//! Work off the UI thread: discovery, opening devices, scanning and saving. Workers post
//! [`Event`]s and wake the app; `poll` drains them.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune::AppHandle;
use shinscan_devices::{Capabilities, Device, Error, Progress, Registry, ScanOutcome, ScanRequest};
use shinscan_image::{Image16, PageFit, PageOptions, Tone, develop_rgb16};

use crate::State;

pub enum Event {
    Devices(Vec<Device>),
    Caps { identity: String, result: Result<Capabilities, Error> },
    /// The feeder's paper sensor changed (`None`: the device can't tell).
    Feeder { identity: String, loaded: Option<bool>, era: u64 },
    Progress(f32),
    /// The page so far while it is being scanned, reduced; `full` is the whole page's size at
    /// that reduction (rows below the image haven't arrived yet).
    /// Page `n` (from 1) of a feeder scan has started.
    ScanPage(usize),
    Live { image: Arc<Image16>, full: (u32, u32) },
    /// `secs`: how long the scanner took, for the time estimates.
    Scanned { preview: bool, result: Result<ScanOutcome, Error>, secs: f32 },
    /// Page `id` re-rendered from its original; `rev` tells a stale result from the latest.
    /// `small` is a reduced copy for its thumbnail.
    Processed { id: u64, rev: u64, image: Arc<Image16>, small: Arc<Image16>, result: PageResult },
    /// Page `id`'s original was written.
    SavedOriginal { id: u64, result: Result<PathBuf, String> },
    Saved(Result<Vec<PathBuf>, String>),
    /// Page `index` of `count` of an opened PDF, rendered (image and its dpi), or why not.
    PdfPage { path: PathBuf, index: usize, count: usize, result: Result<(Image16, f32), String> },
    /// What an opened PDF holds besides its pages' look (before its pages).
    PdfHidden { path: PathBuf, hidden: crate::pdf::Hidden },
    /// An opened PDF could not be read at all.
    PdfFailed { path: PathBuf, error: String },
}

/// Renders a PDF's pages on a worker; each arrives as `Event::PdfPage`.
pub fn open_pdf(path: PathBuf) {
    std::thread::spawn(move || {
        let outcome = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
            crate::pdf::render_pages(bytes, |hidden| send(Event::PdfHidden { path: path.clone(), hidden }), |index, count, result| send(Event::PdfPage { path: path.clone(), index, count, result }))
        });
        if let Err(error) = outcome {
            send(Event::PdfFailed { path, error });
        }
    });
}

static INBOX: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static HANDLE: OnceLock<AppHandle<State>> = OnceLock::new();
static REGISTRY: OnceLock<Registry> = OnceLock::new();

pub fn init(handle: AppHandle<State>, registry: Registry) {
    HANDLE.set(handle).ok();
    REGISTRY.set(registry).ok();
}

pub fn registry() -> &'static Registry {
    REGISTRY.get().expect("jobs::init")
}

/// The registry once [`init`] has run (prefs snapshots can come before).
pub fn registry_if_ready() -> Option<&'static Registry> {
    REGISTRY.get()
}

fn send(e: Event) {
    INBOX.lock().unwrap().push(e);
    if let Some(h) = HANDLE.get() {
        h.wake();
    }
}

pub fn drain() -> Vec<Event> {
    std::mem::take(&mut *INBOX.lock().unwrap())
}

pub fn discover() {
    std::thread::spawn(|| send(Event::Devices(registry().discover(Duration::from_secs(2)))));
}

pub fn open(device: Device) {
    std::thread::spawn(move || {
        let result = registry().capabilities(&device).map(|(c, _)| c);
        send(Event::Caps { identity: device.identity, result });
    });
}

/// Watch generation: a watcher runs while its generation is current.
static FEEDER_WATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// No sensor reads while a scan talks to the device.
static SCANNING: AtomicBool = AtomicBool::new(false);

/// Events may already be queued when the user changes sources.
pub fn current_watch(era: u64) -> bool {
    FEEDER_WATCH.load(std::sync::atomic::Ordering::SeqCst) == era
}

/// Watches the feeder's paper sensor of `device` (every 1.5 s, reporting changes only) until
/// called again; `None` just stops watching.
pub fn watch_feeder(device: Option<Device>) {
    let era = FEEDER_WATCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let Some(device) = device else { return };
    std::thread::spawn(move || {
        let mut last: Option<Option<bool>> = None;
        while current_watch(era) {
            if !SCANNING.load(std::sync::atomic::Ordering::SeqCst) {
                let now = registry().feeder_loaded(&device);
                if last != Some(now) && current_watch(era) && !SCANNING.load(std::sync::atomic::Ordering::SeqCst) {
                    last = Some(now);
                    send(Event::Feeder { identity: device.identity.clone(), loaded: now, era });
                }
            }
            std::thread::sleep(Duration::from_millis(1500));
        }
    });
}

