//! Shared capture store, verified backing state, LRU byte-budget eviction,
//! session-cache hygiene, and orphan/staging recovery.
//!
//! Every acquired scan or opened file becomes one [`CaptureRecord`] keyed by stable
//! `capture_id`. Duplicates and multi-item splits reference the same `capture_id` so pixels,
//! source facts, overview, and backing state are never duplicated.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use shinscan_image::{
    Image16, MasterFormat, NativeImage, NativePixelLayout, SourceFacts,
};

use crate::memory::{ByteLease, CpuBudget, MemoryOwner, ResourceBudgets, ScratchDiskBudget};
use crate::{OriginalSaveState, jobs};

/// Resident native-precision capture pixels plus their single shared CPU byte lease.
#[derive(Debug)]
pub struct ResidentCapture {
    /// Shared with the pages that show it unchanged.
    pub native: Arc<NativeImage>,
    _lease: ByteLease,
}

impl ResidentCapture {
    pub fn new(native: NativeImage, lease: ByteLease) -> Arc<Self> {
        Arc::new(Self { native: Arc::new(native), _lease: lease })
    }

    pub fn bytes(&self) -> u64 {
        self._lease.bytes()
    }
}

/// Resident rendered or marked image paired with its single shared CPU byte lease.
pub struct ResidentImage {
    pub image: Arc<NativeImage>,
    _lease: ByteLease,
}

impl ResidentImage {
    pub fn new(image: Arc<NativeImage>, lease: ByteLease) -> Arc<Self> {
        Arc::new(Self { image, _lease: lease })
    }

    pub fn bytes(&self) -> u64 {
        self._lease.bytes()
    }
}

/// Snapshot of storage policy captured when an acquisition starts.
#[derive(Clone, Debug)]
pub struct CaptureSavePolicy {
    pub keep_originals: bool,
    pub save_plan: jobs::SavePlan,
    /// Only when explicitly permitted may a Keep-originals-off capture spill to a private,
    /// bounded, disposable session cache; otherwise unsaved captures remain pinned in RAM.
    pub allow_session_cache: bool,
}

/// Durable or disposable backing file that can losslessly reload an evicted capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackingState {
    /// No verified file backing exists; the in-memory copy is the sole recoverable copy.
    None,
    /// Permanent, verified lossless master in the Originals archive (never evicted or deleted).
    VerifiedMaster {
        path: PathBuf,
        format: MasterFormat,
        bytes: u64,
        crc32: u32,
    },
    /// User-opened image file on disk (read-only reference; never deleted).
    /// `page_index` selects the 0-based IFD for multi-page TIFFs (`None` for single-image files).
    OpenedFile {
        path: PathBuf,
        bytes: u64,
        page_index: Option<usize>,
    },
    /// Explicitly permitted, bounded private session cache file (deleted on exit).
    SessionCache {
        path: PathBuf,
        format: MasterFormat,
        bytes: u64,
        crc32: u32,
    },
}

impl BackingState {
    pub fn is_reloadable(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn path(&self) -> Option<&PathBuf> {
        match self {
            Self::None => None,
            Self::VerifiedMaster { path, .. }
            | Self::OpenedFile { path, .. }
            | Self::SessionCache { path, .. } => Some(path),
        }
    }

    pub fn is_permanent_master(&self) -> bool {
        matches!(self, Self::VerifiedMaster { .. })
    }
}

/// Shared capture record owned by [`CaptureStore`] and referenced by `Page.capture_id`.
pub struct CaptureRecord {
    pub capture_id: u64,
    pub size: (u32, u32),
    pub srgb: bool,
    pub layout: NativePixelLayout,
    pub source_meta: Arc<SourceFacts>,
    /// Small reduced overview kept resident even after full pixels are evicted.
    pub overview: Arc<Image16>,
    _overview_lease: ByteLease,
    /// Full-resolution native pixels when resident; `None` when evicted to verified backing.
    pub resident: Option<Arc<ResidentCapture>>,
    pub backing: BackingState,
    pub save_state: OriginalSaveState,
    pub policy: CaptureSavePolicy,
    /// Active operation pins (render, export, edit, or failed save).
    pub pins: u32,
    pub last_used_tick: u64,
    /// Monotonic reload generation so stale/cancelled reloads are discarded.
    pub reload_gen: u64,
    pub reloading: bool,
    /// Explicit error when a backing file is missing, moved, or corrupted.
    pub backing_error: Option<String>,
}

impl CaptureRecord {
    pub fn is_resident(&self) -> bool {
        self.resident.is_some()
    }

