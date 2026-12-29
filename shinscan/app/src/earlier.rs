//! Opening earlier scans again, with everything done to them.
//!
//! Every folder of originals keeps an `edits.json` beside its untouched files: which pages were
//! made from them, in what order, and each page's settings. It is written a moment after a
//! change and when ShinScan closes. The originals themselves are only ever read.
//!
//! Files opened from elsewhere are copied there too, so they stay as easy to find as a scan. Any
//! image put in the Originals folder by hand, or in a folder inside it, is offered as well.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use rune::Tx;
use serde::{Deserialize, Serialize};
use shinscan_devices::{ColorMode, ScanRequest, Source};
use shinscan_image::{CropRect, Item, Mark, NativeImage, PageOptions, SourceColorModel, SourceFacts, Tone};

use crate::identify::Kind;
use crate::jobs::{self, Event};
use crate::page_state::{ActiveModal, PageField, Selection};
use crate::{State, doc, options, sides};

const FILE: &str = "edits.json";
const VERSION: u32 = 1;
/// Changes are written at most this often, in seconds.
const EVERY: f64 = 1.0;

// ---------------------------------------------------------------------------------------------
// What is kept
// ---------------------------------------------------------------------------------------------

/// One page as it was left: its original and its settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedPage {
    /// The original, seen from the folder this is kept in. Empty for two pages on one sheet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    file: String,
    /// The two pages on one sheet, each with its own settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sides: Vec<SavedPage>,
    /// Taken out of the document. It is only opened again when asked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    removed: bool,
    size: (u32, u32),
    srgb: bool,
    facts: SourceFacts,
    source: String,
    kind: Kind,
    #[serde(default)]
    auto_detected: bool,
    #[serde(default)]
    manual: BTreeSet<PageField>,
    region: Option<Item>,
    #[serde(deserialize_with = "kept_options")]
    opts: Option<PageOptions>,
    turns: u8,
    /// The turn that was found automatically, below the page's own `turns`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upright: Option<u8>,
    crop: Option<CropRect>,
    #[serde(default)]
    marks: Vec<Mark>,
    /// Never optional: a page must not come back without what was blacked out.
    redactions: Vec<CropRect>,
    tone: Tone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tone_aside: Option<Tone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop_aside: Option<CropRect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    marks_aside: Vec<Mark>,
}

impl SavedPage {
    /// The names of the originals it is made from.
    fn files(&self) -> Vec<&str> {
        if self.sides.is_empty() { vec![&self.file] } else { self.sides.iter().flat_map(|p| p.files()).collect() }
    }

    /// Its scan as it came from the scanner: no type, nothing cut, turned or drawn.
    fn plain(&self) -> SavedPage {
        SavedPage {
            removed: false,
            kind: Kind::Raw,
            auto_detected: false,
            manual: BTreeSet::new(),
            region: None,
            opts: None,
            turns: 0,
            upright: None,
            crop: None,
            marks: Vec::new(),
            redactions: Vec::new(),
            tone: crate::tone_for(Some(self.source())),
            tone_aside: None,
            crop_aside: None,
            marks_aside: Vec::new(),
            ..self.clone()
        }
    }

    fn is_plain(&self) -> bool {
        self.sides.is_empty() && *self == SavedPage { removed: self.removed, upright: self.upright, ..self.plain() }
    }

    /// A scan with edits of its own, not a part of it or two on one sheet.
    fn is_whole(&self) -> bool {
        self.sides.is_empty() && self.region.is_none() && !self.is_plain()
    }

    fn source(&self) -> Source {
        SOURCES.iter().find(|(_, key)| *key == self.source).map_or(Source::Flatbed, |(s, _)| *s)
    }

    /// Puts the page's settings back on `p`.
    fn restore(&self, p: &mut doc::Page) {
        p.kind = self.kind;
        p.auto_detected = self.auto_detected;
        p.manual = self.manual.clone();
        p.opts = self.opts;
        p.turns = self.turns % 4;
        (p.auto_turns, p.look_up) = (self.upright.unwrap_or(0) % 4, self.upright.is_none() && self.opts.is_some_and(|o| o.upright));
        p.crop = self.crop;
        p.marks = self.marks.clone();
        p.redactions = self.redactions.clone();
        p.tone = self.tone;
        p.tone_aside = self.tone_aside;
        p.crop_aside = self.crop_aside;
        p.marks_aside = self.marks_aside.clone();
    }
}

const SOURCES: [(Source, &str); 4] =
    [(Source::Flatbed, "flatbed"), (Source::Adf, "feeder"), (Source::AdfDuplex, "feeder-both-sides"), (Source::Film, "film")];

#[derive(Serialize, Deserialize)]
struct Edits {
    version: u32,
    pages: Vec<SavedPage>,
}

/// Whiten paper darkened the ink as well before that had its own switch: pages kept then look the same.
fn kept_options<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PageOptions>, D::Error> {
    let mut kept = serde_json::Value::deserialize(d)?;
    if let Some(o) = kept.as_object_mut()
        && !o.contains_key("darken")
        && let Some(clean) = o.get("clean").cloned()
    {
        o.insert("darken".into(), clean);
    }
    serde_json::from_value(kept).map_err(serde::de::Error::custom)
}

/// The pages kept in `folder`: none when nothing was kept, an error when they can't be read.
fn read(folder: &Path) -> Result<Vec<SavedPage>, String> {
    let bytes = match std::fs::read(folder.join(FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let edits: Edits = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if edits.version > VERSION {
        return Err("written by a newer ShinScan".into());
    }
    Ok(edits.pages)
}

/// `file` seen from `folder`, with forward slashes.
fn relative(folder: &Path, file: &Path) -> Option<String> {
    let (a, b): (Vec<_>, Vec<_>) = (folder.components().collect(), file.components().collect());
    let same = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    if same == 0 {
        return None;
    }
    let mut parts = vec!["..".to_owned(); a.len() - same];
    for c in &b[same..] {
        parts.push(c.as_os_str().to_str()?.to_owned());
    }
    Some(parts.join("/"))
}

/// The file a kept name means. Only files inside `root` or `folder` are ever opened by name.
fn resolve(root: &Path, folder: &Path, name: &str) -> Option<PathBuf> {
    let mut path = folder.to_path_buf();
    for c in Path::new(name).components() {
        match c {
            Component::ParentDir => {
                path.pop();
            }
            Component::Normal(n) => path.push(n),
            _ => return None,
        }
    }
    (path.starts_with(root) || path.parent() == Some(folder)).then_some(path)
}

// ---------------------------------------------------------------------------------------------
// Keeping
// ---------------------------------------------------------------------------------------------

/// Live filesystem watcher active ONLY while `ActiveModal::Earlier` is open.
/// Dropping it stops the watcher and debounce thread cleanly with zero lingering handles.
struct EarlierWatcher {
    _watcher: rune_fs_watch::Watcher,
    stop: Arc<AtomicBool>,
    tx: Sender<()>,
}

impl Drop for EarlierWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(());
    }
}