pub fn scan(device: Device, req: ScanRequest, preview: bool, cancel: Arc<AtomicBool>) {
    SCANNING.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        // Strips go to their own thread, which keeps a reduced copy of the page and sends it at
        // a steady pace, so the scanner's thread never waits on the view.
        let (strips, rx) = std::sync::mpsc::channel::<shinscan_devices::Strip>();
        let live = std::thread::spawn(move || live_view(rx));
        let mut page = 0;
        let result = registry().scan(&device, &req, &cancel, &mut |p| match p {
            Progress::Fraction(f) => send(Event::Progress(f)),
            Progress::Rows(s) => {
                if s.page != page {
                    page = s.page;
                    send(Event::ScanPage(page));
                }
                let _ = strips.send(s);
            }
            _ => {}
        });
        drop(strips);
        let _ = live.join(); // no live frame may land after the finished page
        SCANNING.store(false, std::sync::atomic::Ordering::SeqCst);
        send(Event::Scanned { preview, result, secs: t.elapsed().as_secs_f32() });
    });
}

/// Longest side of the live view: enough for a sharp window, small enough to upload often.
const LIVE_MAX: u32 = 2000;
/// At most this often a new live frame.
const LIVE_EVERY: Duration = Duration::from_millis(150);

fn live_view(rx: std::sync::mpsc::Receiver<shinscan_devices::Strip>) {
    use std::sync::mpsc::RecvTimeoutError;
    let mut view: Option<(usize, LiveView)> = None;
    let mut sent = std::time::Instant::now() - LIVE_EVERY;
    let mut dirty = false;
    loop {
        match rx.recv_timeout(LIVE_EVERY) {
            Ok(st) => {
                if view.as_ref().map(|(p, _)| *p) != Some(st.page) {
                    view = Some((st.page, LiveView::new(st.width, st.height, st.rows.srgb)));
                }
                view.as_mut().unwrap().1.add(st.y, &st.rows);
                dirty = true;
                if sent.elapsed() < LIVE_EVERY {
                    continue;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if let (true, Some((_, v))) = (dirty, &view) {
            send(Event::Live { image: Arc::new(v.snapshot()), full: v.size() });
            sent = std::time::Instant::now();
            dirty = false;
        }
    }
}

/// A box-filtered, reduced copy of a page being scanned, built from strips in any order.
pub struct LiveView {
    scale: usize,
    w: usize,
    rw: usize,
    rh: usize,
    /// Per reduced pixel and channel: sum of the source samples.
    sums: Vec<u32>,
    /// Per reduced row: how many source rows went in.
    rows: Vec<u16>,
    /// Reduced rows `0..bottom` have started (the live image is that tall).
    bottom: usize,
    srgb: bool,
}

impl LiveView {
    pub fn new(w: u32, h: u32, srgb: bool) -> LiveView {
        let scale = w.max(h).div_ceil(LIVE_MAX).max(1) as usize;
        let (rw, rh) = ((w as usize).div_ceil(scale), (h as usize).div_ceil(scale));
        LiveView { scale, w: w as usize, rw, rh, sums: vec![0; rw * rh * 3], rows: vec![0; rh], bottom: 0, srgb }
    }

    /// Size of the whole reduced page.
    pub fn size(&self) -> (u32, u32) {
        (self.rw as u32, self.rh as u32)
    }

    pub fn add(&mut self, y: u32, strip: &Image16) {
        for i in 0..strip.height as usize {
            let ry = (y as usize + i) / self.scale;
            if ry >= self.rh {
                break;
            }
            let src = &strip.data[i * strip.width as usize * 4..][..self.w.min(strip.width as usize) * 4];
            let dst = &mut self.sums[ry * self.rw * 3..][..self.rw * 3];
            for (x, px) in src.chunks_exact(4).enumerate() {
                let o = x / self.scale * 3;
                dst[o] += px[0] as u32;
                dst[o + 1] += px[1] as u32;
                dst[o + 2] += px[2] as u32;
            }
            self.rows[ry] += 1;
            self.bottom = self.bottom.max(ry + 1);
        }
    }

    /// The page so far: reduced rows `0..bottom` (rows not yet scanned in between are grey).
    pub fn snapshot(&self) -> Image16 {
        let mut data = vec![0u16; self.rw * self.bottom * 4];
        for ry in 0..self.bottom {
            for rx in 0..self.rw {
                let cols = (self.w - rx * self.scale).min(self.scale) as u32;
                let n = self.rows[ry] as u32 * cols;
                let o = (ry * self.rw + rx) * 4;
                for c in 0..3 {
                    data[o + c] = if n == 0 { 32768 } else { (self.sums[(ry * self.rw + rx) * 3 + c] / n) as u16 };
                }
                data[o + 3] = 65535;
            }
        }
        Image16 { width: self.rw as u32, height: self.bottom as u32, data, srgb: self.srgb }
    }
}

/// A page to render from its untouched original.
pub struct RenderJob {
    pub id: u64,
    pub rev: u64,
    pub original: Arc<Image16>,
    /// One item cut from a scan of several (multi-crop), before everything else.
    pub region: Option<shinscan_image::Item>,
    pub opts: Option<PageOptions>,
    /// Quarter turns clockwise, after the page step.
    pub turns: u8,
    pub dpi: f32,
}

/// Longest side of a page's thumbnail source.
pub const THUMB_MAX: u32 = 320;

/// Queues a render. One worker renders pages in turn (a feeder batch never runs them all at
/// once), and a newer job for the same page replaces one still waiting.
pub fn process(job: RenderJob) {
    static QUEUE: Mutex<Vec<RenderJob>> = Mutex::new(Vec::new());
    static WORKER: OnceLock<std::sync::mpsc::Sender<()>> = OnceLock::new();
    {
        let mut q = QUEUE.lock().unwrap();
        q.retain(|j| j.id != job.id);
        q.push(job);
    }
    let wake = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                loop {
                    let next = {
                        let mut q = QUEUE.lock().unwrap();
                        if q.is_empty() { None } else { Some(q.remove(0)) }
                    };
                    let Some(j) = next else { break };
                    // A newly acquired page can share the raw buffer. Only build a thumbnail.
                    let (img, result) = if j.opts.is_none() && j.region.is_none() && j.turns == 0 {
                        (j.original.clone(), PageResult { ink: shinscan_image::ink(&j.original), ..Default::default() })
                    } else {
                        let (img, result) = render_page(&j.original, j.region, j.opts, j.turns, j.dpi);
                        (Arc::new(img), result)
                    };
                    let small = Arc::new(shinscan_image::reduce(&img, THUMB_MAX));
                    send(Event::Processed { id: j.id, rev: j.rev, image: img, small, result });
                }
            }
        });
        tx
    });
    let _ = wake.send(());
}

