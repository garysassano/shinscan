//! Work off the UI thread: discovery, opening devices, scanning and saving. Workers post
//! [`Event`]s and wake the app; `poll` drains them.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune::AppHandle;
use shinscan_devices::{Capabilities, Device, Error, Progress, Registry, ScanRequest};
use shinscan_image::{Image16, NativeImage, PageFit, PageOptions, Pixels, Tone};

use crate::State;

/// One completed page compacted into native storage on the scan worker and handed off once
/// to both the bounded original writer and the binder.
pub struct DeliveredCapture {
    pub job_id: u64,
    pub sequence: usize,
    pub side: shinscan_devices::PageSide,
    pub route: shinscan_devices::Route,
    pub capture_id: u64,
    pub capture: Arc<crate::capture::ResidentCapture>,
    pub overview: Arc<Image16>,
    pub meta: Arc<shinscan_image::SourceFacts>,
    pub save_queued: bool,
    pub policy: crate::capture::CaptureSavePolicy,
}

pub enum Event {
    /// A page's picture for the clipboard; `seq` is the request's number.
    PageCopied { number: usize, seq: u64, result: Result<rune::ClipboardImage, String> },
    /// A page before its changes (`None`: it couldn't be made).
    Before { id: u64, rev: u64, image: Option<Arc<NativeImage>> },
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
    /// One completed page delivered incrementally during an active scan job.
    ScanPageDelivered { req: ScanRequest, page: DeliveredCapture },
    /// Scan job completion (or failure/cancellation after any partial deliveries).
    ScanFinished {
        req: ScanRequest,
        result: Result<shinscan_devices::ScanCompletion, Error>,
        secs: f32,
        total_mp: f32,
    },
    /// Page `id` re-rendered from its original; `rev` tells a stale result from the latest.
    /// `small` is a reduced copy for its thumbnail.
    Processed { id: u64, rev: u64, image: Arc<NativeImage>, small: Arc<Image16>, result: PageResult },
    /// Completion belongs to the capture, even if its page was removed.
    SavedOriginal { capture_id: u64, result: Result<OriginalReceipt, String> },
    /// An evicted capture finished reloading from its verified backing file.
    CaptureReloaded {
        capture_id: u64,
        reload_gen: u64,
        result: Result<shinscan_image::NativeImage, String>,
    },
    Saved(Result<Vec<PathBuf>, String>),
    /// Page `index` of `count` of an opened PDF, rendered (image and its source facts), or why not.
    /// `kept` is its picture among the originals.
    PdfPage { path: PathBuf, kept: Option<PathBuf>, index: usize, count: usize, result: Result<(NativeImage, shinscan_image::SourceFacts), String> },
    /// What an opened PDF holds besides its pages' look (before its pages).
    PdfHidden { path: PathBuf, hidden: crate::pdf::Hidden },
    /// An opened PDF could not be read at all.
    PdfFailed { path: PathBuf, error: String },
    /// An ordinary image file (PNG, JPEG, BMP, TIFF) decoded off the UI thread in drop order.
    /// `kept` is its copy among the originals.
    FileOpened { path: PathBuf, kept: Option<PathBuf>, name: String, result: Result<(NativeImage, shinscan_image::SourceFacts), String> },
    /// The folders with originals, for the Earlier scans dialog.
    EarlierFound { turn: u64, folders: Vec<crate::earlier::Folder> },
    /// A small picture of one page in that dialog.
    EarlierPicture { turn: u64, index: usize, picture: Option<(u32, u32, Vec<u8>)> },
    /// An original opened again.
    EarlierLoaded { path: PathBuf, result: Result<(NativeImage, shinscan_image::SourceFacts), String> },
    /// The edits beside the originals could not be written.
    EditsNotKept(String),
    /// An opened file could not be copied to the originals.
    CopyNotKept(String),
    /// A queued background reload was superseded by a newer interactive page switch before decoding.
    CaptureReloadSuperseded { capture_id: u64, reload_gen: u64 },
    /// Next unused filename stem computed off the UI thread for Settings → Saving.
    NextStem { seq: u64, stem: String },
    /// Rasterized pages ready for the native OS print dialog on the UI thread.
    PrintPrepared { title: String, result: Result<PreparedPrint, String> },
    /// Installed OS printers discovered asynchronously for the Print Preview dialog.
    PrintersListed { seq: u64, printers: Vec<crate::print_win::PrinterInfo> },
    /// Direct OS print job finished off the UI thread.
    PrintFinished { count: usize, printer: String, result: Result<rune::PrintOutcome, String> },
    /// The watched Originals folder changed on disk while the Earlier scans dialog is open.
    EarlierChanged,
    /// Off-thread Export dialog trial byte-size estimate for the first page.
    ExportPreviewReady {
        seq: u64,
        page_count: usize,
        bytes_first_page: Option<u64>,
    },
    /// Developed RGBA8 preview rendered off the UI thread for the detached live preview window.
    DetachedPreviewReady { seq: u64, w: u32, h: u32, rgba: Vec<u8> },
    /// Post-redacted OCR text recognized off the UI thread for canvas selection and `Ctrl+F`.
    OcrReady { page_id: u64, fingerprint: u64, page: shinscan_image::OcrPage },
    /// One page (IFD) of a multi-page TIFF decoded off the UI thread.
    TiffPage {
        path: PathBuf,
        kept: Option<PathBuf>,
        index: usize,
        count: usize,
        result: Result<(NativeImage, shinscan_image::SourceFacts), String>,
    },
}

/// Rasterized print payload ready to hand to `rune::PrintJob::raster_pages`.
pub struct PreparedPrint {
    pub pages: Vec<rune::PrintPage>,
    pub paper: rune::PaperSize,
    pub orientation: rune::PageOrientation,
    pub copies: u32,
}

/// Scans WebP RIFF `EXIF` chunk or ISO-BMFF/JXL `Exif` payloads for TIFF resolution tags.
fn extract_modern_exif_dpi(bytes: &[u8]) -> Option<(f32, f32)> {
    // WebP RIFF container: walk chunks looking for `EXIF`.
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let tag = &bytes[pos..pos + 4];
            let len = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
            let data_end = pos + 8 + len;
            if data_end > bytes.len() {
                break;
            }
            if tag == b"EXIF" {
                let payload = &bytes[pos + 8..data_end];
                let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
                if let Some(dpi) = shinscan_image::meta::parse_exif_tiff_dpi(tiff) {
                    return Some(dpi);
                }
            }
            pos = data_end + (len & 1);
        }
    }
    // Generic Exif\0\0 scan for AVIF / HEIC / JXL containers (bounded to first 512 KiB).
    let scan = &bytes[..bytes.len().min(512 * 1024)];
    if let Some(idx) = scan.windows(6).position(|w| w == b"Exif\0\0") {
        if let Some(dpi) = shinscan_image::meta::parse_exif_tiff_dpi(&scan[idx + 6..]) {
            return Some(dpi);
        }
    }
    None
}

/// Identifies a modern image format by magic bytes or extension for `rune::image` decoding.
fn modern_format_label(path: &Path, bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("WebP");
    }
    if bytes.starts_with(&[0xFF, 0x0A]) || bytes.starts_with(b"\x00\x00\x00\x0CJXL \x0D\x0A\x87\x0A") {
        return Some("JPEG XL");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if matches!(brand, b"avif" | b"avis") {
            return Some("AVIF");
        }
        if matches!(brand, b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1") {
            return Some("HEIC");
        }
    }
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("webp") => Some("WebP"),
        Some("avif") => Some("AVIF"),
        Some("heic" | "heif") => Some("HEIC"),
        Some("jxl") => Some("JPEG XL"),
        _ => None,
    }
}

/// Decodes WebP, AVIF, HEIC/HEIF, or JPEG XL via `rune-image` (EXIF orientation + ICC→sRGB included).
fn load_modern_image(path: &Path, bytes: Vec<u8>, route: &'static str) -> Result<(NativeImage, shinscan_image::SourceFacts), String> {
    let exif_dpi = extract_modern_exif_dpi(&bytes);
    let cache = rune::image::ImageCache::new(Arc::new(|| {}));
    let handle = cache.load(bytes);
    handle.wait().map_err(|e| format!("{}: {e}", path.display()))?;
    let (w, h, rgba) = handle
        .to_rgba()
        .ok_or_else(|| format!("{}: failed to read decoded {route} pixels", path.display()))?;
    if w == 0 || h == 0 || rgba.len() < w as usize * h as usize * 4 {
        return Err(format!("{}: invalid decoded {route} dimensions", path.display()));
    }
    let is_gray = rgba.chunks_exact(4).all(|px| px[0] == px[1] && px[1] == px[2]);
    let (layout, color_model, raw) = if is_gray {
        let g: Vec<u8> = rgba.chunks_exact(4).map(|px| px[0]).collect();
        (shinscan_image::NativePixelLayout::Gray8, shinscan_image::SourceColorModel::Gray, g)
    } else {
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for px in rgba.chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        (shinscan_image::NativePixelLayout::Rgb8, shinscan_image::SourceColorModel::Rgb, rgb)
    };
    let (dpi_x, dpi_y, dpi_provenance) = match exif_dpi {
        Some((dx, dy)) => (dx, dy, shinscan_image::DpiProvenance::Header),
        None => (
            shinscan_image::DEFAULT_ASSUMED_DPI,
            shinscan_image::DEFAULT_ASSUMED_DPI,
            shinscan_image::DpiProvenance::Assumed,
        ),
    };
    let meta = shinscan_image::SourceFacts {
        dpi_x,
        dpi_y,
        dpi_provenance,
        requested_dpi: None,
        bits_per_sample: 8,
        depth_provenance: shinscan_image::DepthProvenance::Header,
        requested_bits: None,
        color_model,
        route: Some(route.into()),
        lossy_transport: matches!(route, "AVIF" | "HEIC"),
        source_note: None,
        pdf_page_mm: None,
        icc_profile: None,
    };
    let native = NativeImage::from_raw(w, h, layout, true, raw)?;
    Ok((native, meta))
}

/// Decodes one image file (PNG, JPEG, BMP, TIFF, WebP, AVIF, HEIC/HEIF, or JPEG XL).
pub(crate) fn load_image(path: &Path) -> Result<(NativeImage, shinscan_image::SourceFacts), String> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff")) {
        return shinscan_image::load_tiff_native(path);
    }
    if let Some(ours) = shinscan_image::load_packed(path) {
        return Ok(ours);
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(route) = modern_format_label(path, &bytes) {
        return load_modern_image(path, bytes, route);
    }
    shinscan_devices::decode_native(&bytes).map_err(|e| format!("{}: {}", path.display(), e.message))
}

/// Decodes a mixed list of image files and PDFs off the UI thread in exact drop order. With
/// `originals`, a copy of each is kept in that folder.
pub fn open_files_ordered(paths: Vec<PathBuf>, originals: Option<PathBuf>) {
    std::thread::spawn(move || {
        let mut keeper = originals.and_then(|root| crate::earlier::Keeper::new(root, &paths, local_now()));
        for path in paths {
            if crate::doc::is_pdf(&path) {
                let outcome = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
                    crate::pdf::render_pages(
                        bytes,
                        |hidden| send(Event::PdfHidden { path: path.clone(), hidden }),
                        |index, count, result| {
                            let kept = result.as_ref().ok().zip(keeper.as_mut()).and_then(|((img, facts), k)| k.pdf_page(&path, index, count, img, facts));
                            send(Event::PdfPage { path: path.clone(), kept, index, count, result });
                        },
                    )
                });
                if let Err(error) = outcome {
                    send(Event::PdfFailed { path, error });
                }
            } else if crate::doc::is_tiff(&path) && shinscan_image::tiff_page_count(&path).unwrap_or(1) > 1 {
                let count = shinscan_image::tiff_page_count(&path).unwrap_or(1);
                let kept_once = keeper.as_mut().and_then(|k| k.image(&path));
                for index in 0..count {
                    let result = shinscan_image::load_tiff_native_page(&path, index);
                    send(Event::TiffPage {
                        path: path.clone(),
                        kept: if index == 0 { kept_once.clone() } else { None },
                        index,
                        count,
                        result,
                    });
                }
            } else {
                let result = load_image(&path);
                let kept = keeper.as_mut().filter(|_| result.is_ok()).and_then(|k| k.image(&path));
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                send(Event::FileOpened { path, kept, name, result });
            }
        }
        if let Some(e) = keeper.and_then(|k| k.failed) {
            send(Event::CopyNotKept(e));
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

/// Initializes the device registry without a Rune window handle (headless benchmarks & tests).
pub fn init_headless(registry: Registry) {
    REGISTRY.set(registry).ok();
}

pub fn registry() -> &'static Registry {
    REGISTRY.get().expect("jobs::init")
}

/// The registry once [`init`] has run (prefs snapshots can come before).
pub fn registry_if_ready() -> Option<&'static Registry> {
    REGISTRY.get()
}

static MANUAL_ESCL: OnceLock<Arc<std::sync::RwLock<Vec<String>>>> = OnceLock::new();

pub fn init_manual_escl(shared: Arc<std::sync::RwLock<Vec<String>>>) {
    let _ = MANUAL_ESCL.set(shared);
}

pub fn set_manual_scanners(urls: &[String]) {
    if let Some(shared) = MANUAL_ESCL.get() {
        if let Ok(mut guard) = shared.write() {
            *guard = urls.to_vec();
        }
    }
}

pub fn diagnostics_report(app_version: &str, devices: &[Device]) -> String {
    match registry_if_ready() {
        Some(reg) => reg.diagnostics_report(app_version, devices),
        None => format!("ShinScan {app_version} Scanner Diagnostics\nRegistry not initialized.\n"),
    }
}

pub fn wake() {
    if let Some(h) = HANDLE.get() {
        h.wake();
    }
}

pub fn handle() -> Option<&'static AppHandle<State>> {
    HANDLE.get()
}

pub(crate) fn send(e: Event) {
    let mut inbox = INBOX.lock().unwrap();
    if matches!(e, Event::Live { .. }) {
        // A stalled UI only needs the most recent reduced picture.
        inbox.retain(|queued| !matches!(queued, Event::Live { .. }));
    }
    inbox.push(e);
    drop(inbox);
    wake();
}

pub fn drain() -> Vec<Event> {
    std::mem::take(&mut *INBOX.lock().unwrap())
}

pub fn discover() {
    std::thread::spawn(|| {
        let start = std::time::Instant::now();
        let found = registry().discover(Duration::from_secs(2));
        if found.is_empty() {
            // Without a network this ends at once, and looking again would seem to do nothing.
            std::thread::sleep(Duration::from_millis(700).saturating_sub(start.elapsed()));
        }
        send(Event::Devices(found));
    });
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

/// Maximum completed pages queued ahead of the sequential original writer before the feeder pauses.
const ORIGINAL_QUEUE_CAPACITY: usize = 2;

fn inbox_has_pending_page_or_save_events() -> bool {
    let inbox = INBOX.lock().unwrap();
    inbox.iter().any(|e| {
        matches!(
            e,
            Event::ScanPageDelivered { .. } | Event::SavedOriginal { .. } | Event::Processed { .. }
        )
    })
}

/// Runs a scan incrementally, compacting each completed page into native storage, applying
/// memory & writer backpressure before accepting the next page, and handing ownership once
/// to both the bounded original writer (when `policy.keep_originals`) and the UI binder.
#[allow(clippy::too_many_arguments)]
pub fn scan(
    device: Device,
    req: ScanRequest,
    cancel: Arc<AtomicBool>,
    policy: crate::capture::CaptureSavePolicy,
    cpu: Arc<crate::memory::CpuBudget>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    previous_originals: Option<std::thread::JoinHandle<()>>,
) -> (std::thread::JoinHandle<()>, Option<std::thread::JoinHandle<()>>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    SCANNING.store(true, Ordering::SeqCst);

    let keep_originals = policy.keep_originals;
    let in_flight_saves = Arc::new(AtomicUsize::new(0));
    let (orig_tx, originals_handle) = if keep_originals {
        let (tx, rx) = std::sync::mpsc::sync_channel::<OriginalJob>(ORIGINAL_QUEUE_CAPACITY);
        let plan = policy.save_plan.clone();
        let in_flight_w = in_flight_saves.clone();
        let handle = std::thread::spawn(move || {
            if let Some(prev) = previous_originals {
                let _ = prev.join();
            }
            for OriginalJob { capture_id, capture, meta } in rx {
                let result = std::panic::catch_unwind(|| {
                    write_original_verified_native(capture_id, &capture.native, &meta, &plan)
                })
                .unwrap_or_else(|_| Err("Original writer stopped unexpectedly".into()));
                drop(capture);
                in_flight_w.fetch_sub(1, Ordering::AcqRel);
                send(Event::SavedOriginal { capture_id, result });
            }
        });
        (Some(tx), Some(handle))
    } else {
        (None, previous_originals)
    };

    let scan_handle = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let (strips, rx) = std::sync::mpsc::sync_channel::<shinscan_devices::Strip>(2);
        let live = std::thread::spawn(move || live_view(rx));
        let mut page = 0usize;
        let mut total_mp = 0.0f32;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registry().scan_incremental(
                &device,
                &req,
                &cancel,
                &mut |p| match p {
                    Progress::Fraction(f) => send(Event::Progress(f)),
                    Progress::Rows(s) => {
                        if s.page != page {
                            page = s.page;
                            send(Event::ScanPage(page));
                        }
                        let _ = strips.send(s);
                    }
                    Progress::Page(n) => {
                        if n != page {
                            page = n;
                            send(Event::ScanPage(page));
                        }
                    }
                    _ => {}
                },
                &mut |delivered| {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(Error::new(shinscan_devices::ErrorKind::Cancelled, "cancelled"));
                    }
                    total_mp += delivered.image.width as f32 * delivered.image.height as f32 / 1e6;
                    let native = delivered.image;
                    let overview = Arc::new(native.reduce(THUMB_MAX));
                    let native_bytes = native.capacity_bytes() as u64;

                    // Backpressure: wait while CPU budget is exceeded and either disk writes or
                    // UI eviction events are still draining. Always check `cancel` promptly.
                    let wait_start = std::time::Instant::now();
                    while cpu.used_bytes().saturating_add(native_bytes) > cpu.limit_bytes() {
                        if cancel.load(Ordering::Relaxed) {
                            return Err(Error::new(shinscan_devices::ErrorKind::Cancelled, "cancelled"));
                        }
                        let saves_active = in_flight_saves.load(Ordering::Acquire) > 0;
                        let ui_pending = inbox_has_pending_page_or_save_events();
                        if !saves_active && !ui_pending {
                            if !policy.keep_originals
                                && !policy.allow_session_cache
                                && delivered.sequence > 1
                            {
                                return Err(Error::new(
                                    shinscan_devices::ErrorKind::Rejected,
                                    "Memory budget full with unsaved pages; enable Keep originals or export before scanning more pages",
                                ));
                            }
                            break;
                        }
                        if !saves_active && wait_start.elapsed() > Duration::from_millis(500) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }

                    let capture_id = next_id.fetch_add(1, Ordering::Relaxed) + 1;
                    let lease = cpu.account_existing(crate::memory::MemoryOwner::DecodedCapture, native_bytes);
                    let capture = crate::capture::ResidentCapture::new(native, lease);
                    let meta = Arc::new(delivered.meta);

                    let mut save_queued = false;
                    if let Some(tx) = &orig_tx {
                        let mut job = Some(OriginalJob {
                            capture_id,
                            capture: capture.clone(),
                            meta: meta.clone(),
                        });
                        in_flight_saves.fetch_add(1, Ordering::AcqRel);
                        loop {
                            if cancel.load(Ordering::Relaxed) {
                                in_flight_saves.fetch_sub(1, Ordering::AcqRel);
                                return Err(Error::new(shinscan_devices::ErrorKind::Cancelled, "cancelled"));
                            }
                            let j = job.take().unwrap();
                            match tx.try_send(j) {
                                Ok(()) => {
                                    save_queued = true;
                                    break;
                                }
                                Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                                    job = Some(returned);
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                                    in_flight_saves.fetch_sub(1, Ordering::AcqRel);
                                    return Err(Error::new(
                                        shinscan_devices::ErrorKind::Protocol,
                                        "Original writer stopped unexpectedly",
                                    ));
                                }
                            }
                        }
                    }

                    send(Event::ScanPageDelivered {
                        req: req.clone(),
                        page: DeliveredCapture {
                            job_id: delivered.job_id,
                            sequence: delivered.sequence,
                            side: delivered.side,
                            route: delivered.route,
                            capture_id,
                            capture,
                            overview,
                            meta,
                            save_queued,
                            policy: policy.clone(),
                        },
                    });
                    Ok(())
                },
            )
        }))
        .unwrap_or_else(|_| Err(Error::new(shinscan_devices::ErrorKind::Protocol, "Scanner worker stopped unexpectedly")));
        drop(orig_tx);
        drop(strips);
        let _ = live.join();
        SCANNING.store(false, Ordering::SeqCst);
        send(Event::ScanFinished {
            req,
            result,
            secs: t.elapsed().as_secs_f32(),
            total_mp,
        });
    });

    (scan_handle, originals_handle)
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

/// Quarter turns clockwise, after the page step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turns {
    /// The way up that was found, or `None` to look for it now.
    pub found: Option<u8>,
    /// The user's own, on top of it.
    pub own: u8,
}

impl Turns {
    /// Looks for the way up when the recipe says so, as a page's first render does.
    pub fn first(opts: Option<PageOptions>, own: u8) -> Self {
        Self { found: (!opts.is_some_and(|o| o.upright)).then_some(0), own }
    }

    /// Whether the page stays as it lies, with nothing to look for.
    fn none(self) -> bool {
        self == Self { found: Some(0), own: 0 }
    }
}

/// A page to render from its untouched original capture.
pub struct RenderJob {
    pub id: u64,
    pub rev: u64,
    pub capture: Arc<crate::capture::ResidentCapture>,
    /// One item cut from a scan of several (multi-crop), before everything else.
    pub region: Option<shinscan_image::Item>,
    pub opts: Option<PageOptions>,
    pub turns: Turns,
    pub dpi: f32,
    pub axes: (f32, f32),
    /// Target paper length (mm) for trimming blank trailing ADF padding even when `opts` is `None`.
    pub fed_trim_mm: Option<f32>,
}

/// One item of a "before" picture: a page's own, or one of the two on a joined page, which is
/// then cut by hand as it was and brought to `size`.
pub struct BeforePart {
    pub capture: Arc<crate::capture::ResidentCapture>,
    pub region: Option<shinscan_image::Item>,
    pub opts: Option<PageOptions>,
    pub turns: Turns,
    pub dpi: f32,
    pub axes: (f32, f32),
    pub fed_trim_mm: Option<f32>,
    pub crop: Option<shinscan_image::CropRect>,
    pub size: (u32, u32),
}

impl BeforePart {
    fn picture(&self) -> Arc<NativeImage> {
        render_before_trimmed(&self.capture.native, self.region, self.opts, self.turns, self.dpi, self.axes, self.fed_trim_mm)
    }
}

/// The page `part` describes before its changes. For a joined page `sides` are its two items and
/// the color and height of the picture they were laid on.
pub fn before_picture(part: &BeforePart, sides: Option<&([BeforePart; 2], u16, u32)>) -> Option<Arc<NativeImage>> {
    let Some(([a, b], paper, height)) = sides else { return Some(part.picture()) };
    let [a, b] = [a, b].map(|p| crate::sides::sized(&*p.picture(), p.crop, p.size));
    let gap = height.checked_sub(a.height + b.height)?;
    let joined = Arc::new(NativeImage::compact(&crate::sides::stack(&a, &b, gap, *paper)));
    Some(render_before_trimmed(&joined, part.region, part.opts, part.turns, part.dpi, part.axes, part.fed_trim_mm))
}