impl EarlierWatcher {
    fn start(root: PathBuf) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel::<()>();
        let stop_bg = stop.clone();
        std::thread::spawn(move || {
            let debounce = Duration::from_millis(300);
            while rx.recv().is_ok() {
                if stop_bg.load(Ordering::SeqCst) {
                    return;
                }
                // Coalesce bursts of filesystem events into one refresh.
                loop {
                    match rx.recv_timeout(debounce) {
                        Ok(()) => {
                            if stop_bg.load(Ordering::SeqCst) {
                                return;
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if !stop_bg.load(Ordering::SeqCst) {
                    jobs::send(Event::EarlierChanged);
                }
            }
        });
        let tx_ev = tx.clone();
        let mut watcher = rune_fs_watch::Watcher::new(move |res| {
            let Ok(ev) = res else { return };
            // Ignore ShinScan's own edits.json and atomic temp staging files to avoid refresh loops.
            let relevant = ev.paths.is_empty()
                || ev.paths.iter().any(|p| {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    name != FILE && !name.starts_with(".shinscan-") && !name.ends_with(".tmp")
                });
            if relevant {
                let _ = tx_ev.send(());
            }
        })
        .ok()?;
        let _ = watcher.watch_when_present(&root, rune_fs_watch::RecursiveMode::Recursive);
        Some(Self { _watcher: watcher, stop, tx })
    }
}

/// What the app knows of the kept edits, and what the open dialog shows.
#[derive(Default)]
pub(crate) struct Earlier {
    /// What each folder in use holds.
    disk: BTreeMap<PathBuf, Vec<SavedPage>>,
    /// Folders whose edits couldn't be read. That file is set aside, never written over.
    unreadable: BTreeSet<PathBuf>,
    /// Pages to keep though they aren't in the document: removed, or not picked when others of
    /// the same scan were opened.
    aside: Vec<(PathBuf, SavedPage)>,
    checked: f64,
    waiting: bool,
    pub list: Option<Vec<Folder>>,
    /// Live search query filtering earlier scan folders (Unicode case + accent folding).
    pub query: rune::TextEdit,
    /// Active filesystem watcher while the Earlier dialog is open.
    watcher: Option<EarlierWatcher>,
    /// The folder shown, and its picked pages (none: all).
    pub at: usize,
    pub picked: BTreeSet<usize>,
    /// Pictures of the shown folder's pages; `None` where one couldn't be made.
    pub pictures: HashMap<usize, Option<rune::Pixels>>,
    opening: Option<Opening>,
    /// The pages being opened, in order. Empty again when all are there.
    slots: Vec<Slot>,
    /// What was shown when opening began: the first page takes its place, unless another was picked.
    show_first: Option<Selection>,
    /// Pages to put on one sheet again once both are ready.
    rejoin: Vec<([u64; 2], SavedPage)>,
}

/// Whether a page's original is one of ShinScan's, so its edits are kept beside it.
fn is_original(s: &State, p: &doc::Page) -> bool {
    let saved = s.captures.get(p.capture_id).is_some_and(|c| c.backing.is_permanent_master());
    p.original_file.as_ref().is_some_and(|f| saved || f.starts_with(options::resolved_originals_folder(&s.panel)))
}

/// The folder a page's edits are kept in: that of its (first) original.
fn home(s: &State, p: &doc::Page) -> Option<PathBuf> {
    let first = p.sides.first().unwrap_or(p);
    (is_original(s, first)).then(|| first.original_file.as_ref()?.parent().map(Path::to_path_buf)).flatten()
}

fn snapshot(s: &State, p: &doc::Page, folder: &Path) -> Option<SavedPage> {
    let kept = p.sides.iter().map(|q| snapshot(s, q, folder)).collect::<Option<Vec<_>>>()?;
    let file = match kept.is_empty() {
        true => relative(folder, p.original_file.as_ref().filter(|_| is_original(s, p))?)?,
        false => String::new(),
    };
    Some(SavedPage {
        file,
        sides: kept,
        removed: false,
        size: p.original_size,
        srgb: p.original_srgb,
        facts: (*p.source_meta).clone(),
        source: SOURCES.iter().find(|(s, _)| *s == p.req.source).map_or("flatbed", |(_, key)| key).into(),
        kind: p.kind,
        auto_detected: p.auto_detected,
        manual: p.manual.clone(),
        region: p.region,
        opts: p.opts,
        turns: p.turns,
        upright: (!p.look_up).then_some(p.auto_turns),
        crop: p.crop,
        marks: p.marks.clone(),
        redactions: p.redactions.clone(),
        tone: p.tone,
        tone_aside: p.tone_aside,
        crop_aside: p.crop_aside,
        marks_aside: p.marks_aside.clone(),
    })
}

/// Remembers a page that is about to be taken out of the document.
pub(crate) fn put_aside(s: &mut State, p: &doc::Page) {
    if let Some(folder) = home(s, p) {
        if let Some(kept) = snapshot(s, p, &folder) {
            s.earlier.aside.push((folder, SavedPage { removed: true, ..kept }));
        }
    }
}

/// The new content of a folder's edits: its pages in the document, then those put aside, in the
/// place the same scans had; everything about its other scans stays.
fn merge(disk: &[SavedPage], live: Vec<SavedPage>, mut aside: Vec<SavedPage>) -> Vec<SavedPage> {
    // A raw scan opened again and split the same way makes the pages that were kept.
    let same = |a: &SavedPage, b: &SavedPage| *a == SavedPage { removed: a.removed, ..b.clone() };
    let mut n = 0;
    while n < aside.len() {
        if live.iter().chain(&aside[..n]).any(|p| same(p, &aside[n])) {
            aside.remove(n);
        } else {
            n += 1;
        }
    }
    let touched: BTreeSet<String> = live.iter().chain(&aside).flat_map(|p| p.files()).map(str::to_owned).collect();
    let is = |p: &SavedPage| p.files().iter().any(|f| touched.contains(*f));
    let mut new = Some(live.into_iter().chain(aside));
    let mut out = Vec::new();
    for d in disk {
        if !is(d) {
            out.push(d.clone());
            continue;
        }
        out.extend(new.take().into_iter().flatten());
        // Half of a sheet whose other half is used elsewhere now.
        out.extend(d.sides.iter().filter(|p| !is(p)).cloned());
    }
    out.extend(new.into_iter().flatten());
    out
}

/// Hands every folder whose pages changed to the writer.
fn save(s: &mut State) {
    // Half-opened scans must not replace what was kept.
    if s.earlier.opening.is_some() || !s.earlier.rejoin.is_empty() {
        return;
    }
    let mut folders: BTreeMap<PathBuf, (Vec<SavedPage>, Vec<SavedPage>)> = BTreeMap::new();
    for (p, removed) in s.pages.iter().map(|p| (p, false)).chain(s.skipped_blanks.iter().map(|p| (p, true))) {
        let Some(folder) = home(s, p) else { continue };
        let Some(kept) = snapshot(s, p, &folder) else { continue };
        // A side from another folder keeps its settings there too.
        for q in &p.sides {
            if let Some(other) = home(s, q).filter(|o| *o != folder) {
                if let Some(kept) = snapshot(s, q, &other) {
                    folders.entry(other).or_default().0.push(kept);
                }
            }
        }
        let entry = folders.entry(folder).or_default();
        if removed { entry.1.push(SavedPage { removed, ..kept }) } else { entry.0.push(kept) }
    }
    for (folder, kept) in &s.earlier.aside {
        folders.entry(folder.clone()).or_default().1.push(kept.clone());
    }
    for (folder, (live, aside)) in folders {
        let new = merge(known(s, &folder), live, aside);
        if s.earlier.disk.get(&folder) != Some(&new) {
            match serde_json::to_vec(&Edits { version: VERSION, pages: new.clone() }) {
                Ok(bytes) => write(Job::Write { set_aside: s.earlier.unreadable.remove(&folder), folder: folder.clone(), bytes }),
                Err(e) => s.status = format!("Couldn't keep the edits of this scan: {e}"),
            }
            s.earlier.disk.insert(folder, new);
        }
    }
}

/// What `folder` holds, read the first time it is needed.
fn known<'a>(s: &'a mut State, folder: &Path) -> &'a [SavedPage] {
    if !s.earlier.disk.contains_key(folder) {
        let pages = read(folder).unwrap_or_else(|_| {
            s.earlier.unreadable.insert(folder.to_path_buf());
            Vec::new()
        });
        s.earlier.disk.insert(folder.to_path_buf(), pages);
    }
    &s.earlier.disk[folder]
}

/// Called every poll: writes what changed, at most once a second.
pub(crate) fn track(s: &mut State, t: f64, tx: &mut Tx) {
    if t - s.earlier.checked < EVERY {
        if !std::mem::replace(&mut s.earlier.waiting, true) {
            tx.wake_at(s.earlier.checked + EVERY);
        }
        return;
    }
    (s.earlier.checked, s.earlier.waiting) = (t, false);
    save(s);
}

/// Writes everything now, and waits for it: before closing.
pub(crate) fn finish(s: &mut State) {
    save(s);
    flush();
}

enum Job {
    Write { folder: PathBuf, bytes: Vec<u8>, set_aside: bool },
    Flush(Sender<()>),
}

fn write(job: Job) {
    static WRITER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for job in rx {
                match job {
                    Job::Write { folder, bytes, set_aside } => {
                        if let Err(e) = write_edits(&folder, &bytes, set_aside) {
                            jobs::send(Event::EditsNotKept(e));
                        }
                    }
                    Job::Flush(done) => {
                        done.send(()).ok();
                    }
                }
            }
        });
        Mutex::new(tx)
    });
    writer.lock().unwrap_or_else(|p| p.into_inner()).send(job).ok();
}

