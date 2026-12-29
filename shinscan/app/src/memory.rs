//! Explicit byte accounting and reservations for CPU pixel buffers, GPU residency,
//! and private scratch disk storage.
//!
//! Shared `Arc` buffers carry one [`ByteLease`] inside the shared allocation so duplicates
//! and split items never double-count memory, and bytes are released automatically on last
//! owner drop, cancellation, or error.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static GAUGE_CPU_CAPTURES: procwatch::Gauge = procwatch::Gauge::heap("shinscan.cpu.captures");
static GAUGE_CPU_RENDERS: procwatch::Gauge = procwatch::Gauge::heap("shinscan.cpu.renders");
static GAUGE_CPU_THUMBS: procwatch::Gauge = procwatch::Gauge::heap("shinscan.cpu.thumbnails");
static GAUGE_CPU_OTHER: procwatch::Gauge = procwatch::Gauge::heap("shinscan.cpu.other");
static GAUGE_GPU_TEXTURES: procwatch::Gauge = procwatch::Gauge::new("shinscan.gpu.textures");
static GAUGE_DISK_SCRATCH: procwatch::Gauge = procwatch::Gauge::new("shinscan.disk.scratch");

fn owner_gauge(owner: MemoryOwner) -> &'static procwatch::Gauge {
    match owner {
        MemoryOwner::DecodedCapture | MemoryOwner::Incoming => &GAUGE_CPU_CAPTURES,
        MemoryOwner::Render | MemoryOwner::Marked => &GAUGE_CPU_RENDERS,
        MemoryOwner::Thumbnail => &GAUGE_CPU_THUMBS,
        MemoryOwner::WorkerScratch | MemoryOwner::QueuedWork => &GAUGE_CPU_OTHER,
    }
}

/// Concise telemetry summary reported to `App::dev_stats` (zero overhead when unopened).
pub fn dev_stats_line() -> String {
    let mb = |b: i64| format!("{:.1}M", b.max(0) as f64 / (1024.0 * 1024.0));
    let rss = procwatch::memory_usage()
        .resident
        .map(|b| format!("rss {}", procwatch::mb(b)))
        .unwrap_or_else(|| "rss -".into());
    format!(
        "{rss} | cap {} ren {} thm {} gpu {} scr {}",
        mb(GAUGE_CPU_CAPTURES.get()),
        mb(GAUGE_CPU_RENDERS.get()),
        mb(GAUGE_CPU_THUMBS.get()),
        mb(GAUGE_GPU_TEXTURES.get()),
        mb(GAUGE_DISK_SCRATCH.get()),
    )
}

/// Owner category for CPU memory reservations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum MemoryOwner {
    Incoming = 0,
    DecodedCapture = 1,
    Render = 2,
    Marked = 3,
    WorkerScratch = 4,
    QueuedWork = 5,
    Thumbnail = 6,
}

impl MemoryOwner {
    pub const COUNT: usize = 7;

    pub const fn label(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::DecodedCapture => "decoded_captures",
            Self::Render => "renders",
            Self::Marked => "marked",
            Self::WorkerScratch => "worker_scratch",
            Self::QueuedWork => "queued_work",
            Self::Thumbnail => "thumbnails",
        }
    }
}

/// Returned when a reservation exceeds the configured CPU budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetError {
    pub owner: MemoryOwner,
    pub requested: u64,
    pub used: u64,
    pub limit: u64,
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CPU memory budget exceeded for {} (requested {:.1} MiB, used {:.1} / {:.1} MiB)",
            self.owner.label(),
            self.requested as f64 / (1024.0 * 1024.0),
            self.used as f64 / (1024.0 * 1024.0),
            self.limit as f64 / (1024.0 * 1024.0),
        )
    }
}

impl std::error::Error for BudgetError {}

/// Point-in-time snapshot of tracked CPU bytes by owner and high-water marks.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct CpuBudgetSnapshot {
    pub limit_bytes: u64,
    pub used_bytes: u64,
    pub hwm_bytes: u64,
    pub incoming: u64,
    pub decoded_captures: u64,
    pub renders: u64,
    pub marked: u64,
    pub worker_scratch: u64,
    pub queued_work: u64,
    pub thumbnails: u64,
}