/// Makes a page's "before" picture beside the page renders, and posts [`Event::Before`].
pub fn before(id: u64, rev: u64, part: BeforePart, sides: Option<([BeforePart; 2], u16, u32)>) {
    std::thread::spawn(move || {
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| before_picture(&part, sides.as_ref())));
        send(Event::Before { id, rev, image: made.ok().flatten() });
    });
}

/// Reloads a capture synchronously from its verified [`crate::capture::BackingState`],
/// checking file existence, CRC32 (when recorded), and exact pixel dimensions.
pub fn reload_backing_sync(
    backing: &crate::capture::BackingState,
    expected_size: (u32, u32),
    srgb: bool,
) -> Result<shinscan_image::NativeImage, String> {
    use crate::capture::BackingState;
    match backing {
        BackingState::None => Err("Capture has no backing file on disk.".into()),
        BackingState::VerifiedMaster { path, crc32, .. }
        | BackingState::SessionCache { path, crc32, .. } => {
            let (native, _) = shinscan_image::load_master_native(path, expected_size, Some(*crc32), srgb)?;
            Ok(native)
        }
        BackingState::OpenedFile { path, page_index, .. } => {
            if !path.is_file() {
                return Err(format!("Opened file is missing or moved: {}", path.display()));
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if let Some(idx) = page_index.filter(|_| matches!(ext.as_str(), "tif" | "tiff")) {
                let (mut native, _) = shinscan_image::load_tiff_native_page(path, idx)?;
                if native.size() != expected_size {
                    return Err(format!(
                        "Opened TIFF {} page {} dimensions {}×{} differ from expected {}×{}",
                        path.display(),
                        idx + 1,
                        native.width,
                        native.height,
                        expected_size.0,
                        expected_size.1
                    ));
                }
                native.srgb = srgb;
                Ok(native)
            } else if matches!(ext.as_str(), "png" | "tif" | "tiff") {
                let (native, _) = shinscan_image::load_master_native(path, expected_size, None, srgb)?;
                Ok(native)
            } else {
                let (mut native, _) = load_image(path)?;
                if native.size() != expected_size {
                    return Err(format!(
                        "Opened file {} dimensions {}×{} differ from expected {}×{}",
                        path.display(),
                        native.width,
                        native.height,
                        expected_size.0,
                        expected_size.1
                    ));
                }
                native.srgb = srgb;
                Ok(native)
            }
        }
    }
}

/// Reloads an evicted capture on a single serialized background worker and posts
/// [`Event::CaptureReloaded`]. Coalesces queued reloads for the same capture and discards
/// superseded interactive requests when a newer page selection takes over, preventing
/// concurrent multi-page decode memory spikes during rapid page switching.
pub fn reload_capture(
    capture_id: u64,
    reload_gen: u64,
    backing: crate::capture::BackingState,
    expected_size: (u32, u32),
    srgb: bool,
) {
    struct ReloadJob {
        capture_id: u64,
        reload_gen: u64,
        backing: crate::capture::BackingState,
        expected_size: (u32, u32),
        srgb: bool,
    }
    static QUEUE: Mutex<Vec<ReloadJob>> = Mutex::new(Vec::new());
    static WORKER: OnceLock<std::sync::mpsc::Sender<()>> = OnceLock::new();
    {
        let mut q = QUEUE.lock().unwrap();
        q.retain(|j| j.capture_id != capture_id);
        // Keep at most the 2 most recent queued reloads so rapid flipping through a large
        // evicted batch never builds an unbounded backlog of stale decodes.
        while q.len() >= 2 {
            let dropped = q.remove(0);
            send(Event::CaptureReloadSuperseded {
                capture_id: dropped.capture_id,
                reload_gen: dropped.reload_gen,
            });
        }
        q.push(ReloadJob { capture_id, reload_gen, backing, expected_size, srgb });
    }
    let wake = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                loop {
                    // Always pick the newest queued reload first (LIFO) for interactive responsiveness.
                    let next = {
                        let mut q = QUEUE.lock().unwrap();
                        q.pop()
                    };
                    let Some(j) = next else { break };
                    let result = std::panic::catch_unwind(|| {
                        reload_backing_sync(&j.backing, j.expected_size, j.srgb)
                    })
                    .unwrap_or_else(|_| Err("Capture reload worker stopped unexpectedly".into()));
                    send(Event::CaptureReloaded {
                        capture_id: j.capture_id,
                        reload_gen: j.reload_gen,
                        result,
                    });
                }
            }
        });
        tx
    });
    let _ = wake.send(());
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
                    let (img, result) = render_job(&j);
                    let small = Arc::new(img.reduce(THUMB_MAX));
                    send(Event::Processed { id: j.id, rev: j.rev, image: img, small, result });
                }
            }
        });
        tx
    });
    let _ = wake.send(());
}

/// Expected physical length (mm) for trimming blank trailing ADF padding when no explicit
/// output paper was chosen. Uses `explicit_paper` if set, else `binder_paper`, else infers
/// A4 (297 mm) or US Letter (279.4 mm) from the scan's physical width.
pub(crate) fn feeder_trim_height_mm(
    width_px: u32,
    dpi_x: f32,
    explicit_paper: Option<(f32, f32)>,
    binder_paper: Option<(f32, f32)>,
) -> Option<f32> {
    if let Some((w, h)) = explicit_paper.or(binder_paper) {
        return Some(w.max(h));
    }
    let width_mm = width_px as f32 * 25.4 / dpi_x.max(1.0);
    if (205.0..=214.0).contains(&width_mm) {
        Some(297.0)
    } else if (214.0..=222.0).contains(&width_mm) {
        Some(279.4)
    } else {
        None
    }
}

/// One render, as the worker does it.
pub(crate) fn render_job(j: &RenderJob) -> (Arc<NativeImage>, PageResult) {
    let scan = &j.capture.native;
    // A newly acquired page is its scan while no fixes apply.
    if j.opts.is_none() && j.region.is_none() && j.turns.own == 0 && j.turns.found.unwrap_or(0) == 0 {
        let mut base = Working::Scan(scan.clone());
        if let Some(h_mm) = j.fed_trim_mm {
            trim_padding(&mut base, (h_mm / 25.4 * j.axes.1).round() as u32);
        }
        let trimmed = base.finish();
        let ink = shinscan_image::ink(&trimmed);
        let (mut detected_rect, suggested_kind, apart) = recognize((&*trimmed).into(), j.dpi, ink);
        let mut img = trimmed.clone();
        let mut upright = 0;
        if j.turns.found.is_none() && as_it_is(suggested_kind, &apart) {
            upright = surely_upright(&Working::Scan(trimmed.clone()), j.dpi);
        }
        if upright != 0 {
            img = Arc::new(trimmed.rotate_quarters(upright));
            detected_rect = detected_rect.map(|r| rotate_frac_rect(r, upright));
        }
        let sz = img.size();
        (img, PageResult {
            ink,
            detected_rect,
            suggested_kind,
            apart,
            upright,
            render_frame: Some(RenderFrame { pre_px: sz, offset_px: (0.0, 0.0), rendered_px: sz }),
            ..Default::default()
        })
    } else {
        render_page_axes_trimmed(scan, j.region, j.opts, j.turns, j.dpi, j.axes, j.fed_trim_mm)
    }
}

/// Exact 1:1 pixel mapping between the pre-sheet oriented content image (`pre_px`) and the
/// final rendered image (`rendered_px`): `rendered_px_coord = pre_px_coord + offset_px`.
/// Keeps redactions, manual marks, and hand crops locked to the exact same physical pixels when
/// toggling `Just the item` (`Embed`) vs `The whole sheet` (`Blend`) or changing sheet size,
/// orientation, or item position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderFrame {
    pub pre_px: (u32, u32),
    pub offset_px: (f32, f32),
    pub rendered_px: (u32, u32),
}

impl RenderFrame {
    /// Rotates the frame `quarters` × 90° clockwise to stay synchronized with `doc::turn`.
    pub fn turned(self, quarters: i32) -> Self {
        let mut f = self;
        for _ in 0..quarters.rem_euclid(4) {
            let (pw, ph) = f.pre_px;
            let (rw, rh) = f.rendered_px;
            let (ox, oy) = f.offset_px;
            f = Self {
                pre_px: (ph, pw),
                rendered_px: (rh, rw),
                offset_px: (rh as f32 - ph as f32 - oy, ox),
            };
        }
        f
    }

    pub fn can_remap_to(self, next: Self) -> bool {
        self != next
            && self.pre_px == next.pre_px
            && self.pre_px.0 > 0
            && self.pre_px.1 > 0
            && self.rendered_px.0 > 0
            && self.rendered_px.1 > 0
            && next.rendered_px.0 > 0
            && next.rendered_px.1 > 0
    }

    pub fn remap_point(self, next: Self, [u, v]: [f32; 2]) -> Option<[f32; 2]> {
        if !self.can_remap_to(next) {
            return None;
        }
        let px = u * self.rendered_px.0 as f32 - self.offset_px.0;
        let py = v * self.rendered_px.1 as f32 - self.offset_px.1;
        Some([
            (px + next.offset_px.0) / next.rendered_px.0 as f32,
            (py + next.offset_px.1) / next.rendered_px.1 as f32,
        ])
    }

    pub fn remap_rect(self, next: Self, r: shinscan_image::CropRect) -> Option<shinscan_image::CropRect> {
        let a = self.remap_point(next, [r[0], r[1]])?;
        let b = self.remap_point(next, [r[2], r[3]])?;
        let out = [
            a[0].min(b[0]).clamp(0.0, 1.0),
            a[1].min(b[1]).clamp(0.0, 1.0),
            a[0].max(b[0]).clamp(0.0, 1.0),
            a[1].max(b[1]).clamp(0.0, 1.0),
        ];
        (out[2] > out[0] && out[3] > out[1]).then_some(out)
    }

    pub fn remap_mark(self, next: Self, mark: &shinscan_image::Mark) -> Option<shinscan_image::Mark> {
        if !self.can_remap_to(next) {
            return None;
        }
        let old_min = self.rendered_px.0.min(self.rendered_px.1) as f32;
        let new_min = next.rendered_px.0.min(next.rendered_px.1) as f32;
        let radius_scale = old_min / new_min.max(1.0);
        match mark {
            shinscan_image::Mark::Stroke { points, radius, erase } => {
                let mapped = points.iter().filter_map(|&pt| self.remap_point(next, pt)).collect();
                Some(shinscan_image::Mark::Stroke {
                    points: mapped,
                    radius: *radius * radius_scale,
                    erase: *erase,
                })
            }
            shinscan_image::Mark::WhiteArea(quad) => {
                let mapped = [
                    self.remap_point(next, quad[0])?,
                    self.remap_point(next, quad[1])?,
                    self.remap_point(next, quad[2])?,
                    self.remap_point(next, quad[3])?,
                ];
                Some(shinscan_image::Mark::WhiteArea(mapped))
            }
        }
    }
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
    /// Detected document boundary as fractions `[l, t, r, b]` of the full flatbed glass
    /// (in the page's rotated frame), when smaller than the full glass.
    pub detected_rect: Option<[f32; 4]>,
    /// Pre-sheet → final rendered pixel frame mapping for keeping redactions/marks/crop anchored.
    pub render_frame: Option<RenderFrame>,
    /// Auto-detected document type from physical size, paper/color balance, and ink.
    pub(crate) suggested_kind: Option<crate::identify::Kind>,
    /// Two or more things on the glass, each of a known type, and nothing else.
    pub(crate) apart: Vec<(shinscan_image::Item, crate::identify::Kind)>,
}

fn normalize_fit_rect(crop: [f32; 4], (w, h): (u32, u32)) -> Option<[f32; 4]> {
    if w == 0 || h == 0 {
        return None;
    }
    let r = [
        (crop[0] / w as f32).clamp(0.0, 1.0),
        (crop[1] / h as f32).clamp(0.0, 1.0),
        (crop[2] / w as f32).clamp(0.0, 1.0),
        (crop[3] / h as f32).clamp(0.0, 1.0),
    ];
    let area = (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    (area > 0.005 && area < 0.94).then_some(r)
}

/// The box around an item on the glass, as fractions of the scan.
fn item_rect(item: &shinscan_image::Item, size: (u32, u32)) -> Option<[f32; 4]> {
    let p = shinscan_image::item_corners(item);
    let range = |k: usize| p.iter().fold((f32::MAX, f32::MIN), |(a, b), c| (a.min(c[k]), b.max(c[k])));
    let ((x0, x1), (y0, y1)) = (range(0), range(1));
    normalize_fit_rect([x0, y0, x1, y1], size)
}

/// What a scan without settings of its own shows: where the item lies, its likely type, and
/// each thing with its type when there are several and every one of them is known.
fn recognize(img: Pixels, dpi: f32, ink: shinscan_image::Ink) -> (Option<[f32; 4]>, Option<crate::identify::Kind>, Vec<(shinscan_image::Item, crate::identify::Kind)>) {
    use crate::identify::Kind;
    let cards = shinscan_image::find_cards(img, dpi);
    let alone = cards.iter().all(|c| c.radius_mm > 0.0) && shinscan_image::nothing_else(img, dpi, &cards);
    if let ([card], true) = (&cards[..], alone) {
        return (item_rect(&card.item, img.size()), Some(Kind::Id), Vec::new());
    }
    let mut apart: Vec<_> = cards.iter().filter(|_| alone).map(|c| (c.item, Kind::Id)).collect();
    if apart.is_empty() {
        let things = shinscan_image::things(img, dpi, &cards);
        if let [t] = &things[..] && thing_kind(img, dpi, t) == Some(Kind::Passport) {
            return (item_rect(&t.item, img.size()), Some(Kind::Passport), Vec::new());
        }
        // Something without edges of its own may be a page that the others are printed on.
        if things.len() >= 2 && things.iter().all(|t| t.sure) {
            apart = things.iter().map(|t| (t.item, thing_kind(img, dpi, t).unwrap_or(Kind::Raw))).collect();
        }
    }
    // A plain cover has no grain to be found by.
    let lone = shinscan_image::lone_photo(img, dpi);
    if let Some(it) = lone.filter(|it| apart.is_empty() && is_passport(img, dpi, it)) {
        return (item_rect(&it, img.size()), Some(Kind::Passport), Vec::new());
    }
    // What lifts the lid leaves a dark strip along the glass, and the whole glass looks like the page.
    let rect = detect_glass_rect(img, dpi, shinscan_image::ItemProfile::Automatic)
        .or_else(|| lone.and_then(|it| item_rect(&it, img.size())));
    (rect, crate::identify::classify(img, dpi, rect, ink), apart)
}

/// Whether a scan stays without a type. Otherwise the type, or each of the things on it once they
/// are apart, says how to look for the way up.
fn as_it_is(kind: Option<crate::identify::Kind>, apart: &[(shinscan_image::Item, crate::identify::Kind)]) -> bool {
    kind.is_none() && apart.len() < 2
}

/// The turn for what is not known to be a page of print: a photo, notes or a scan without a type.
/// What looks like lines of text must also read clearly better that way.
fn surely_upright(img: &Working, dpi: f32) -> u8 {
    let turns = shinscan_image::upright(img.px(), dpi).map_or(0, |u| u.turns);
    if turns == 0 {
        return 0;
    }
    let (small, dpi) = for_reading(img, dpi, 300.0);
    if crate::ocr::reads_better(&small, dpi, turns) { turns } else { 0 }
}

/// The picture for text recognition, at no more than about `most` dpi.
fn for_reading(img: &Working, dpi: f32, most: f32) -> (Image16, f32) {
    let k = (dpi / most).max(1.0);
    let max = (img.px().width.max(img.px().height) as f32 / k).ceil() as u32;
    let small = match img {
        Working::Scan(n) => n.reduce(max),
        Working::Full(i) => shinscan_image::reduce(i, max),
    };
    (small, dpi / k)
}

/// The type of one thing among others, when its own edges leave no doubt.
pub(crate) fn thing_kind<'a>(img: impl Into<Pixels<'a>>, dpi: f32, t: &shinscan_image::Thing) -> Option<crate::identify::Kind> {
    use crate::identify::Kind;
    let img = img.into();
    let mm = |v: f32| v * 25.4 / dpi;
    let (short, long) = (mm(t.item.size[0].min(t.item.size[1])), mm(t.item.size[0].max(t.item.size[1])));
    if !t.sure {
        None
    } else if t.look == shinscan_image::Look::Card {
        Some(Kind::Id)
    } else if is_passport(img, dpi, &t.item) {
        Some(Kind::Passport)
    } else if (54.0..=60.0).contains(&short) && long >= 92.0 || (76.5..=82.0).contains(&short) && long >= 95.0 {
        // The usual rolls; shorter ones could be a business card.
        Some(Kind::Receipt).filter(|_| t.look == shinscan_image::Look::Paper)
    } else {
        None
    }
}

/// A passport by its size: 125 × 88 mm closed (a cover is up to 1.5 mm longer), where a 9 × 13 cm
/// photo is 89 × 127 mm. Open it is as large as a B6 page and a 13 × 18 cm photo hardly larger,
/// so it must also have light pages and the fold between them.
fn is_passport(img: Pixels, dpi: f32, it: &shinscan_image::Item) -> bool {
    let mm = |v: f32| v * 25.4 / dpi;
    let (short, long) = (mm(it.size[0].min(it.size[1])), mm(it.size[0].max(it.size[1])));
    if (85.5..=88.2).contains(&short) && (123.5..=127.2).contains(&long) {
        return true;
    }
    if !(122.5..=127.0).contains(&short) || !(171.0..=179.0).contains(&long) {
        return false;
    }
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let light = (0..2500).filter(|i| {
        let (u, v) = (((i % 50) as f32 / 49.0 - 0.5) * 0.9 * it.size[0], ((i / 50) as f32 / 49.0 - 0.5) * 0.9 * it.size[1]);
        let (x, y) = (it.center[0] + u * c - v * s, it.center[1] + u * s + v * c);
        let (x, y) = (x.clamp(0.0, img.width as f32 - 1.0) as usize, y.clamp(0.0, img.height as f32 - 1.0) as usize);
        let p = img.at(x, y);
        p[0] as u32 + 2 * p[1] as u32 + p[2] as u32 > 4 * 165 * 257
    }).count();
    light >= 1500 && shinscan_image::fold(img, dpi, it) >= 8.0
}

fn detect_glass_rect(img: Pixels, dpi: f32, profile: shinscan_image::ItemProfile) -> Option<[f32; 4]> {
    let probe = PageOptions { crop: true, straighten: true, profile, ..Default::default() };
    let (fit, outlined) = shinscan_image::fit_scan(img, dpi, probe);
    if outlined || fit.edges.iter().any(|&e| e) {
        if let Some(r) = normalize_fit_rect(fit.crop, img.size()) {
            return Some(r);
        }
    }
    shinscan_image::suggest_area(img, dpi).and_then(|r| {
        let area = (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
        (area > 0.005 && area < 0.94).then_some(r)
    })
}

fn rotate_frac_rect([l, t, r, b]: [f32; 4], quarters: u8) -> [f32; 4] {
    match quarters % 4 {
        1 => [1.0 - b, l, 1.0 - t, r],
        2 => [1.0 - r, 1.0 - b, 1.0 - l, 1.0 - t],
        3 => [t, 1.0 - r, b, 1.0 - l],
        _ => [l, t, r, b],
    }
}

/// A page's recipe applied to its original: page options, then upright from the text
/// (lossless quarter turns), then the user's own turns.
/// Straightens, crops, cleans, filters, turns upright, and optionally places onto a sheet.
/// Turning happens BEFORE sheet placement so a rotated receipt lands upright on a portrait sheet.
/// The text is only read when `turns` doesn't know the way up yet.
pub fn render_page_axes(
    original: &Arc<NativeImage>, region: Option<shinscan_image::Item>, opts: Option<PageOptions>,
    turns: Turns, dpi: f32, axes: (f32, f32),
) -> (Arc<NativeImage>, PageResult) {
    render_with(original, region, opts, turns, dpi, axes, None, &mut None)
}

/// Like [`render_page_axes`], also trimming blank trailing ADF padding past `fed_trim_mm`
/// even when `opts` is `None` or has no explicit output paper.
pub fn render_page_axes_trimmed(
    original: &Arc<NativeImage>, region: Option<shinscan_image::Item>, opts: Option<PageOptions>,
    turns: Turns, dpi: f32, axes: (f32, f32), fed_trim_mm: Option<f32>,
) -> (Arc<NativeImage>, PageResult) {
    render_with(original, region, opts, turns, dpi, axes, fed_trim_mm, &mut None)
}

/// [`render_page_axes`] on a picture at full depth.
#[cfg(test)]
pub fn render_page(original: &Image16, region: Option<shinscan_image::Item>, opts: Option<PageOptions>, turns: u8, dpi: f32) -> (Image16, PageResult) {
    let (out, result) = render_page_axes(&Arc::new(NativeImage::compact(original)), region, opts, Turns::first(opts, turns), dpi, (dpi, dpi));
    (out.to_rgba16().unwrap(), result)
}

/// The page before cleaning, filters and color changes: cut, straightened, turned and placed
/// exactly as [`render_page_axes`] does it, so the two lie on each other pixel for pixel.
pub fn render_before_trimmed(
    original: &Arc<NativeImage>, region: Option<shinscan_image::Item>, opts: Option<PageOptions>,
    turns: Turns, dpi: f32, axes: (f32, f32), fed_trim_mm: Option<f32>,
) -> Arc<NativeImage> {
    let mut before = Some(None);
    let (img, _) = render_with(original, region, opts, turns, dpi, axes, fed_trim_mm, &mut before);
    before.flatten().map_or(img, Working::finish)
}

/// A page on its way through the steps. What only looks at it reads it in the few bytes a pixel
/// it was scanned with, without a copy; the first step that writes to it gets one at full depth.
#[derive(Clone)]
enum Working {
    Scan(Arc<NativeImage>),
    Full(Image16),
}

impl Working {
    fn px(&self) -> Pixels<'_> {
        match self {
            Self::Scan(n) => n.into(),
            Self::Full(i) => i.into(),
        }
    }

    fn full(&self) -> Cow<'_, Image16> {
        match self {
            Self::Scan(n) => Cow::Owned(n.to_rgba16().expect("a page's pixels are all there")),
            Self::Full(i) => Cow::Borrowed(i),
        }
    }

    fn to_mut(&mut self) -> &mut Image16 {
        if let Self::Scan(_) = self {
            *self = Self::Full(self.full().into_owned());
        }
        match self {
            Self::Full(i) => i,
            Self::Scan(_) => unreachable!(),
        }
    }

    fn turned(&self, quarters: u8) -> Self {
        match self {
            Self::Scan(n) => Self::Scan(Arc::new(n.rotate_quarters(quarters))),
            Self::Full(i) => Self::Full(shinscan_image::rotate_quarters(i, quarters)),
        }
    }

    fn cropped(&self, to: shinscan_image::CropRect) -> Self {
        match self {
            Self::Scan(n) => Self::Scan(Arc::new(n.crop_fraction(to))),
            Self::Full(i) => Self::Full(shinscan_image::crop_fraction(i, to)),
        }
    }

    fn to_gray(&mut self) {
        match self {
            Self::Scan(n) if let Some(gray) = n.gray() => *n = Arc::new(gray),
            _ => shinscan_image::to_gray(self.to_mut()),
        }
    }

    fn finish(self) -> Arc<NativeImage> {
        match self {
            Self::Scan(n) => n,
            Self::Full(i) => Arc::new(NativeImage::compact(&i)),
        }
    }
}

