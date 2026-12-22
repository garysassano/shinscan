//! Opening earlier scans again, with everything done to them.
//!
//! Every folder of originals keeps an `edits.json` beside its untouched files: which pages were
//! made from them, in what order, and each page's settings. It is written a moment after a
//! change and when ShinScan closes. The originals themselves are only ever read.
//!
//! The Originals folder is also the place to put pictures from elsewhere: any image in it, or in
//! a folder inside it, is offered here.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::Tx;
use serde::{Deserialize, Serialize};
use shinscan_devices::{ColorMode, ScanRequest, Source};
use shinscan_image::{CropRect, Image16, Item, Mark, PageOptions, SourceColorModel, SourceFacts, Tone};

use crate::identify::Kind;
use crate::jobs::{self, Event};
use crate::page_state::{ActiveModal, PageField};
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
}

impl SavedPage {
    /// The names of the originals it is made from.
    fn files(&self) -> Vec<&str> {
        if self.sides.is_empty() { vec![&self.file] } else { self.sides.iter().flat_map(|p| p.files()).collect() }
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
        p.kept_turn = self.upright;
        p.crop = self.crop;
        p.marks = self.marks.clone();
        p.redactions = self.redactions.clone();
        p.tone = self.tone;
        p.tone_aside = self.tone_aside;
    }
}

const SOURCES: [(Source, &str); 4] =
    [(Source::Flatbed, "flatbed"), (Source::Adf, "feeder"), (Source::AdfDuplex, "feeder-both-sides"), (Source::Film, "film")];

#[derive(Serialize, Deserialize)]
struct Edits {
    version: u32,
    pages: Vec<SavedPage>,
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
    /// The folder shown, and its picked pages (none: all).
    pub at: usize,
    pub picked: BTreeSet<usize>,
    /// Pictures of the shown folder's pages; `None` where one couldn't be made.
    pub pictures: HashMap<usize, Option<rune::Pixels>>,
    opening: Option<Opening>,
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
        upright: p.kept_turn.or(p.rendered_size.map(|_| p.auto_turns)),
        crop: p.crop,
        marks: p.marks.clone(),
        redactions: p.redactions.clone(),
        tone: p.tone,
        tone_aside: p.tone_aside,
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
fn merge(disk: &[SavedPage], live: Vec<SavedPage>, aside: Vec<SavedPage>) -> Vec<SavedPage> {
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
    pub entries: Vec<Entry>,
    /// Its edits are there but can't be read.
    pub unreadable: bool,
}

/// One page to open: as it was left, or an original nothing was kept about.
#[derive(Clone)]
pub(crate) struct Entry {
    files: Vec<PathBuf>,
    saved: Option<SavedPage>,
}

impl Entry {
    pub fn removed(&self) -> bool {
        self.saved.as_ref().is_some_and(|p| p.removed)
    }
}

type Time = (i64, u32, u32, u32, u32, u32);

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
        let mut entries: Vec<Entry> = pages
            .into_iter()
            .filter_map(|p| {
                let files = p.files().iter().map(|f| resolve(root, dir, f).filter(|f| f.is_file())).collect::<Option<Vec<_>>>()?;
                Some(Entry { files, saved: Some(p) })
            })
            .collect();
        let used: BTreeSet<PathBuf> = entries.iter().flat_map(|e| e.files.clone()).collect();
        let newest = files.iter().filter_map(|f| f.1).max();
        entries.extend(files.into_iter().filter(|f| !used.contains(&f.0)).map(|f| Entry { files: vec![f.0], saved: None }));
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

/// Opens the dialog.
pub(crate) fn show(s: &mut State) {
    save(s);
    close(s);
    crate::page_state::open_modal(s, ActiveModal::Earlier);
    let (turn, root) = (TURN.load(Ordering::SeqCst), options::resolved_originals_folder(&s.panel));
    std::thread::spawn(move || {
        flush();
        jobs::send(Event::EarlierFound { turn, folders: list(&root, jobs::local_now()) });
    });
}

/// Closes the dialog and forgets its pictures.
pub(crate) fn close(s: &mut State) {
    TURN.fetch_add(1, Ordering::SeqCst);
    if matches!(s.modal, ActiveModal::Earlier) {
        s.modal = ActiveModal::None;
    }
    let e = &mut s.earlier;
    (e.list, e.at) = (None, 0);
    e.picked.clear();
    e.pictures.clear();
}

pub(crate) fn found(s: &mut State, turn: u64, folders: Vec<Folder>) {
    if turn == TURN.load(Ordering::SeqCst) {
        s.earlier.list = Some(folders);
        show_folder(s, 0);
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
        for (index, entry) in entries.iter().enumerate() {
            if TURN.load(Ordering::SeqCst) != turn {
                return;
            }
            jobs::send(Event::EarlierPicture { turn, index, picture: picture(entry) });
        }
    });
}