/// Lock-free CPU byte budget shared across the UI thread and worker threads.
pub struct CpuBudget {
    limit_bytes: AtomicU64,
    used_total: AtomicU64,
    hwm_total: AtomicU64,
    by_owner: [AtomicU64; MemoryOwner::COUNT],
    hwm_by_owner: [AtomicU64; MemoryOwner::COUNT],
}

impl CpuBudget {
    /// Picks a safe default CPU pixel budget from measured host RAM headroom
    /// (`clamp(35% of RAM, 512 MiB, 2 GiB)`), overridden by `SHINSCAN_MEMORY_BUDGET_MIB` when set.
    pub fn default_limit_bytes() -> u64 {
        if let Ok(val) = std::env::var("SHINSCAN_MEMORY_BUDGET_MIB") {
            if let Ok(mib) = val.trim().parse::<u64>() {
                if mib >= 4 {
                    return mib.saturating_mul(1024 * 1024);
                }
            }
        }
        let sys_bytes = system_ram_bytes().unwrap_or(8u64 << 30);
        let target = sys_bytes.saturating_mul(35) / 100;
        target.clamp(512u64 << 20, 2u64 << 30)
    }

    pub fn new(limit_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            limit_bytes: AtomicU64::new(limit_bytes.max(1)),
            used_total: AtomicU64::new(0),
            hwm_total: AtomicU64::new(0),
            by_owner: std::array::from_fn(|_| AtomicU64::new(0)),
            hwm_by_owner: std::array::from_fn(|_| AtomicU64::new(0)),
        })
    }

    pub fn limit_bytes(&self) -> u64 {
        self.limit_bytes.load(Ordering::Relaxed)
    }

    pub fn set_limit_bytes(&self, limit_bytes: u64) {
        self.limit_bytes.store(limit_bytes.max(1), Ordering::Relaxed);
    }

    pub fn used_bytes(&self) -> u64 {
        self.used_total.load(Ordering::Relaxed)
    }

    pub fn owner_bytes(&self, owner: MemoryOwner) -> u64 {
        self.by_owner[owner as usize].load(Ordering::Relaxed)
    }

    pub fn available_bytes(&self) -> u64 {
        self.limit_bytes().saturating_sub(self.used_bytes())
    }

    /// Reserves `bytes` under `owner` if `used + bytes <= limit`. Never blocks or holds locks.
    pub fn try_reserve(self: &Arc<Self>, owner: MemoryOwner, bytes: u64) -> Result<ByteLease, BudgetError> {
        if bytes == 0 {
            return Ok(ByteLease { budget: Arc::clone(self), owner, bytes: 0 });
        }
        loop {
            let cur = self.used_total.load(Ordering::Acquire);
            let limit = self.limit_bytes.load(Ordering::Relaxed);
            let Some(next) = cur.checked_add(bytes) else {
                return Err(BudgetError { owner, requested: bytes, used: cur, limit });
            };
            if next > limit {
                return Err(BudgetError { owner, requested: bytes, used: cur, limit });
            }
            if self
                .used_total
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                bump_max(&self.hwm_total, next);
                let owner_next = self.by_owner[owner as usize].fetch_add(bytes, Ordering::AcqRel) + bytes;
                bump_max(&self.hwm_by_owner[owner as usize], owner_next);
                owner_gauge(owner).add(bytes as usize);
                return Ok(ByteLease { budget: Arc::clone(self), owner, bytes });
            }
        }
    }

    /// Records `bytes` for an already-existing or pinned allocation even if currently over the
    /// soft budget (the caller should run eviction promptly).
    pub fn account_existing(self: &Arc<Self>, owner: MemoryOwner, bytes: u64) -> ByteLease {
        if bytes > 0 {
            let next = self.used_total.fetch_add(bytes, Ordering::AcqRel) + bytes;
            bump_max(&self.hwm_total, next);
            let owner_next = self.by_owner[owner as usize].fetch_add(bytes, Ordering::AcqRel) + bytes;
            bump_max(&self.hwm_by_owner[owner as usize], owner_next);
            owner_gauge(owner).add(bytes as usize);
        }
        ByteLease { budget: Arc::clone(self), owner, bytes }
    }

    pub fn snapshot(&self) -> CpuBudgetSnapshot {
        CpuBudgetSnapshot {
            limit_bytes: self.limit_bytes.load(Ordering::Relaxed),
            used_bytes: self.used_total.load(Ordering::Relaxed),
            hwm_bytes: self.hwm_total.load(Ordering::Relaxed),
            incoming: self.owner_bytes(MemoryOwner::Incoming),
            decoded_captures: self.owner_bytes(MemoryOwner::DecodedCapture),
            renders: self.owner_bytes(MemoryOwner::Render),
            marked: self.owner_bytes(MemoryOwner::Marked),
            worker_scratch: self.owner_bytes(MemoryOwner::WorkerScratch),
            queued_work: self.owner_bytes(MemoryOwner::QueuedWork),
            thumbnails: self.owner_bytes(MemoryOwner::Thumbnail),
        }
    }
}