/// `before` is `Some` when the page without its changes is wanted as well.
#[allow(clippy::too_many_arguments)]
fn render_with(
    original: &Arc<NativeImage>, region: Option<shinscan_image::Item>, opts: Option<PageOptions>,
    turns: Turns, dpi: f32, axes: (f32, f32), fed_trim_mm: Option<f32>, before: &mut Option<Option<Working>>,
) -> (Arc<NativeImage>, PageResult) {
    let is_card = opts.is_some_and(|o| o.profile == shinscan_image::ItemProfile::Card);
    let mut img = match region {
        Some(it) => Working::Full(match shinscan_image::card_at(original, dpi, &it).filter(|_| is_card) {
            Some(card) => shinscan_image::cut_card(original, dpi, &card),
            None => shinscan_image::cut_item(original, &it),
        }),
        None => Working::Scan(original.clone()),
    };
    if region.is_none() {
        let trim_mm = opts
            .filter(|o| o.fed)
            .and_then(|o| o.paper.map(|(w, h)| w.max(h)))
            .or(fed_trim_mm);
        if let Some(h_mm) = trim_mm {
            trim_padding(&mut img, (h_mm / 25.4 * axes.1).round() as u32);
        }
    }
    let mut fitted = region.is_some();
    let mut item_hint: Option<[usize; 4]> = None;
    let mut result = match opts.filter(|o| o.fixes()) {
        Some(o) => {
            let (r, was_fitted, hint) = fix_item(&mut img, o, dpi, region.is_some(), before);
            fitted = was_fitted;
            item_hint = hint;
            r
        }
        None => {
            if let Some(b) = before {
                *b = Some(img.clone());
            }
            PageResult::default()
        }
    };
    let mut before = before.as_mut().and_then(|b| b.as_mut());
    let plain = (region.is_none() && opts.is_none()).then(|| recognize(original.into(), dpi, result.ink));
    let mut detected_rect = if let Some((rect, ..)) = plain {
        rect
    } else if region.is_none() && !opts.is_some_and(|o| o.fed) {
        if opts.is_some_and(|o| o.crop) {
            result.fit.and_then(|f| normalize_fit_rect(f.crop, original.size()))
        } else {
            detect_glass_rect(img.px(), dpi, opts.map_or(shinscan_image::ItemProfile::Automatic, |o| o.profile))
        }
    } else {
        None
    };
    if let Some(o) = opts.filter(|o| o.despeckle && o.filters.negative) {
        let _ = o;
        if shinscan_image::has_ir_channel(&img.full()) {
            shinscan_image::heal_ir_dust(img.to_mut(), 2);
        }
    }
    if let Some(o) = opts.filter(|o| o.filters.any()) {
        shinscan_image::apply_filters(img.to_mut(), o.filters, dpi);
    }
    result.upright = if let Some(found) = turns.found {
        found
    } else if !opts.is_some_and(|o| o.upright) {
        let known = plain.as_ref().is_some_and(|(_, kind, apart)| !as_it_is(*kind, apart));
        if known { 0 } else { surely_upright(&img, dpi) }
    } else if is_card {
        crate::ocr::card_turns(&img.full(), dpi).unwrap_or(0)
    } else if let Some(turns) = opts.filter(|o| o.profile == shinscan_image::ItemProfile::Passport).and_then(|_| crate::ocr::passport_turns(&img.full(), dpi)) {
        turns
    } else {
        let shape = shinscan_image::upright(img.px(), dpi).map(|u| u.turns);
        if shape == Some(0) || result.ink == shinscan_image::Ink::Blank {
            0
        } else {
            // Capitals and digits have no shape that tells, a few lines are too few to vote, and
            // pictures can look like lines. What can be read decides.
            let (small, dpi) = for_reading(&img, dpi, 200.0);
            crate::ocr::page_turns(&small, dpi).or(shape).unwrap_or(0)
        }
    };
    let total_turns = (result.upright + turns.own) % 4;
    if total_turns != 0 {
        let (ow, oh) = (img.px().width as usize, img.px().height as usize);
        img = img.turned(total_turns);
        if let Some(b) = &mut before {
            **b = b.turned(total_turns);
        }
        item_hint = item_hint.map(|r| rotate_rect(r, ow, oh, total_turns));
        detected_rect = detected_rect.map(|r| rotate_frac_rect(r, total_turns));
    }
    result.detected_rect = detected_rect;
    result.suggested_kind = if let Some((_, kind, apart)) = plain {
        result.apart = apart;
        kind
    } else if is_card && (region.is_some() || result.matched_profile == Some(true)) {
        Some(crate::identify::Kind::Id)
    } else if region.is_some_and(|it| is_passport(original.into(), dpi, &it)) || (opts.is_some_and(|o| o.profile == shinscan_image::ItemProfile::Passport) && result.matched_profile == Some(true)) {
        Some(crate::identify::Kind::Passport)
    } else {
        // A part of the scan is judged by itself.
        crate::identify::classify(original, dpi, region.and_then(|it| item_rect(&it, original.size())).or(detected_rect), result.ink)
    };
    let pre_px = (img.px().width, img.px().height);
    let mut from_px = (0.0f32, 0.0f32);
    let mut to_px = (0.0f32, 0.0f32);
    if let Some(o) = opts {
        let mut lay = None;
        if let Some(paper) = o.paper {
            let (dx, dy) = if total_turns % 2 == 1 { (axes.1, axes.0) } else { axes };
            // For an unfitted flatbed scan in Embed mode, trim to the detected item before embedding.
            if !fitted && !o.fed && o.sheet_mode == shinscan_image::SheetMode::Embed {
                if let Some([x0, y0, x1, y1]) = item_hint.filter(|r| r[2] > r[0] && r[3] > r[1]) {
                    let (w, h) = (img.px().width as f32, img.px().height as f32);
                    let part = [x0 as f32 / w, y0 as f32 / h, x1 as f32 / w, y1 as f32 / h];
                    let cpx = shinscan_image::crop_pixels(part, img.px().width, img.px().height);
                    from_px = (cpx[0] as f32, cpx[1] as f32);
                    img = img.cropped(part);
                    if let Some(b) = &mut before {
                        **b = b.cropped(part);
                    }
                    fitted = true;
                }
            }
            let item_mm = (img.px().width as f32 * 25.4 / dx, img.px().height as f32 * 25.4 / dy);
            let sheet_mm = shinscan_image::resolve_sheet_mm(paper, o.sheet_orientation, item_mm);
            let lie = |sheet_mm| match o.sheet_mode {
                shinscan_image::SheetMode::Embed if shinscan_image::fits_sheet(sheet_mm, item_mm) => (shinscan_image::Placement::Placed { item_mm }, None),
                shinscan_image::SheetMode::Embed => (shinscan_image::Placement::TooLarge { item_mm }, None),
                shinscan_image::SheetMode::Blend if fitted => shinscan_image::place_on_sheet_axes(img.px(), (dx, dy), sheet_mm, o.sheet_align),
                shinscan_image::SheetMode::Blend => shinscan_image::place_on_paper_axes(img.px(), (dx, dy), sheet_mm, item_hint, o.fed, total_turns),
            };
            let mut laid = lie(sheet_mm);
            // On a glass larger than the page only its content tells which way it fits.
            if matches!(laid.0, shinscan_image::Placement::TooLarge { .. }) {
                let other = lie((sheet_mm.1, sheet_mm.0));
                if !matches!(other.0, shinscan_image::Placement::TooLarge { .. }) {
                    laid = other;
                }
            }
            result.placed = Some(laid.0);
            // A whole page fills its sheet. An item found on the glass goes where it is wanted.
            let item = matches!(laid.0, shinscan_image::Placement::Placed { .. }) && o.sheet_align != shinscan_image::SheetAlign::Center;
            lay = laid.1.map(|lay| if item { lay.aligned((dx, dy), o.sheet_align) } else { lay });
        } else if o.center {
            (result.moved, lay) = shinscan_image::centered(img.px(), dpi).unzip();
        }
        if let Some(lay) = lay {
            from_px = (from_px.0 + lay.from().0 as f32, from_px.1 + lay.from().1 as f32);
            to_px = (lay.to().0 as f32, lay.to().1 as f32);
            for img in [Some(&mut img), before].into_iter().flatten() {
                *img = Working::Scan(Arc::new(lay.of(img.px())));
            }
        }
    }
    let finished = img.finish();
    result.render_frame = Some(RenderFrame {
        pre_px,
        offset_px: (to_px.0 - from_px.0, to_px.1 - from_px.1),
        rendered_px: finished.size(),
    });
    (finished, result)
}

fn rotate_rect([l, t, r, b]: [usize; 4], w: usize, h: usize, quarters: u8) -> [usize; 4] {
    match quarters % 4 {
        1 => [h.saturating_sub(b), l, h.saturating_sub(t), r],
        2 => [w.saturating_sub(r), h.saturating_sub(b), w.saturating_sub(l), h.saturating_sub(t)],
        3 => [t, w.saturating_sub(r), b, w.saturating_sub(l)],
        _ => [l, t, r, b],
    }
}

/// Straightens, crops, removes stains, cleans and removes specks on the item (before rotation & sheet).
#[cfg(test)]
fn fix_pages(pages: &mut [Image16], opts: PageOptions, dpi: f32) -> Vec<PageResult> {
    pages
        .iter_mut()
        .map(|img| {
            let (out, r) = render_page(img, None, Some(opts), 0, dpi);
            *img = out;
            r
        })
        .collect()
}

fn fix_item(
    img: &mut Working, opts: PageOptions, dpi: f32, separate_item: bool, before: &mut Option<Option<Working>>,
) -> (PageResult, bool, Option<[usize; 4]>) {
    let mut r = PageResult::default();
    r.ink = shinscan_image::ink(img.px());
    if let Some((_, h_mm)) = opts.paper.filter(|_| opts.fed) {
        trim_padding(img, (h_mm / 25.4 * dpi).round() as u32);
    }
    let card = (opts.profile == shinscan_image::ItemProfile::Card && opts.crop && !separate_item && opts.manual_angle_deg.is_none())
        .then(|| shinscan_image::find_cards(img.px(), dpi))
        .and_then(|cards| if let [card] = cards[..] { Some(card) } else { None });
    let (fit, outlined) = match card {
        Some(card) if opts.straighten => (card.fit(img.px().size()), true),
        // As it lies: the box around it.
        Some(card) => {
            let (w, h) = (img.px().width as f32, img.px().height as f32);
            let [l, t, r, b] = item_rect(&card.item, img.px().size()).unwrap_or([0.0, 0.0, 1.0, 1.0]);
            (shinscan_image::PageFit { angle_deg: 0.0, crop: [l * w, t * h, r * w, b * h], ..card.fit(img.px().size()) }, true)
        }
        None => shinscan_image::fit_scan(img.px(), dpi, opts),
    };
    // A photo has no size of its own to miss.
    let guided = opts.crop && !opts.fed && match opts.profile {
        shinscan_image::ItemProfile::Automatic => false,
        shinscan_image::ItemProfile::Photo => outlined,
        _ => true,
    };
    r.matched_profile = guided.then_some(outlined);
    if let Some(card) = card.filter(|_| opts.straighten) {
        *img = Working::Full(shinscan_image::cut_card(img.px(), dpi, &card));
    } else if !fit.is_noop(img.px()) {
        *img = Working::Full(shinscan_image::straighten(img.px(), &fit));
    }
    r.fit = Some(fit);
    if let Some(b) = before {
        *b = Some(img.clone());
    }
    // A small item's edges are measured before cleaning whitens their faint shadows.
    let fitted = separate_item || outlined;
    let item = opts.paper.filter(|_| !fitted).and_then(|_| shinscan_image::find_item(img.px(), dpi)).map(|i| i.rect);
    if opts.stains {
        r.stains = shinscan_image::remove_stains(img.to_mut(), dpi);
    }
    if opts.clean && opts.profile != shinscan_image::ItemProfile::Card {
        shinscan_image::clean_borders(img.to_mut(), dpi);
    }
    if opts.clean || opts.darken {
        // Faint print on the glass is faded ink (a feeder's faint page is more likely
        // the back of a sheet, which is warned about instead).
        r.faded = opts.darken && r.ink == shinscan_image::Ink::FaintOnly && !opts.fed;
        let fix = shinscan_image::PaperInk { whiten: opts.clean, darken: opts.darken, faded: r.faded, strength: opts.strength };
        r.cleaned = shinscan_image::fix_paper_and_ink(img.to_mut(), fix).is_some() && opts.clean;
    }
    if opts.despeckle {
        r.specks = shinscan_image::remove_dust(img.to_mut(), dpi);
    }
    match opts.color {
        shinscan_image::OutputColor::Color => {}
        shinscan_image::OutputColor::Gray => img.to_gray(),
        shinscan_image::OutputColor::BlackAndWhite => {
            shinscan_image::to_black_and_white(img.to_mut(), dpi);
        }
    }
    if r.cleaned && opts.darken && opts.profile.receipt() {
        shinscan_image::deepen_receipt(img.to_mut(), opts.strength);
    }
    (r, fitted, item)
}

/// Where and how scans and originals are written.
#[derive(Clone, Debug)]
pub struct SavePlan {
    pub folder: PathBuf,
    pub originals_folder: PathBuf,
    /// Session subfolder under `originals_folder` (e.g. `2026-12-22 09.37.23`), created lazily.
    pub session_id: String,
    pub pattern: String,
}

/// Verified receipt for an immutable original written to the originals archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalReceipt {
    pub capture_id: u64,
    pub path: PathBuf,
    pub format: shinscan_image::MasterFormat,
    pub bytes: u64,
    pub crc32: u32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct CaptureIndexEntry {
    capture_id: u64,
    file: String,
    width: u32,
    height: u32,
    dpi_x: f32,
    dpi_y: f32,
    dpi_provenance: shinscan_image::DpiProvenance,
    bits_per_sample: u8,
    color_model: shinscan_image::SourceColorModel,
    route: Option<String>,
    bytes: u64,
    crc32: u32,
}

/// The folder name for this run's originals: when ShinScan was opened, in the computer's own
/// time. Names in order are in order of time, and hold no character Windows forbids.
pub fn new_session_id() -> String {
    let (y, mo, d, h, mi, s) = local_now();
    format!("{y:04}-{mo:02}-{d:02} {h:02}.{mi:02}.{s:02}")
}

#[cfg(windows)]
pub(crate) fn local_now() -> (i64, u32, u32, u32, u32, u32) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (t.wYear.into(), t.wMonth.into(), t.wDay.into(), t.wHour.into(), t.wMinute.into(), t.wSecond.into())
}

/// UTC: the standard library knows no time zones.
#[cfg(not(windows))]
pub(crate) fn local_now() -> (i64, u32, u32, u32, u32, u32) {
    clock(unix_seconds(std::time::SystemTime::now()))
}

/// `at` in the computer's own time, as far from universal time as now.
pub(crate) fn local_time(at: std::time::SystemTime) -> (i64, u32, u32, u32, u32, u32) {
    let (y, mo, d, h, mi, s) = local_now();
    let here = day_number(y, mo, d) * 86_400 + i64::from(h * 3600 + mi * 60 + s);
    let quarters = ((here - unix_seconds(std::time::SystemTime::now())) as f64 / 900.0).round() as i64;
    clock(unix_seconds(at) + quarters * 900)
}

fn unix_seconds(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn clock(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400) as u32;
    (y, m, d, s / 3600, s / 60 % 60, s % 60)
}

/// Days since 1970-01-01 (Howard Hinnant's days-from-civil).
pub(crate) fn day_number(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * i64::from(if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Howard Hinnant's civil-from-days algorithm (UTC calendar date from Unix day count).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + (m <= 2) as i64, m as u32, d as u32)
}

/// Feeders pad each sheet to their longest page (14 in on the HP): rows past the paper's
/// length that hold nothing (near-white across the whole row) are dropped. Content is never cut.
fn trim_padding(img: &mut Working, paper_h: u32) {
    let px = img.px();
    let (w, h) = (px.width as usize, px.height as usize);
    let keep = paper_h as usize + paper_h as usize / 100; // 1% for feed slack
    if h <= keep {
        return;
    }
    let mut room = Vec::new();
    let mut blank = |y: usize| px.row(y, 0, w, &mut room).chunks_exact(4).all(|p| p[..3].iter().all(|&v| v >= 60_000));
    // The last row with anything on it, if any lies past the paper.
    let last = (keep..h).rev().find(|&y| !blank(y));
    let cut = match last {
        Some(y) => y + 1,
        None => paper_h as usize,
    };
    if cut < h {
        match img {
            Working::Scan(n) => *n = Arc::new(n.window(0, 0, w, cut)),
            Working::Full(img) => {
                img.height = cut as u32;
                img.data.truncate(cut * w * 4);
            }
        }
    }
}

/// A feeder delivers pages whose compact native buffers are shared with one sequential writer.
/// Writes a verified lossless native file into a private disposable session cache directory.
pub(crate) fn write_session_cache_verified(
    dir: &Path,
    stem: &str,
    native: &shinscan_image::NativeImage,
    meta: &shinscan_image::SourceFacts,
) -> Result<(PathBuf, shinscan_image::MasterFormat, u64, u32), String> {
    let native_gray = meta.color_model != shinscan_image::SourceColorModel::Rgb;
    let (eight_exact, _) = shinscan_image::inspect_master_native(native, meta.bits_per_sample, native_gray);
    let ext = if eight_exact { "png" } else { "tif" };
    let path = dir.join(format!("{stem}-cache.{ext}"));
    let stage = StagedFile::new(&path)?;
    let (format, bytes, crc32) = shinscan_image::in_background(|| {
        shinscan_image::save_original_verified(&stage.0, native, meta.bits_per_sample, (meta.dpi_x, meta.dpi_y), native_gray)
    })
    .map_err(|e| format!("save {}: {e}", path.display()))?;
    stage.publish(&path, true)?;
    Ok((path, format, bytes, crc32))
}

pub struct OriginalJob {
    pub capture_id: u64,
    pub capture: Arc<crate::capture::ResidentCapture>,
    pub meta: Arc<shinscan_image::SourceFacts>,
}

pub fn save_batch(batch: Vec<OriginalJob>, plan: SavePlan, notify: impl Fn(Event) + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for OriginalJob { capture_id, capture, meta } in batch {
            let result = std::panic::catch_unwind(|| {
                write_original_verified_native(capture_id, &capture.native, &meta, &plan)
            })
            .unwrap_or_else(|_| Err("Original writer stopped unexpectedly".into()));
            notify(Event::SavedOriginal { capture_id, result });
        }
    })
}

/// Keep the format suffix for encoders that choose their format from the path.
/// An output only becomes visible by its final name after encoding and checks.
struct StagedFile(PathBuf);

impl StagedFile {
    fn new(dest: &Path) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let ext = dest.extension().unwrap_or_default().to_string_lossy();
        let path = dest.with_file_name(format!(".shinscan-{}-{seq}.tmp.{ext}", std::process::id()));
        std::fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self(path))
    }

    fn publish(self, dest: &Path, replace: bool) -> Result<(), String> {
        let result = if replace {
            std::fs::rename(&self.0, dest)
        } else {
            publish_new(&self.0, dest)
        };
        result.map_err(|e| format!("{}: {e}", dest.display()))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(not(windows))]
fn publish_new(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::hard_link(src, dest)
}