fn flush() {
    let (tx, rx) = channel();
    write(Job::Flush(tx));
    rx.recv_timeout(Duration::from_secs(10)).ok();
}

fn write_edits(folder: &Path, bytes: &[u8], set_aside: bool) -> Result<(), String> {
    // The folder was deleted or moved away meanwhile: it must not come back empty.
    if !folder.is_dir() {
        return Ok(());
    }
    let path = folder.join(FILE);
    if set_aside && path.exists() {
        let free = (1..1000).map(|n| folder.join(format!("edits-unreadable-{n}.json"))).find(|p| !p.exists());
        std::fs::rename(&path, free.ok_or("too many unreadable edits")?).map_err(|e| e.to_string())?;
    }
    shinscan_image::write_atomic(&path, |tmp| std::fs::write(tmp, bytes).map_err(|e| e.to_string()))
}

// ---------------------------------------------------------------------------------------------
// Finding
// ---------------------------------------------------------------------------------------------

/// A folder with originals.
pub(crate) struct Folder {
    pub path: PathBuf,
    pub title: String,
    /// The day, when the title doesn't say it.
    pub day: Option<String>,
    sort: String,
    /// The raw scans, then the pages made from them.
    pub entries: Vec<Entry>,
    /// Its edits are there but can't be read.
    pub unreadable: bool,
}

/// One thing to open: a raw scan, or a page made from it as it was left.
#[derive(Clone)]
pub(crate) struct Entry {
    files: Vec<PathBuf>,
    /// For a raw scan only what is known of the scan itself.
    saved: Option<SavedPage>,
    pub raw: bool,
    /// The type of the page that is this whole raw scan.
    kind: Option<Kind>,
    /// Taken out of the document; a raw scan when all that was made from it is.
    pub removed: bool,
}

pub(crate) type Time = (i64, u32, u32, u32, u32, u32);

/// The type the scan was given as a whole, from the pages made of it.
fn whole_kind<'a>(made: impl IntoIterator<Item = &'a SavedPage>) -> Option<Kind> {
    made.into_iter().find(|p| p.sides.is_empty() && p.region.is_none() && p.kind != Kind::Raw).map(|p| p.kind)
}

/// Every folder with images in `root`, the newest first.
fn list(root: &Path, now: Time) -> Vec<Folder> {
    fn walk(root: &Path, dir: &Path, depth: u8, now: Time, out: &mut Vec<Folder>) {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if meta.is_dir() {
                if depth < 5 {
                    walk(root, &path, depth + 1, now, out);
                }
            } else if meta.len() > 0 && doc::OPENABLE.iter().any(|x| path.extension().is_some_and(|e| e.eq_ignore_ascii_case(x))) && !doc::is_pdf(&path) {
                files.push((path, meta.modified().ok()));
            }
        }
        files.sort();
        let (pages, unreadable) = match read(dir) {
            Ok(p) => (p, false),
            Err(_) => (Vec::new(), true),
        };
        let made: Vec<Entry> = pages
            .into_iter()
            .filter_map(|p| {
                let files = p.files().iter().map(|f| resolve(root, dir, f).filter(|f| f.is_file())).collect::<Option<Vec<_>>>()?;
                Some(Entry { files, removed: p.removed, saved: Some(p), raw: false, kind: None })
            })
            .collect();
        let newest = files.iter().filter_map(|f| f.1).max();
        let mut entries: Vec<Entry> = files
            .into_iter()
            .map(|(file, _)| {
                let from: Vec<(&SavedPage, bool)> = made
                    .iter()
                    .filter_map(|e| {
                        let (at, p) = (e.files.iter().position(|f| *f == file)?, e.saved.as_ref()?);
                        Some((p.sides.get(at).unwrap_or(p), e.removed))
                    })
                    .collect();
                Entry { saved: from.first().map(|p| p.0.plain()), removed: !from.is_empty() && from.iter().all(|p| p.1), kind: whole_kind(from.iter().map(|p| p.0)), files: vec![file], raw: true }
            })
            .collect();
        entries.extend(made.into_iter().filter(|e| e.saved.as_ref().is_some_and(|p| !p.is_plain())));
        if entries.is_empty() {
            return;
        }
        let name = if dir == root { "Loose files".into() } else { dir.file_name().unwrap_or_default().to_string_lossy().into_owned() };
        let (title, day, sort) = describe(&name, newest.map(|t| jobs::local_time(t)), now);
        out.push(Folder { path: dir.to_path_buf(), title, day, sort, entries, unreadable });
    }
    let mut out = Vec::new();
    walk(root, root, 0, now, &mut out);
    out.sort_by(|a, b| b.sort.cmp(&a.sort).then_with(|| a.title.cmp(&b.title)));
    out
}