fn bump_max(slot: &AtomicU64, value: u64) {
    let mut cur = slot.load(Ordering::Relaxed);
    while value > cur {
        match slot.compare_exchange_weak(cur, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

/// RAII byte reservation released automatically when the last owner drops.
pub struct ByteLease {
    budget: Arc<CpuBudget>,
    owner: MemoryOwner,
    bytes: u64,
}

impl fmt::Debug for ByteLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByteLease")
            .field("owner", &self.owner)
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl ByteLease {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn owner(&self) -> MemoryOwner {
        self.owner
    }

    /// Releases excess reserved bytes after a buffer shrinks or finishes compacting.
    pub fn shrink(&mut self, new_bytes: u64) {
        if new_bytes < self.bytes {
            let delta = self.bytes - new_bytes;
            self.bytes = new_bytes;
            self.budget.by_owner[self.owner as usize].fetch_sub(delta, Ordering::AcqRel);
            self.budget.used_total.fetch_sub(delta, Ordering::AcqRel);
            owner_gauge(self.owner).sub(delta as usize);
        }
    }
}

impl Drop for ByteLease {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.budget.by_owner[self.owner as usize].fetch_sub(self.bytes, Ordering::AcqRel);
            self.budget.used_total.fetch_sub(self.bytes, Ordering::AcqRel);
            owner_gauge(self.owner).sub(self.bytes as usize);
        }
    }
}

/// Separate accounting for GPU scan texture residency (kept distinct from CPU RAM).
pub struct GpuBudget {
    pub limit_bytes: AtomicU64,
    pub resident_bytes: AtomicU64,
    pub hwm_bytes: AtomicU64,
}

impl GpuBudget {
    pub fn new(limit_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            limit_bytes: AtomicU64::new(limit_bytes),
            resident_bytes: AtomicU64::new(0),
            hwm_bytes: AtomicU64::new(0),
        })
    }

    pub fn record_resident(&self, bytes: u64) {
        self.resident_bytes.store(bytes, Ordering::Relaxed);
        bump_max(&self.hwm_bytes, bytes);
        GAUGE_GPU_TEXTURES.set(bytes as usize);
    }
}

/// Separate accounting for disposable private session-cache files (never counts permanent masters).
pub struct ScratchDiskBudget {
    limit_bytes: AtomicU64,
    used_bytes: AtomicU64,
    hwm_bytes: AtomicU64,
}

impl ScratchDiskBudget {
    pub const DEFAULT_LIMIT_BYTES: u64 = 2u64 << 30;