// MoveFileW refuses to replace an existing destination, including on FAT/exFAT.
#[cfg(windows)]
fn publish_new(src: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(src: *const u16, dest: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (src, dest) = (wide(src), wide(dest));
    // SAFETY: both UTF-16 buffers are NUL-terminated and live through the call.
    if unsafe { MoveFileW(src.as_ptr(), dest.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

static BENCH_SLOW_DISK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Configures an optional artificial delay per original write (for slow-disk benchmarks; 0 in normal runs).
pub fn set_bench_slow_disk_ms(ms: u64) {
    BENCH_SLOW_DISK_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

pub fn write_original_verified(
    capture_id: u64,
    img: &Image16,
    meta: &shinscan_image::SourceFacts,
    plan: &SavePlan,
) -> Result<OriginalReceipt, String> {
    let native = shinscan_image::NativeImage::from_rgba16_with_facts(img, meta);
    write_original_verified_native(capture_id, &native, meta, plan)
}

pub fn write_original_verified_native(
    capture_id: u64,
    native: &shinscan_image::NativeImage,
    meta: &shinscan_image::SourceFacts,
    plan: &SavePlan,
) -> Result<OriginalReceipt, String> {
    let dir = if plan.session_id.is_empty() {
        plan.originals_folder.clone()
    } else {
        plan.originals_folder.join(&plan.session_id)
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if plan.pattern.contains(['/', '\\', ':']) {
        return Err("The original name pattern must be a filename.".into());
    }
    let index_path = dir.join("captures.json");
    let mut entries: Vec<CaptureIndexEntry> = match std::fs::read(&index_path) {
        Ok(data) => serde_json::from_slice(&data)
            .map_err(|e| format!("Repair or restore {} before saving more originals: {e}", index_path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{}: {e}", index_path.display())),
    };
    if entries.iter().any(|e| e.capture_id == capture_id) {
        return Err(format!("Capture {capture_id} already exists in {}", index_path.display()));
    }
    let stem = next_stem(&dir, &plan.pattern);
    let native_gray = meta.color_model != shinscan_image::SourceColorModel::Rgb;
    let (eight_exact, _) = shinscan_image::inspect_master_native(native, meta.bits_per_sample, native_gray);
    let ext = if eight_exact { "png" } else { "tif" };
    let path = dir.join(format!("{stem}-original.{ext}"));
    let stage = StagedFile::new(&path)?;
    let (format, bytes, crc32) = shinscan_image::in_background(|| {
        shinscan_image::save_original_verified(&stage.0, native, meta.bits_per_sample, (meta.dpi_x, meta.dpi_y), native_gray)
    })
    .map_err(|e| format!("save {}: {e}", path.display()))?;
    stage.publish(&path, false)?;

    let entry = CaptureIndexEntry {
        capture_id,
        file: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        width: native.width,
        height: native.height,
        dpi_x: meta.dpi_x,
        dpi_y: meta.dpi_y,
        dpi_provenance: meta.dpi_provenance,
        bits_per_sample: meta.bits_per_sample,
        color_model: meta.color_model,
        route: meta.route.clone(),
        bytes,
        crc32,
    };
    entries.push(entry);
    let json = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
    shinscan_image::write_atomic(&index_path, |tmp| {
        std::fs::write(tmp, json.as_bytes()).map_err(|e| format!("{}: {e}", index_path.display()))
    }).map_err(|e| format!("Original saved at {} but its index could not be updated: {e}", path.display()))?;
    let delay = BENCH_SLOW_DISK_MS.load(std::sync::atomic::Ordering::Relaxed);
    if delay > 0 {
        std::thread::sleep(Duration::from_millis(delay));
    }
    Ok(OriginalReceipt { capture_id, path, format, bytes, crc32 })
}

/// Source pixels for one exported page: either an already-resident rendered/marked buffer,
/// or a deferred recipe that reloads an evicted capture from its verified backing file on the
/// export worker one page at a time.
#[derive(Clone)]
pub enum ExportSource {
    Ready(Arc<NativeImage>),
    Deferred {
        resident: Option<Arc<crate::capture::ResidentCapture>>,
        backing: crate::capture::BackingState,
        size: (u32, u32),
        srgb: bool,
        region: Option<shinscan_image::Item>,
        opts: Option<PageOptions>,
        turns: Turns,
        dpi: f32,
        axes: (f32, f32),
        fed_trim_mm: Option<f32>,
        marks: Vec<shinscan_image::Mark>,
        invert: bool,
    },
}

/// One page to export: pixel source, hand crop, tone, source axes DPI, optional blended
/// sheet size, optional Embed PDF sheet frame, redaction boxes, and protected source path.
#[derive(Clone)]
pub struct ExportPage {
    pub source: ExportSource,
    /// Crop by hand, cut here on the worker.
    pub crop: Option<shinscan_image::CropRect>,
    pub tone: Tone,
    pub dpi_x: f32,
    pub dpi_y: f32,
    /// Exact oriented sheet size in mm when `SheetMode::Blend` succeeded without a hand crop.
    pub blended_sheet_mm: Option<(f32, f32)>,
    /// When `SheetMode::Embed` is active, places the cropped image inside a PDF `/MediaBox`
    /// without baking white border pixels into the image XObject.
    pub sheet: Option<shinscan_image::PdfSheet>,
    /// Redaction rectangles in rendered-page fractions, re-applied with outward rounding after resampling.
    pub redactions: Vec<shinscan_image::CropRect>,
    /// Items that go into a PDF as images of their own, in rendered-page fractions; empty when the
    /// page is one picture.
    pub parts: Vec<shinscan_image::CropRect>,
    /// Path to this page's saved original or opened source file, protected from accidental overwrite.
    pub source_path: Option<PathBuf>,
}

/// Writes the pages using validated [`shinscan_image::ExportOptions`]: one PDF with every page,
/// or one TIFF / PNG / JPEG per page (`name-1`, `name-2`… when there is more than one).
/// `info`: document info the user chose to keep (PDF only).
#[derive(Default)]
pub struct ExportPolicy {
    pub protected: Vec<PathBuf>,
    /// Only the exact filename returned by the native Save dialog may replace a file.
    pub confirmed: Option<PathBuf>,
    /// Grants the memory for making the next page while one is written; without it pages are
    /// made one after the other.
    pub memory: Option<Arc<crate::memory::CpuBudget>>,
    /// Per-page embedded source ICC color profiles (indexed matching `pages`) preserved on export.
    pub icc_profiles: Vec<Option<Arc<[u8]>>>,
}

/// Computes exact encoded bytes for the first export page through the real export encoder.
pub(crate) fn compute_export_preview(
    page: &ExportPage,
    opts: shinscan_image::ExportOptions,
    tag: u64,
) -> Result<u64, String> {
    opts.validate()?;
    let cancel = AtomicBool::new(false);
    let tmp = std::env::temp_dir().join(format!(
        "shinscan-est-{}-{tag}.{}",
        std::process::id(),
        opts.format.ext()
    ));
    let single_opts = shinscan_image::ExportOptions { separate: false, searchable_pdf: false, ..opts };
    let policy = ExportPolicy { confirmed: Some(tmp.clone()), ..Default::default() };
    let written = write_export_protected(std::slice::from_ref(page), &tmp, single_opts, &[], &cancel, &policy);
    match written {
        Ok(paths) => {
            let sz = paths.first().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
            for p in &paths {
                let _ = std::fs::remove_file(p);
            }
            let _ = std::fs::remove_file(&tmp);
            Ok(sz)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Runs [`compute_export_preview`] off the UI thread and posts [`Event::ExportPreviewReady`].
pub(crate) fn estimate_export_preview(
    seq: u64,
    page: ExportPage,
    page_count: usize,
    opts: shinscan_image::ExportOptions,
) {
    std::thread::spawn(move || {
        let bytes_first_page = std::panic::catch_unwind(|| compute_export_preview(&page, opts, seq))
            .ok()
            .and_then(Result::ok);
        send(Event::ExportPreviewReady { seq, page_count, bytes_first_page });
    });
}

/// Runs post-redacted OCR off the UI thread for canvas text selection and cross-page search.
pub(crate) fn recognize_page_ocr(
    page_id: u64,
    fingerprint: u64,
    base: Arc<NativeImage>,
    crop: Option<shinscan_image::CropRect>,
    tone: Tone,
    redactions: Vec<shinscan_image::CropRect>,
    dpi: (f32, f32),
) {
    std::thread::spawn(move || {
        let page = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::find::run_page_ocr(&base, crop, &tone, &redactions, dpi)
        }))
        .unwrap_or_default();
        send(Event::OcrReady { page_id, fingerprint, page });
    });
}

/// Renders a developed preview (up to `max_px` on its longest side) off the UI thread for
/// the detached live preview window and posts [`Event::DetachedPreviewReady`].
pub(crate) fn render_detached_preview(
    seq: u64,
    img: Arc<NativeImage>,
    crop: Option<shinscan_image::CropRect>,
    tone: Tone,
    max_px: u32,
) {
    std::thread::spawn(move || {
        let ok = std::panic::catch_unwind(|| {
            let [x0, y0, x1, y1] = crop.map_or([0, 0, img.width, img.height], |c| {
                shinscan_image::crop_pixels(c, img.width, img.height)
            });
            let (cw, ch) = ((x1 - x0).max(1), (y1 - y0).max(1));
            let longest = cw.max(ch);
            let (dw, dh) = if longest > max_px {
                let s = max_px as f32 / longest as f32;
                (((cw as f32 * s).round() as u32).max(1), ((ch as f32 * s).round() as u32).max(1))
            } else {
                (cw, ch)
            };
            let cancel = AtomicBool::new(false);
            let mut rgba = Vec::with_capacity(dw as usize * dh as usize * 4);
            let tone = Tone { srgb_input: img.srgb, ..tone };
            shinscan_image::stream_export_rgb16_bands(
                img.as_ref(),
                crop,
                &tone,
                dw,
                dh,
                shinscan_image::ResampleMethod::Lanczos3AntiRing,
                &[],
                false,
                &cancel,
                |_y0, _y1, band| {
                    for px in band.chunks_exact(3) {
                        rgba.push(((px[0] as u32 + 128) / 257) as u8);
                        rgba.push(((px[1] as u32 + 128) / 257) as u8);
                        rgba.push(((px[2] as u32 + 128) / 257) as u8);
                        rgba.push(255);
                    }
                    Ok(())
                },
            )?;
            Ok::<_, String>((dw, dh, rgba))
        });
        if let Ok(Ok((w, h, rgba))) = ok {
            send(Event::DetachedPreviewReady { seq, w, h, rgba });
        }
    });
}

pub fn export(
    pages: Vec<ExportPage>,
    path: PathBuf,
    opts: shinscan_image::ExportOptions,
    info: Vec<(String, String)>,
    policy: ExportPolicy,
    cancel: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| {
            write_export_protected(&pages, &path, opts, &info, &cancel, &policy)
        }).unwrap_or_else(|_| Err("Export worker stopped unexpectedly".into()));
        send(Event::Saved(result));
    })
}

/// Discovers installed OS printers off the UI thread for the Print Preview dialog.
pub fn list_printers(seq: u64) {
    std::thread::spawn(move || {
        let printers = crate::print_win::enumerate_printers();
        send(Event::PrintersListed { seq, printers });
    });
}

/// Prepares print pages off the UI thread through ShinScan's export pipeline (crop, tone,
/// cleanup, outward-rounded redactions, grayscale option, and Embed/Blend sheet composition) at
/// up to 300 dpi, then sends `Event::PrintPrepared` so the OS system print dialog runs on the UI
/// thread.
pub fn prepare_print_configured(
    pages: Vec<ExportPage>,
    title: String,
    paper: rune::PaperSize,
    orientation: rune::PageOrientation,
    color: crate::print_win::PrintColor,
    copies: u32,
    cancel: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| {
            let (raw_pages, _) = rasterize_print_pages(&pages, color, &cancel)?;
            let rune_pages = raw_pages
                .into_iter()
                .map(|p| {
                    rune::PrintPage::from_rgba(p.width, p.height, p.rgba)
                        .map_err(|e| format!("Print page invalid: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(PreparedPrint {
                pages: rune_pages,
                paper,
                orientation,
                copies: copies.clamp(1, 99),
            })
        })
        .unwrap_or_else(|_| Err("Print preparation stopped unexpectedly".into()));
        send(Event::PrintPrepared { title, result });
    })
}

/// Rasterizes and prints pages directly to the selected Windows printer off the UI thread
/// (bypassing the legacy Win32 `PrintDlgW` popup), sending `Event::PrintFinished` when complete.
pub fn run_direct_print(
    pages: Vec<ExportPage>,
    spec: crate::print_win::DirectPrintSpec,
    cancel: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let count = pages.len();
        let printer = spec.printer_name.clone();
        let result = std::panic::catch_unwind(|| {
            let (raw_pages, _) = rasterize_print_pages(&pages, spec.color, &cancel)?;
            crate::print_win::print_direct(&raw_pages, &spec, &cancel)
        })
        .unwrap_or_else(|_| Err("Direct printing stopped unexpectedly".into()));
        send(Event::PrintFinished { count, printer, result });
    })
}

/// Infers Rune's [`rune::PaperSize`] and [`rune::PageOrientation`] from physical mm dimensions.
pub(crate) fn infer_print_paper(w_mm: f32, h_mm: f32) -> (rune::PaperSize, rune::PageOrientation) {
    let orientation = if w_mm > h_mm + 1.0 {
        rune::PageOrientation::Landscape
    } else {
        rune::PageOrientation::Portrait
    };
    let (short, long) = (w_mm.min(h_mm), w_mm.max(h_mm));
    let near = |a: f32, b: f32, tw: f32, th: f32| (a - tw).abs() <= 3.0 && (b - th).abs() <= 3.0;
    let paper = if near(short, long, 210.0, 297.0) {
        rune::PaperSize::A4
    } else if near(short, long, 215.9, 279.4) {
        rune::PaperSize::Letter
    } else if near(short, long, 215.9, 355.6) {
        rune::PaperSize::Legal
    } else {
        rune::PaperSize::Custom {
            width_pt: (short * 72.0 / 25.4).max(72.0),
            height_pt: (long * 72.0 / 25.4).max(72.0),
        }
    };
    (paper, orientation)
}

/// Renders every targeted page into print-ready RGBA8 pixels + physical mm (compositing
/// `SheetMode::Embed` items onto their physical white sheet so cards and receipts print at real
/// physical scale) capped at 300 dpi.
pub(crate) fn rasterize_print_pages(
    pages: &[ExportPage],
    color: crate::print_win::PrintColor,
    cancel: &AtomicBool,
) -> Result<(Vec<crate::print_win::PreparedPrintPage>, (f32, f32)), String> {
    use shinscan_image::{ExportDpi, ExportEncoding, ExportFormat, ExportOptions};
    if pages.is_empty() {
        return Err("Nothing to print.".into());
    }
    let print_opts = ExportOptions {
        format: ExportFormat::Png,
        dpi: ExportDpi::Max(300),
        encoding: match color {
            crate::print_win::PrintColor::Color => ExportEncoding::Rgb8,
            crate::print_win::PrintColor::Grayscale => ExportEncoding::Gray8,
        },
        ..Default::default()
    };
    let mut out = Vec::with_capacity(pages.len());
    let mut first_mm: Option<(f32, f32)> = None;

    for p in pages {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Printing cancelled.".into());
        }
        let base = resolve_export_base(p)?;
        let (dst_w, dst_h, rgb16, phys_mm, out_dpi) =
            prepare_export_page_materialized(base.as_ref(), p, print_opts, cancel)?;
        let (page_w, page_h, rgba, mm) = if let Some(sheet) = p.sheet {
            let sw = (sheet.size_mm.0 * out_dpi.0 / 25.4).round().max(dst_w as f32) as u32;
            let sh = (sheet.size_mm.1 * out_dpi.1 / 25.4).round().max(dst_h as f32) as u32;
            let ox = (sheet.offset_mm.0 * out_dpi.0 / 25.4)
                .round()
                .clamp(0.0, sw.saturating_sub(dst_w) as f32) as u32;
            let oy = (sheet.offset_mm.1 * out_dpi.1 / 25.4)
                .round()
                .clamp(0.0, sh.saturating_sub(dst_h) as f32) as u32;
            let mut canvas = vec![255u8; sw as usize * sh as usize * 4];
            let src_stride = dst_w as usize * 3;
            let dst_stride = sw as usize * 4;
            for y in 0..dst_h as usize {
                let srow = &rgb16[y * src_stride..(y + 1) * src_stride];
                let drow = &mut canvas[(oy as usize + y) * dst_stride + ox as usize * 4..];
                for (x, px) in srow.chunks_exact(3).enumerate() {
                    let o = x * 4;
                    drow[o] = ((px[0] as u32 + 128) / 257) as u8;
                    drow[o + 1] = ((px[1] as u32 + 128) / 257) as u8;
                    drow[o + 2] = ((px[2] as u32 + 128) / 257) as u8;
                    drow[o + 3] = 255;
                }
            }
            (sw, sh, canvas, sheet.size_mm)
        } else {
            let mut rgba = Vec::with_capacity(dst_w as usize * dst_h as usize * 4);
            for px in rgb16.chunks_exact(3) {
                rgba.push(((px[0] as u32 + 128) / 257) as u8);
                rgba.push(((px[1] as u32 + 128) / 257) as u8);
                rgba.push(((px[2] as u32 + 128) / 257) as u8);
                rgba.push(255);
            }
            (dst_w, dst_h, rgba, phys_mm)
        };
        if first_mm.is_none() {
            first_mm = Some(mm);
        }
        out.push(crate::print_win::PreparedPrintPage {
            width: page_w,
            height: page_h,
            rgba,
            phys_mm: mm,
        });
    }
    Ok((out, first_mm.unwrap_or((210.0, 297.0))))
}

/// Renders every targeted page into a print-ready RGBA8 [`rune::PrintPage`] (compositing
/// `SheetMode::Embed` items onto their physical white sheet so cards and receipts print at real
/// physical scale) capped at 300 dpi.
#[cfg(test)]
pub(crate) fn prepare_print_pages(
    pages: &[ExportPage],
    cancel: &AtomicBool,
) -> Result<PreparedPrint, String> {
    let (raw, (w_mm, h_mm)) = rasterize_print_pages(pages, crate::print_win::PrintColor::Color, cancel)?;
    let out = raw
        .into_iter()
        .map(|p| {
            rune::PrintPage::from_rgba(p.width, p.height, p.rgba)
                .map_err(|e| format!("Print page invalid: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (paper, orientation) = infer_print_paper(w_mm, h_mm);
    Ok(PreparedPrint { pages: out, paper, orientation, copies: 1 })
}

/// Builds a lazy OS [`rune::DragItem`] backed by [`rune::PromisedFile`] so dragging pages out
/// of ShinScan onto Explorer, Mail, or Slack runs the export pipeline off the UI thread ONLY
/// when actually dropped. Multiple pages always export as a single combined PDF; a single page
/// uses the current export format (defaulting to PDF or PNG).
pub(crate) fn drag_out_promised_file(
    pages: Vec<ExportPage>,
    mut opts: shinscan_image::ExportOptions,
    stem: &str,
) -> Option<rune::DragItem> {
    use shinscan_image::ExportFormat;
    if pages.is_empty() {
        return None;
    }
    // Multi-page drag-out always delivers one self-contained PDF.
    if pages.len() > 1 {
        opts.format = ExportFormat::Pdf;
        opts.separate = false;
        if opts.format.check_encoding(opts.encoding).is_err() {
            opts.encoding = shinscan_image::ExportEncoding::MatchPage;
        }
    }
    if opts.validate().is_err() {
        opts = shinscan_image::ExportOptions::default();
    }
    let ext = opts.format.ext();
    let mime = match opts.format {
        ExportFormat::Pdf => "application/pdf",
        ExportFormat::Png => "image/png",
        ExportFormat::Jpeg => "image/jpeg",
        ExportFormat::Tiff => "image/tiff",
    };
    let clean_stem = if stem.trim().is_empty() { "scan" } else { stem.trim() };
    let filename = format!("{clean_stem}.{ext}");
    let promise = rune::PromisedFile::new(filename, move |dest| {
        // Export writes via StagedFile (`publish_new` refuses to overwrite existing files);
        // Rune's promise staging creates an empty target or supplies a fresh path inside a
        // temp staging directory, so allow replacing `dest` itself while keeping originals safe.
        let policy = ExportPolicy {
            protected: pages.iter().filter_map(|p| p.source_path.clone()).collect(),
            confirmed: Some(dest.to_path_buf()),
            memory: None,
            icc_profiles: Vec::new(),
        };
        write_export_protected(&pages, dest, opts, &[], &AtomicBool::new(false), &policy)
            .map(|_| ())
            .map_err(std::io::Error::other)
    })
    .mime(mime);
    Some(rune::DragItem::new().promised_file(promise))
}

/// Most pixels a copied page holds: as 8-bit colour they always fit Rune's 32 MiB clipboard
/// limit. A4 stays at up to 344 dpi; anything larger is reduced.
const COPY_PIXELS: f32 = 11_000_000.0;

/// Makes the picture of one page for the clipboard on a worker, as [`export`] would write it.
pub fn copy_page(page: ExportPage, number: usize, seq: u64) {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| page_png(&page)).unwrap_or_else(|_| Err("the copy stopped unexpectedly".into()));
        let result = result.and_then(|png| rune::ClipboardImage::from_png(png).ok_or_else(|| "the page is too large for the clipboard".into()));
        send(Event::PageCopied { number, seq, result });
    });
}

/// One page as an 8-bit PNG in memory: crop, tone, cleanup and redactions as in an export.
pub(crate) fn page_png(p: &ExportPage) -> Result<Vec<u8>, String> {
    use shinscan_image::{ExportDpi, ExportEncoding, ExportFormat, ExportOptions};
    let resolved = resolve_export_base(p)?;
    let base = resolved.as_ref();
    let crop = p.crop.map_or([0, 0, base.width, base.height], |c| shinscan_image::crop_pixels(c, base.width, base.height));
    let (w, h) = (crop[2] - crop[0], crop[3] - crop[1]);
    let (_, mm, _) = ExportDpi::Original.target_geometry(w, h, p.dpi_x, p.dpi_y, p.blended_sheet_mm);
    let dpi = if w as f32 * h as f32 <= COPY_PIXELS {
        ExportDpi::Original
    } else {
        ExportDpi::Max((COPY_PIXELS / (mm.0 / 25.4 * mm.1 / 25.4).max(f32::EPSILON)).sqrt().max(1.0) as u32)
    };
    let gray = shinscan_image::is_developed_crop_gray8(base, crop, &p.tone);
    let encoding = if gray { ExportEncoding::Gray8 } else { ExportEncoding::Rgb8 };
    let opts = ExportOptions { format: ExportFormat::Png, dpi, encoding, ..Default::default() };
    let (w, h, rgb16, _, out_dpi) = prepare_export_page_materialized(base, p, opts, &AtomicBool::new(false))?;
    let step = if gray { 3 } else { 1 };
    let bytes: Vec<u8> = rgb16.iter().step_by(step).map(|&v| ((v as u32 + 128) / 257) as u8).collect();
    drop(rgb16);
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Eight);
    enc.set_pixel_dims(Some(png::PixelDimensions {
        xppu: (out_dpi.0 / 0.0254).round() as u32,
        yppu: (out_dpi.1 / 0.0254).round() as u32,
        unit: png::Unit::Meter,
    }));
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&bytes).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
pub(crate) fn write_export(pages: &[ExportPage], path: &Path, format: usize, info: &[(String, String)]) -> Result<Vec<PathBuf>, String> {
    let opts = shinscan_image::ExportOptions {
        format: shinscan_image::ExportFormat::from_index(format),
        ..Default::default()
    };
    write_export_with_options(pages, path, opts, info, &AtomicBool::new(false))
}

fn same_file_target(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb || (cfg!(windows) && ca.as_os_str().eq_ignore_ascii_case(cb.as_os_str())),
        _ => false,
    }
}

fn resolve_export_base(p: &ExportPage) -> Result<Arc<NativeImage>, String> {
    match &p.source {
        ExportSource::Ready(img) => Ok(img.clone()),
        ExportSource::Deferred {
            resident,
            backing,
            size,
            srgb,
            region,
            opts: page_opts,
            turns,
            dpi,
            axes,
            fed_trim_mm,
            marks,
            invert,
        } => {
            let raw = match resident {
                Some(cap) => cap.native.clone(),
                None => Arc::new(reload_backing_sync(backing, *size, *srgb)?),
            };
            let mut rendered = if page_opts.is_none() && region.is_none() && turns.none() {
                if let Some(h_mm) = *fed_trim_mm {
                    let mut w = Working::Scan(raw);
                    trim_padding(&mut w, (h_mm / 25.4 * axes.1).round() as u32);
                    w.finish()
                } else {
                    raw
                }
            } else {
                render_page_axes_trimmed(&raw, *region, *page_opts, *turns, *dpi, *axes, *fed_trim_mm).0
            };
            if !marks.is_empty() || !p.redactions.is_empty() {
                let rendered = Arc::make_mut(&mut rendered);
                shinscan_image::apply_marks(rendered, marks);
                shinscan_image::burn_boxes(rendered, &p.redactions, if *invert { u16::MAX } else { 0 });
            }
            Ok(rendered)
        }
    }
}

/// Hands out the pixels of the pages in order. While one page is written the next is reloaded and
/// rendered, when the budget has room for it. Scans without fixes gain too little from that.
struct Ahead<'scope, 'env, 'a> {
    scope: &'scope std::thread::Scope<'scope, 'env>,
    pages: std::slice::Iter<'a, ExportPage>,
    memory: Option<&'a Arc<crate::memory::CpuBudget>>,
    coming: Option<std::thread::ScopedJoinHandle<'scope, Result<HeldBase, String>>>,
}

type HeldBase = (Arc<NativeImage>, Option<crate::memory::ByteLease>);

impl<'scope, 'a: 'scope> Ahead<'scope, '_, 'a> {
    fn next(&mut self) -> Result<HeldBase, String> {
        let page = self.pages.next().ok_or("no pages left")?;
        let base = match self.coming.take() {
            Some(made) => made.join().unwrap_or_else(|_| Err("Export worker stopped unexpectedly".into()))?,
            None => (resolve_export_base(page)?, None),
        };
        if let Some(next) = self.pages.as_slice().first()
            && let ExportSource::Deferred { size, opts, region, .. } = &next.source
            && (opts.is_some() || region.is_some())
            // The scan, the page made from it, and what the fixes need meanwhile.
            && let Some(lease) = self.memory.and_then(|m| m.try_reserve(crate::memory::MemoryOwner::Render, size.0 as u64 * size.1 as u64 * 24).ok())
        {
            self.coming = Some(self.scope.spawn(move || resolve_export_base(next).map(|base| (base, Some(lease)))));
        }
        Ok(base)
    }
}

/// The pixels of a page's items, when each can be an image of its own: only if all the rest of
/// the page is white, so that leaving it out changes nothing. Items that are all white are left out.
fn separate_parts(base: &NativeImage, p: &ExportPage) -> Option<Vec<[u32; 4]>> {
    if p.parts.len() < 2 || p.crop.is_some() || p.blended_sheet_mm.is_some() {
        return None;
    }
    let parts: Vec<[u32; 4]> = p.parts.iter().map(|&f| shinscan_image::crop_pixels(f, base.width, base.height)).collect();
    let white = |r: [u32; 4]| shinscan_image::analyze_developed_crop_8bit(base, r, &p.tone, &p.redactions, false).non_white_bounds.is_none();
    // The edges of the items cut the page into cells that lie in an item or beside all of them.
    let cuts = |axis: usize, end: u32| {
        let mut at: Vec<u32> = parts.iter().flat_map(|r| [r[axis], r[axis + 2]]).chain([0, end]).collect();
        at.sort_unstable();
        at.dedup();
        at
    };
    let (xs, ys) = (cuts(0, base.width), cuts(1, base.height));
    for y in ys.windows(2) {
        for x in xs.windows(2) {
            let owners = parts.iter().filter(|r| r[0] <= x[0] && x[1] <= r[2] && r[1] <= y[0] && y[1] <= r[3]).count();
            if owners > 1 || owners == 0 && !white([x[0], y[0], x[1], y[1]]) {
                return None;
            }
        }
    }
    let shown: Vec<[u32; 4]> = parts.into_iter().filter(|&r| !white(r)).collect();
    (!shown.is_empty()).then_some(shown)
}

/// Computes a post-redacted PDF invisible text overlay mapped to the page's exact sheet placement.
fn build_pdf_text_overlay(
    base: &NativeImage,
    p: &ExportPage,
    phys_mm: (f32, f32),
    opts: shinscan_image::ExportOptions,
) -> Option<shinscan_image::PdfTextOverlay> {
    if !opts.searchable_pdf {
        return None;
    }
    let page = crate::ocr::recognize_native_post_redacted(
        base,
        p.crop,
        &p.tone,
        &p.redactions,
        (p.dpi_x, p.dpi_y),
        None,
    )?;
    if page.is_empty() {
        return None;
    }
    let (ox, oy) = p.sheet.map_or((0.0, 0.0), |s| s.offset_mm);
    Some(shinscan_image::PdfTextOverlay {
        page,
        rect_mm: [ox, oy, phys_mm.0, phys_mm.1],
    })
}