/// A folder's title, its day when the title has none, and what orders it in time.
fn describe(name: &str, newest: Option<Time>, now: Time) -> (String, Option<String>, String) {
    let numbers = |s: &str, mark: char| -> Option<Vec<u32>> { s.split(mark).map(|n| n.parse().ok()).collect() };
    let date = |s: &str| match numbers(s, '-')?[..] {
        [y, m @ 1..=12, d @ 1..=31] if s.len() == 10 => Some((i64::from(y), m, d)),
        _ => None,
    };
    let clock = |s: &str| match numbers(s, '.')?[..] {
        [h @ 0..=23, m @ 0..=59, _] if s.len() == 8 => Some((h, m)),
        _ => None,
    };
    let (first, rest) = name.split_once(' ').unwrap_or((name, ""));
    if let Some(d) = date(first) {
        return match clock(rest) {
            Some((h, m)) => (format!("{}, {h:02}:{m:02}", day(d, now)), None, name.into()),
            None if rest.is_empty() => (day(d, now), None, name.into()),
            // Opened files: "2026-12-22 14.10.05 name".
            None if rest.split_once(' ').is_some_and(|(t, _)| clock(t).is_some()) => {
                let (t, title) = rest.split_once(' ').unwrap_or_default();
                let (h, m) = clock(t).unwrap_or_default();
                (title.into(), Some(format!("{}, {h:02}:{m:02}", day(d, now))), name.into())
            }
            None => (rest.into(), Some(day(d, now)), name.into()),
        };
    }
    let Some((y, mo, d, h, m, s)) = newest else { return (name.into(), None, String::new()) };
    let sort = format!("{y:04}-{mo:02}-{d:02} {h:02}.{m:02}.{s:02}");
    // The folders of older versions were numbered.
    let numbered = name.strip_prefix('s').and_then(|n| n.split_once('-')).is_some_and(|(a, b)| a.len() > 8 && [a, b].iter().all(|n| n.bytes().all(|c| c.is_ascii_digit())));
    let when = day((y, mo, d), now);
    if numbered { (format!("{when}, {h:02}:{m:02}"), None, sort) } else { (name.into(), Some(when), sort) }
}

fn day((y, m, d): (i64, u32, u32), now: Time) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let ago = jobs::day_number(now.0, now.1, now.2) - jobs::day_number(y, m, d);
    let month = MONTHS[(m as usize - 1).min(11)];
    match ago {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if y == now.0 => format!("{d} {month}"),
        _ => format!("{d} {month} {y}"),
    }
}

/// Counts up whenever the dialog shows something else, so older work stops.
static TURN: AtomicU64 = AtomicU64::new(0);

/// Opens the dialog and starts watching the Originals folder for live changes.
pub(crate) fn show(s: &mut State) {
    save(s);
    close(s);
    crate::page_state::open_modal(s, ActiveModal::Earlier);
    let root = options::resolved_originals_folder(&s.panel);
    if !crate::window_frame::headless() {
        s.earlier.watcher = EarlierWatcher::start(root.clone());
    }
    let turn = TURN.load(Ordering::SeqCst);
    std::thread::spawn(move || {
        flush();
        jobs::send(Event::EarlierFound { turn, folders: list(&root, jobs::local_now()) });
    });
}

/// Re-scans the Originals folder in the background when filesystem changes arrive while the
/// dialog is open, preserving the active folder and search query.
pub(crate) fn refresh(s: &mut State) {
    if !matches!(s.modal, ActiveModal::Earlier) {
        return;
    }
    let root = options::resolved_originals_folder(&s.panel);
    let turn = TURN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        jobs::send(Event::EarlierFound { turn, folders: list(&root, jobs::local_now()) });
    });
}

/// Closes the dialog, stops the filesystem watcher, and forgets its pictures.
pub(crate) fn close(s: &mut State) {
    TURN.fetch_add(1, Ordering::SeqCst);
    if matches!(s.modal, ActiveModal::Earlier) {
        s.modal = ActiveModal::None;
    }
    let e = &mut s.earlier;
    e.watcher = None;
    e.query = rune::TextEdit::default();
    (e.list, e.at) = (None, 0);
    e.picked.clear();
    e.pictures.clear();
}

/// Indices into `s.earlier.list` matching `s.earlier.query` via Unicode case/accent folding
/// (`rune_kit::search::Fold`). Matches folder title, date, filenames, and recognized page types.
pub(crate) fn filtered_folders(s: &State) -> Vec<usize> {
    let Some(folders) = s.earlier.list.as_ref() else {
        return Vec::new();
    };
    let q = s.earlier.query.text.trim();
    if q.is_empty() {
        return (0..folders.len()).collect();
    }
    let searcher = rune_kit::search::FoldSearcher::new(rune_kit::search::Fold::default(), q);
    let mut scratch = rune_kit::search::FoldScratch::default();
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| folder_matches(f, &searcher, &mut scratch))
        .map(|(i, _)| i)
        .collect()
}

fn folder_matches(
    f: &Folder,
    searcher: &rune_kit::search::FoldSearcher,
    scratch: &mut rune_kit::search::FoldScratch,
) -> bool {
    if searcher.contains(&f.title, scratch) {
        return true;
    }
    if f.day.as_deref().is_some_and(|d| searcher.contains(d, scratch)) {
        return true;
    }
    for e in &f.entries {
        if let Some(kind) = e.kind.or_else(|| e.saved.as_ref().map(|p| p.kind))
            && kind != Kind::Raw
            && searcher.contains(kind.title(), scratch)
        {
            return true;
        }
        for file in &e.files {
            if let Some(name) = file.file_name().and_then(|n| n.to_str())
                && searcher.contains(name, scratch)
            {
                return true;
            }
        }
    }
    false
}

/// Keeps the active folder synchronized with the live search filter.
pub(crate) fn sync_filtered_selection(s: &mut State) {
    let matches = filtered_folders(s);
    if !matches.is_empty() && !matches.contains(&s.earlier.at) {
        show_folder(s, matches[0]);
    }
}

pub(crate) fn found(s: &mut State, turn: u64, folders: Vec<Folder>) {
    if turn == TURN.load(Ordering::SeqCst) {
        let prev_path = s.earlier.list.as_ref().and_then(|l| l.get(s.earlier.at)).map(|f| f.path.clone());
        let next_at = prev_path
            .and_then(|p| folders.iter().position(|f| f.path == p))
            .unwrap_or(0);
        s.earlier.list = Some(folders);
        let matches = filtered_folders(s);
        let pick = if matches.is_empty() {
            next_at
        } else if matches.contains(&next_at) {
            next_at
        } else {
            matches[0]
        };
        show_folder(s, pick);
    }
}

/// Shows folder `i` and starts on its pictures.
pub(crate) fn show_folder(s: &mut State, i: usize) {
    let e = &mut s.earlier;
    e.at = i;
    e.picked.clear();
    e.pictures.clear();
    let Some(entries) = e.list.as_ref().and_then(|l| l.get(i)).map(|f| f.entries.clone()) else { return };
    let turn = TURN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        // A scan and the pages made from it one after the other: they share its file.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| &entries[i].files[0]);
        let mut last = None;
        for index in order {
            if TURN.load(Ordering::SeqCst) != turn {
                return;
            }
            jobs::send(Event::EarlierPicture { turn, index, picture: picture(&entries[index], &mut last) });
        }
    });
}