    pub fn new(limit_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            limit_bytes: AtomicU64::new(limit_bytes.max(1)),
            used_bytes: AtomicU64::new(0),
            hwm_bytes: AtomicU64::new(0),
        })
    }

    pub fn set_limit_bytes(&self, limit: u64) {
        self.limit_bytes.store(limit.max(1), Ordering::Relaxed);
    }

    pub fn used_bytes(&self) -> u64 {
        self.used_bytes.load(Ordering::Relaxed)
    }

    pub fn limit_bytes(&self) -> u64 {
        self.limit_bytes.load(Ordering::Relaxed)
    }

    pub fn try_reserve(&self, bytes: u64) -> Result<(), String> {
        loop {
            let cur = self.used_bytes.load(Ordering::Acquire);
            let limit = self.limit_bytes.load(Ordering::Relaxed);
            let next = cur.checked_add(bytes).ok_or("scratch disk overflow")?;
            if next > limit {
                return Err(format!(
                    "session cache disk budget exceeded ({:.1} + {:.1} > {:.1} MiB)",
                    cur as f64 / (1024.0 * 1024.0),
                    bytes as f64 / (1024.0 * 1024.0),
                    limit as f64 / (1024.0 * 1024.0),
                ));
            }
            if self
                .used_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                bump_max(&self.hwm_bytes, next);
                GAUGE_DISK_SCRATCH.set(next as usize);
                return Ok(());
            }
        }
    }

    pub fn release(&self, bytes: u64) {
        let prev = self.used_bytes.fetch_sub(bytes.min(self.used_bytes.load(Ordering::Acquire)), Ordering::AcqRel);
        GAUGE_DISK_SCRATCH.set(prev.saturating_sub(bytes) as usize);
    }
}

/// All three resource budgets kept explicitly separate.
#[derive(Clone)]
pub struct ResourceBudgets {
    pub cpu: Arc<CpuBudget>,
    pub gpu: Arc<GpuBudget>,
    pub scratch_disk: Arc<ScratchDiskBudget>,
}

impl Default for ResourceBudgets {
    fn default() -> Self {
        Self {
            cpu: CpuBudget::new(CpuBudget::default_limit_bytes()),
            gpu: GpuBudget::new(crate::gpu::MAX_GPU_TEX_BYTES),
            scratch_disk: ScratchDiskBudget::new(ScratchDiskBudget::DEFAULT_LIMIT_BYTES),
        }
    }
}

fn system_ram_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
                return Some(kb.saturating_mul(1024));
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_reservations_enforce_limits_and_release_on_last_owner_drop() {
        let b = CpuBudget::new(1000);
        let l1 = b.try_reserve(MemoryOwner::DecodedCapture, 600).unwrap();
        let l2 = b.try_reserve(MemoryOwner::Render, 300).unwrap();
        assert_eq!(b.used_bytes(), 900);
        assert_eq!(b.owner_bytes(MemoryOwner::DecodedCapture), 600);
        assert_eq!(b.owner_bytes(MemoryOwner::Render), 300);

        // Exhaustion is deterministic.
        let err = b.try_reserve(MemoryOwner::Marked, 200).unwrap_err();
        assert_eq!(err.used, 900);
        assert_eq!(err.limit, 1000);

        // Shared Arc counts once and releases on last drop.
        let shared = Arc::new(l1);
        let clone = Arc::clone(&shared);
        assert_eq!(b.used_bytes(), 900);
        drop(shared);
        assert_eq!(b.used_bytes(), 900);
        drop(clone);
        assert_eq!(b.used_bytes(), 300);
        assert_eq!(b.owner_bytes(MemoryOwner::DecodedCapture), 0);

        // Now the previously rejected reservation succeeds.
        let mut l3 = b.try_reserve(MemoryOwner::Marked, 500).unwrap();
        assert_eq!(b.used_bytes(), 800);
        l3.shrink(200);
        assert_eq!(b.used_bytes(), 500);
        drop((l2, l3));
        assert_eq!(b.used_bytes(), 0);
        assert_eq!(b.snapshot().hwm_bytes, 900);
    }

    #[test]
    fn cpu_gpu_and_scratch_disk_accounting_stay_separate() {
        let rb = ResourceBudgets::default();
        rb.cpu.set_limit_bytes(1024);
        rb.scratch_disk.set_limit_bytes(2048);
        let _c = rb.cpu.try_reserve(MemoryOwner::Incoming, 512).unwrap();
        rb.gpu.record_resident(256 << 20);
        rb.scratch_disk.try_reserve(1024).unwrap();
        assert_eq!(rb.cpu.used_bytes(), 512);
        assert_eq!(rb.gpu.resident_bytes.load(Ordering::Relaxed), 256 << 20);
        assert_eq!(rb.scratch_disk.used_bytes(), 1024);
        assert!(rb.scratch_disk.try_reserve(1500).is_err());
        rb.scratch_disk.release(1024);
        assert_eq!(rb.scratch_disk.used_bytes(), 0);
    }
}