    pub fn resident_bytes(&self) -> u64 {
        self.resident.as_ref().map_or(0, |r| r.bytes())
    }

    /// True when this capture holds the sole recoverable copy (must remain pinned).
    pub fn is_sole_recoverable_copy(&self) -> bool {
        !self.backing.is_reloadable() || matches!(self.save_state, OriginalSaveState::Failed(_))
    }

    /// Whether full-resolution resident pixels may be evicted safely right now.
    pub fn can_evict(&self, active_capture_id: Option<u64>) -> bool {
        self.resident.is_some()
            && self.pins == 0
            && active_capture_id != Some(self.capture_id)
            && self.backing.is_reloadable()
            && self.backing_error.is_none()
            && !matches!(
                self.save_state,
                OriginalSaveState::Queued | OriginalSaveState::Failed(_)
            )
    }
}

/// Summary returned by an eviction pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvictionReport {
    pub freed_bytes: u64,
    pub evicted_marked: usize,
    pub evicted_renders: usize,
    pub evicted_captures: usize,
}

/// Central store of shared captures keyed by `capture_id`.
#[derive(Default)]
pub struct CaptureStore {
    records: HashMap<u64, CaptureRecord>,
    tick: u64,
    pub session_cache_dir: Option<PathBuf>,
    pub evictions_marked: u64,
    pub evictions_renders: u64,
    pub evictions_captures: u64,
}