pub(crate) fn drawn(s: &mut State, turn: u64, index: usize, picture: Option<(u32, u32, Vec<u8>)>) {
    if turn == TURN.load(Ordering::SeqCst) {
        s.earlier.pictures.insert(index, picture.map(|(w, h, rgba)| rune::Pixels::from_rgba(w, h, rgba)));
    }
}

/// A small picture of a page as it was left, made from a reduced copy of its original.
fn picture(entry: &Entry) -> Option<(u32, u32, Vec<u8>)> {
    let make = |file: &Path, saved: Option<&SavedPage>| -> Option<Image16> {
        let (img, _) = jobs::load_image(file).ok()?;
        let small = shinscan_image::reduce(&img, 1000);
        let Some(p) = saved.filter(|p| p.size == img.size()) else { return Some(small) };
        let f = small.width as f32 / img.width as f32;
        let small = Image16 { srgb: p.srgb, ..small };
        let region = p.region.map(|r| Item { center: r.center.map(|v| v * f), size: r.size.map(|v| v * f), angle_deg: r.angle_deg });
        // The way up is known; it could be read wrong on the small picture.
        let opts = p.opts.map(|o| PageOptions { filters: Default::default(), upright: o.upright && p.upright.is_none(), ..o });
        let (img, _) = jobs::render_page_axes(&small, region, opts, (p.turns + p.upright.unwrap_or(0)) % 4, p.facts.dpi() * f, (p.facts.dpi_x * f, p.facts.dpi_y * f));
        Some(edited(img, p))
    };
    let edits = entry.saved.as_ref();
    let img = match edits.map(|p| &p.sides[..]) {
        Some([a, b]) => {
            let joined = sides::stack(&make(&entry.files[0], Some(a))?, &make(&entry.files[1], Some(b))?, 60, u16::MAX);
            let (joined, _) = jobs::render_page_axes(&joined, None, None, edits?.turns % 4, 100.0, (100.0, 100.0));
            edited(joined, edits?)
        }
        _ => make(&entry.files[0], edits)?,
    };
    let small = shinscan_image::reduce(&img, 280);
    let tone = edits.map_or_else(|| crate::tone_for(Some(Source::Flatbed)), |p| p.tone);
    let rgba = doc::developed_rgba(&small, &tone);
    Some((small.width, small.height, rgba))
}