/// Writes a page whose items are images of their own, each where the whole picture has it.
fn write_pdf_parts(
    writer: &mut shinscan_image::PdfStreamWriter,
    base: &NativeImage,
    p: &ExportPage,
    parts: &[[u32; 4]],
    opts: shinscan_image::ExportOptions,
    cancel: &AtomicBool,
) -> Result<(), String> {
    use shinscan_image::ExportEncoding;
    let mm = |x: u32, y: u32| (x as f32 * 25.4 / p.dpi_x.max(1.0), y as f32 * 25.4 / p.dpi_y.max(1.0));
    let whole_mm = mm(base.width, base.height);
    let (page_mm, at) = p.sheet.map_or((whole_mm, (0.0, 0.0)), |s| (s.size_mm, s.offset_mm));
    if opts.searchable_pdf {
        let overlay = build_pdf_text_overlay(base, p, whole_mm, opts);
        writer.set_next_page_text(overlay);
    }
    let (fw, fh) = (base.width as f32, base.height as f32);
    let crop = |r: [u32; 4]| Some([r[0] as f32 / fw, r[1] as f32 / fh, r[2] as f32 / fw, r[3] as f32 / fh]);
    let picture = |r: [u32; 4]| {
        let ((width, height), size_mm, _) = opts.dpi.target_geometry(r[2] - r[0], r[3] - r[1], p.dpi_x, p.dpi_y, None);
        let (dx, dy) = mm(r[0], r[1]);
        shinscan_image::PdfPicture { width, height, size_mm, offset_mm: (at.0 + dx, at.1 + dy) }
    };
    match opts.encoding {
        ExportEncoding::MatchPage | ExportEncoding::Rgb8 | ExportEncoding::Gray8 => {
            let force_gray = opts.encoding == ExportEncoding::Gray8;
            let gray = |r: [u32; 4]| match opts.encoding {
                ExportEncoding::MatchPage => shinscan_image::is_developed_crop_gray8(base, r, &p.tone),
                _ => force_gray,
            };
            let pictures: Vec<_> = parts.iter().map(|&r| (picture(r), gray(r))).collect();
            writer.write_page_pictures(page_mm, &pictures, |n, sink| {
                shinscan_image::stream_export_rgb16_bands(
                    base,
                    crop(parts[n]),
                    &p.tone,
                    pictures[n].0.width,
                    pictures[n].0.height,
                    shinscan_image::ResampleMethod::Lanczos3AntiRing,
                    &p.redactions,
                    force_gray,
                    cancel,
                    sink,
                )
            })
        }
        ExportEncoding::Bw1 => {
            // Ink is told from paper by what lies around it, so the items are cut from the whole
            // page once it is black and white.
            let (w, h, rgb16, whole_mm, out_dpi) = prepare_export_page_materialized(base, p, opts, cancel)?;
            let rows = shinscan_image::threshold_to_bw1_packed(&rgb16, w, h, out_dpi.0.min(out_dpi.1), opts.bw_threshold);
            drop(rgb16);
            let stride = (w as usize).div_ceil(8);
            let to = |v: u32, from: u32, to: u32| (v as f32 * to as f32 / from as f32).round() as u32;
            let mm = |x: u32, y: u32| (x as f32 * whole_mm.0 / w as f32, y as f32 * whole_mm.1 / h as f32);
            let pictures: Vec<_> = parts
                .iter()
                .map(|&[x0, y0, x1, y1]| {
                    let (x0, x1) = (to(x0, base.width, w), to(x1, base.width, w));
                    let (y0, y1) = (to(y0, base.height, h), to(y1, base.height, h));
                    let (width, height) = (x1 - x0, y1 - y0);
                    let row_bytes = (width as usize).div_ceil(8);
                    let mut cut = vec![0u8; row_bytes * height as usize];
                    for (y, out) in cut.chunks_exact_mut(row_bytes.max(1)).enumerate() {
                        let row = &rows[(y0 as usize + y) * stride..][..stride];
                        for x in 0..width as usize {
                            let from = x0 as usize + x;
                            out[x / 8] |= (row[from / 8] >> (7 - from % 8) & 1) << (7 - x % 8);
                        }
                    }
                    let (dx, dy) = mm(x0, y0);
                    (shinscan_image::PdfPicture { width, height, size_mm: mm(width, height), offset_mm: (at.0 + dx, at.1 + dy) }, cut)
                })
                .collect();
            writer.write_page_bw1_pictures(page_mm, &pictures)
        }
        ExportEncoding::Rgb16 | ExportEncoding::Gray16 => Err("16-bit PDF image streams are not enabled in this release".into()),
    }
}

fn prepare_export_page_materialized(
    base: &NativeImage,
    p: &ExportPage,
    opts: shinscan_image::ExportOptions,
    cancel: &AtomicBool,
) -> Result<(u32, u32, Vec<u16>, (f32, f32), (f32, f32)), String> {
    let crop_px = p.crop.map_or([0, 0, base.width, base.height], |c| shinscan_image::crop_pixels(c, base.width, base.height));
    let (cw, ch) = (crop_px[2] - crop_px[0], crop_px[3] - crop_px[1]);
    let ((dst_w, dst_h), phys_mm, out_dpi) =
        opts.dpi.target_geometry(cw, ch, p.dpi_x, p.dpi_y, p.blended_sheet_mm);
    let force_gray = matches!(opts.encoding, shinscan_image::ExportEncoding::Gray8 | shinscan_image::ExportEncoding::Gray16);
    let mut rgb16 = Vec::with_capacity(dst_w as usize * dst_h as usize * 3);
    shinscan_image::stream_export_rgb16_bands(
        base,
        p.crop,
        &p.tone,
        dst_w,
        dst_h,
        shinscan_image::ResampleMethod::Lanczos3AntiRing,
        &p.redactions,
        force_gray,
        cancel,
        |_y0, _y1, band| {
            rgb16.extend_from_slice(band);
            Ok(())
        },
    )?;
    Ok((dst_w, dst_h, rgb16, phys_mm, out_dpi))
}

#[cfg(test)]
pub fn write_export_with_options(
    pages: &[ExportPage],
    path: &Path,
    opts: shinscan_image::ExportOptions,
    info: &[(String, String)],
    cancel: &AtomicBool,
) -> Result<Vec<PathBuf>, String> {
    write_export_protected(pages, path, opts, info, cancel, &ExportPolicy::default())
}

pub(crate) fn write_export_protected(
    pages: &[ExportPage],
    path: &Path,
    opts: shinscan_image::ExportOptions,
    info: &[(String, String)],
    cancel: &AtomicBool,
    policy: &ExportPolicy,
) -> Result<Vec<PathBuf>, String> {
    use shinscan_image::{ExportEncoding, ExportFormat};
    if pages.is_empty() {
        return Err("no pages".into());
    }
    opts.validate()?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("Export cancelled.".into());
    }
    let path = match path.extension() {
        None => path.with_extension(opts.format.ext()),
        Some(ext) if ext.to_str().and_then(|e| ExportFormat::from_key(&e.to_ascii_lowercase())) == Some(opts.format) => path.to_owned(),
        _ => return Err(format!("Choose a .{} filename for this export.", opts.format.ext())),
    };
    let planned_files: Vec<PathBuf> = if opts.files(pages.len()) == 1 {
        vec![path.clone()]
    } else {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let ext = path.extension().unwrap().to_string_lossy();
        (1..=pages.len()).map(|i| path.with_file_name(format!("{stem}-{i}.{ext}"))).collect()
    };
    let replace = planned_files.len() == 1 && policy.confirmed.as_ref() == Some(&path);
    for dest in &planned_files {
        let mut protected = policy.protected.iter().chain(pages.iter().filter_map(|p| p.source_path.as_ref()));
        let archive = dest.file_stem().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().ends_with("-original"))
            && dest.parent().is_some_and(|dir| dir.join("captures.json").exists());
        if protected.any(|src| same_file_target(dest, src)) || archive {
            return Err(format!("Export destination {} matches an original source file. Choose a different name.", dest.display()));
        }
        if !replace && dest.try_exists().map_err(|e| format!("{}: {e}", dest.display()))? {
            return Err(format!("{} already exists. Choose a different name.", dest.display()));
        }
    }
    let staged = planned_files.iter().map(|dest| StagedFile::new(dest)).collect::<Result<Vec<_>, _>>()?;
    std::thread::scope(|scope| {
        let mut ahead = Ahead { scope, pages: pages.iter(), memory: policy.memory.as_ref(), coming: None };
        if opts.format == ExportFormat::Pdf {
            let chunk_len = pages.len().div_ceil(staged.len());
            for (chunk_idx, (pages, stage)) in pages.chunks(chunk_len).zip(&staged).enumerate() {
                let mut writer = shinscan_image::PdfStreamWriter::new_with_pdf_a(&stage.0, opts.pdf_a)?;
                writer.set_jpeg_quality(opts.pdf_jpeg.then_some(opts.jpeg_quality));
                for (in_chunk, p) in pages.iter().enumerate() {
                    let page_idx = chunk_idx * chunk_len + in_chunk;
                    let src_icc = policy.icc_profiles.get(page_idx).and_then(|x| x.as_deref());
                    writer.set_icc_profile(src_icc);
                    writer.check_cancel(cancel)?;
                    let (resolved, _memory) = ahead.next()?;
                    let base = resolved.as_ref();
                    if let Some(parts) = separate_parts(base, p) {
                        write_pdf_parts(&mut writer, base, p, &parts, opts, cancel)?;
                        continue;
                    }
                    let crop_px = p.crop.map_or([0, 0, base.width, base.height], |c| shinscan_image::crop_pixels(c, base.width, base.height));
                    let (cw, ch) = (crop_px[2] - crop_px[0], crop_px[3] - crop_px[1]);
                    let ((dst_w, dst_h), phys_mm, out_dpi) =
                        opts.dpi.target_geometry(cw, ch, p.dpi_x, p.dpi_y, p.blended_sheet_mm);
                    match opts.encoding {
                        ExportEncoding::MatchPage | ExportEncoding::Rgb8 | ExportEncoding::Gray8 => {
                            let force_gray = opts.encoding == ExportEncoding::Gray8;
                            if opts.pdf_mrc {
                                let (dw, dh, rgb16, phys, od) = prepare_export_page_materialized(base, p, opts, cancel)?;
                                if opts.searchable_pdf {
                                    if let Some(mut ocr_page) = crate::ocr::recognize_rgb16(&rgb16, dw, dh, od, None) {
                                        if !p.redactions.is_empty() {
                                            let [cl, ct, cr, cb] = p.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                                            let (rcw, rch) = ((cr - cl).max(1e-6), (cb - ct).max(1e-6));
                                            let mapped: Vec<shinscan_image::CropRect> = p
                                                .redactions
                                                .iter()
                                                .filter_map(|&[l, t, r, b]| {
                                                    let nl = ((l - cl) / rcw).clamp(0.0, 1.0);
                                                    let nt = ((t - ct) / rch).clamp(0.0, 1.0);
                                                    let nr = ((r - cl) / rcw).clamp(0.0, 1.0);
                                                    let nb = ((b - ct) / rch).clamp(0.0, 1.0);
                                                    (nr > nl && nb > nt).then_some([nl, nt, nr, nb])
                                                })
                                                .collect();
                                            ocr_page.strip_redacted(&mapped);
                                        }
                                        if !ocr_page.is_empty() {
                                            let (ox, oy) = p.sheet.map_or((0.0, 0.0), |s| s.offset_mm);
                                            writer.set_next_page_text(Some(shinscan_image::PdfTextOverlay {
                                                page: ocr_page,
                                                rect_mm: [ox, oy, phys.0, phys.1],
                                            }));
                                        }
                                    }
                                }
                                let eff_dpi = od.0.min(od.1);
                                if let Some(mrc) = shinscan_image::decompose_mrc(&rgb16, dw, dh, eff_dpi, opts.bw_threshold) {
                                    drop(rgb16);
                                    writer.write_page_mrc(&mrc, phys, p.sheet, opts.jpeg_quality)?;
                                    continue;
                                }
                                // Fallback when MRC finds no clear foreground/background split (e.g. solid photo/blank):
                                writer.write_page_rgb16(dw, dh, &rgb16, phys, p.sheet, force_gray.then_some(true))?;
                                continue;
                            }
                            let analysis = shinscan_image::analyze_developed_crop_8bit(
                                base,
                                crop_px,
                                &p.tone,
                                &p.redactions,
                                force_gray,
                            );
                            let gray = match opts.encoding {
                                ExportEncoding::Gray8 => true,
                                ExportEncoding::Rgb8 => false,
                                ExportEncoding::MatchPage => analysis.is_gray8,
                                _ => unreachable!(),
                            };
                            if analysis.non_white_bounds.is_none() {
                                // Exact all-white page: omit image XObject while preserving exact MediaBox.
                                writer.write_page_blank(phys_mm, p.sheet)?;
                            } else {
                                // Always respect the user's explicit Embed vs Blend ("The whole sheet") choice:
                                // in Blend (`p.sheet == None`), write one full-sheet image covering the entire
                                // MediaBox rather than silently cropping white margins into an embedded sub-image;
                                // in Embed (`p.sheet == Some(...)`), embed the exact item bounds matching the UI.
                                if opts.searchable_pdf {
                                    writer.set_next_page_text(build_pdf_text_overlay(base, p, phys_mm, opts));
                                }
                                writer.write_page_rgb16_streamed(
                                    dst_w,
                                    dst_h,
                                    phys_mm,
                                    p.sheet,
                                    gray,
                                    |sink| {
                                        shinscan_image::stream_export_rgb16_bands(
                                            base,
                                            p.crop,
                                            &p.tone,
                                            dst_w,
                                            dst_h,
                                            shinscan_image::ResampleMethod::Lanczos3AntiRing,
                                            &p.redactions,
                                            force_gray,
                                            cancel,
                                            sink,
                                        )
                                    },
                                )?;
                            }
                        }
                        ExportEncoding::Bw1 => {
                            let (dw, dh, rgb16, phys, _) = prepare_export_page_materialized(base, p, opts, cancel)?;
                            if opts.searchable_pdf {
                                if let Some(mut ocr_page) = crate::ocr::recognize_rgb16(&rgb16, dw, dh, out_dpi, None) {
                                    if !p.redactions.is_empty() {
                                        let [cl, ct, cr, cb] = p.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                                        let (rcw, rch) = ((cr - cl).max(1e-6), (cb - ct).max(1e-6));
                                        let mapped: Vec<shinscan_image::CropRect> = p
                                            .redactions
                                            .iter()
                                            .filter_map(|&[l, t, r, b]| {
                                                let nl = ((l - cl) / rcw).clamp(0.0, 1.0);
                                                let nt = ((t - ct) / rch).clamp(0.0, 1.0);
                                                let nr = ((r - cl) / rcw).clamp(0.0, 1.0);
                                                let nb = ((b - ct) / rch).clamp(0.0, 1.0);
                                                (nr > nl && nb > nt).then_some([nl, nt, nr, nb])
                                            })
                                            .collect();
                                        ocr_page.strip_redacted(&mapped);
                                    }
                                    if !ocr_page.is_empty() {
                                        let (ox, oy) = p.sheet.map_or((0.0, 0.0), |s| s.offset_mm);
                                        writer.set_next_page_text(Some(shinscan_image::PdfTextOverlay {
                                            page: ocr_page,
                                            rect_mm: [ox, oy, phys.0, phys.1],
                                        }));
                                    }
                                }
                            }
                            let eff_dpi = out_dpi.0.min(out_dpi.1);
                            let packed = shinscan_image::threshold_to_bw1_packed(&rgb16, dw, dh, eff_dpi, opts.bw_threshold);
                            drop(rgb16);
                            writer.write_page_bw1(dw, dh, &packed, phys, p.sheet)?;
                        }
                        ExportEncoding::Rgb16 | ExportEncoding::Gray16 => {
                            return Err("16-bit PDF image streams are not enabled in this release".into());
                        }
                    }
                }
                writer.check_cancel(cancel)?;
                let info_refs: Vec<(&str, &str)> = info.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                writer.finish(&info_refs)?;
            }
        } else if opts.format == ExportFormat::Tiff && staged.len() == 1 && pages.len() > 1 {
            // Multi-page TIFF: stream every page as its own IFD into a single Deflate TIFF file.
            let mut writer = shinscan_image::TiffStreamWriter::new(&staged[0].0)?;
            for (page_idx, p) in pages.iter().enumerate() {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err("Export cancelled.".into());
                }
                let src_icc = policy.icc_profiles.get(page_idx).and_then(|x| x.as_deref());
                let (resolved, _memory) = ahead.next()?;
                let base = resolved.as_ref();
                let crop_px = p.crop.map_or([0, 0, base.width, base.height], |c| shinscan_image::crop_pixels(c, base.width, base.height));
                let (cw, ch) = (crop_px[2] - crop_px[0], crop_px[3] - crop_px[1]);
                let ((dst_w, dst_h), _phys_mm, out_dpi) =
                    opts.dpi.target_geometry(cw, ch, p.dpi_x, p.dpi_y, p.blended_sheet_mm);
                let dpi = Some(out_dpi);
                let (sixteen_bit, gray, force_gray) = match opts.encoding {
                    ExportEncoding::MatchPage => (true, shinscan_image::is_developed_crop_gray16(base, crop_px, &p.tone), false),
                    ExportEncoding::Rgb16 => (true, false, false),
                    ExportEncoding::Gray16 => (true, true, true),
                    ExportEncoding::Rgb8 => (false, false, false),
                    ExportEncoding::Gray8 => (false, true, true),
                    ExportEncoding::Bw1 => return Err("1-bit packed TIFF is not enabled in this release".into()),
                };
                let icc = Some(shinscan_image::icc::output_icc_for(src_icc, gray));
                writer.write_page_streamed(dst_w, dst_h, dpi, sixteen_bit, gray, icc, |sink| {
                    shinscan_image::stream_export_rgb16_bands(
                        base,
                        p.crop,
                        &p.tone,
                        dst_w,
                        dst_h,
                        shinscan_image::ResampleMethod::Lanczos3AntiRing,
                        &p.redactions,
                        force_gray,
                        cancel,
                        sink,
                    )
                })?;
            }
            writer.finish()?;
        } else {
            for (page_idx, (p, stage)) in pages.iter().zip(&staged).enumerate() {
                let file = &stage.0;
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err("Export cancelled.".into());
                }
                let src_icc = policy.icc_profiles.get(page_idx).and_then(|x| x.as_deref());
                let (resolved, _memory) = ahead.next()?;
                let base = resolved.as_ref();
                let crop_px = p.crop.map_or([0, 0, base.width, base.height], |c| shinscan_image::crop_pixels(c, base.width, base.height));
                let (cw, ch) = (crop_px[2] - crop_px[0], crop_px[3] - crop_px[1]);
                let ((dst_w, dst_h), _phys_mm, out_dpi) =
                    opts.dpi.target_geometry(cw, ch, p.dpi_x, p.dpi_y, p.blended_sheet_mm);
                let dpi = Some(out_dpi);
                match opts.format {
                    ExportFormat::Png => match opts.encoding {
                        ExportEncoding::MatchPage | ExportEncoding::Rgb8 | ExportEncoding::Gray8 => {
                            let gray = match opts.encoding {
                                ExportEncoding::Gray8 => true,
                                ExportEncoding::Rgb8 => false,
                                ExportEncoding::MatchPage => shinscan_image::is_developed_crop_gray8(base, crop_px, &p.tone),
                                _ => unreachable!(),
                            };
                            let force_gray = opts.encoding == ExportEncoding::Gray8;
                            let icc = Some(shinscan_image::icc::output_icc_for(src_icc, gray));
                            shinscan_image::save_png8_streamed_icc(
                                file,
                                dst_w,
                                dst_h,
                                dpi,
                                gray,
                                icc,
                                |sink| {
                                    shinscan_image::stream_export_rgb16_bands(
                                        base,
                                        p.crop,
                                        &p.tone,
                                        dst_w,
                                        dst_h,
                                        shinscan_image::ResampleMethod::Lanczos3AntiRing,
                                        &p.redactions,
                                        force_gray,
                                        cancel,
                                        sink,
                                    )
                                },
                            )?;
                        }
                        ExportEncoding::Rgb16 | ExportEncoding::Gray16 => {
                            let gray = opts.encoding == ExportEncoding::Gray16;
                            let icc = Some(shinscan_image::icc::output_icc_for(src_icc, gray));
                            shinscan_image::save_png16_streamed_icc(file, dst_w, dst_h, dpi, gray, icc, |sink| {
                                shinscan_image::stream_export_rgb16_bands(
                                    base,
                                    p.crop,
                                    &p.tone,
                                    dst_w,
                                    dst_h,
                                    shinscan_image::ResampleMethod::Lanczos3AntiRing,
                                    &p.redactions,
                                    gray,
                                    cancel,
                                    sink,
                                )
                            })?;
                        }
                        ExportEncoding::Bw1 => {
                            let (dw, dh, rgb16, _, od) = prepare_export_page_materialized(base, p, opts, cancel)?;
                            let eff_dpi = od.0.min(od.1);
                            let packed = shinscan_image::threshold_to_bw1_packed(&rgb16, dw, dh, eff_dpi, opts.bw_threshold);
                            drop(rgb16);
                            shinscan_image::save_png1_bw_dpi(file, dw, dh, &packed, dpi)?;
                        }
                    },
                    ExportFormat::Tiff => match opts.encoding {
                        ExportEncoding::MatchPage | ExportEncoding::Rgb16 | ExportEncoding::Gray16 => {
                            let gray = match opts.encoding {
                                ExportEncoding::Gray16 => true,
                                ExportEncoding::Rgb16 => false,
                                ExportEncoding::MatchPage => shinscan_image::is_developed_crop_gray16(base, crop_px, &p.tone),
                                _ => unreachable!(),
                            };
                            let force_gray = opts.encoding == ExportEncoding::Gray16;
                            let icc = Some(shinscan_image::icc::output_icc_for(src_icc, gray));
                            shinscan_image::save_tiff_streamed_icc(file, dst_w, dst_h, dpi, true, gray, icc, |sink| {
                                shinscan_image::stream_export_rgb16_bands(
                                    base,
                                    p.crop,
                                    &p.tone,
                                    dst_w,
                                    dst_h,
                                    shinscan_image::ResampleMethod::Lanczos3AntiRing,
                                    &p.redactions,
                                    force_gray,
                                    cancel,
                                    sink,
                                )
                            })?;
                        }
                        ExportEncoding::Rgb8 | ExportEncoding::Gray8 => {
                            let gray = opts.encoding == ExportEncoding::Gray8;
                            let icc = Some(shinscan_image::icc::output_icc_for(src_icc, gray));
                            shinscan_image::save_tiff_streamed_icc(file, dst_w, dst_h, dpi, false, gray, icc, |sink| {
                                shinscan_image::stream_export_rgb16_bands(
                                    base,
                                    p.crop,
                                    &p.tone,
                                    dst_w,
                                    dst_h,
                                    shinscan_image::ResampleMethod::Lanczos3AntiRing,
                                    &p.redactions,
                                    gray,
                                    cancel,
                                    sink,
                                )
                            })?;
                        }
                        ExportEncoding::Bw1 => {
                            return Err("1-bit packed TIFF is not enabled in this release".into());
                        }
                    },
                    ExportFormat::Jpeg => match opts.encoding {
                        ExportEncoding::MatchPage | ExportEncoding::Rgb8 | ExportEncoding::Gray8 => {
                            let gray = opts.encoding == ExportEncoding::Gray8;
                            let icc = Some(shinscan_image::icc::output_icc_for(src_icc, gray));
                            shinscan_image::save_jpeg_streamed_icc(file, dst_w, dst_h, dpi, opts.jpeg_quality, gray, icc, |sink| {
                                shinscan_image::stream_export_rgb16_bands(
                                    base,
                                    p.crop,
                                    &p.tone,
                                    dst_w,
                                    dst_h,
                                    shinscan_image::ResampleMethod::Lanczos3AntiRing,
                                    &p.redactions,
                                    gray,
                                    cancel,
                                    sink,
                                )
                            })?;
                        }
                        ExportEncoding::Rgb16 | ExportEncoding::Gray16 | ExportEncoding::Bw1 => {
                            return Err("JPEG supports only 8-bit RGB or Gray".into());
                        }
                    },
                    ExportFormat::Pdf => unreachable!(),
                }
            }
        }
        Ok::<_, String>(())
    })?;
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("Export cancelled.".into());
    }
    for (n, (stage, dest)) in staged.into_iter().zip(&planned_files).enumerate() {
        stage.publish(dest, replace).map_err(|e| format!("Published {n} of {} files. {e}", planned_files.len()))?;
    }
    Ok(planned_files)
}