/// What the page step did to one page.
#[derive(Clone, Debug, Default)]
pub struct PageResult {
    pub fit: Option<PageFit>,
    /// None for ordinary pages. False means the requested outline was uncertain.
    pub matched_profile: Option<bool>,
    pub stains: usize,
    pub specks: usize,
    pub cleaned: bool,
    pub placed: Option<shinscan_image::Placement>,
    pub moved: Option<(i64, i64)>,
    /// What the page held as scanned (before any processing).
    pub ink: shinscan_image::Ink,
    /// Quarter turns clockwise applied to make the text upright (before the user's own turns).
    pub upright: u8,
    /// Faint print was darkened (see `clean_document_with`).
    pub faded: bool,
}

/// A page's recipe applied to its original: page options, then upright from the text
/// (lossless quarter turns), then the user's own turns.
pub fn render_page(original: &Image16, region: Option<shinscan_image::Item>, opts: Option<PageOptions>, turns: u8, dpi: f32) -> (Image16, PageResult) {
    let mut img = match region {
        Some(it) => shinscan_image::cut_item(original, &it),
        None => original.clone(),
    };
    let mut result = match opts.filter(|o| o.fixes()) {
        Some(o) => fix_images(std::slice::from_mut(&mut img), o, dpi, region.is_some()).pop().unwrap_or_default(),
        None => PageResult::default(),
    };
    if let Some(o) = opts.filter(|o| o.filters.any()) {
        shinscan_image::apply_filters(&mut img, o.filters, dpi);
    }
    if opts.is_some_and(|o| o.upright) {
        result.upright = shinscan_image::upright(&img, dpi).map_or(0, |u| u.turns);
    }
    let turns = (result.upright + turns) % 4;
    if turns != 0 {
        img = shinscan_image::rotate_quarters(&img, turns);
    }
    (img, result)
}