pub(crate) fn drawn(s: &mut State, turn: u64, index: usize, picture: Option<(u32, u32, Vec<u8>)>) {
    if turn == TURN.load(Ordering::SeqCst) {
        s.earlier.pictures.insert(index, picture.map(|(w, h, rgba)| rune::Pixels::from_rgba(w, h, rgba)));
    }
}

/// A small picture of a page as it was left, made from a reduced copy of its original.
/// `last` is the file read last, reduced, and its full size.
fn picture(entry: &Entry, last: &mut Option<(PathBuf, Arc<NativeImage>, (u32, u32))>) -> Option<(u32, u32, Vec<u8>)> {
    let mut make = |file: &Path, saved: Option<&SavedPage>| -> Option<Arc<NativeImage>> {
        if last.as_ref().is_none_or(|l| l.0 != file) {
            let (img, _) = jobs::load_image(file).ok()?;
            *last = Some((file.to_path_buf(), Arc::new(NativeImage::compact(&img.reduce(1000))), img.size()));
        }
        let (_, small, size) = last.as_ref()?;
        let small = small.clone();
        let Some(p) = saved.filter(|p| p.size == *size) else { return Some(small) };
        let f = small.width as f32 / size.0 as f32;
        let small = if small.srgb == p.srgb { small } else { Arc::new(NativeImage { srgb: p.srgb, ..(*small).clone() }) };
        let region = p.region.map(|r| Item { center: r.center.map(|v| v * f), size: r.size.map(|v| v * f), angle_deg: r.angle_deg });
        let opts = p.opts.map(|o| PageOptions { filters: Default::default(), ..o });
        // Nearly always the way up is known. It could be read wrong on the small picture.
        let found = p.upright.or((!p.opts.is_some_and(|o| o.upright)).then_some(0));
        let (img, _) = jobs::render_page_axes(&small, region, opts, jobs::Turns { found, own: p.turns }, p.facts.dpi() * f, (p.facts.dpi_x * f, p.facts.dpi_y * f));
        Some(edited(img, p))
    };
    let edits = entry.saved.as_ref();
    let img = match edits.map(|p| &p.sides[..]) {
        Some([a, b]) => {
            let [a, b] = [make(&entry.files[0], Some(a))?, make(&entry.files[1], Some(b))?].map(|i| i.to_rgba16());
            let joined = Arc::new(NativeImage::compact(&sides::stack(&a.ok()?, &b.ok()?, 60, u16::MAX)));
            let (joined, _) = jobs::render_page_axes(&joined, None, None, jobs::Turns { found: Some(0), own: edits?.turns }, 100.0, (100.0, 100.0));
            edited(joined, edits?)
        }
        _ => make(&entry.files[0], edits)?,
    };
    let small = img.reduce(280);
    let tone = edits.map_or_else(|| crate::tone_for(Some(Source::Flatbed)), |p| p.tone);
    let rgba = doc::developed_rgba(&small, &tone);
    Some((small.width, small.height, rgba))
}

/// The marks, black boxes and crop by hand.
fn edited(mut img: Arc<NativeImage>, p: &SavedPage) -> Arc<NativeImage> {
    let page = Arc::make_mut(&mut img);
    shinscan_image::apply_marks(page, &p.marks);
    shinscan_image::burn_boxes(page, &p.redactions, if p.tone.invert { u16::MAX } else { 0 });
    match p.crop {
        Some(c) => Arc::new(img.crop_fraction(c)),
        None => img,
    }
}

// ---------------------------------------------------------------------------------------------
// Opening
// ---------------------------------------------------------------------------------------------

/// Pages on their way from the disk.
struct Opening {
    entries: Vec<Entry>,
    /// Files still to come.
    left: usize,
    /// Each page made: its entry, its side, its id.
    made: Vec<(usize, usize, u64)>,
    failed: Vec<String>,
    unreadable: bool,
}

/// The place in the page list of a page being opened. It is there from the start, so the list
/// doesn't move while the pages come in.
pub(crate) struct Slot {
    /// Its picture from the dialog, and its width over height.
    pub picture: Option<rune::Pixels>,
    pub aspect: f32,
    pub kind: Kind,
    /// The page, once it is there; with two on one sheet, once they are together.
    page: Option<u64>,
    /// The two pages until they are together. The list leaves them out.
    sides: Vec<u64>,
}

/// A card in the page list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Card {
    /// A page, by its place in `State.pages`.
    Page(usize),
    /// A page still being opened, by its place in the slots.
    Slot(usize),
}

/// The page list: the pages, with the places of those still being opened.
pub(crate) fn cards(s: &State) -> Vec<Card> {
    let slots = &s.earlier.slots;
    let (mut out, mut next) = (Vec::new(), 0);
    for (i, p) in s.pages.iter().enumerate() {
        if slots.iter().any(|l| l.sides.contains(&p.id)) {
            continue;
        }
        if let Some(n) = slots.iter().position(|l| l.page == Some(p.id)) {
            out.extend((next..n).filter(|&m| slots[m].page.is_none()).map(Card::Slot));
            next = next.max(n + 1);
        }
        out.push(Card::Page(i));
    }
    out.extend((next..slots.len()).filter(|&m| slots[m].page.is_none()).map(Card::Slot));
    out
}

pub(crate) fn slot(s: &State, n: usize) -> &Slot {
    &s.earlier.slots[n]
}

/// The card shown as selected: the first page being opened, before it is there.
pub(crate) fn selected_card(s: &State) -> Option<Card> {
    match s.earlier.show_first {
        Some(was) if was == s.selection => (!s.earlier.slots.is_empty()).then_some(Card::Slot(0)),
        _ => doc::selected_index(s).map(Card::Page),
    }
}

/// The number of the shown page, and how many there are.
pub(crate) fn place(s: &State) -> (usize, usize) {
    let cards = cards(s);
    let at = doc::selected_index(s).and_then(|i| cards.iter().position(|c| *c == Card::Page(i)));
    (at.map_or(0, |i| i + 1), cards.len())
}

/// Shows the first opened page when it is there.
fn show_first(s: &mut State) {
    let Some(was) = s.earlier.show_first else { return };
    if was != s.selection {
        s.earlier.show_first = None;
    } else if let Some(id) = s.earlier.slots.first().and_then(|l| l.page) {
        s.earlier.show_first = None;
        doc::select_id(s, id);
    }
}

/// Puts page `id` in place `n`, with the picture shown there until it has its own.
fn fill(s: &mut State, n: usize, id: u64) {
    let slot = &mut s.earlier.slots[n];
    (slot.page, slot.sides) = (Some(id), Vec::new());
    let picture = slot.picture.take();
    if let Some(p) = doc::find_mut(s, id).filter(|p| p.thumb.is_none()) {
        p.thumb = picture.map(|px| (None, px));
    }
}

/// What to call them.
pub(crate) fn noun<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> &'static str {
    let mut kinds: Vec<bool> = entries.into_iter().map(|e| e.raw).collect();
    kinds.dedup();
    match kinds[..] {
        [true] => "scan",
        [false] => "page",
        _ => "item",
    }
}