/// Pure in-memory preview of `pattern` (first sequence number, zero filesystem I/O) used
/// while [`compute_next_stem`] scans the folder off the UI thread.
pub fn preview_stem_pattern(pattern: &str) -> String {
    let pattern = if pattern.trim().is_empty() { "scan####" } else { pattern.trim() };
    match (pattern.find('#'), pattern.rfind('#')) {
        (Some(a), Some(b)) => {
            let width = b - a + 1;
            format!("{}{:0width$}{}", &pattern[..a], 1u64, &pattern[b + 1..])
        }
        _ => pattern.to_owned(),
    }
}

/// Computes [`next_stem`] on a worker thread and posts [`Event::NextStem`], keeping `view()` free
/// of synchronous `read_dir` calls.
pub fn compute_next_stem(folder: PathBuf, pattern: String, seq: u64) {
    std::thread::spawn(move || {
        let stem = next_stem(&folder, &pattern);
        send(Event::NextStem { seq, stem });
    });
}

/// The next unused stem: a run of `#` becomes a zero-padded counter (`scan####` → `scan0001`)
/// that goes on after the highest number there, so newer files never sort before older ones;
/// without one, `-2`, `-3`… are appended. A stem is taken when any file of that scan exists
/// (`stem.*` or `stem-*`).
pub fn next_stem(folder: &Path, pattern: &str) -> String {
    let pattern = if pattern.trim().is_empty() { "scan####" } else { pattern.trim() };
    let names: Vec<String> = std::fs::read_dir(folder).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    let taken = |stem: &str| names.iter().any(|n| n.strip_prefix(stem).is_some_and(|rest| rest.starts_with('.') || rest.starts_with('-')));
    match (pattern.find('#'), pattern.rfind('#')) {
        (Some(a), Some(b)) => {
            let width = b - a + 1;
            let (before, after) = (&pattern[..a], &pattern[b + 1..]);
            // A much longer number is something else, such as a date.
            let number = |name: &str| {
                let rest = name.strip_prefix(before)?;
                let len = rest.bytes().take_while(u8::is_ascii_digit).count();
                let end = rest[len..].strip_prefix(after)?;
                let ours = len == width || (len == width + 1 && !rest.starts_with('0'));
                (ours && end.starts_with(['.', '-'])).then(|| rest[..len].parse::<u64>().ok()).flatten()
            };
            let next = names.iter().filter_map(|n| number(n)).max().unwrap_or(0) + 1;
            (next..).map(|n| format!("{before}{n:0width$}{after}")).find(|s| !taken(s)).unwrap()
        }
        _ if !taken(pattern) => pattern.to_owned(),
        _ => (2..).map(|n| format!("{pattern}-{n}")).find(|s| !taken(s)).unwrap(),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn preflight_protects_siblings_other_sources_archives_and_typed_extensions() {
        use super::{ExportPage, ExportPolicy, StagedFile, write_export_protected};
        use std::{fs, sync::atomic::AtomicBool};
        let dir = std::env::temp_dir().join(format!("shinscan-policy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let image = Arc::new(Image16 { width: 3, height: 2, data: vec![12336; 24], srgb: true });
        let page = || ExportPage {
            source: super::ExportSource::Ready(crate::packed(&image)), crop: None, tone: Default::default(), dpi_x: 300., dpi_y: 300.,
            blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: None,
        };
        let opts = shinscan_image::ExportOptions { format: shinscan_image::ExportFormat::Png, ..Default::default() };
        let pages = [page(), page()];
        let run = |n, name: &str, protected| {
            let path = dir.join(name);
            let policy = ExportPolicy { protected, confirmed: Some(path.clone()), ..Default::default() };
            write_export_protected(&pages[..n], &path, opts, &[], &AtomicBool::new(false), &policy)
        };
        let second = dir.join("batch-2.png");
        fs::write(&second, b"sentinel").unwrap();
        assert!(run(2, "batch.png", vec![]).is_err());
        assert!(!dir.join("batch-1.png").exists());
        assert!(run(1, "batch-2.png", vec![second.clone()]).is_err());
        assert!(run(1, "batch-2.jpg", vec![]).is_err());
        assert!(run(1, "batch-2", vec![]).is_err());
        let stage = StagedFile::new(&second).unwrap();
        assert!(stage.publish(&second, false).is_err());
        assert_eq!(fs::read(&second).unwrap(), b"sentinel");
        fs::write(dir.join("captures.json"), b"[]").unwrap();
        let archived = dir.join("scan-original.png");
        fs::write(&archived, b"master").unwrap();
        assert!(run(1, "scan-original.png", vec![]).is_err());
        assert_eq!(fs::read(archived).unwrap(), b"master");
        assert_eq!(run(1, "batch-2.png", vec![]).unwrap(), [second.clone()]);
        assert!(fs::read(&second).unwrap().starts_with(b"\x89PNG"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pdf_holds_all_pages_or_each_page_gets_its_own() {
        use super::{ExportPage, ExportPolicy, write_export_protected};
        use std::{fs, sync::atomic::AtomicBool};
        let dir = std::env::temp_dir().join(format!("shinscan-separate-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Three pages of different widths, so that each can be told by its size.
        let pages: Vec<ExportPage> = [30u32, 60, 90].iter().map(|&w| ExportPage {
            source: super::ExportSource::Ready(crate::packed(&Image16 { width: w, height: 20, data: vec![12336; w as usize * 80], srgb: true })),
            crop: None, tone: Default::default(), dpi_x: 72., dpi_y: 72.,
            blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: None,
        }).collect();
        let export = |pages: &[ExportPage], name: &str, separate: bool| {
            let opts = shinscan_image::ExportOptions { separate, ..Default::default() };
            write_export_protected(pages, &dir.join(name), opts, &[], &AtomicBool::new(false), &ExportPolicy::default())
        };
        let widths = |path: &std::path::Path| -> Vec<u32> {
            let text = String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned();
            text.split("/MediaBox").skip(1).map(|t| t.trim_start_matches([' ', '[']).split_whitespace().nth(2).unwrap().trim_end_matches(']').parse::<f32>().unwrap().round() as u32).collect()
        };
        let one = export(&pages, "all.pdf", false).unwrap();
        assert_eq!((one.len(), widths(&one[0])), (1, vec![30, 60, 90]));
        let each = export(&pages, "each.pdf", true).unwrap();
        assert_eq!(each, ["each-1.pdf", "each-2.pdf", "each-3.pdf"].map(|n| dir.join(n)));
        assert_eq!(each.iter().map(|p| widths(p)).collect::<Vec<_>>(), [[30], [60], [90]]);
        // The JPEG quality chosen counts, and only for a PDF with JPEG images.
        let mut seed = 1u32;
        let noise = Image16 { width: 300, height: 200, srgb: true, data: (0..240_000).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 16) as u16
        }).collect() };
        let noisy = [ExportPage {
            source: super::ExportSource::Ready(crate::packed(&noise)),
            crop: None, tone: Default::default(), dpi_x: 72., dpi_y: 72.,
            blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: None,
        }];
        let size = |name: &str, pdf_jpeg: bool, jpeg_quality: u8| {
            let opts = shinscan_image::ExportOptions { pdf_jpeg, jpeg_quality, ..Default::default() };
            let files = write_export_protected(&noisy, &dir.join(name), opts, &[], &AtomicBool::new(false), &ExportPolicy::default()).unwrap();
            fs::metadata(&files[0]).unwrap().len()
        };
        let (low, high) = (size("low.pdf", true, 50), size("high.pdf", true, 75));
        let plain = size("plain.pdf", false, 50);
        assert!(low * 5 < high * 4 && high < plain, "{low}, {high} and {plain} bytes");
        assert_eq!(plain, size("plain-too.pdf", false, 95));
        // A single page needs no number.
        assert_eq!(export(&pages[..1], "single.pdf", true).unwrap(), [dir.join("single.pdf")]);
        // One name that is taken stops them all.
        fs::write(dir.join("again-2.pdf"), b"mine").unwrap();
        assert!(export(&pages, "again.pdf", true).is_err());
        assert!(!dir.join("again-1.pdf").exists() && fs::read(dir.join("again-2.pdf")).unwrap() == b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_index_is_preserved_and_no_unindexed_master_is_created() {
        let dir = std::env::temp_dir().join(format!("shinscan-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = super::SavePlan { folder: dir.clone(), originals_folder: dir.clone(), session_id: String::new(), pattern: "scan##".into() };
        let img = Image16 { width: 2, height: 2, data: vec![65535; 16], srgb: true };
        let meta = shinscan_image::SourceFacts::assumed(8, shinscan_image::SourceColorModel::Gray);
        let index = dir.join("captures.json");
        std::fs::write(&index, b"[truncated").unwrap();
        assert!(super::write_original_verified(7, &img, &meta, &plan).unwrap_err().contains("captures.json"));
        assert_eq!(std::fs::read(index).unwrap(), b"[truncated");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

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
        let page = super::ExportPage {
            source: super::ExportSource::Ready(crate::packed(&img)),
            crop: Some([0.25, 0.1, 0.75, 0.9]),
            tone: shinscan_image::Tone::default(),
            dpi_x: 300.0,
            dpi_y: 300.0,
            blended_sheet_mm: None,
            sheet: None,
            redactions: Vec::new(),
            parts: Vec::new(),
            source_path: None,
        };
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
        let page = crate::wide(&out.pages.remove(0));
        let data = page.data.iter().map(|&v| (v / 257) * 257).collect();
        let original = shinscan_image::Image16 { data, srgb: true, ..page };
        let dir = std::env::temp_dir().join(format!("shinscan-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let orig_dir = dir.join("Originals");
        let plan = super::SavePlan {
            folder: dir.clone(),
            originals_folder: orig_dir.clone(),
            session_id: "test-session".into(),
            pattern: "doc##".into(),
        };
        let meta = shinscan_image::SourceFacts::confirmed(300.0, 8, shinscan_image::SourceColorModel::Rgb, "Test scanner");
        let receipt = super::write_original_verified(1, &original, &meta, &plan).unwrap();
        let path = receipt.path;
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), "doc01-original.png");
        assert!(path.starts_with(&orig_dir), "originals must live under dedicated Originals folder");
        assert!(orig_dir.join("test-session").join("captures.json").is_file(), "session captures.json index must be written");
        // Lossless: reading it back gives the same samples.
        let (back, back_meta) = shinscan_devices::decode_with_meta(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back.data, original.data);
        assert!((back_meta.dpi() - 300.0).abs() < 0.5);
        // Exports of a two-page document live in the export folder and never touch the original.
        let tone = shinscan_image::Tone { invert: false, ..Default::default() };
        let mut copy = original.clone();
        shinscan_image::clean_document(&mut copy);
        let pages = || vec![
            super::ExportPage { source: super::ExportSource::Ready(crate::packed(&copy)), crop: None, tone, dpi_x: 150.0, dpi_y: 150.0, blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: Some(path.clone()) },
            super::ExportPage { source: super::ExportSource::Ready(crate::packed(&original)), crop: None, tone, dpi_x: 150.0, dpi_y: 150.0, blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: Some(path.clone()) },
        ];
        let stem = super::next_stem(&dir, "doc##");
        let pdf = super::write_export(&pages(), &dir.join(format!("{stem}.pdf")), 0, &[]).unwrap();
        let bytes = std::fs::read(&pdf[0]).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("/Count 2"), "one PDF with both pages");
        let pngs = super::write_export(&pages(), &dir.join(format!("{stem}.png")), 2, &[]).unwrap();
        assert_eq!(pngs.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(), ["doc01-1.png", "doc01-2.png"]);
        assert_eq!(shinscan_devices::decode(&std::fs::read(&pngs[1]).unwrap()).unwrap().data, original.data, "untouched page exports exactly");
        assert_eq!(super::next_stem(&dir, "doc##"), "doc02", "doc01 is taken in export folder");
        assert_eq!(shinscan_devices::decode(&std::fs::read(&path).unwrap()).unwrap().data, original.data);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancelled_streaming_pdf_leaves_previous_file_intact() {
        let dir = std::env::temp_dir().join(format!("shinscan-cancel-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("existing.pdf");
        std::fs::write(&pdf_path, b"PREVIOUS-VALID-PDF").unwrap();

        let img = Arc::new(Image16 { width: 16, height: 16, data: vec![50_000; 16 * 16 * 4], srgb: true });
        let page = super::ExportPage { source: super::ExportSource::Ready(crate::packed(&img)), crop: None, tone: shinscan_image::Tone { invert: false, ..Default::default() }, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: None };
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let err = super::write_export_with_options(&[page], &pdf_path, shinscan_image::ExportOptions::default(), &[], &cancel).unwrap_err();
        assert!(err.contains("cancelled"));
        assert_eq!(std::fs::read(&pdf_path).unwrap(), b"PREVIOUS-VALID-PDF", "cancelled export must leave prior file untouched");
        // No leftover staging temp files in directory.
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(entries, vec!["existing.pdf"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_card_is_recognized_cut_turned_and_split_from_another() {
        use crate::identify::Kind;
        let dpi = 200.0;
        let glass = |two| shinscan_image::synthetic_cards(1700, 2338, dpi, two);
        let size = ((85.6f32 / 25.4 * dpi).round() as u32, (53.98f32 / 25.4 * dpi).round() as u32);
        let (_, seen) = super::render_page(&glass(false), None, None, 0, dpi);
        assert_eq!(seen.suggested_kind, Some(Kind::Id));
        let opts = shinscan_image::PageOptions { profile: shinscan_image::ItemProfile::Card, crop: true, straighten: true, upright: true, paper: Some((210., 297.)), sheet_mode: shinscan_image::SheetMode::Embed, ..Default::default() };
        let (page, result) = super::render_page(&glass(false), None, Some(opts), 0, dpi);
        // It lay on its side: the stripe belongs along the top.
        assert_eq!((page.size(), result.upright, result.matched_profile), (size, 3, Some(true)));
        let at = |x: u32, y: u32| page.data[((y * page.width + x) * 4) as usize] / 257;
        assert!(at(size.0 / 2, size.1 / 5) < 60 && at(size.0 / 2, size.1 - 10) > 200);
        assert_eq!([at(0, 0), at(size.0 - 1, size.1 - 1)], [255, 255], "round corners");
        assert!(matches!(result.placed, Some(shinscan_image::Placement::Placed { .. })));

        // Two on the glass are not one card; each is cut the same way as a part of the scan.
        let both = glass(true);
        let seen = super::render_page(&both, None, None, 0, dpi).1;
        assert_ne!(seen.suggested_kind, Some(Kind::Id));
        assert_eq!(seen.apart.len(), 2);
        for card in shinscan_image::find_cards(&both, dpi) {
            let part = shinscan_image::PageOptions { crop: false, straighten: false, ..opts };
            let (page, _) = super::render_page(&both, Some(card.item), Some(part), 0, dpi);
            assert_eq!(page.size(), size);
            assert_eq!(page.data[0], u16::MAX);
        }
        // A page of print stays what it was.
        let print = shinscan_image::synthetic_print(1700, 2338);
        let seen = super::render_page(&print, None, None, 0, dpi).1;
        assert!(seen.suggested_kind != Some(Kind::Id) && seen.apart.is_empty());
    }

    /// Measured on a real passport: the booklet lifts the lid, so the lid is gray and the edge
    /// of the glass dark.
    #[test]
    fn a_closed_passport_is_recognized_under_a_lifted_lid_and_a_photo_stays_a_photo() {
        use crate::identify::Kind;
        let mm = 200.0 / 25.4;
        let glass = |w_mm: f32, h_mm: f32, tilt: f32| {
            let mut img = Image16 { width: 1700, height: 2338, data: vec![65535; 1700 * 2338 * 4], srgb: true };
            let (s, c) = tilt.to_radians().sin_cos();
            for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
                let (col, row) = (i % 1700, i / 1700);
                let edge = (col as f32 / mm).min((2338 - row) as f32 / mm);
                // Softer and wider at the right, most where the item lies.
                let far = (1699 - col) as f32 / mm + (row as f32 / mm - 110.0).abs() / 12.0;
                let (x, y) = (col as f32 + 0.5 - 830.0, row as f32 + 0.5 - 950.0);
                let (u, v) = ((x * c + y * s).abs() / mm, (y * c - x * s).abs() / mm);
                let noise = ((i * 7919) % 5) as u16;
                let color = if u < w_mm / 2.0 && v < h_mm / 2.0 {
                    if u < 18.0 && v < 14.0 && (u + v) % 5.0 < 1.5 { [190, 160, 90] } else { [90 + noise, 42, 62] }
                } else {
                    [if edge < 1.5 { 30 + (edge * 60.0) as u16 } else { 225 + (row / 90) as u16 + noise - (45.0 * (1.0 - far / 9.0).clamp(0.0, 1.0)) as u16 }; 3]
                };
                p[..3].copy_from_slice(&color.map(|v| v * 257));
            }
            img
        };
        for (w, h, tilt, kind) in [
            (87.0, 126.2, 0.1, Kind::Passport), (126.2, 87.0, 3.0, Kind::Passport), (125.0, 88.0, 0.0, Kind::Passport),
            (88.9, 127.0, 0.0, Kind::Photo), (100.0, 150.0, 2.0, Kind::Photo),
        ] {
            let img = glass(w, h, tilt);
            let (_, seen) = super::render_page(&img, None, None, 0, 200.0);
            assert_eq!(seen.suggested_kind, Some(kind), "{w} × {h} mm, tilt {tilt}: {:?}", seen.detected_rect);
            let opts = shinscan_image::PageOptions { profile: kind.profile(), crop: true, straighten: true, ..Default::default() };
            let (page, seen) = super::render_page(&img, None, Some(opts), 0, 200.0);
            assert_eq!(seen.suggested_kind, Some(kind), "the same once it is cut");
            assert!((page.width as f32 / mm - w).abs() < 0.8 && (page.height as f32 / mm - h).abs() < 0.8, "{:?}", page.size());
        }
    }

    /// Laid out as measured on a real glass: an open passport close to the edge under a lifted
    /// lid, a white slip on the white lid, and two cards lying a little askew.
    #[test]
    fn a_passport_a_slip_and_two_cards_come_apart_and_a_page_stays_whole() {
        use crate::identify::Kind;
        const DPI: f32 = 200.0;
        let mm = DPI / 25.4;
        type Paint = fn(f32, f32) -> Option<[u16; 3]>;
        // Center, size, tilt, corner radius (mm), and the print at a place from the center.
        type Thing = ([f32; 2], [f32; 2], f32, f32, Paint);
        /// 0–1, the same for every place within one cell.
        fn any(u: f32, v: f32, cell: [f32; 2]) -> f32 {
            let (a, b) = ((u / cell[0]).floor() as i32, (v / cell[1]).floor() as i32);
            ((a.wrapping_mul(73_856_093) ^ b.wrapping_mul(19_349_663)).wrapping_mul(83_492_791) as u32 >> 16) as f32 / 65535.0
        }
        let booklet: Paint = |u, v| Some(if v.abs() < 0.4 { [150, 150, 145] } else {
            let wave = (any(u, v, [0.4, 0.4]) * 30.0 - 15.0) as i32;
            [(212 + wave) as u16, (206 + wave) as u16, 196]
        });
        // With a ruled line across, close to where its print ends.
        let slip: Paint = |u, v| Some(if u.abs() < 26.5 && (v - 46.0).abs() < 0.4 { [60; 3] } else if u.abs() < 21.0 && v.abs() < 48.0 && v.rem_euclid(4.0) < 2.0 && any(u, v, [1.5, 4.0]) > 0.4 { [70; 3] } else { [253; 3] });
        let card: Paint = |u, v| Some([(120.0 + 40.0 * (u * 0.9).sin()) as u16, (130.0 + 30.0 * (v * 1.1).sin()) as u16, 170]);
        let photo: Paint = |u, v| Some([(150.0 + 70.0 * (u * 0.8).sin()) as u16, (120.0 + 60.0 * (v * 0.6).sin()) as u16, 90]);
        // Print alone: the paper around it is the page's.
        let text: Paint = |u, v| (v.rem_euclid(5.0) < 2.2 && any(u, v, [1.7, 5.0]) > 0.3).then_some([50; 3]);
        // `page`: everything is printed on one white sheet that fills the glass.
        let glass = |things: &[Thing], page: bool| {
            let mut img = Image16 { width: 1700, height: 2338, data: vec![65535; 1700 * 2338 * 4], srgb: true };
            for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
                let (x, y) = (((i % 1700) as f32 + 0.5) / mm, ((i / 1700) as f32 + 0.5) / mm);
                // The dark end of the glass, then shadows next to whatever lies there.
                let edge = x.min(y).min(215.9 - x).min(296.9 - y);
                let mut lid = 249.0 - if page { 0.0 } else { (190.0 - 70.0 * edge).max(0.0) };
                let mut on = None;
                for &([cx, cy], [w, h], tilt, radius, paint) in things {
                    let (s, c) = tilt.to_radians().sin_cos();
                    let (u, v) = ((x - cx) * c + (y - cy) * s, (y - cy) * c - (x - cx) * s);
                    let (a, b) = (u.abs() - w / 2.0 + radius, v.abs() - h / 2.0 + radius);
                    let out = a.max(0.0).hypot(b.max(0.0)) + a.max(b).min(0.0) - radius;
                    if out <= 0.0 {
                        on = on.or(paint(u, v));
                    } else if !page {
                        lid -= 32.0 * (-out / 3.0).exp();
                    }
                }
                let color = on.unwrap_or([if page { 253 } else { lid.max(12.0) as u16 }; 3]);
                p[..3].copy_from_slice(&color.map(|v| v * 257));
            }
            img
        };
        let first = |img: &Image16| super::render_page(img, None, None, 0, DPI).1;
        let four: [Thing; 4] = [
            ([67.5, 105.5], [125.0, 177.0], 0.2, 0.0, booklet), ([173.8, 95.4], [56.5, 117.0], 0.0, 0.0, slip),
            ([59.0, 228.0], [85.6, 53.98], 1.0, 3.18, card), ([156.0, 229.0], [85.6, 53.98], 1.1, 3.18, card),
        ];
        let all = glass(&four, false);
        let seen = first(&all).apart;
        assert_eq!(seen.iter().map(|t| t.1).collect::<Vec<_>>(), [Kind::Passport, Kind::Receipt, Kind::Id, Kind::Id], "{seen:?}");
        for ((it, kind), (at, size, tilt, ..)) in seen.iter().zip(four) {
            let off = (0..2).map(|k| (it.size[k] / mm - size[k]).abs().max((it.center[k] / mm - at[k]).abs())).fold(0.0, f32::max);
            assert!(off < 0.8 && (it.angle_deg - tilt).abs() < 0.3, "{kind:?} {it:?}");
        }
        // A loose box around the slip ends at the slip, and not at the line printed across it.
        let [l, t, r, b] = [143.0, 35.5, 206.5, 158.0].map(|v| v * mm);
        let own = shinscan_image::thing_in(&all, DPI, [l, t, r, b]);
        assert!(own.sure && (own.item.size[1] / mm - 117.0).abs() < 0.8, "{own:?}");

        // The same things printed on a page are left as they are.
        let words: Thing = ([105.0, 150.0], [170.0, 230.0], 0.0, 0.0, text);
        for (what, things, page) in [
            ("a copy of them on one sheet", &[four[0], four[1], ([105.0, 270.0], [150.0, 30.0], 0.0, 0.0, text)][..], true),
            ("a letter with two pictures", &[([60.0, 60.0], [80.0, 60.0], 0.0, 0.0, photo), ([150.0, 200.0], [60.0, 90.0], 0.0, 0.0, photo), words], true),
        ] {
            assert!(first(&glass(things, page)).apart.is_empty(), "{what}");
        }
        // Something unknown beside them is shown too, without a type, and never left out.
        for (things, kinds) in [
            (&[([110.0, 90.0], [150.0, 110.0], 0.0, 0.0, (|_, _| Some([60, 66, 90])) as Paint), four[2], four[3]][..], &[Kind::Raw, Kind::Id, Kind::Id][..]),
            (&[four[0], ([170.0, 100.0], [70.0, 100.0], 0.0, 0.0, photo)], &[Kind::Passport, Kind::Raw]),
        ] {
            let seen = first(&glass(things, false)).apart;
            assert_eq!(seen.iter().map(|t| t.1).collect::<Vec<_>>(), kinds, "{seen:?}");
        }
        // As large as an open passport, but no fold, or no light pages.
        for paint in [photo, |u, v| Some([(215.0 + 12.0 * (u * 1.9).sin()) as u16, (205.0 + 12.0 * (v * 2.1).sin()) as u16, 200])] {
            let seen = first(&glass(&[([90.0, 120.0], [126.0, 177.0], 0.0, 0.0, paint)], false));
            assert_ne!(seen.suggested_kind, Some(Kind::Passport));
        }
        assert_eq!(first(&glass(&[([90.0, 120.0], [125.0, 177.0], 0.0, 0.0, booklet)], false)).suggested_kind, Some(Kind::Passport));
    }

    #[test]
    fn a_lone_photo_is_cropped_and_a_page_typed_as_photo_is_not() {
        use shinscan_image::{ItemProfile, PageOptions};
        let mm = 200.0 / 25.4;
        // 150 × 100 mm, turned 3°, on a light lid.
        let mut glass = Image16 { width: 1700, height: 2338, data: vec![60_000; 1700 * 2338 * 4], srgb: true };
        let (s, c) = 3f32.to_radians().sin_cos();
        for (i, p) in glass.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % 1700) as f32 + 0.5 - 800.0, (i / 1700) as f32 + 0.5 - 900.0);
            let (u, v) = (x * c + y * s, y * c - x * s);
            if u.abs() < 75.0 * mm && v.abs() < 50.0 * mm {
                p[..3].copy_from_slice(&[50_000 - (v + 400.0) as u16 * 30, 30_000, 20_000 + (u + 600.0) as u16 * 10]);
            }
        }
        let photo = |straighten| PageOptions { profile: ItemProfile::Photo, crop: true, straighten, ..Default::default() };
        let near = |(w, h): (u32, u32), want: (f32, f32)| (w as f32 / mm - want.0).abs() < 1.0 && (h as f32 / mm - want.1).abs() < 1.0;
        let (page, result) = super::render_page(&glass, None, Some(photo(true)), 0, 200.0);
        assert!(near(page.size(), (150.0, 100.0)) && result.matched_profile == Some(true), "{:?}", page.size());
        // No lid along any side.
        let lid = |x: u32, y: u32| page.data[((y * page.width + x) * 4 + 1) as usize] > 45_000;
        let (w, h) = page.size();
        assert!((0..w).all(|x| !lid(x, 1) && !lid(x, h - 2)) && (0..h).all(|y| !lid(1, y) && !lid(w - 2, y)));
        // Left as it lies, it is cut around its corners.
        let (page, _) = super::render_page(&glass, None, Some(photo(false)), 0, 200.0);
        assert!(near(page.size(), (155.0, 107.7)), "{:?}", page.size());
        // As a postcard, which has a size.
        let (page, _) = super::render_page(&glass, None, Some(PageOptions { profile: ItemProfile::Fixed(1000, 1500), ..photo(true) }), 0, 200.0);
        assert!(near(page.size(), (150.0, 100.0)), "{:?}", page.size());

        // A page of print keeps everything, whichever of the two types it has.
        let print = shinscan_image::synthetic_print(1700, 2338);
        let (page, result) = super::render_page(&print, None, Some(photo(true)), 0, 200.0);
        let (plain, _) = super::render_page(&print, None, Some(PageOptions { profile: ItemProfile::Automatic, ..photo(true) }), 0, 200.0);
        assert_eq!((page.size(), page.data == plain.data, result.matched_profile), (plain.size(), true, None));
    }

    /// Optional local regression with a single 300 dpi flatbed receipt. No copies written.
    #[test]
    fn real_receipt_placement() {
        let Some(path) = std::env::var_os("SHINSCAN_RECEIPT") else { return };
        let img = shinscan_devices::decode(&std::fs::read(path).unwrap()).unwrap();
        let opts = shinscan_image::PageOptions {
            profile: shinscan_image::ItemProfile::Receipt, straighten: true, crop: true, color: shinscan_image::OutputColor::Gray,
            clean: true, despeckle: true, upright: true, ..Default::default()
        };
        let (receipt, result) = super::render_page(&img, None, Some(opts), 0, 300.0);
        eprintln!("Receipt {:?} {:?}", result.fit, receipt.size());
        assert_eq!(result.matched_profile, Some(true));
        assert!(receipt.data.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]));
        // Blended sheet mode bakes the receipt into a 2480 × 3508 A4 raster.
        let automatic = shinscan_image::PageOptions {
            straighten: true, crop: true, upright: true, paper: Some((210., 297.)),
            sheet_mode: shinscan_image::SheetMode::Blend, ..Default::default()
        };
        let (sheet, automatic_result) = super::render_page(&img, None, Some(automatic), 0, 300.0);
        let residual = shinscan_image::find_page_with(&sheet, automatic).measured_deg;
        eprintln!("Automatic {:?}, residual {residual:.2}", automatic_result.fit);
        assert_eq!(sheet.size(), (2480, 3508));
        assert_eq!(automatic_result.fit, result.fit);
        assert!(residual.abs() < 0.2);
        let framed = shinscan_image::PageOptions { paper: Some((210., 297.)), sheet_mode: shinscan_image::SheetMode::Blend, ..opts };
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

    /// A real scan through the pipeline: `SHINSCAN_PAGE=file.png cargo test -p shinscan -- --ignored --nocapture real_page`.
    #[test]
    #[ignore = "prints a report on a scan of your own"]
    fn real_page_report() {
        let Some(path) = std::env::var_os("SHINSCAN_PAGE") else { return };
        let bytes = std::fs::read(&path).unwrap();
        let img = shinscan_devices::decode(&bytes).unwrap();
        let opts = shinscan_image::PageOptions { straighten: false, crop: true, paper: Some((210.0, 297.0)), stains: false, despeckle: true, clean: true, center: false, fed: true, upright: true, ..Default::default() };
        let mut trimmed = super::Working::Scan(crate::packed(&img));
        super::trim_padding(&mut trimmed, 3508);
        let trimmed = trimmed.finish();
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
    /// exports one PDF: `SHINSCAN_RERENDER=dir cargo test -p shinscan -- --ignored --nocapture rerender`.
    #[test]
    #[ignore = "prints a report on scans of your own"]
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
            pages.push(super::ExportPage { source: super::ExportSource::Ready(crate::packed(&img.pop().unwrap())), crop: None, tone: shinscan_image::Tone { invert: false, ..Default::default() }, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: Vec::new(), parts: Vec::new(), source_path: None });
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
        let height = |page: Image16| {
            let [scan, full] = [super::Working::Scan(crate::packed(&page)), super::Working::Full(page)].map(|mut p| {
                super::trim_padding(&mut p, 100);
                p.px().height
            });
            assert_eq!(scan, full);
            full
        };
        assert_eq!(height(page(140, Some(10))), 100, "blank rows past the paper go");
        assert_eq!(height(page(140, Some(120))), 121, "a mark past the paper stays");
        assert_eq!(height(page(90, None)), 90);
    }

    #[test]
    fn overlapped_export_writes_the_same_file_within_the_budget() {
        use super::{ExportPage, ExportPolicy, ExportSource, write_export_protected};
        use std::sync::atomic::AtomicBool;
        let dir = std::env::temp_dir().join(format!("shinscan-overlap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (240u32, 330u32);
        // Pages that differ, so one in the wrong place shows.
        let pages: Vec<ExportPage> = (0..4u32)
            .map(|n| {
                let mut rgb = vec![60_000u16; (w * h * 3) as usize];
                for (i, p) in rgb.chunks_exact_mut(3).enumerate() {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    if (40..200).contains(&x) && (60..60 + 40 * (n + 1)).contains(&y) && y / 6 % 2 == 0 {
                        p.fill(4_000);
                    }
                }
                let path = dir.join(format!("scan-{n}.tif"));
                shinscan_image::save_tiff16(&path, w, h, &rgb).unwrap();
                ExportPage {
                    source: ExportSource::Deferred {
                        resident: None,
                        backing: crate::capture::BackingState::OpenedFile { path: path.clone(), bytes: 0, page_index: None },
                        size: (w, h),
                        srgb: true,
                        region: None,
                        opts: Some(shinscan_image::PageOptions { clean: true, despeckle: true, ..Default::default() }),
                        turns: super::Turns { found: Some(0), own: (n % 4) as u8 },
                        dpi: 100.0,
                        axes: (100.0, 100.0),
                        fed_trim_mm: None,
                        marks: Vec::new(),
                        invert: false,
                    },
                    crop: None,
                    tone: shinscan_image::Tone { invert: false, srgb_input: true, ..Default::default() },
                    dpi_x: 100.0,
                    dpi_y: 100.0,
                    blended_sheet_mm: None,
                    sheet: None,
                    redactions: Vec::new(),
                    parts: Vec::new(),
                    source_path: Some(path),
                }
            })
            .collect();
        let one = (w * h * 24) as u64;
        let export = |name: &str, limit: Option<u64>| {
            let memory = limit.map(crate::memory::CpuBudget::new);
            let policy = ExportPolicy { memory: memory.clone(), ..Default::default() };
            let file = write_export_protected(&pages, &dir.join(name), Default::default(), &[], &AtomicBool::new(false), &policy).unwrap().remove(0);
            let (most, left) = memory.map_or((0, 0), |m| (m.snapshot().hwm_bytes, m.used_bytes()));
            assert_eq!(left, 0, "all of it is given back");
            (std::fs::read(file).unwrap(), most)
        };
        let (plain, _) = export("plain.pdf", None);
        let (tight, most) = export("tight.pdf", Some(one - 1));
        assert_eq!(most, 0, "no room, no overlap");
        assert!(tight == plain);
        let (roomy, most) = export("roomy.pdf", Some(one * 10));
        assert!((one..=one * 2).contains(&most), "one page ahead, not more: {most}");
        assert!(roomy == plain);
        // A page that can't be read fails the export, ahead of its turn or not.
        std::fs::remove_file(pages[2].source_path.as_ref().unwrap()).unwrap();
        for limit in [1, one * 10] {
            let policy = ExportPolicy { memory: Some(crate::memory::CpuBudget::new(limit)), ..Default::default() };
            let dest = dir.join("missing.pdf");
            assert!(write_export_protected(&pages, &dest, Default::default(), &[], &AtomicBool::new(false), &policy).is_err());
            assert!(!dest.exists(), "nothing half-written stays");
        }
        std::fs::remove_dir_all(&dir).unwrap();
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
    fn originals_are_filed_under_a_plain_date_and_time() {
        let id = super::new_session_id();
        assert_eq!(id.len(), "2026-12-22 09.37.23".len(), "{id}");
        assert!(id.chars().all(|c| c.is_ascii_digit() || "-. ".contains(c)), "one folder with a name Windows allows: {id}");
        assert_eq!(id.matches('-').count() + id.matches('.').count() + id.matches(' ').count(), 5, "{id}");
    }

    #[test]
    fn numbers_files() {
        let dir = std::env::temp_dir().join(format!("shinscan-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan0001");
        std::fs::write(dir.join("scan0001-original.png"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan0002");
        // After the highest number, whatever is missing before it.
        std::fs::write(dir.join("scan0060.pdf"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan0061");
        // Names that only look alike don't count.
        for other in ["scan20261222.pdf", "scan0099b.pdf", "myscan0098.pdf", "scan97.pdf", "scan-0096.pdf"] {
            std::fs::write(dir.join(other), b"").unwrap();
        }
        assert_eq!(super::next_stem(&dir, "scan####"), "scan0061");
        std::fs::write(dir.join("scan9999-p2.pdf"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan10000");
        std::fs::write(dir.join("scan10000.pdf"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "scan####"), "scan10001");
        assert_eq!(super::next_stem(&dir, "#-bill"), "1-bill");
        std::fs::write(dir.join("7-bill.pdf"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "#-bill"), "8-bill");
        assert_eq!(super::next_stem(&dir, "photo"), "photo");
        std::fs::write(dir.join("photo.tif"), b"").unwrap();
        assert_eq!(super::next_stem(&dir, "photo"), "photo-2");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn turned_receipt_lands_upright_on_portrait_a4_in_blend_mode() {
        // A sideways 100×60 mm receipt at 100 dpi (394×236 px) turned 90° clockwise becomes 236×394 px (60×100 mm).
        // When placed on A4 with Blend mode, rotation must happen BEFORE placement so the sheet stays portrait A4.
        let dpi = 100.0;
        let receipt = Image16 { width: 394, height: 236, data: vec![40000; (394 * 236 * 4) as usize], srgb: true };
        let opts = shinscan_image::PageOptions {
            paper: Some((210.0, 297.0)),
            sheet_mode: shinscan_image::SheetMode::Blend,
            sheet_orientation: shinscan_image::SheetOrientation::Auto,
            sheet_align: shinscan_image::SheetAlign::Center,
            ..shinscan_image::PageOptions::default()
        };
        let region = shinscan_image::Item { center: [197.0, 118.0], size: [394.0, 236.0], angle_deg: 0.0 };
        let (out, res) = super::render_page(&receipt, Some(region), Some(opts), 1, dpi);
        let a4_w = (210.0 / 25.4 * dpi).round() as u32;
        let a4_h = (297.0 / 25.4 * dpi).round() as u32;
        assert_eq!((out.width, out.height), (a4_w, a4_h), "turned receipt must sit upright on portrait A4, not rotate A4 into landscape");
        assert!(matches!(res.placed, Some(shinscan_image::Placement::Placed { .. })));
    }

    /// Landscape turns the sheet around what fits on it both ways. A full page keeps its sheet
    /// upright instead of losing it.
    #[test]
    fn a_page_never_loses_its_sheet_to_the_wrong_orientation() {
        let dpi = 100.0;
        let px = |mm: f32| (mm / 25.4 * dpi).round() as u32;
        let printed = |w: f32, h: f32, print: [f32; 4]| {
            let (w, h) = (px(w), px(h));
            let mut img = Image16 { width: w, height: h, data: vec![65_000; (w * h * 4) as usize], srgb: true };
            for y in px(print[1])..px(print[3]) {
                for x in (px(print[0])..px(print[2])).filter(|_| y % 12 < 6) {
                    let o = ((y * w + x) * 4) as usize;
                    img.data[o..o + 3].fill(5_000);
                }
            }
            img
        };
        use shinscan_image::{SheetMode::{Blend, Embed}, SheetOrientation::{Landscape, Portrait}};
        let a4 = (px(210.0), px(297.0));
        let page = printed(216.0, 297.0, [15.0, 15.0, 195.0, 280.0]);
        let wide = printed(297.0, 216.0, [15.0, 15.0, 280.0, 195.0]);
        let receipt = printed(60.0, 100.0, [5.0, 5.0, 55.0, 95.0]);
        for (img, alone, mode, way, size) in [
            (&page, false, Blend, Landscape, a4),
            (&page, false, Blend, Portrait, a4),
            (&wide, false, Blend, Portrait, (a4.1, a4.0)),
            (&receipt, true, Blend, Landscape, (a4.1, a4.0)),
            (&receipt, true, Blend, Portrait, a4),
            (&receipt, true, Embed, Landscape, (receipt.width, receipt.height)),
        ] {
            let opts = shinscan_image::PageOptions { paper: Some((210.0, 297.0)), sheet_mode: mode, sheet_orientation: way, ..Default::default() };
            let (w, h) = (img.width as f32, img.height as f32);
            let region = alone.then_some(shinscan_image::Item { center: [w / 2.0, h / 2.0], size: [w, h], angle_deg: 0.0 });
            let (out, res) = super::render_page(img, region, Some(opts), 0, dpi);
            assert_eq!((out.width, out.height), size, "{mode:?} {way:?} {:?}", res.placed);
            assert!(!matches!(res.placed, Some(shinscan_image::Placement::TooLarge { .. })));
        }
    }

    #[test]
    fn an_item_goes_where_it_is_wanted_and_a_full_page_stays() {
        use shinscan_image::SheetAlign::{Center, TopCenter, TopLeft};
        let dpi = 100.0;
        let px = |mm: f32| (mm / 25.4 * dpi).round() as usize;
        // On a glass a little larger than A4: a small dark item, or a full page of lines.
        let (w, h) = (px(216.0), px(297.0));
        let glass = |b: [f32; 4], gap: usize| {
            let mut img = Image16 { width: w as u32, height: h as u32, data: vec![65_000; w * h * 4], srgb: true };
            for y in (px(b[1])..px(b[3])).filter(|y| y % 12 >= gap) {
                img.data[(y * w + px(b[0])) * 4..(y * w + px(b[2])) * 4].fill(9_000);
            }
            img
        };
        let first_ink = |img: &Image16| {
            let dark = |x: usize, y: usize| img.data[(y * img.width as usize + x) * 4] < 30_000;
            let (w, h) = (img.width as usize, img.height as usize);
            [(0..w).find(|&x| (0..h).any(|y| dark(x, y))).unwrap(), (0..h).find(|&y| (0..w).any(|x| dark(x, y))).unwrap()]
        };
        let at = |img: &Image16, align| {
            let opts = shinscan_image::PageOptions { paper: Some((210.0, 297.0)), sheet_mode: shinscan_image::SheetMode::Blend, sheet_align: align, ..Default::default() };
            first_ink(&super::render_page(img, None, Some(opts), 0, dpi).0)
        };
        let item = glass([100.0, 150.0, 150.0, 210.0], 0);
        let [center, top, left] = [Center, TopCenter, TopLeft].map(|a| at(&item, a));
        // Half pixels round either way.
        assert!(top[0].abs_diff(center[0]) <= 1 && top[1] + px(80.0) < center[1], "{center:?} {top:?}");
        assert!(left[1] == top[1] && left[0] + px(50.0) < center[0], "{center:?} {left:?}");
        let page = glass([15.0, 15.0, 195.0, 280.0], 6);
        assert!([TopCenter, TopLeft].iter().all(|a| at(&page, *a) == at(&page, Center)));
    }

    #[test]
    fn embed_mode_preserves_item_pixel_bounds_inside_a4_sheet() {
        let dpi = 100.0;
        let receipt = Image16 { width: 236, height: 394, data: vec![40000; (236 * 394 * 4) as usize], srgb: true };
        let opts = shinscan_image::PageOptions {
            paper: Some((210.0, 297.0)),
            sheet_mode: shinscan_image::SheetMode::Embed,
            sheet_orientation: shinscan_image::SheetOrientation::Portrait,
            sheet_align: shinscan_image::SheetAlign::Center,
            ..shinscan_image::PageOptions::default()
        };
        let region = shinscan_image::Item { center: [118.0, 197.0], size: [236.0, 394.0], angle_deg: 0.0 };
        let (out, _res) = super::render_page(&receipt, Some(region), Some(opts), 0, dpi);
        assert_eq!(out.width, 236);
        assert_eq!(out.height, 394);
    }

    #[test]
    fn milestone1_600_dpi_export_300_dpi_pdf_and_png_reopen_and_reexport_600_dpi() {
        // Core Milestone 1 acceptance test:
        // A 600 dpi scan exports a physically correct 300 dpi PDF and PNG, both reopen at the
        // exact physical size, and the same untouched original can later re-export at 600 dpi.
        let dir = std::env::temp_dir().join(format!("shinscan-m1-600-300-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1200 × 1800 px at 600 dpi = exact 50.8 × 76.2 mm (2 × 3 inches), with a faint line & colored stamp.
        let (sw, sh) = (1200u32, 1800u32);
        let mut data = vec![65_535u16; (sw * sh * 4) as usize];
        for y in 0..sh as usize {
            for x in 0..sw as usize {
                let o = (y * sw as usize + x) * 4;
                data[o..o + 3].fill(60_000);
                // 2-px dark rule at y=200 and 1-px faint line at y=400.
                if y == 200 || y == 201 {
                    data[o..o + 3].fill(8_000);
                } else if y == 400 {
                    data[o..o + 3].fill(57_000);
                }
                // Small blue stamp in corner (tests exact color preservation under MatchPage).
                if (900..1020).contains(&x) && (1400..1520).contains(&y) {
                    data[o] = 10_000;
                    data[o + 1] = 20_000;
                    data[o + 2] = 55_000;
                }
            }
        }
        let original = Arc::new(Image16 { width: sw, height: sh, data, srgb: true });
        let original_snapshot = original.data.clone();
        let tone = shinscan_image::Tone { invert: false, ..Default::default() };
        let make_page = || super::ExportPage {
            source: super::ExportSource::Ready(crate::packed(&original)),
            crop: None,
            tone,
            dpi_x: 600.0,
            dpi_y: 600.0,
            blended_sheet_mm: None,
            sheet: None,
            redactions: Vec::new(),
            parts: Vec::new(),
            source_path: None,
        };
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // 1. Export at Max(300) as PDF and PNG.
        let pdf300 = dir.join("scan-300.pdf");
        let png300 = dir.join("scan-300.png");
        let opts_pdf300 = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Pdf,
            dpi: shinscan_image::ExportDpi::Max(300),
            encoding: shinscan_image::ExportEncoding::MatchPage,
            ..Default::default()
        };
        let opts_png300 = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Png,
            dpi: shinscan_image::ExportDpi::Max(300),
            encoding: shinscan_image::ExportEncoding::MatchPage,
            ..Default::default()
        };
        super::write_export_with_options(&[make_page()], &pdf300, opts_pdf300, &[], &cancel).unwrap();
        super::write_export_with_options(&[make_page()], &png300, opts_png300, &[], &cancel).unwrap();

        // 2. Verify 300 dpi PNG reopens at exact 600 × 900 px and 300 dpi (50.8 × 76.2 mm).
        let (reopen_png, png_meta) = shinscan_devices::decode_with_meta(&std::fs::read(&png300).unwrap()).unwrap();
        assert_eq!(reopen_png.size(), (600, 900));
        assert!((png_meta.dpi() - 300.0).abs() < 0.5, "got {} dpi", png_meta.dpi());
        assert_eq!(png_meta.color_model, shinscan_image::SourceColorModel::Rgb, "colored stamp must keep RGB");
        let ext = png_meta.extent_mm(reopen_png.width, reopen_png.height);
        assert!((ext.0 - 50.8).abs() < 0.15 && (ext.1 - 76.2).abs() < 0.15, "got {ext:?}");

        // 3. Verify 300 dpi PDF has exact MediaBox (2×3 in = 144×216 pt), embedded 600×900 stream, and reopens cleanly.
        let pdf_bytes = std::fs::read(&pdf300).unwrap();
        let pdf_text = String::from_utf8_lossy(&pdf_bytes);
        assert!(pdf_text.contains("/MediaBox [0 0 144.000 216.000]"), "PDF MediaBox mismatch");
        assert!(pdf_text.contains("/Width 600 /Height 900"), "PDF image grid must be resampled 600×900");
        let mut rendered_pdf = Vec::new();
        crate::pdf::render_pages(pdf_bytes, |_| {}, |_, _, res| rendered_pdf.push(res.unwrap())).unwrap();
        assert_eq!(rendered_pdf.len(), 1);
        let (pdf_img, pdf_meta) = &rendered_pdf[0];
        let pdf_mm = pdf_meta.pdf_page_mm.expect("reopened PDF must carry physical MediaBox mm");
        assert!((pdf_mm.0 - 50.8).abs() < 0.05 && (pdf_mm.1 - 76.2).abs() < 0.05, "reopened PDF mm: {pdf_mm:?}");
        assert_eq!(pdf_img.size(), (600, 900), "reopened 300 dpi PDF renders at 600×900");

        // 4. Re-export the SAME untouched original at Original (600 dpi) -> full 1200 × 1800 px at 600 dpi.
        let png600 = dir.join("scan-600.png");
        let opts_png600 = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Png,
            dpi: shinscan_image::ExportDpi::Original,
            encoding: shinscan_image::ExportEncoding::MatchPage,
            ..Default::default()
        };
        super::write_export_with_options(&[make_page()], &png600, opts_png600, &[], &cancel).unwrap();
        let (reopen600, meta600) = shinscan_devices::decode_with_meta(&std::fs::read(&png600).unwrap()).unwrap();
        assert_eq!(reopen600.size(), (1200, 1800));
        assert!((meta600.dpi() - 600.0).abs() < 0.5);
        assert_eq!(original.data, original_snapshot, "original buffer must remain completely untouched");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mixed_dpi_binder_caps_independently_and_never_upscales() {
        let dir = std::env::temp_dir().join(format!("shinscan-mixed-dpi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tone = shinscan_image::Tone { invert: false, ..Default::default() };
        let make = |w: u32, h: u32, dpi: f32| super::ExportPage {
            source: super::ExportSource::Ready(crate::packed(&Image16 { width: w, height: h, data: vec![50_000; (w * h * 4) as usize], srgb: true })),
            crop: None,
            tone,
            dpi_x: dpi,
            dpi_y: dpi,
            blended_sheet_mm: None,
            sheet: None,
            redactions: Vec::new(),
            parts: Vec::new(),
            source_path: None,
        };
        // 150 dpi (150×150 = 1×1 in), 300 dpi (300×300 = 1×1 in), 600 dpi (600×600 = 1×1 in).
        let pages = vec![make(150, 150, 150.0), make(300, 300, 300.0), make(600, 600, 600.0)];
        let opts = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Png,
            dpi: shinscan_image::ExportDpi::Max(300),
            encoding: shinscan_image::ExportEncoding::MatchPage,
            ..Default::default()
        };
        let files = super::write_export_with_options(&pages, &dir.join("binder.png"), opts, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(files.len(), 3);
        let expected = [(150u32, 150.0f32), (300, 300.0), (300, 300.0)];
        for (file, (exp_px, exp_dpi)) in files.iter().zip(expected) {
            let (img, meta) = shinscan_devices::decode_with_meta(&std::fs::read(file).unwrap()).unwrap();
            assert_eq!(img.size(), (exp_px, exp_px));
            assert!((meta.dpi() - exp_dpi).abs() < 0.5, "got {} expected {exp_dpi}", meta.dpi());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn embed_pdf_resampling_preserves_a4_mediabox_and_item_offsets() {
        let dir = std::env::temp_dir().join(format!("shinscan-embed-resample-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 600 dpi receipt: 1200 × 1800 px (50.8 × 76.2 mm) embedded centered on A4 (210 × 297 mm).
        let item_mm = (50.8f32, 76.2f32);
        let sheet_mm = (210.0f32, 297.0f32);
        let offset_mm = ((sheet_mm.0 - item_mm.0) / 2.0, (sheet_mm.1 - item_mm.1) / 2.0);
        let page = super::ExportPage {
            source: super::ExportSource::Ready(crate::packed(&Image16 { width: 1200, height: 1800, data: vec![55_000; 1200 * 1800 * 4], srgb: true })),
            crop: None,
            tone: shinscan_image::Tone { invert: false, ..Default::default() },
            dpi_x: 600.0,
            dpi_y: 600.0,
            blended_sheet_mm: None,
            sheet: Some(shinscan_image::PdfSheet { size_mm: sheet_mm, offset_mm }),
            redactions: Vec::new(),
            parts: Vec::new(),
            source_path: None,
        };
        let pdf_path = dir.join("receipt-embed-300.pdf");
        let opts = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Pdf,
            dpi: shinscan_image::ExportDpi::Max(300),
            encoding: shinscan_image::ExportEncoding::MatchPage,
            ..Default::default()
        };
        super::write_export_with_options(&[page], &pdf_path, opts, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let text = String::from_utf8_lossy(&std::fs::read(&pdf_path).unwrap()).into_owned();
        assert!(text.contains("/MediaBox [0 0 595.276 841.890]"), "A4 MediaBox must be preserved: {text}");
        assert!(text.contains("/Width 600 /Height 900"), "embedded item XObject must be resampled to 300 dpi");
        assert!(text.contains("q 144.000 0 0 216.000 "), "embedded item physical dimensions must stay 144×216 pt");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn redacted_pages_export_identically_after_downsampling_and_refuse_source_overwrite() {
        let dir = std::env::temp_dir().join(format!("shinscan-redact-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (160u32, 160u32);
        let redaction = [0.25f32, 0.25, 0.75, 0.75];
        let mut a = Image16 { width: w, height: h, data: vec![60_000; (w * h * 4) as usize], srgb: true };
        let mut b = Image16 { width: w, height: h, data: vec![60_000; (w * h * 4) as usize], srgb: true };
        for y in 40..120 {
            for x in 40..120 {
                let o = (y * w as usize + x) * 4;
                a.data[o..o + 3].copy_from_slice(&[65_000, 1_000, 2_000]);
                b.data[o..o + 3].copy_from_slice(&[5_000, 60_000, 50_000]);
            }
        }
        shinscan_image::burn_boxes(&mut a, &[redaction], 0);
        shinscan_image::burn_boxes(&mut b, &[redaction], 0);
        let tone = shinscan_image::Tone { invert: false, ..Default::default() };
        let orig_file = dir.join("original.png");
        std::fs::write(&orig_file, b"KEEP-ORIGINAL").unwrap();

        let make = |img: Image16| super::ExportPage {
            source: super::ExportSource::Ready(crate::packed(&img)),
            crop: None,
            tone,
            dpi_x: 600.0,
            dpi_y: 600.0,
            blended_sheet_mm: None,
            sheet: None,
            redactions: vec![redaction],
            parts: Vec::new(),
            source_path: Some(orig_file.clone()),
        };

        // Destination matching source_path must be refused without touching original.
        let err = super::write_export_with_options(
            &[make(a.clone())],
            &orig_file,
            shinscan_image::ExportOptions { format: shinscan_image::ExportFormat::Png, ..Default::default() },
            &[],
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(err.contains("original source file"), "unexpected error: {err}");
        assert_eq!(std::fs::read(&orig_file).unwrap(), b"KEEP-ORIGINAL");

        // Downsampled PNG & PDF from A and B must be bit-identical.
        let opts_png = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Png,
            dpi: shinscan_image::ExportDpi::Max(300),
            encoding: shinscan_image::ExportEncoding::MatchPage,
            ..Default::default()
        };
        let pa = dir.join("a.png");
        let pb = dir.join("b.png");
        super::write_export_with_options(&[make(a.clone())], &pa, opts_png, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        super::write_export_with_options(&[make(b.clone())], &pb, opts_png, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let dec_a = shinscan_devices::decode(&std::fs::read(&pa).unwrap()).unwrap();
        let dec_b = shinscan_devices::decode(&std::fs::read(&pb).unwrap()).unwrap();
        assert_eq!(dec_a.data, dec_b.data, "downsampled redacted PNGs must be bit-identical");
        // Center of redacted area must be pure black (0, 0, 0).
        let mid = (40 * 80 + 40) * 4;
        assert_eq!(&dec_a.data[mid..mid + 3], &[0, 0, 0]);

        let opts_pdf = shinscan_image::ExportOptions { format: shinscan_image::ExportFormat::Pdf, ..opts_png };
        let pdf_a = dir.join("a.pdf");
        let pdf_b = dir.join("b.pdf");
        super::write_export_with_options(&[make(a)], &pdf_a, opts_pdf, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        super::write_export_with_options(&[make(b)], &pdf_b, opts_pdf, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(&pdf_a).unwrap(), std::fs::read(&pdf_b).unwrap(), "downsampled redacted PDFs must be byte-identical");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn encoding_matrix_writes_gray8_gray16_bw1_odd_widths_and_rejects_unsupported() {
        use shinscan_image::{ExportDpi, ExportEncoding, ExportFormat, ExportOptions};
        let dir = std::env::temp_dir().join(format!("shinscan-enc-matrix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tone = shinscan_image::Tone { invert: false, ..Default::default() };
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // 16-bit ramp with distinct low bytes (1000..1015).
        let mut ramp_data = vec![65_535u16; 16 * 8 * 4];
        for y in 0..8 {
            for x in 0..16 {
                let v = 1000 + (y * 16 + x) as u16 * 37;
                ramp_data[(y * 16 + x) * 4..][..3].fill(v);
            }
        }
        let ramp_img = Arc::new(Image16 { width: 16, height: 8, data: ramp_data.clone(), srgb: true });

        // Gray 16 PNG & TIFF preserve 16-bit depth and low bytes.
        let g16_png = dir.join("g16.png");
        super::write_export_with_options(
            &[super::ExportPage { source: super::ExportSource::Ready(crate::packed(&ramp_img)), crop: None, tone, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: vec![], parts: Vec::new(), source_path: None }],
            &g16_png,
            ExportOptions { format: ExportFormat::Png, dpi: ExportDpi::Original, encoding: ExportEncoding::Gray16, ..Default::default() },
            &[],
            &cancel,
        )
        .unwrap();
        let (back_g16, meta_g16) = shinscan_devices::decode_with_meta(&std::fs::read(&g16_png).unwrap()).unwrap();
        assert_eq!(meta_g16.bits_per_sample, 16);
        assert_eq!(meta_g16.color_model, shinscan_image::SourceColorModel::Gray);
        assert_eq!(back_g16.data[4], ramp_data[4], "16-bit low byte must survive Gray16 PNG");

        let g16_tif = dir.join("g16.tif");
        super::write_export_with_options(
            &[super::ExportPage { source: super::ExportSource::Ready(crate::packed(&ramp_img)), crop: None, tone, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: vec![], parts: Vec::new(), source_path: None }],
            &g16_tif,
            ExportOptions { format: ExportFormat::Tiff, dpi: ExportDpi::Original, encoding: ExportEncoding::Gray16, ..Default::default() },
            &[],
            &cancel,
        )
        .unwrap();
        let (back_tif, meta_tif) = shinscan_image::load_tiff_with_meta(&g16_tif).unwrap();
        assert_eq!(meta_tif.bits_per_sample, 16);
        assert_eq!(meta_tif.color_model, shinscan_image::SourceColorModel::Gray);
        assert_eq!(back_tif.data[4], ramp_data[4], "16-bit low byte must survive Gray16 TIFF");

        // Gray 8 JPEG writes single-channel Luma.
        let g8_jpg = dir.join("g8.jpg");
        super::write_export_with_options(
            &[super::ExportPage { source: super::ExportSource::Ready(crate::packed(&ramp_img)), crop: None, tone, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: vec![], parts: Vec::new(), source_path: None }],
            &g8_jpg,
            ExportOptions { format: ExportFormat::Jpeg, dpi: ExportDpi::Original, encoding: ExportEncoding::Gray8, ..Default::default() },
            &[],
            &cancel,
        )
        .unwrap();
        let (_, meta_jpg) = shinscan_devices::decode_with_meta(&std::fs::read(&g8_jpg).unwrap()).unwrap();
        assert_eq!(meta_jpg.color_model, shinscan_image::SourceColorModel::Gray);

        // B&W 1-bit across odd widths 1, 7, 8, 9, 13 in both PNG and PDF.
        for w in [1u32, 7, 8, 9, 13] {
            let h = 4u32;
            let mut d = vec![65_535u16; (w * h * 4) as usize];
            for y in 0..h as usize {
                d[(y * w as usize) * 4..][..3].fill(0);
            }
            let p_img = Arc::new(Image16 { width: w, height: h, data: d, srgb: true });
            let png_bw = dir.join(format!("bw-{w}.png"));
            super::write_export_with_options(
                &[super::ExportPage { source: super::ExportSource::Ready(crate::packed(&p_img)), crop: None, tone, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: vec![], parts: Vec::new(), source_path: None }],
                &png_bw,
                ExportOptions { format: ExportFormat::Png, dpi: ExportDpi::Original, encoding: ExportEncoding::Bw1, ..Default::default() },
                &[],
                &cancel,
            )
            .unwrap();
            let (dec_bw, meta_bw) = shinscan_devices::decode_with_meta(&std::fs::read(&png_bw).unwrap()).unwrap();
            assert_eq!(dec_bw.size(), (w, h));
            assert_eq!(meta_bw.bits_per_sample, 1);
            assert_eq!(dec_bw.data[0], 0, "width {w}: col 0 must be black");
            if w > 1 {
                assert_eq!(dec_bw.data[4], 65_535, "width {w}: col 1 must be white");
            }

            let pdf_bw = dir.join(format!("bw-{w}.pdf"));
            super::write_export_with_options(
                &[super::ExportPage { source: super::ExportSource::Ready(crate::packed(&p_img)), crop: None, tone, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: vec![], parts: Vec::new(), source_path: None }],
                &pdf_bw,
                ExportOptions { format: ExportFormat::Pdf, dpi: ExportDpi::Original, encoding: ExportEncoding::Bw1, ..Default::default() },
                &[],
                &cancel,
            )
            .unwrap();
            let pdf_str = String::from_utf8_lossy(&std::fs::read(&pdf_bw).unwrap()).into_owned();
            assert!(pdf_str.contains("/ColorSpace /DeviceGray /BitsPerComponent 1"));
        }

        // Unsupported combinations must be rejected cleanly.
        for (fmt, enc) in [
            (ExportFormat::Pdf, ExportEncoding::Rgb16),
            (ExportFormat::Pdf, ExportEncoding::Gray16),
            (ExportFormat::Tiff, ExportEncoding::Bw1),
            (ExportFormat::Jpeg, ExportEncoding::Bw1),
            (ExportFormat::Jpeg, ExportEncoding::Rgb16),
        ] {
            let err = super::write_export_with_options(
                &[super::ExportPage { source: super::ExportSource::Ready(crate::packed(&ramp_img)), crop: None, tone, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None, redactions: vec![], parts: Vec::new(), source_path: None }],
                &dir.join("bad.out"),
                ExportOptions { format: fmt, dpi: ExportDpi::Original, encoding: enc, ..Default::default() },
                &[],
                &cancel,
            );
            assert!(err.is_err(), "{fmt:?} + {enc:?} must be rejected");
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn copied_page_matches_its_export_and_keeps_redactions() {
        let dir = std::env::temp_dir().join(format!("shinscan-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for colored in [false, true] {
            let (w, h) = (120u32, 80u32);
            let data = (0..w * h).flat_map(|i| {
                let v = 20_000 + ((i * 97) % 40_000) as u16;
                [v, if colored { v / 2 } else { v }, v, 65_535]
            }).collect();
            let mut img = shinscan_image::Image16 { width: w, height: h, data, srgb: true };
            let redaction = [0.25, 0.25, 0.5, 0.5];
            shinscan_image::burn_boxes(&mut img, &[redaction], 0);
            let page = || super::ExportPage {
                source: super::ExportSource::Ready(crate::packed(&img)),
                crop: Some([0.1, 0.1, 0.9, 0.9]),
                tone: Default::default(), dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None,
                redactions: vec![redaction], parts: Vec::new(), source_path: None,
            };
            let copy = super::page_png(&page()).unwrap();
            let file = super::write_export(&[page()], &dir.join(format!("page-{colored}.png")), 2, &[]).unwrap();
            let (a, _) = shinscan_devices::decode_with_meta(&copy).unwrap();
            let (b, _) = shinscan_devices::decode_with_meta(&std::fs::read(&file[0]).unwrap()).unwrap();
            assert_eq!(a.size(), b.size());
            assert!(a.data == b.data, "a copy must show exactly what the export holds");
            // Pixel (45, 30) of the page lies inside the box: black in the copy too.
            let at = ((30 - 8) * a.width + (45 - 12)) as usize * 4;
            assert_eq!(&a.data[at..at + 3], &[0, 0, 0]);
            assert!(rune::ClipboardImage::from_png(copy).is_some());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn copied_page_is_reduced_only_when_too_large_for_the_clipboard() {
        let page = |w: u32, h: u32, dpi: f32| super::ExportPage {
            source: super::ExportSource::Ready(crate::packed(&shinscan_image::Image16 {
                width: w, height: h, data: vec![50_000; (w * h * 4) as usize], srgb: true,
            })),
            crop: None, tone: Default::default(), dpi_x: dpi, dpi_y: dpi, blended_sheet_mm: None, sheet: None,
            redactions: vec![], parts: Vec::new(), source_path: None,
        };
        let size = |p| rune::ClipboardImage::from_png(super::page_png(&p).unwrap()).unwrap().size();
        assert_eq!(size(page(2480, 3508, 300.0)), (2480, 3508)); // A4 at 300 dpi is untouched
        let (w, h) = size(page(4960, 3508, 600.0));
        assert!((w * h) as f32 <= super::COPY_PIXELS && (w * h) as f32 > super::COPY_PIXELS * 0.95);
        assert!((w as f32 / h as f32 - 4960.0 / 3508.0).abs() < 0.002);
    }

    #[test]
    fn a_smaller_pdf_looks_like_the_lossless_one_and_black_and_white_stays_as_it_is() {
        use shinscan_image::{ExportEncoding, ExportOptions};
        let (w, h) = (400u32, 300u32);
        let mut seed = 7u32;
        let data = (0..w * h).flat_map(|i| {
            let (x, y) = (i % w, i / w);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = if y % 40 < 6 && x % 23 < 9 { 40 } else { 225 } + (seed >> 16) as u16 % 9;
            [v * 257, (v - 10) * 257, (v - 30) * 257, 65_535]
        }).collect();
        let img = std::sync::Arc::new(shinscan_image::Image16 { width: w, height: h, data, srgb: true });
        let covered = [0.25, 0.25, 0.5, 0.5];
        let pdf = |encoding, pdf_jpeg| {
            let page = super::ExportPage {
                source: super::ExportSource::Ready(crate::packed(&img)), crop: None,
                tone: shinscan_image::Tone { invert: false, srgb_input: true, ..Default::default() }, dpi_x: 300.0, dpi_y: 300.0, blended_sheet_mm: None, sheet: None,
                redactions: vec![covered], parts: Vec::new(), source_path: None,
            };
            let path = std::env::temp_dir().join(format!("shinscan-smaller-{}-{pdf_jpeg}.pdf", std::process::id()));
            super::write_export_with_options(&[page], &path, ExportOptions { encoding, pdf_jpeg, ..Default::default() }, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            bytes
        };
        let look = |bytes| {
            let mut look = None;
            crate::pdf::render_pages(bytes, |_| {}, |_, _, r| look = Some(r.unwrap().0)).unwrap();
            crate::wide(&look.unwrap())
        };
        for encoding in [ExportEncoding::MatchPage, ExportEncoding::Gray8] {
            let (plain, small) = (pdf(encoding, false), pdf(encoding, true));
            assert!(small.len() * 2 < plain.len(), "{encoding:?}: {} and {}", small.len(), plain.len());
            let (a, b) = (look(plain), look(small));
            assert_eq!(a.size(), b.size());
            let off: u64 = a.data.iter().zip(&b.data).map(|(a, b)| a.abs_diff(*b) as u64 / 257).sum();
            assert!(off < a.data.len() as u64 * 3, "{encoding:?}: mean error {}", off as f32 / a.data.len() as f32);
            // The covered part stays covered, also when compressed.
            let at = |x: u32, y: u32| b.data[((y * b.height / h * b.width + x * b.width / w) * 4) as usize] / 257;
            assert!(at(150, 110) < 8 && at(120, 90) < 8);
        }
        assert!(pdf(ExportEncoding::Bw1, true) == pdf(ExportEncoding::Bw1, false));
    }

    #[test]
    fn raw_feeder_sheets_trim_blank_trailing_padding_without_cutting_legal_content() {
        // 150 dpi A4 is 1240 x 1754 px; a 14-inch feeder pads to 1240 x 2100 px.
        let dpi = 150.0f32;
        let w = 1240u32;
        let h_padded = 2100u32;
        let expected_a4_h = (297.0 / 25.4 * dpi).round() as u32;
        assert_eq!(super::feeder_trim_height_mm(w, dpi, None, None), Some(297.0));

        // Positive case: A4 feeder page with blank white trailing rows and opts=None (Kind::Raw).
        let mut blank_padded = shinscan_image::Image16 { width: w, height: h_padded, data: vec![65_535; (w * h_padded * 4) as usize], srgb: true };
        // Put a small faint mark near the top so it's a sparse raw page.
        for x in 100..200 {
            let at = (100 * w as usize + x) * 4;
            blank_padded.data[at..at + 3].fill(20_000);
        }
        let cap_blank = crate::capture::ResidentCapture::new(
            shinscan_image::NativeImage::compact(&blank_padded),
            crate::memory::CpuBudget::new(64 << 20).account_existing(crate::memory::MemoryOwner::DecodedCapture, 0),
        );
        let (trimmed, _) = super::render_job(&super::RenderJob {
            id: 1,
            rev: 1,
            capture: cap_blank.clone(),
            region: None,
            opts: None,
            turns: super::Turns { found: Some(0), own: 0 },
            dpi,
            axes: (dpi, dpi),
            fed_trim_mm: super::feeder_trim_height_mm(w, dpi, None, None),
        });
        assert_eq!(trimmed.size(), (w, expected_a4_h), "blank 14-inch feeder padding should trim to A4 length even when opts is None");

        // Do-no-harm 1: flatbed scan (fed_trim_mm = None) is untouched.
        let (untrimmed_flatbed, _) = super::render_job(&super::RenderJob {
            id: 2,
            rev: 1,
            capture: cap_blank,
            region: None,
            opts: None,
            turns: super::Turns { found: Some(0), own: 0 },
            dpi,
            axes: (dpi, dpi),
            fed_trim_mm: None,
        });
        assert_eq!(untrimmed_flatbed.size(), (w, h_padded), "flatbed scan without fed_trim_mm must not be trimmed");

        // Do-no-harm 2: genuine 14-inch legal feeder page with ink at row 2050 keeps every row of content.
        let mut legal = blank_padded;
        for x in 100..200 {
            let at = (2050 * w as usize + x) * 4;
            legal.data[at..at + 3].fill(10_000);
        }
        let cap_legal = crate::capture::ResidentCapture::new(
            shinscan_image::NativeImage::compact(&legal),
            crate::memory::CpuBudget::new(64 << 20).account_existing(crate::memory::MemoryOwner::DecodedCapture, 0),
        );
        let (kept_legal, _) = super::render_job(&super::RenderJob {
            id: 3,
            rev: 1,
            capture: cap_legal,
            region: None,
            opts: None,
            turns: super::Turns { found: Some(0), own: 0 },
            dpi,
            axes: (dpi, dpi),
            fed_trim_mm: super::feeder_trim_height_mm(w, dpi, None, None),
        });
        assert_eq!(kept_legal.height, 2051, "content past A4 length must never be cut");
    }
}