/// Straightens, crops, removes stains, cleans, removes specks and centres each page in place,
/// in that order (stains need the original colours; specks need clean paper).
#[cfg(test)]
fn fix_pages(pages: &mut [Image16], opts: PageOptions, dpi: f32) -> Vec<PageResult> {
    fix_images(pages, opts, dpi, false)
}

fn fix_images(pages: &mut [Image16], opts: PageOptions, dpi: f32, separate_item: bool) -> Vec<PageResult> {
    pages
        .iter_mut()
        .map(|img| {
            let mut r = PageResult::default();
            r.ink = shinscan_image::ink(img);
            if let Some((_, h_mm)) = opts.paper.filter(|_| opts.fed) {
                trim_padding(img, (h_mm / 25.4 * dpi).round() as u32);
            }
            let (fit, outlined) = shinscan_image::fit_scan(img, dpi, opts);
            let guided = opts.crop && !opts.fed && opts.profile != shinscan_image::ItemProfile::Automatic;
            r.matched_profile = guided.then_some(outlined);
            if !fit.is_noop(img) {
                *img = shinscan_image::straighten(img, &fit);
            }
            r.fit = Some(fit);
            // A small item's edges are measured before cleaning whitens their faint shadows.
            let fitted = separate_item || outlined;
            let item = opts.paper.filter(|_| !fitted).and_then(|_| shinscan_image::find_item(img, dpi)).map(|i| i.rect);
            if opts.stains {
                r.stains = shinscan_image::remove_stains(img, dpi);
            }
            if opts.clean {
                // Faint print on the glass is faded ink (a feeder's faint page is more likely
                // the back of a sheet, which is warned about instead).
                r.faded = r.ink == shinscan_image::Ink::FaintOnly && !opts.fed;
                r.cleaned = shinscan_image::clean_document_at(img, r.faded, opts.strength).is_some();
            }
            if opts.despeckle {
                r.specks = shinscan_image::remove_specks_at(img, dpi, opts.strength);
            }
            if opts.grayscale {
                for pixel in img.data.chunks_exact_mut(4) {
                    let gray = (54 * pixel[0] as u32 + 183 * pixel[1] as u32 + 19 * pixel[2] as u32 + 128) / 256;
                    pixel[..3].fill(gray as u16);
                }
            }
            if r.cleaned && opts.profile.receipt() {
                shinscan_image::deepen_receipt(img, opts.strength);
            }
            if let Some(paper) = opts.paper {
                r.placed = Some(if fitted {
                    shinscan_image::document::place_fitted(img, dpi, paper)
                } else {
                    shinscan_image::place_on_paper_fed(img, dpi, paper, item, opts.fed)
                });
            } else if opts.center {
                r.moved = shinscan_image::center_content(img, dpi);
            }
            r
        })
        .collect()
}

/// Where and how scans are written.
pub struct SavePlan {
    pub folder: PathBuf,
    pub pattern: String,
}

/// Writes the original exactly as scanned: PNG for 8-bit data (every sample is v·257, so it
/// round-trips bit for bit), 16-bit TIFF otherwise. Reserves the stem the copies share.
/// Feeders pad each sheet to their longest page (14 in on the HP): rows past the paper's
/// length that hold nothing (near-white across the whole row) are dropped. Content is never cut.
fn trim_padding(img: &mut Image16, paper_h: u32) {
    let (w, h) = (img.width as usize, img.height as usize);
    let keep = paper_h as usize + paper_h as usize / 100; // 1% for feed slack
    if h <= keep {
        return;
    }
    let blank = |y: usize| img.data[y * w * 4..(y + 1) * w * 4].chunks_exact(4).all(|p| p[..3].iter().all(|&v| v >= 60_000));
    // The last row with anything on it, if any lies past the paper.
    let last = (keep..h).rev().find(|&y| !blank(y));
    let cut = match last {
        Some(y) => y + 1,
        None => paper_h as usize,
    };
    if cut < h {
        img.height = cut as u32;
        img.data.truncate(cut * w * 4);
    }
}

/// Originals are written one at a time, in scan order, so each takes the next free name.
pub fn save_original(id: u64, img: Arc<Image16>, bits: u8, dpi: f32, plan: SavePlan) {
    type Job = (u64, Arc<Image16>, u8, f32, SavePlan);
    static QUEUE: OnceLock<Mutex<std::sync::mpsc::Sender<Job>>> = OnceLock::new();
    let q = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for (id, img, bits, dpi, plan) in rx {
                send(Event::SavedOriginal { id, result: write_original(&img, bits, dpi, &plan).map(|(p, _)| p) });
            }
        });
        Mutex::new(tx)
    });
    let _ = q.lock().unwrap().send((id, img, bits, dpi, plan));
}