/// Files the loader has handed over that became pages, so it never runs far ahead.
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The page in the document an entry of `folder` is shown by, if it is there.
pub(crate) fn open_page(s: &State, folder: &Path, entry: &Entry) -> Option<u64> {
    if entry.raw {
        let whole = |p: &&doc::Page| p.original_file.as_ref() == entry.files.first() && snapshot(s, p, folder).is_some_and(|p| p.is_plain());
        return s.pages.iter().find(whole).map(|p| p.id);
    }
    let saved = entry.saved.as_ref().filter(|p| !p.removed)?;
    s.pages.iter().find(|p| home(s, p).as_deref() == Some(folder) && snapshot(s, p, folder).as_ref() == Some(saved)).map(|p| p.id)
}

/// What the main button opens: what is picked, or all scans that weren't removed, each as it was
/// left if it has edits of its own. When every one was removed, as after clearing a finished
/// document, all of them.
pub(crate) fn chosen(s: &State) -> Vec<usize> {
    let Some(f) = s.earlier.list.as_ref().and_then(|l| l.get(s.earlier.at)) else { return Vec::new() };
    if !s.earlier.picked.is_empty() {
        return s.earlier.picked.iter().copied().collect();
    }
    // Pages can be made from the scans of another folder.
    let raw = f.entries.iter().any(|e| e.raw);
    let all = f.entries.iter().filter(|e| e.raw == raw).all(|e| e.removed);
    (0..f.entries.len()).filter(|&i| f.entries[i].raw == raw && (all || !f.entries[i].removed)).map(|i| left_as(f, i).unwrap_or(i)).collect()
}

/// The page that raw scan `i` was left as, if it has edits of its own.
pub(crate) fn left_as(f: &Folder, i: usize) -> Option<usize> {
    let raw = f.entries.get(i).filter(|e| e.raw)?;
    let whole = |e: &Entry| !e.raw && e.files == raw.files && e.saved.as_ref().is_some_and(SavedPage::is_whole);
    let find = |removed| f.entries.iter().position(|e| whole(e) && e.removed == removed);
    find(false).or_else(|| find(true).filter(|_| raw.removed))
}

/// Opens what is chosen in the dialog.
pub(crate) fn go(s: &mut State) {
    let chosen = chosen(s);
    if chosen.is_empty() || s.earlier.opening.is_some() {
        return;
    }
    let folder = s.earlier.list.take().unwrap().swap_remove(s.earlier.at);
    let pictures = std::mem::take(&mut s.earlier.pictures);
    close(s);
    open(s, folder, &chosen, pictures);
}

fn open(s: &mut State, folder: Folder, chosen: &[usize], mut pictures: HashMap<usize, Option<rune::Pixels>>) {
    known(s, &folder.path);
    let here: Vec<Option<u64>> = folder.entries.iter().map(|e| open_page(s, &folder.path, e)).collect();
    let is_chosen = |i: &usize| chosen.contains(i) && here[*i].is_none();
    let entries: Vec<Entry> = (0..folder.entries.len()).filter(is_chosen).map(|i| folder.entries[i].clone()).collect();
    if entries.is_empty() {
        if let Some(id) = chosen.iter().find_map(|&i| here[i]) {
            doc::select_id(s, id);
            s.status = "Already open.".into();
        }
        return;
    }
    // Pages of the same scans that stay closed keep their edits.
    let files: BTreeSet<&PathBuf> = entries.iter().flat_map(|e| &e.files).collect();
    for i in (0..folder.entries.len()).filter(|i| !is_chosen(i) && here[*i].is_none()) {
        let e = &folder.entries[i];
        if let Some(p) = e.saved.as_ref().filter(|_| !e.raw && e.files.iter().any(|f| files.contains(f))) {
            let item = (folder.path.clone(), p.clone());
            if !s.earlier.aside.contains(&item) {
                s.earlier.aside.push(item);
            }
        }
    }
    s.earlier.aside.retain(|(f, p)| *f != folder.path || !entries.iter().any(|e| !e.raw && e.saved.as_ref() == Some(p)));

    let mut paths: Vec<PathBuf> = Vec::new();
    for f in entries.iter().flat_map(|e| &e.files) {
        if !paths.contains(f) {
            paths.push(f.clone());
        }
    }
    s.status = match entries.len() {
        1 => format!("Opening the {}…", noun(&entries)),
        n => format!("Opening {n} {}s…", noun(&entries)),
    };
    s.earlier.slots = (0..folder.entries.len()).filter(is_chosen).map(|i| {
        let (e, picture) = (&folder.entries[i], pictures.remove(&i).flatten());
        // Two pages on one sheet stand upright on it.
        let size = e.saved.as_ref().filter(|p| p.sides.is_empty()).map(|p| if (p.turns + p.upright.unwrap_or(0)) % 2 == 1 { (p.size.1, p.size.0) } else { p.size });
        let (w, h) = picture.as_ref().map(|p| p.size()).or(size).filter(|s| s.0 > 0 && s.1 > 0).unwrap_or((210, 297));
        Slot { picture, aspect: w as f32 / h as f32, kind: e.saved.as_ref().map_or(Kind::Raw, |p| p.kind), page: None, sides: Vec::new() }
    }).collect();
    s.earlier.show_first = Some(s.selection);
    s.earlier.opening = Some(Opening { entries, left: paths.len(), made: Vec::new(), failed: Vec::new(), unreadable: folder.unreadable });
    let start = TAKEN.load(Ordering::SeqCst);
    std::thread::spawn(move || {
        for (n, path) in paths.into_iter().enumerate() {
            let since = Instant::now();
            while TAKEN.load(Ordering::SeqCst).wrapping_sub(start) < n && since.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(4));
            }
            let result = jobs::load_image(&path);
            jobs::send(Event::EarlierLoaded { path, result });
        }
    });
}

/// An original arrived from the disk: makes its pages.
pub(crate) fn loaded(s: &mut State, path: PathBuf, result: Result<(NativeImage, SourceFacts), String>) {
    TAKEN.fetch_add(1, Ordering::SeqCst);
    let Some(mut o) = s.earlier.opening.take() else { return };
    match result {
        Ok((img, meta)) => {
            let mut wanted = Vec::new();
            for (i, e) in o.entries.iter().enumerate() {
                for (side, _) in e.files.iter().enumerate().filter(|(_, f)| **f == path) {
                    let saved = e.saved.as_ref().map(|p| p.sides.get(side).unwrap_or(p).clone());
                    wanted.push(((i, side), saved));
                }
            }
            let (places, saved): (Vec<_>, Vec<_>) = wanted.into_iter().unzip();
            let raw = o.entries.iter().find(|e| e.raw && e.files[0] == path);
            let (ids, changed) = add(s, img, meta, &path, saved, raw.is_some(), raw.and_then(|e| e.kind));
            for ((i, side), id) in places.into_iter().zip(ids) {
                o.made.push((i, side, id));
                if o.entries[i].files.len() > 1 {
                    s.earlier.slots[i].sides.push(id);
                } else {
                    fill(s, i, id);
                }
            }
            o.made.sort_unstable();
            order(&mut s.pages, &o.made.iter().map(|m| m.2).collect::<Vec<_>>());
            show_first(s);
            if changed {
                o.failed.push(format!("{} was changed since, so it opened without its edits.", file_name(&path)));
            }
        }
        Err(e) => o.failed.push(e),
    }
    o.left -= 1;
    if o.left > 0 {
        s.earlier.opening = Some(o);
        s.evict_to_budget(0);
        return;
    }
    done(s, o);
    s.evict_to_budget(0);
}