/// The marks, black boxes and crop by hand.
fn edited(mut img: Image16, p: &SavedPage) -> Image16 {
    shinscan_image::apply_marks(&mut img, &p.marks);
    shinscan_image::burn_boxes(&mut img, &p.redactions, if p.tone.invert { u16::MAX } else { 0 });
    match p.crop {
        Some(c) => shinscan_image::crop_fraction(&img, c),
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

/// Files the loader has handed over that became pages, so it never runs far ahead.
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The page in the document an entry of `folder` is shown by, if it is there.
pub(crate) fn open_page(s: &State, folder: &Path, entry: &Entry) -> Option<u64> {
    let saved = entry.saved.as_ref().filter(|p| !p.removed)?;
    s.pages.iter().find(|p| home(s, p).as_deref() == Some(folder) && snapshot(s, p, folder).as_ref() == Some(saved)).map(|p| p.id)
}

/// What the main button opens: the picked pages, or all that weren't removed. When every page
/// was removed, as after clearing a finished document, all of them.
pub(crate) fn chosen(s: &State) -> Vec<usize> {
    let Some(f) = s.earlier.list.as_ref().and_then(|l| l.get(s.earlier.at)) else { return Vec::new() };
    if !s.earlier.picked.is_empty() {
        return s.earlier.picked.iter().copied().collect();
    }
    let all = f.entries.iter().all(Entry::removed);
    (0..f.entries.len()).filter(|&i| all || !f.entries[i].removed()).collect()
}

/// Opens what is chosen in the dialog.
pub(crate) fn go(s: &mut State) {
    let chosen = chosen(s);
    if chosen.is_empty() || s.earlier.opening.is_some() {
        return;
    }
    let folder = s.earlier.list.take().unwrap().swap_remove(s.earlier.at);
    close(s);
    open(s, folder, &chosen);
}

fn open(s: &mut State, folder: Folder, chosen: &[usize]) {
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
        if let Some(p) = e.saved.as_ref().filter(|_| e.files.iter().any(|f| files.contains(f))) {
            let item = (folder.path.clone(), p.clone());
            if !s.earlier.aside.contains(&item) {
                s.earlier.aside.push(item);
            }
        }
    }
    s.earlier.aside.retain(|(f, p)| *f != folder.path || !entries.iter().any(|e| e.saved.as_ref() == Some(p)));

    let mut paths: Vec<PathBuf> = Vec::new();
    for f in entries.iter().flat_map(|e| &e.files) {
        if !paths.contains(f) {
            paths.push(f.clone());
        }
    }
    s.status = match entries.len() {
        1 => "Opening the page…".into(),
        n => format!("Opening {n} pages…"),
    };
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
pub(crate) fn loaded(s: &mut State, path: PathBuf, result: Result<(Image16, SourceFacts), String>) {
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
            let (ids, changed) = add(s, img, meta, &path, saved);
            o.made.extend(places.into_iter().zip(ids).map(|((i, side), id)| (i, side, id)));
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
fn add(s: &mut State, mut img: Image16, mut meta: SourceFacts, path: &Path, pages: Vec<Option<SavedPage>>) -> (Vec<u64>, bool) {
    let size = img.size();
    let changed = pages.iter().flatten().any(|p| p.size != size);
    if let Some(p) = pages.iter().flatten().find(|p| p.size == size) {
        (img.srgb, meta) = (p.srgb, p.facts.clone());
    }
    let color_mode = match meta.color_model {
        SourceColorModel::Rgb => ColorMode::Color,
        SourceColorModel::Gray => ColorMode::Gray,
        SourceColorModel::BlackWhite => ColorMode::BlackWhite,
    };
    let (img, meta) = (Arc::new(img), Arc::new(meta));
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
        let mut page = match capture {
            Some(id) => doc::new_page_for_capture(s, id, req, file_name(path), None),
            None => doc::new_page_shared_with_meta(s, img.clone(), req, meta.clone(), file_name(path)),
        };
        capture = Some(page.capture_id);
        page.original_file = Some(path.to_path_buf());
        match &saved {
            Some(p) => {
                page.region = p.region;
                p.restore(&mut page);
            }
            None => page.offer = Some(Vec::new()),
        }
        let id = page.id;
        s.pages.push(page);
        ids.push(id);
    }
    if let Some(rec) = capture.and_then(|id| s.captures.get_mut(id)) {
        rec.backing = crate::capture::BackingState::OpenedFile { path: path.to_path_buf(), bytes };
    }
    drop(img);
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
    o.made.sort_unstable();
    let ids: Vec<u64> = o.made.iter().map(|m| m.2).collect();
    order(&mut s.pages, &ids);
    for (i, e) in o.entries.iter().enumerate() {
        let sides: Vec<u64> = o.made.iter().filter(|m| m.0 == i).map(|m| m.2).collect();
        if let (Some(p), [a, b]) = (e.saved.as_ref().filter(|p| !p.sides.is_empty()), &sides[..]) {
            s.earlier.rejoin.push(([*a, *b], p.clone()));
        }
    }
    if let Some(&id) = ids.first() {
        doc::select_id(s, id);
    }
    let opened = o.entries.iter().enumerate().filter(|(i, _)| o.made.iter().any(|m| m.0 == *i)).count();
    s.status = match opened {
        0 => "Nothing was opened.".into(),
        1 => "Opened the page as you left it.".into(),
        n => format!("Opened {n} pages as you left them."),
    };
    if o.unreadable {
        o.failed.push("The edits of these scans couldn't be read, so they opened as scanned. Check for anything you had blacked out.".into());
    }
    if !o.failed.is_empty() {
        s.status = o.failed[0].clone();
        s.toast = Some(crate::Toast {
            title: if opened == 0 { "Couldn't open the scan".into() } else { "Some edits are missing".into() },
            detail: o.failed.join("\n"),
            error: true,
            path: None,
            until: 0.0,
            hovered: false,
        });
    }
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
    let Some((ids, _)) = s.earlier.rejoin.first() else { return false };
    let at = ids.map(|id| s.pages.iter().position(|p| p.id == id));
    if let [Some(i), Some(j)] = at {
        if [i, j].iter().any(|&k| s.pages[k].pending) {
            return false;
        }
    }
    let (_, saved) = s.earlier.rejoin.remove(0);
    let [Some(i), Some(j)] = at else { return true };
    let back = s.pages.remove(j);
    let i = if j < i { i - 1 } else { i };
    s.pages.insert(i + 1, back);
    if !sides::join(s, i) {
        s.status = "Couldn't put the two pages on one sheet again, so they opened separately.".into();
        return true;
    }
    let p = &mut s.pages[i];
    saved.restore(p);
    let id = p.id;
    doc::render(s, id);
    doc::select_id(s, id);
    true
}

/// A single original opened as a file: its pages come back as they were left. Returns the image
/// when there is nothing to bring back.
pub(crate) fn opened_file(s: &mut State, path: &Path, img: Image16, meta: SourceFacts) -> Option<(Image16, SourceFacts)> {
    let root = options::resolved_originals_folder(&s.panel);
    let live = |p: &doc::Page| p.original_file.as_deref() == Some(path) || p.sides.iter().any(|q| q.original_file.as_deref() == Some(path));
    // A scan that is open already is wanted as it was scanned.
    let Some(folder) = path.parent().filter(|_| path.starts_with(&root) && !s.pages.iter().any(live)) else { return Some((img, meta)) };
    save(s);
    let name = file_name(path);
    let mut pages: Vec<SavedPage> = Vec::new();
    for p in known(s, folder) {
        if p.sides.is_empty() {
            pages.extend((p.file == name).then(|| p.clone()));
        } else {
            pages.extend(p.sides.iter().filter(|q| q.file == name).cloned());
        }
    }
    let all = pages.iter().all(|p| p.removed);
    let (open, rest): (Vec<_>, Vec<_>) = pages.into_iter().partition(|p| all || !p.removed);
    if open.is_empty() {
        return Some((img, meta));
    }
    s.earlier.aside.retain(|(f, p)| f != folder || p.files() != [name.as_str()]);
    s.earlier.aside.extend(rest.into_iter().map(|p| (folder.to_path_buf(), p)));
    let (ids, changed) = add(s, img, meta, path, open.into_iter().map(Some).collect());
    doc::select_id(s, ids[0]);
    s.status = if changed { format!("{name} was changed since, so it opened without its edits.") } else { format!("Opened {name} as you left it.") };
    None
}

#[cfg(test)]
#[path = "earlier_tests.rs"]
mod tests;