fn write_original(img: &Image16, bits: u8, dpi: f32, plan: &SavePlan) -> Result<(PathBuf, String), String> {
    std::fs::create_dir_all(&plan.folder).map_err(|e| format!("{}: {e}", plan.folder.display()))?;
    let stem = next_stem(&plan.folder, &plan.pattern);
    let rgb: Vec<u16> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let eight = bits <= 8 && rgb.iter().all(|v| v % 257 == 0);
    let path = plan.folder.join(format!("{stem}-original.{}", if eight { "png" } else { "tif" }));
    if eight {
        shinscan_image::save_png8_dpi(&path, img.width, img.height, &rgb, Some(dpi))?;
    } else {
        shinscan_image::save_tiff16_dpi(&path, img.width, img.height, &rgb, Some(dpi))?;
    }
    Ok((path, stem))
}

/// One page to export: the rendered page, its tone, and its resolution.
pub struct ExportPage {
    pub image: Arc<Image16>,
    /// Crop by hand, cut here on the worker.
    pub crop: Option<shinscan_image::CropRect>,
    pub tone: Tone,
    pub dpi: f32,
}

/// Format of an export.
pub const EXPORTS: [(&str, &str); 4] = [("PDF", "pdf"), ("TIFF, 16-bit", "tif"), ("PNG", "png"), ("JPEG", "jpg")];

/// Writes the pages: one PDF with every page, or one TIFF / PNG / JPEG per page (`name-1`, `name-2`…
/// when there is more than one).
/// `info`: document info the user chose to keep (PDF only).
pub fn export(pages: Vec<ExportPage>, path: PathBuf, format: usize, info: Vec<(String, String)>) {
    std::thread::spawn(move || send(Event::Saved(write_export(&pages, &path, format, &info))));
}

fn write_export(pages: &[ExportPage], path: &Path, format: usize, info: &[(String, String)]) -> Result<Vec<PathBuf>, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let format = format.min(EXPORTS.len() - 1);
    let ext = EXPORTS[format].1;
    let path = path.with_extension(ext);
    let cut: Vec<ExportPage> = pages
        .iter()
        .map(|p| ExportPage { image: p.crop.map_or_else(|| p.image.clone(), |c| Arc::new(shinscan_image::crop_fraction(&p.image, c))), crop: None, tone: p.tone, dpi: p.dpi })
        .collect();
    let pages = &cut[..];
    if format == 0 {
        let developed: Vec<Vec<u16>> = pages.iter().map(|p| develop_rgb16(&p.image, &p.tone)).collect();
        let pdf: Vec<shinscan_image::PdfPage> = pages.iter().zip(&developed).map(|(p, d)| shinscan_image::PdfPage { width: p.image.width, height: p.image.height, rgb16: d, dpi: p.dpi }).collect();
        let info: Vec<(&str, &str)> = info.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        shinscan_image::save_pdf_pages_with_info(&path, &pdf, &info)?;
        return Ok(vec![path]);
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut out = Vec::new();
    for (i, p) in pages.iter().enumerate() {
        let file = if pages.len() == 1 { path.clone() } else { path.with_file_name(format!("{stem}-{}.{ext}", i + 1)) };
        let d = develop_rgb16(&p.image, &p.tone);
        let dpi = Some(p.dpi);
        match format {
            1 => shinscan_image::save_tiff16_dpi(&file, p.image.width, p.image.height, &d, dpi)?,
            2 => shinscan_image::save_png8_dpi(&file, p.image.width, p.image.height, &d, dpi)?,
            _ => shinscan_image::save_jpeg(&file, p.image.width, p.image.height, &d, dpi, shinscan_image::JPEG_QUALITY)?,
        }
        out.push(file);
    }
    Ok(out)
}