/// Adds the pages of one original; true when the file isn't the one the edits were made on.
/// Raw scans are set up like new ones, as `kind` when that is known; other pages come back as they were.
fn add(s: &mut State, mut img: NativeImage, mut meta: SourceFacts, path: &Path, pages: Vec<Option<SavedPage>>, raw: bool, kind: Option<Kind>) -> (Vec<u64>, bool) {
    let size = img.size();
    let changed = pages.iter().flatten().any(|p| p.size != size && !p.is_plain());
    if let Some(p) = pages.iter().flatten().find(|p| p.size == size) {
        (img.srgb, meta) = (p.srgb, p.facts.clone());
    }
    let color_mode = match meta.color_model {
        SourceColorModel::Rgb => ColorMode::Color,
        SourceColorModel::Gray => ColorMode::Gray,
        SourceColorModel::BlackWhite => ColorMode::BlackWhite,
    };
    let (mut img, meta) = (Some(img), Arc::new(meta));
    let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
    let mut capture = None;
    let mut ids = Vec::new();
    for saved in pages {
        let saved = saved.filter(|p| p.size == size);
        let req = ScanRequest {
            source: saved.as_ref().map_or(Source::Flatbed, SavedPage::source),
            resolution: meta.dpi().round().max(1.0) as u32,
            color_mode,
            bit_depth: meta.bits_per_sample,
            area_mm: None,
        };
        let mut page = match (img.take(), capture) {
            (Some(img), _) => doc::new_page_of(s, img, req, meta.clone(), file_name(path)),
            (None, Some(id)) => doc::new_page_for_capture(s, id, req, file_name(path), None),
            (None, None) => unreachable!("the first page takes the picture"),
        };
        capture = Some(page.capture_id);
        page.original_file = Some(path.to_path_buf());
        match &saved {
            Some(p) => {
                page.region = p.region;
                p.restore(&mut page);
                page.offer = p.is_plain().then(Default::default);
            }
            None => page.offer = Some(Default::default()),
        }
        if raw && page.offer.is_some() && doc::is_scan(path, size, &meta) {
            doc::like_a_new_scan(&mut page, kind);
        }
        let id = page.id;
        s.pages.push(page);
        ids.push(id);
    }
    if let Some(rec) = capture.and_then(|id| s.captures.get_mut(id)) {
        rec.backing = crate::capture::BackingState::OpenedFile { path: path.to_path_buf(), bytes };
    }
    for &id in &ids {
        doc::render(s, id);
    }
    (ids, changed)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Every file is there: puts the pages in their order.
fn done(s: &mut State, mut o: Opening) {
    for (i, e) in o.entries.iter().enumerate() {
        let sides: Vec<u64> = o.made.iter().filter(|m| m.0 == i).map(|m| m.2).collect();
        if let (Some(p), [a, b]) = (e.saved.as_ref().filter(|p| !p.sides.is_empty()), &sides[..]) {
            s.earlier.rejoin.push(([*a, *b], p.clone()));
        }
    }
    // Places stay only for pages still to be put together.
    let rejoin: BTreeSet<u64> = s.earlier.rejoin.iter().flat_map(|r| r.0).collect();
    s.earlier.slots.retain_mut(|l| {
        l.sides.retain(|id| rejoin.contains(id));
        l.page.is_some() || !l.sides.is_empty()
    });
    if rejoin.is_empty() {
        settled(s);
    } else {
        show_first(s);
    }
    let opened = o.entries.iter().enumerate().filter(|(i, _)| o.made.iter().any(|m| m.0 == *i)).count();
    s.status = match opened {
        0 => "Nothing was opened.".into(),
        1 if o.entries.iter().all(|e| e.raw) => "Opened the raw scan.".into(),
        n if o.entries.iter().all(|e| e.raw) => format!("Opened {n} raw scans."),
        1 => "Opened the page as you left it.".into(),
        n => format!("Opened {n} {}s.", noun(&o.entries)),
    };
    if o.unreadable {
        o.failed.push("The edits of these scans couldn't be read, so they opened as scanned. Check for anything you had blacked out.".into());
    }
    if !o.failed.is_empty() {
        s.status = o.failed[0].clone();
        s.push_toast(
            "earlier-error",
            crate::ToastItem {
                title: if opened == 0 { "Couldn't open the scan".into() } else { "Some edits are missing".into() },
                detail: o.failed.join("\n"),
                error: true,
                path: None,
                duration_secs: crate::ERROR_TOAST_SECS,
            },
        );
    }
}

/// Everything opened is there: the list shows the pages alone.
fn settled(s: &mut State) {
    show_first(s);
    // The first couldn't be opened: another is shown, unless one is already.
    if s.earlier.show_first.take() == Some(Selection::None) && s.selection == Selection::None && !s.pages.is_empty() {
        doc::select(s, 0);
    }
    s.earlier.slots.clear();
}

/// Puts the pages `ids` in this order, in the places they have between the others.
fn order(pages: &mut Vec<doc::Page>, ids: &[u64]) {
    let places: Vec<usize> = (0..pages.len()).filter(|&i| ids.contains(&pages[i].id)).collect();
    for (&place, &id) in places.iter().zip(ids) {
        if let Some(from) = pages.iter().position(|p| p.id == id) {
            pages.swap(place, from);
        }
    }
}

/// Puts two pages on one sheet again once both are ready. True when something changed.
pub(crate) fn settle(s: &mut State) -> bool {
    if s.earlier.opening.is_some() {
        return false;
    }
    let Some(&(ids, _)) = s.earlier.rejoin.first() else { return false };
    let at = ids.map(|id| s.pages.iter().position(|p| p.id == id));
    if let [Some(i), Some(j)] = at {
        if [i, j].iter().any(|&k| s.pages[k].pending) {
            return false;
        }
    }
    let (_, saved) = s.earlier.rejoin.remove(0);
    let slot = s.earlier.slots.iter().position(|l| l.sides.contains(&ids[0]) || l.sides.contains(&ids[1]));
    match at {
        [Some(i), Some(j)] => {
            let back = s.pages.remove(j);
            let i = if j < i { i - 1 } else { i };
            s.pages.insert(i + 1, back);
            if sides::join(s, i) {
                let p = &mut s.pages[i];
                saved.restore(p);
                let id = p.id;
                if let Some(n) = slot {
                    fill(s, n, id);
                }
                doc::render(s, id);
                if ids.iter().any(|id| s.selection == Selection::Page(*id)) {
                    doc::select_id(s, id);
                }
            } else {
                s.status = "Couldn't put the two pages on one sheet again, so they opened separately.".into();
                if let Some(n) = slot {
                    fill(s, n, ids[0]);
                }
            }
        }
        // One was removed meanwhile: the other stays on its own.
        _ => {
            if let Some(n) = slot {
                s.earlier.slots.remove(n);
            }
        }
    }
    if s.earlier.rejoin.is_empty() {
        settled(s);
    } else {
        show_first(s);
    }
    true
}

/// A single original opened as a file starts over from the scan. The pages made from it keep
/// their edits and stay under Earlier scans. Returns the page to open instead, when the whole scan
/// has edits of its own.
pub(crate) fn opened_file(s: &mut State, path: &Path) -> Option<SavedPage> {
    let root = options::resolved_originals_folder(&s.panel);
    let live = |p: &doc::Page| p.original_file.as_deref() == Some(path) || p.sides.iter().any(|q| q.original_file.as_deref() == Some(path));
    let folder = path.parent().filter(|_| path.starts_with(&root) && !s.pages.iter().any(live))?;
    save(s);
    let name = file_name(path);
    let mut kept: Vec<SavedPage> = known(s, folder).iter().filter(|p| p.files().contains(&name.as_str())).cloned().collect();
    let whole = kept.iter().position(|p| p.is_whole() && !p.removed).or_else(|| kept.iter().position(SavedPage::is_whole));
    let left = whole.map(|i| kept.remove(i));
    for p in kept {
        let item = (folder.to_path_buf(), p);
        if !s.earlier.aside.contains(&item) {
            s.earlier.aside.push(item);
        }
    }
    left
}

/// Adds an opened original as the page it was left as.
pub(crate) fn as_left(s: &mut State, img: NativeImage, meta: SourceFacts, path: &Path, left: SavedPage) {
    let same = left.size == img.size();
    let (ids, changed) = add(s, img, meta, path, vec![Some(left).filter(|_| same)], !same, None);
    if std::mem::take(&mut s.show_opened) {
        doc::select_id(s, ids[0]);
        s.panel_tab = crate::workspace::IDENTIFY;
    }
    s.status = if changed || !same {
        format!("{} was changed since, so it opened without its edits.", file_name(path))
    } else {
        "Opened the scan as you left it.".into()
    };
}

// ---------------------------------------------------------------------------------------------
// Files from elsewhere
// ---------------------------------------------------------------------------------------------

/// The page's file from now on: the copy that was kept, or the opened file itself.
pub(crate) fn note_kept(s: &mut State, path: PathBuf, kept: Option<PathBuf>) -> PathBuf {
    let Some(kept) = kept else { return path };
    s.opened_from.insert(kept.clone(), path);
    kept
}

/// Copies opened files into a folder of their own among the originals. Files that are there
/// already, or were copied there before, are not copied again.
pub(crate) struct Keeper {
    root: PathBuf,
    folder: PathBuf,
    /// The pages made from them in ShinScan on another computer.
    edits: Option<PathBuf>,
    /// What the originals hold already, by name.
    there: HashMap<String, Vec<(PathBuf, SystemTime)>>,
    /// Why something could not be kept.
    pub failed: Option<String>,
}

impl Keeper {
    /// `None` when all of `paths` are originals already.
    pub(crate) fn new(root: PathBuf, paths: &[PathBuf], now: Time) -> Option<Keeper> {
        let new: Vec<&PathBuf> = paths.iter().filter(|p| !p.starts_with(&root)).collect();
        let stem: String = new.first()?.file_stem()?.to_string_lossy().chars().take(60).collect();
        let (y, mo, d, h, mi, sec) = now;
        let more = if new.len() > 1 { format!(" and {} more", new.len() - 1) } else { String::new() };
        let folder = free(&root, &format!("{y:04}-{mo:02}-{d:02} {h:02}.{mi:02}.{sec:02} {}{more}", stem.trim().trim_end_matches('.')), "");
        let from = new[0].parent()?;
        let together = new.iter().all(|p| p.parent() == Some(from) && !doc::is_pdf(p));
        let edits = Some(from.join(FILE)).filter(|f| together && f.is_file());
        let mut there: HashMap<String, Vec<_>> = HashMap::new();
        let mut dirs = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = dirs.pop() {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let Ok(meta) = e.metadata() else { continue };
                if meta.is_dir() {
                    if depth < 5 {
                        dirs.push((e.path(), depth + 1));
                    }
                } else if let Ok(time) = meta.modified() {
                    there.entry(e.file_name().to_string_lossy().into_owned()).or_default().push((e.path(), time));
                }
            }
        }
        Some(Keeper { root, folder, edits, there, failed: None })
    }

    /// Copies an image as it is.
    pub(crate) fn image(&mut self, path: &Path) -> Option<PathBuf> {
        if path.starts_with(&self.root) {
            return None;
        }
        let meta = std::fs::metadata(path).ok()?;
        let known = self.known(&file_name(path), meta.modified().ok()).filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() == meta.len()));
        if known.is_some() {
            return known;
        }
        let ext = path.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
        self.keep(path, &path.file_stem()?.to_string_lossy(), &ext, |to| std::fs::copy(path, to).map(|_| ()).map_err(|e| e.to_string()))
    }

    /// Keeps a page of a PDF as a picture.
    pub(crate) fn pdf_page(&mut self, path: &Path, index: usize, count: usize, img: &NativeImage, facts: &SourceFacts) -> Option<PathBuf> {
        let stem = path.file_stem()?.to_string_lossy();
        let stem = if count == 1 { stem.into_owned() } else { format!("{stem} {:03}", index + 1) };
        let time = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some(known) = self.known(&format!("{stem}.png"), time) {
            return Some(known);
        }
        self.keep(path, &stem, ".png", |to| {
            shinscan_image::save_original_native(to, img, facts.bits_per_sample, Some((facts.dpi_x, facts.dpi_y)), facts.color_model != SourceColorModel::Rgb)?;
            // The PDF's own time tells next time that this page is here already.
            if let Some(time) = time {
                std::fs::File::options().write(true).open(to).and_then(|f| f.set_modified(time)).ok();
            }
            Ok(())
        })
    }

    /// A file of this name and time among the originals. Some disks only keep every other second.
    fn known(&self, name: &str, time: Option<SystemTime>) -> Option<PathBuf> {
        let near = |t: SystemTime| time.is_some_and(|time| time.duration_since(t).unwrap_or_else(|e| e.duration()) <= Duration::from_secs(2));
        self.there.get(name)?.iter().find(|(_, t)| near(*t)).map(|(p, _)| p.clone())
    }

    fn keep(&mut self, path: &Path, stem: &str, ext: &str, write: impl FnOnce(&Path) -> Result<(), String>) -> Option<PathBuf> {
        let done = std::fs::create_dir_all(&self.folder).map_err(|e| e.to_string()).and_then(|()| {
            if let Some(edits) = self.edits.take() {
                std::fs::copy(edits, self.folder.join(FILE)).ok();
            }
            let to = free(&self.folder, stem, ext);
            write(&to).map(|()| to)
        });
        match done {
            Ok(to) => Some(to),
            Err(e) => {
                self.failed.get_or_insert(format!("{}: {e}", file_name(path)));
                None
            }
        }
    }
}

/// `dir/name.ext`, numbered when that is taken.
fn free(dir: &Path, name: &str, ext: &str) -> PathBuf {
    (1u32..).map(|n| dir.join(if n == 1 { format!("{name}{ext}") } else { format!("{name} {n}{ext}") })).find(|p| !p.exists()).unwrap_or_default()
}

#[cfg(test)]
#[path = "earlier_tests.rs"]
mod tests;