impl CaptureStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    pub fn get(&self, capture_id: u64) -> Option<&CaptureRecord> {
        self.records.get(&capture_id)
    }

    pub fn get_mut(&mut self, capture_id: u64) -> Option<&mut CaptureRecord> {
        self.records.get_mut(&capture_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &CaptureRecord)> {
        self.records.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&u64, &mut CaptureRecord)> {
        self.records.iter_mut()
    }

    pub fn touch(&mut self, capture_id: u64) {
        let t = self.next_tick();
        if let Some(rec) = self.records.get_mut(&capture_id) {
            rec.last_used_tick = t;
        }
    }

    pub fn pin(&mut self, capture_id: u64) {
        if let Some(rec) = self.records.get_mut(&capture_id) {
            rec.pins = rec.pins.saturating_add(1);
        }
    }

    pub fn unpin(&mut self, capture_id: u64) {
        if let Some(rec) = self.records.get_mut(&capture_id) {
            rec.pins = rec.pins.saturating_sub(1);
        }
    }

    /// Registers a newly acquired or opened capture in compact native layout, builds its
    /// lightweight overview, and accounts both under the shared [`CpuBudget`].
    #[cfg(test)]
    pub fn insert_from_rgba16(
        &mut self,
        capture_id: u64,
        img: &Image16,
        source_meta: Arc<SourceFacts>,
        backing: BackingState,
        save_state: OriginalSaveState,
        policy: CaptureSavePolicy,
        cpu: &Arc<CpuBudget>,
    ) -> &CaptureRecord {
        let native = NativeImage::from_rgba16_with_facts(img, &source_meta);
        self.insert_native(capture_id, native, source_meta, backing, save_state, policy, cpu)
    }

    /// Registers a capture whose `ResidentCapture` and `overview` were already built and
    /// accounted on a worker thread (zero extra copy or double-counting).
    pub fn insert_resident(
        &mut self,
        capture_id: u64,
        resident: Arc<ResidentCapture>,
        overview: Arc<Image16>,
        source_meta: Arc<SourceFacts>,
        backing: BackingState,
        save_state: OriginalSaveState,
        policy: CaptureSavePolicy,
        cpu: &Arc<CpuBudget>,
    ) -> &CaptureRecord {
        let size = resident.native.size();
        let srgb = resident.native.srgb;
        let layout = resident.native.layout;
        let ov_bytes = (overview.data.capacity() as u64).saturating_mul(2);
        let ov_lease = cpu.account_existing(MemoryOwner::Thumbnail, ov_bytes);
        let t = self.next_tick();
        let rec = CaptureRecord {
            capture_id,
            size,
            srgb,
            layout,
            source_meta,
            overview,
            _overview_lease: ov_lease,
            resident: Some(resident),
            backing,
            save_state,
            policy,
            pins: 0,
            last_used_tick: t,
            reload_gen: 0,
            reloading: false,
            backing_error: None,
        };
        self.records.insert(capture_id, rec);
        self.records.get(&capture_id).unwrap()
    }

    /// Registers a capture directly from an already-compact [`NativeImage`].
    pub fn insert_native(
        &mut self,
        capture_id: u64,
        native: NativeImage,
        source_meta: Arc<SourceFacts>,
        backing: BackingState,
        save_state: OriginalSaveState,
        policy: CaptureSavePolicy,
        cpu: &Arc<CpuBudget>,
    ) -> &CaptureRecord {
        let size = native.size();
        let srgb = native.srgb;
        let layout = native.layout;
        let overview = Arc::new(native.reduce(jobs::THUMB_MAX));
        let ov_bytes = (overview.data.capacity() as u64).saturating_mul(2);
        let ov_lease = cpu.account_existing(MemoryOwner::Thumbnail, ov_bytes);
        let cap_bytes = native.capacity_bytes() as u64;
        let cap_lease = cpu.account_existing(MemoryOwner::DecodedCapture, cap_bytes);
        let resident = ResidentCapture::new(native, cap_lease);
        let t = self.next_tick();
        let rec = CaptureRecord {
            capture_id,
            size,
            srgb,
            layout,
            source_meta,
            overview,
            _overview_lease: ov_lease,
            resident: Some(resident),
            backing,
            save_state,
            policy,
            pins: 0,
            last_used_tick: t,
            reload_gen: 0,
            reloading: false,
            backing_error: None,
        };
        self.records.insert(capture_id, rec);
        self.records.get(&capture_id).unwrap()
    }

    /// Removes capture records no longer referenced by any page or skipped blank.
    /// Permanent masters are NEVER deleted; only owned `SessionCache` files are removed.
    pub fn prune_unreferenced(&mut self, live_ids: &HashSet<u64>, scratch: &ScratchDiskBudget) {
        let dead: Vec<u64> = self
            .records
            .keys()
            .copied()
            .filter(|id| !live_ids.contains(id))
            .collect();
        for id in dead {
            if let Some(rec) = self.records.remove(&id) {
                if let BackingState::SessionCache { path, bytes, .. } = rec.backing {
                    let _ = std::fs::remove_file(&path);
                    scratch.release(bytes);
                }
            }
        }
    }

    /// Evicts inactive buffers until `cpu.used_bytes() + needed_bytes <= cpu.limit_bytes()`
    /// (or until no more evictable buffers remain).
    ///
    /// Order:
    /// 1. Inactive `Page.marked` copies (LRU, breaking ties by largest byte cost)
    /// 2. Inactive `Page.rendered` copies (LRU, breaking ties by largest byte cost)
    /// 3. Inactive decoded `CaptureRecord.resident` with verified backing (LRU, largest first)
    ///
    /// Never evicts pinned captures, active page/capture, or the sole recoverable copy of an
    /// unsaved/failed capture. Never deletes any permanent master.
    pub fn evict_for_budget(
        &mut self,
        budgets: &ResourceBudgets,
        pages: &mut [crate::doc::Page],
        skipped_blanks: &mut [crate::doc::Page],
        active_page_id: Option<u64>,
        active_capture_id: Option<u64>,
        needed_bytes: u64,
    ) -> EvictionReport {
        let mut report = EvictionReport::default();
        let limit = budgets.cpu.limit_bytes();
        let need_to_free = || -> bool {
            budgets.cpu.used_bytes().saturating_add(needed_bytes) > limit
        };
        if !need_to_free() {
            return report;
        }

        // Phase 1: Evict inactive marked copies (oldest LRU first, largest byte cost tie-break).
        let mut marked_candidates: Vec<(bool, usize, u64, u64)> = Vec::new();
        for (idx, p) in pages.iter().enumerate() {
            if Some(p.id) != active_page_id && p.marked_lease.is_some() {
                let bytes = p.marked_lease.as_ref().map_or(0, |r| r.bytes());
                marked_candidates.push((false, idx, p.last_used_tick, bytes));
            }
        }
        for (idx, p) in skipped_blanks.iter().enumerate() {
            if p.marked_lease.is_some() {
                let bytes = p.marked_lease.as_ref().map_or(0, |r| r.bytes());
                marked_candidates.push((true, idx, p.last_used_tick, bytes));
            }
        }
        marked_candidates.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| b.3.cmp(&a.3)));
        for (is_blank, idx, _, bytes) in marked_candidates {
            if !need_to_free() {
                return report;
            }
            let page = if is_blank { &mut skipped_blanks[idx] } else { &mut pages[idx] };
            page.marked = None;
            page.marked_lease = None;
            report.freed_bytes = report.freed_bytes.saturating_add(bytes);
            report.evicted_marked += 1;
            self.evictions_marked += 1;
        }

        // Phase 2: Evict inactive rendered copies. A page that shows its scan unchanged has none
        // (0 bytes): it goes with its capture.
        let mut render_candidates: Vec<(bool, usize, u64, u64)> = Vec::new();
        for (idx, p) in pages.iter().enumerate() {
            if Some(p.id) != active_page_id && p.rendered.is_some() && !p.pending {
                let bytes = p
                    .rendered_lease
                    .as_ref()
                    .map_or_else(|| p.rendered.as_ref().map_or(0, |r| r.capacity_bytes() as u64), |l| l.bytes());
                if bytes == 0 {
                    continue;
                }
                render_candidates.push((false, idx, p.last_used_tick, bytes));
            }
        }
        for (idx, p) in skipped_blanks.iter().enumerate() {
            if p.rendered.is_some() {
                let bytes = p
                    .rendered_lease
                    .as_ref()
                    .map_or_else(|| p.rendered.as_ref().map_or(0, |r| r.capacity_bytes() as u64), |l| l.bytes());
                render_candidates.push((true, idx, p.last_used_tick, bytes));
            }
        }
        render_candidates.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| b.3.cmp(&a.3)));
        for (is_blank, idx, _, bytes) in render_candidates {
            if !need_to_free() {
                return report;
            }
            let page = if is_blank { &mut skipped_blanks[idx] } else { &mut pages[idx] };
            page.marked = None;
            page.marked_lease = None;
            page.rendered = None;
            page.rendered_lease = None;
            report.freed_bytes = report.freed_bytes.saturating_add(bytes);
            report.evicted_renders += 1;
            self.evictions_renders += 1;
        }

        // Phase 3: Evict inactive decoded captures that have verified reloadable backing.
        let mut cap_candidates: Vec<(u64, u64, u64)> = self
            .records
            .values()
            .filter(|rec| rec.can_evict(active_capture_id))
            .map(|rec| (rec.capture_id, rec.last_used_tick, rec.resident_bytes()))
            .collect();
        cap_candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.cmp(&a.2)));
        for (capture_id, _, bytes) in cap_candidates {
            if !need_to_free() {
                return report;
            }
            if let Some(rec) = self.records.get_mut(&capture_id) {
                if rec.can_evict(active_capture_id) {
                    let scan = rec.resident.take().map(|r| r.native.clone());
                    for p in pages.iter_mut().chain(skipped_blanks.iter_mut()) {
                        if p.rendered.as_ref().zip(scan.as_ref()).is_some_and(|(r, scan)| Arc::ptr_eq(r, scan)) {
                            (p.rendered, p.rendered_lease) = (None, None);
                            report.evicted_renders += 1;
                            self.evictions_renders += 1;
                        }
                    }
                    report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                    report.evicted_captures += 1;
                    self.evictions_captures += 1;
                }
            }
        }

        report
    }

    /// Ensures this session's private disposable session-cache directory exists (only created
    /// when `allow_session_cache` is explicitly enabled and spilling is needed).
    pub fn ensure_session_cache_dir(&mut self, session_id: &str) -> Result<PathBuf, String> {
        if let Some(dir) = &self.session_cache_dir {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            return Ok(dir.clone());
        }
        let name = format!("shinscan-session-cache-{}-{session_id}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        self.session_cache_dir = Some(dir.clone());
        Ok(dir)
    }

    /// Cleans ONLY transient files created inside this session's private session cache directory.
    /// Never touches permanent Originals masters or user-opened files.
    pub fn cleanup_session_cache(&mut self, scratch: &ScratchDiskBudget) {
        for rec in self.records.values_mut() {
            if let BackingState::SessionCache { path, bytes, .. } = &rec.backing {
                let _ = std::fs::remove_file(path);
                scratch.release(*bytes);
                rec.backing = BackingState::None;
            }
        }
        if let Some(dir) = self.session_cache_dir.take() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Counts resident captures currently held in RAM.
    pub fn resident_count(&self) -> usize {
        self.records.values().filter(|r| r.is_resident()).count()
    }

    /// Total resident bytes across all captures (counted once per capture).
    pub fn total_resident_bytes(&self) -> u64 {
        self.records.values().map(CaptureRecord::resident_bytes).sum()
    }
}

/// Detects orphaned `*-original.{png,tif}` files in `session_dir` that exist on disk
/// without a corresponding entry in `captures.json` (e.g., interrupted publication).
/// Preserves damaged `captures.json` untouched and returns an error if the index is unreadable.
pub fn detect_orphaned_masters(session_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let index_path = session_dir.join("captures.json");
    let indexed: HashSet<String> = match std::fs::read(&index_path) {
        Ok(bytes) => {
            let entries: Vec<serde_json::Value> = serde_json::from_slice(&bytes)
                .map_err(|e| format!("Damaged index {} preserved untouched: {e}", index_path.display()))?;
            entries
                .iter()
                .filter_map(|v| v.get("file").and_then(|f| f.as_str()).map(str::to_owned))
                .collect()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashSet::new(),
        Err(e) => return Err(format!("{}: {e}", index_path.display())),
    };
    let mut orphans = Vec::new();
    let Ok(rd) = std::fs::read_dir(session_dir) else {
        return Ok(orphans);
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        let is_master = lower.ends_with("-original.png") || lower.ends_with("-original.tif");
        if is_master && !indexed.contains(&name) {
            orphans.push(entry.path());
        }
    }
    orphans.sort();
    Ok(orphans)
}

/// How long a crashed session's cache stays when it holds scans: with Keep originals off they
/// can be the only copy.
const CACHE_GRACE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Removes ONLY abandoned private session-cache directories created by dead ShinScan processes:
/// empty ones at once, ones with files a week after the last was written.
pub fn cleanup_abandoned_session_caches() -> usize {
    cleanup_session_caches_in(&std::env::temp_dir(), SystemTime::now())
}

fn cleanup_session_caches_in(base: &Path, now: SystemTime) -> usize {
    let Ok(rd) = std::fs::read_dir(base) else {
        return 0;
    };
    let my_pid = std::process::id();
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix("shinscan-session-cache-") {
            if let Some(pid_str) = rest.split('-').next() {
                if let Ok(pid) = pid_str.parse::<u32>() {
                    let path = entry.path();
                    let Some(written) = path.is_dir().then(|| last_written(&path)).flatten() else { continue };
                    if pid == my_pid || writer_may_live(pid, written) {
                        continue;
                    }
                    // `remove_dir` only ever removes an empty directory.
                    let gone = std::fs::remove_dir(&path).is_ok()
                        || (now.duration_since(written).is_ok_and(|age| age > CACHE_GRACE) && std::fs::remove_dir_all(&path).is_ok());
                    removed += usize::from(gone);
                }
            }
        }
    }
    removed
}

/// Removes ONLY ShinScan-owned abandoned staging temp files in `dir` left by dead processes.
/// Never touches active processes' temp files, permanent masters, `captures.json`, or user files.
pub fn cleanup_abandoned_staging(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let my_pid = std::process::id();
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = parse_staging_pid(&name);
        if let Some(pid) = pid {
            let Ok(written) = entry.metadata().and_then(|m| m.modified()) else { continue };
            if pid != my_pid && !writer_may_live(pid, written) && !in_use(&entry.path()) {
                if std::fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

fn parse_staging_pid(name: &str) -> Option<u32> {
    if let Some(rest) = name.strip_prefix(".shinscan-") {
        if rest.contains(".tmp.") {
            return rest.split('-').next()?.parse().ok();
        }
    }
    if name.starts_with('.') {
        if let Some((_, after)) = name.split_once(".shinscan-tmp-") {
            return after.split('-').next()?.parse().ok();
        }
    }
    None
}

/// When `dir` or a file directly in it was last written. None when that can't be read for all.
fn last_written(dir: &Path) -> Option<SystemTime> {
    let mut newest = std::fs::metadata(dir).and_then(|m| m.modified()).ok()?;
    for entry in std::fs::read_dir(dir).ok()? {
        newest = newest.max(entry.ok()?.metadata().ok()?.modified().ok()?);
    }
    Some(newest)
}

/// Whether some program has the file open, here or, on a shared folder, on another computer.
fn in_use(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(path).is_err()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// What the system says about a process id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Process {
    Gone,
    /// Running, started at this time.
    Since(SystemTime),
    Unknown,
}

/// Whether the process that wrote something at `written` may still run. Process ids are used
/// again: one that started after the write belongs to another process. Unclear counts as yes.
fn writer_may_live(pid: u32, written: SystemTime) -> bool {
    may_have_written(process(pid), written)
}

fn may_have_written(p: Process, written: SystemTime) -> bool {
    match p {
        Process::Gone => false,
        // Two seconds for file systems that keep coarse times.
        Process::Since(start) => start <= written + Duration::from_secs(2),
        Process::Unknown => true,
    }
}

#[cfg(windows)]
fn process(pid: u32) -> Process {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    if pid == 0 {
        return Process::Gone;
    }
    // SAFETY: plain calls with valid out-pointers; the handle is closed before returning.
    unsafe {
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => h,
            // The documented answer for an id no process has. Anything else, such as no access, is unclear.
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Process::Gone,
            Err(_) => return Process::Unknown,
        };
        let ended = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        let (mut start, mut exit, mut kernel, mut user) = <(FILETIME, FILETIME, FILETIME, FILETIME)>::default();
        let times = GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        if ended {
            return Process::Gone;
        }
        // 100 ns steps since 1601; Unix time starts 11,644,473,600 s later.
        let ticks = (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime);
        match (times, ticks.checked_sub(116_444_736_000_000_000)) {
            (Ok(()), Some(t)) => Process::Since(SystemTime::UNIX_EPOCH + Duration::from_nanos(t * 100)),
            _ => Process::Unknown,
        }
    }
}

#[cfg(target_os = "linux")]
fn process(pid: u32) -> Process {
    if Path::new(&format!("/proc/{pid}")).exists() { Process::Unknown } else { Process::Gone }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process(pid: u32) -> Process {
    if pid == 0 { Process::Gone } else { Process::Unknown }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn only_a_writer_that_is_surely_gone_counts_as_gone() {
        let now = SystemTime::now();
        assert!(!may_have_written(Process::Gone, now));
        assert!(may_have_written(Process::Unknown, now), "unclear keeps the file");
        assert!(may_have_written(Process::Since(now - MINUTE), now), "started before the write");
        assert!(!may_have_written(Process::Since(now), now - MINUTE), "the id went to a newer process");
        assert!(writer_may_live(std::process::id(), now), "this process runs");
        assert!(!writer_may_live(99_999_999, now));
    }

    #[cfg(windows)]
    #[test]
    fn the_system_tells_running_reused_and_ended_processes_apart() {
        let mut child = std::process::Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null()).spawn().unwrap();
        let (pid, now) = (child.id(), SystemTime::now());
        assert!(matches!(process(pid), Process::Since(t) if t <= now + MINUTE && t >= now - MINUTE), "{:?}", process(pid));
        assert!(writer_may_live(pid, now + MINUTE));
        assert!(!writer_may_live(pid, now - 10 * MINUTE), "written before this process began");
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(process(pid), Process::Gone, "ended, though its handle is still open");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_somebody_has_open_stays() {
        let dir = std::env::temp_dir().join(format!("shinscan-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".shinscan-99999999-0.tmp.png");
        let open = std::fs::File::create(&path).unwrap();
        assert_eq!(cleanup_abandoned_staging(&dir), 0);
        assert!(path.exists());
        drop(open);
        assert_eq!(cleanup_abandoned_staging(&dir), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_crashed_sessions_scans_stay_for_a_week() {
        let base = std::env::temp_dir().join(format!("shinscan-caches-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache = |pid: u32, id: &str| base.join(format!("shinscan-session-cache-{pid}-{id}"));
        let (empty, full, mine) = (cache(99_999_999, "a"), cache(99_999_999, "b"), cache(std::process::id(), "c"));
        for d in [&empty, &full, &mine] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(full.join("scan.png"), b"only copy").unwrap();
        std::fs::create_dir_all(base.join("something-else")).unwrap();

        let now = SystemTime::now();
        assert_eq!(cleanup_session_caches_in(&base, now), 1);
        assert!(!empty.exists() && full.join("scan.png").exists() && mine.exists());
        assert_eq!(cleanup_session_caches_in(&base, now + CACHE_GRACE - MINUTE), 0);
        assert_eq!(cleanup_session_caches_in(&base, now + CACHE_GRACE + MINUTE), 1);
        assert!(!full.exists() && mine.exists() && base.join("something-else").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn orphan_detection_and_abandoned_staging_cleanup_preserve_valid_and_damaged_files() {
        let dir = std::env::temp_dir().join(format!("shinscan-orphan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Write valid index referencing scan0001-original.png, plus an unindexed orphan master,
        // a dead-PID staging file, an active-PID staging file, and a user file.
        std::fs::write(dir.join("captures.json"), r#"[{"file":"scan0001-original.png"}]"#).unwrap();
        std::fs::write(dir.join("scan0001-original.png"), b"indexed").unwrap();
        std::fs::write(dir.join("scan0002-original.png"), b"orphan").unwrap();
        std::fs::write(dir.join(".shinscan-99999999-0.tmp.png"), b"dead-tmp").unwrap();
        std::fs::write(
            dir.join(format!(".shinscan-{}-1.tmp.png", std::process::id())),
            b"live-tmp",
        )
        .unwrap();
        std::fs::write(dir.join("notes.txt"), b"user").unwrap();

        let orphans = detect_orphaned_masters(&dir).unwrap();
        assert_eq!(orphans, vec![dir.join("scan0002-original.png")]);

        let cleaned = cleanup_abandoned_staging(&dir);
        assert_eq!(cleaned, 1);
        assert!(!dir.join(".shinscan-99999999-0.tmp.png").exists());
        assert!(dir.join(format!(".shinscan-{}-1.tmp.png", std::process::id())).exists());
        assert!(dir.join("scan0001-original.png").exists());
        assert!(dir.join("scan0002-original.png").exists());
        assert!(dir.join("notes.txt").exists());

        // Damaged index is reported and preserved untouched.
        std::fs::write(dir.join("captures.json"), b"[broken").unwrap();
        assert!(detect_orphaned_masters(&dir).is_err());
        assert_eq!(std::fs::read(dir.join("captures.json")).unwrap(), b"[broken");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