/// The first unused stem: a run of `#` becomes a zero-padded counter (`scan####` → `scan0001`);
/// without one, `-2`, `-3`… are appended. A stem is taken when any file of that scan exists
/// (`stem.*` or `stem-*`).
pub fn next_stem(folder: &Path, pattern: &str) -> String {
    let pattern = if pattern.trim().is_empty() { "scan####" } else { pattern.trim() };
    let names: Vec<String> = std::fs::read_dir(folder).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    let taken = |stem: &str| names.iter().any(|n| n.strip_prefix(stem).is_some_and(|rest| rest.starts_with('.') || rest.starts_with('-')));
    match (pattern.find('#'), pattern.rfind('#')) {
        (Some(a), Some(b)) => {
            let width = b - a + 1;
            (1..).map(|n| format!("{}{n:0width$}{}", &pattern[..a], &pattern[b + 1..])).find(|s| !taken(s)).unwrap()
        }
        _ if !taken(pattern) => pattern.to_owned(),
        _ => (2..).map(|n| format!("{pattern}-{n}")).find(|s| !taken(s)).unwrap(),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn long_folders_are_shortened_in_the_middle() {
        use std::path::Path;
        assert_eq!(crate::short_path(Path::new(r"C:\Scans")), r"C:\Scans");
        assert_eq!(crate::short_path(Path::new(r"C:\Users\Someone\AppData\Local\Temp\deep\Scans")), r"C:\Users\…\Scans");
    }
    use super::{Image16, LiveView};
    use std::sync::Arc;

    /// An export cuts the page's hand crop; the page itself is untouched.
    #[test]
    fn an_item_page_is_cut_before_the_page_step() {
        let mut img = Image16 { width: 300, height: 200, data: vec![60000; 300 * 200 * 4], srgb: true };
        for y in 50..110 {
            for x in 40..160 {
                img.data[(y * 300 + x) * 4..][..3].copy_from_slice(&[9000, 20000, 40000]);
            }
        }
        let items = shinscan_image::find_items(&img, 75.0);
        assert_eq!(items.len(), 1);
        let (page, _) = super::render_page(&img, Some(items[0]), None, 1, 75.0);
        // Cut to the item (120 × 60), then the quarter turn.
        assert!((page.width as i32 - 60).abs() <= 1 && (page.height as i32 - 120).abs() <= 1, "{}×{}", page.width, page.height);
        assert_eq!(&page.data[(30 * page.width as usize + 30) * 4..][..3], &[9000, 20000, 40000]);
    }

    #[test]
    fn exports_cut_the_hand_crop() {
        let img = Arc::new(Image16 { width: 200, height: 100, data: vec![40_000; 200 * 100 * 4], srgb: false });
        let dir = std::env::temp_dir().join(format!("shinscan-crop-{}", std::process::id()));
        let page = super::ExportPage { image: img.clone(), crop: Some([0.25, 0.1, 0.75, 0.9]), tone: shinscan_image::Tone::default(), dpi: 300.0 };
        let files = super::write_export(&[page], &dir.join("cut.png"), 2, &[]).unwrap();
        let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&files[0]).unwrap()));
        let info = d.read_info().unwrap();
        assert_eq!((info.info().width, info.info().height), (100, 80));
        assert_eq!(img.size(), (200, 100));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn keeps_the_original_and_writes_copies_beside_it() {
        use shinscan_devices::synthetic::SyntheticBackend;
        use shinscan_devices::{ColorMode, Registry, ScanRequest, Source};
        let reg = Registry::new(vec![Arc::new(SyntheticBackend { delay: std::time::Duration::ZERO })]);
        let dev = &reg.discover(std::time::Duration::ZERO)[0];
        let req = ScanRequest { source: Source::Flatbed, resolution: 150, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let mut out = reg.scan(dev, &req, &std::sync::atomic::AtomicBool::new(false), &mut |_| {}).unwrap();
        // An 8-bit scanner page, as WIA delivers it (samples are v·257).
        let page = out.pages.remove(0);
        let data = page.data.iter().map(|&v| (v / 257) * 257).collect();
        let original = shinscan_image::Image16 { data, srgb: true, ..page };
        let dir = std::env::temp_dir().join(format!("shinscan-save-{}", std::process::id()));
        let plan = super::SavePlan { folder: dir.clone(), pattern: "doc##".into() };
        let (path, stem) = super::write_original(&original, 8, 300.0, &plan).unwrap();
        assert_eq!((path.file_name().unwrap().to_str().unwrap(), stem.as_str()), ("doc01-original.png", "doc01"));
        // Lossless: reading it back gives the same samples.
        let back = shinscan_devices::decode(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back.data, original.data);
        // Exports of a two-page document never touch the original.
        let tone = shinscan_image::Tone { invert: false, ..Default::default() };
        let mut copy = original.clone();
        shinscan_image::clean_document(&mut copy);
        let pages = || vec![super::ExportPage { image: Arc::new(copy.clone()), crop: None, tone, dpi: 150.0 }, super::ExportPage { image: Arc::new(original.clone()), crop: None, tone, dpi: 150.0 }];
        let pdf = super::write_export(&pages(), &dir.join(format!("{stem}.pdf")), 0, &[]).unwrap();
        let bytes = std::fs::read(&pdf[0]).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("/Count 2"), "one PDF with both pages");
        let pngs = super::write_export(&pages(), &dir.join(format!("{stem}.png")), 2, &[]).unwrap();
        assert_eq!(pngs.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(), ["doc01-1.png", "doc01-2.png"]);
        assert_eq!(shinscan_devices::decode(&std::fs::read(&pngs[1]).unwrap()).unwrap().data, original.data, "untouched page exports exactly");
        assert_eq!(super::next_stem(&dir, "doc##"), "doc02", "doc01 is taken by its original and exports");
        assert_eq!(shinscan_devices::decode(&std::fs::read(&path).unwrap()).unwrap().data, original.data);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Optional local regression with a single 300 dpi flatbed receipt. No copies written.
    #[test]
    fn real_receipt_placement() {
        let Some(path) = std::env::var_os("SHINSCAN_RECEIPT") else { return };
        let img = shinscan_devices::decode(&std::fs::read(path).unwrap()).unwrap();
        let opts = shinscan_image::PageOptions {
            profile: shinscan_image::ItemProfile::Receipt, straighten: true, crop: true, grayscale: true,
            clean: true, despeckle: true, upright: true, ..Default::default()
        };
        let (receipt, result) = super::render_page(&img, None, Some(opts), 0, 300.0);
        eprintln!("Receipt {:?} {:?}", result.fit, receipt.size());
        assert_eq!(result.matched_profile, Some(true));
        assert!(receipt.data.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]));
        // The three switches in Crop and rotate must work without selecting a type.
        let automatic = shinscan_image::PageOptions {
            straighten: true, crop: true, upright: true, paper: Some((210., 297.)), ..Default::default()
        };
        let (sheet, automatic_result) = super::render_page(&img, None, Some(automatic), 0, 300.0);
        let residual = shinscan_image::find_page_with(&sheet, automatic).measured_deg;
        eprintln!("Automatic {:?}, residual {residual:.2}", automatic_result.fit);
        assert_eq!(sheet.size(), (2480, 3508));
        assert_eq!(automatic_result.fit, result.fit);
        assert!(residual.abs() < 0.2);
        let framed = shinscan_image::PageOptions { paper: Some((210., 297.)), ..opts };
        let (a4, result) = super::render_page(&img, None, Some(framed), 0, 300.0);
        assert_eq!(a4.size(), (2480, 3508));
        assert!(matches!(result.placed, Some(shinscan_image::Placement::Placed { .. })));
        let (w, h) = (receipt.width as usize, receipt.height as usize);
        let (x, y) = ((2480 - w) / 2, (3508 - h) / 2);
        for row in 0..h {
            let start = ((row + y) * 2480 + x) * 4;
            assert!(a4.data[start..start + w * 4] == receipt.data[row * w * 4..(row + 1) * w * 4]);
        }
    }

    /// A real scan through the pipeline: `SHINSCAN_PAGE=file.png cargo test -p shinscan -- --nocapture real_page`.
    #[test]
    fn real_page_report() {
        let Some(path) = std::env::var_os("SHINSCAN_PAGE") else { return };
        let bytes = std::fs::read(&path).unwrap();
        let img = shinscan_devices::decode(&bytes).unwrap();
        let opts = shinscan_image::PageOptions { straighten: false, crop: true, paper: Some((210.0, 297.0)), stains: false, despeckle: true, clean: true, center: false, fed: true, upright: true, ..Default::default() };
        let mut trimmed = img.clone();
        super::trim_padding(&mut trimmed, 3508);
        eprintln!("size {}x{} trimmed to {}", img.width, img.height, trimmed.height);
        let mut fit = shinscan_image::find_page_with(&trimmed, opts);
        shinscan_image::keep_printing(&mut fit, &trimmed, 300.0);
        eprintln!("fit {fit:?}");
        eprintln!("content {:?}", shinscan_image::content_bounds(&trimmed, 300.0));
        eprintln!("item {:?}", shinscan_image::find_item(&trimmed, 300.0));
        let mut pages = vec![img];
        let r = super::fix_pages(&mut pages, opts, 300.0);
        eprintln!("result {:?} {}x{} ink {:?}", r[0].placed, pages[0].width, pages[0].height, r[0].ink);
    }

    /// Re-renders a folder of feeder originals as the app would (Document on A4, fed) and
    /// exports one PDF: `SHINSCAN_RERENDER=dir cargo test -p shinscan -- --nocapture rerender`.
    #[test]
    fn rerender_feeder_originals() {
        let Some(dir) = std::env::var_os("SHINSCAN_RERENDER").map(std::path::PathBuf::from) else { return };
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.to_string_lossy().ends_with("-original.png")).collect();
        files.sort();
        // SHINSCAN_RERENDER_GLASS: as if laid on the glass (not fed).
        let fed = std::env::var_os("SHINSCAN_RERENDER_GLASS").is_none();
        let opts = shinscan_image::PageOptions { straighten: false, crop: true, paper: Some((210.0, 297.0)), stains: false, despeckle: true, clean: true, center: false, fed, upright: true, ..Default::default() };
        let mut pages = Vec::new();
        for f in &files {
            let mut img = vec![shinscan_devices::decode(&std::fs::read(f).unwrap()).unwrap()];
            let r = super::fix_pages(&mut img, opts, 300.0);
            eprintln!("{}: {:?} ink {:?} faded {} -> {}x{}", f.file_name().unwrap().to_string_lossy(), r[0].placed, r[0].ink, r[0].faded, img[0].width, img[0].height);
            let base = shinscan_image::upright(&img[0], 300.0);
            eprintln!("    upright {base:?}");
            if let Some(b) = base {
                let got: Vec<Option<u8>> = (1..4u8).map(|q| shinscan_image::upright(&shinscan_image::rotate_quarters(&img[0], q), 300.0).map(|u| u.turns)).collect();
                let want: Vec<Option<u8>> = (1..4u8).map(|q| Some((b.turns + 4 - q) % 4)).collect();
                eprintln!("    turned 1..3: got {got:?} want {want:?} {}", if got == want { "OK" } else { "MISMATCH" });
            }
            pages.push(super::ExportPage { image: std::sync::Arc::new(img.pop().unwrap()), crop: None, tone: shinscan_image::Tone { invert: false, ..Default::default() }, dpi: 300.0 });
        }
        let out = super::write_export(&pages, &dir.join("rerender.pdf"), 0, &[]).unwrap();
        eprintln!("wrote {out:?}");
    }

    #[test]
    fn feeder_padding_is_trimmed_to_the_paper_but_content_is_kept() {
        let page = |h: u32, mark: Option<u32>| {
            let mut img = Image16 { width: 4, height: h, data: vec![65535; (4 * h * 4) as usize], srgb: true };
            if let Some(y) = mark {
                img.data[(y * 4 * 4) as usize] = 0;
            }
            img
        };
        let mut blank = page(140, Some(10));
        super::trim_padding(&mut blank, 100);
        assert_eq!(blank.height, 100, "blank rows past the paper go");
        let mut long = page(140, Some(120));
        super::trim_padding(&mut long, 100);
        assert_eq!(long.height, 121, "a mark past the paper stays");
        let mut short = page(90, None);
        super::trim_padding(&mut short, 100);
        assert_eq!(short.height, 90);
    }

    #[test]
    fn live_view_reduces_strips_in_any_order() {
        // 4500 × 10 page (scale 3): left third black, the rest white; strips arrive out of order.
        let (w, h) = (4500u32, 10u32);
        let mut data = vec![65535u16; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..1500 {
                data[(y * w as usize + x) * 4..][..3].fill(0);
            }
        }
        let page = Image16 { width: w, height: h, data, srgb: true };
        let strip = |y0: u32, y1: u32| Image16 { width: w, height: y1 - y0, data: page.data[(y0 * w * 4) as usize..(y1 * w * 4) as usize].to_vec(), srgb: true };
        let mut v = LiveView::new(w, h, true);
        assert_eq!(v.size(), (1500, 4));
        v.add(5, &strip(5, 10));
        v.add(0, &strip(0, 5));
        let img = v.snapshot();
        assert_eq!((img.width, img.height), (1500, 4));
        assert_eq!(img.data[0], 0);
        assert_eq!(img.data[499 * 4], 0);
        assert_eq!(img.data[500 * 4], 65535);
        // Row 1 mixes source rows 3..6, which came from both strips.
        assert_eq!(img.data[(1500 + 700) * 4], 65535);
    }

    #[test]
    fn numbers_files() {
        let dir = std::env::temp_dir().join(format!("shinscan-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan0001");
        std::fs::write(dir.join("scan0001-original.png"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan0002");
        assert_eq!(super::next_stem(&dir, "photo"), "photo");
        std::fs::write(dir.join("photo.tif"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "photo"), "photo-2");
        std::fs::remove_dir_all(&dir).ok();
    }
}
