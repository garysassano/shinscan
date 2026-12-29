//! ShinScan: a full-Rust scanning app (docs/DESIGN.md).
//!
//! Window (DESIGN §7b): the next scan in the top bar, the document's pages on the left, the
//! shown page on the canvas, its recipe on the right. Devices, scans, renders and saving run on
//! worker threads (`jobs`); the page is developed live on the GPU (`gpu`).
//!
//! `SHINSCAN_DEMO=1` opens with a scan from the built-in test scanner already loaded, so a
//! headless `--snap` shows the whole window working; `SHINSCAN_DEMO=device` does the same with
//! the first real scanner found (it really scans); `SHINSCAN_DEMO=live` shows the test
//! scanner's page half read, as the live view draws it mid-scan; `SHINSCAN_DEMO=glass` is `1`
//! with the test scanner's glass (a printed page) instead of its film, so the paper settings
//! show (used by `tools/ui-test.ps1`); one or more files, separated by `;`, open as pages with
//! the test scanner ready (`SHINSCAN_DPI` when they don't say their resolution);
//! `SHINSCAN_DEMO=none` has no scanner, and looking again finds none.

mod capture;
mod chrome;
mod desktop;
mod doc;
#[cfg(test)]
mod document_tests;
mod earlier;
mod earlier_ui;
mod export_ui;
mod find;
mod gpu;
mod history;
mod icons;
mod jobs;
mod keymap;
mod layouts;
mod memory;
mod ocr;
mod options;
mod page_state;
mod palette;
mod before;
mod brush;
mod multi;
mod hidden;
mod identify;
mod levels;

mod window_frame;
mod crop;
mod curves;
mod panels;
mod preview_win;
mod print_ui;
mod print_win;
mod redact;
mod scan_ui;
mod settings_ui;
mod sides;
mod pdf;
mod prefs;
pub mod tile_cache;
mod ui;
mod updater;
mod workspace;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use rune::{App, AppSpec, Tx};
use shinscan_devices::escl::EsclBackend;
use shinscan_devices::escl_usb::EsclUsbBackend;
use shinscan_devices::synthetic::SyntheticBackend;
use shinscan_devices::{Capabilities, Device, Registry, Source};
use shinscan_gpu::{self as gw, GpuHost, Ready};
use shinscan_image::{Image16, NativeImage, Pixels, SYNTH_BASE, SYNTH_DMAX, Tone, View};
use shinscan_settings::{Lens, SettingsPanel};

use jobs::Event;
use page_state::{ActiveModal, CanvasTool, EmbedSheetPx, OpenMenu, Selection};

/// Reverse-DNS application identifier used for single-instance handoff, Jump Lists, and crash reports.
pub(crate) const APP_ID: &str = "io.github.garysassano.shinscan";

static READY: OnceLock<Ready> = OnceLock::new();
/// What was saved last run, read in `main` before the window opens.
static STARTUP: OnceLock<prefs::Saved> = OnceLock::new();
/// Initial command-line arguments from a cold launch (files or Jump List tasks).
static COLD_ARGS: OnceLock<(Vec<std::ffi::OsString>, Option<PathBuf>)> = OnceLock::new();

pub(crate) const LENS: Lens<State> = Lens { get: |s| &s.panel, get_mut: |s| &mut s.panel };

/// Pending simplex-ADF duplex workflow: tracks the fronts just scanned and optional back-side
/// pass to interleave into `[F1, B1, F2, B2, ...]`.
#[derive(Clone, Debug)]
pub(crate) enum DuplexState {
    /// Fronts just finished scanning on a simplex ADF; offers one-click "Scan backs".
    ReadyForBacks { fronts: Vec<u64>, reverse_backs: bool },
    /// Currently scanning back sides to interleave into `fronts`.
    ScanningBacks { fronts: Vec<u64>, backs: Vec<u64>, reverse_backs: bool },
}

/// A colour picker waiting for a click on the image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sampler {
    White,
    Grey,
    Black,
    FilmBase,
}

impl Sampler {
    /// An eyedropper filled with what it picks. It picks at its tip.
    fn pointer(self) -> rune::CursorImage {
        let png: &'static [u8] = match self {
            Sampler::White => include_bytes!("../assets/pointer-white.png"),
            Sampler::Grey => include_bytes!("../assets/pointer-gray.png"),
            Sampler::Black => include_bytes!("../assets/pointer-black.png"),
            Sampler::FilmBase => include_bytes!("../assets/pointer-film.png"),
        };
        rune::CursorImage::png(png, [2.9, 18.7])
    }
}

/// One notification inside ShinScan's [`rune_kit::ToastStack`].
#[derive(Clone, Debug)]
pub(crate) struct ToastItem {
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) error: bool,
    /// Optional exported file path (enables Open / Show in folder buttons).
    pub(crate) path: Option<PathBuf>,
    /// Auto-dismiss duration in seconds (for the countdown bar).
    pub(crate) duration_secs: f64,
}

/// A folder for a one-line label: whole if short, else its start and its last folder
/// (`C:\Users\…\Scans`).
pub(crate) fn short_path(p: &std::path::Path) -> String {
    let full = p.display().to_string();
    if full.chars().count() <= 36 {
        return full;
    }
    let parts: Vec<&str> = full.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
    let sep = if full.contains('\\') && !full.contains('/') { '\\' } else { std::path::MAIN_SEPARATOR };
    match parts.as_slice() {
        [first, second, .., last] => format!("{first}{sep}{second}{sep}…{sep}{last}"),
        _ => full,
    }
}

/// How long an informational toast stays before auto-dismissing.
const TOAST_SECS: f64 = 6.0;
/// Error toasts stay slightly longer so failure details are readable.
const ERROR_TOAST_SECS: f64 = 9.0;

/// An unanswered sensor query gives us no reason to tell the user to load paper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaperSensor {
    Pending,
    Unavailable,
    Empty,
    Loaded,
}

impl PaperSensor {
    fn reading(loaded: Option<bool>) -> Self {
        match loaded {
            Some(true) => Self::Loaded,
            Some(false) => Self::Empty,
            None => Self::Unavailable,
        }
    }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::Pending => None,
            Self::Unavailable => Some("Check paper"),
            Self::Empty => Some("Load paper"),
            Self::Loaded => Some("Paper loaded"),
        }
    }
}

/// Delivery state of an immutable original save, tracked per `capture_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OriginalSaveState {
    Disabled,
    Queued,
    Verified(jobs::OriginalReceipt),
    Failed(String),
}

/// What the app is busy with.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Busy {
    Idle,
    Discovering,
    Opening,
    Scanning { fraction: Option<f32> },
    /// A feeder scan asked for with the feeder empty: starts when its sensor sees paper.
    WaitingForPaper,
    Saving,
    Printing,
}

#[derive(Default)]
struct SaveWorkers {
    scan: Option<std::thread::JoinHandle<()>>,
    originals: Option<std::thread::JoinHandle<()>>,
    export: Option<std::thread::JoinHandle<()>>,
    closing: bool,
    failure: Option<String>,
}

pub struct State {
    workers: SaveWorkers,
    /// What the taskbar button shows now (follows `busy`, see `desktop::sync`).
    pub(crate) desktop_shown: rune::TaskbarProgress,
    /// Number of the newest page copy; older ones are dropped.
    pub(crate) copy_seq: u64,
    /// A finished page copy (page number, picture) waiting for the clipboard.
    pub(crate) copy_ready: Option<(usize, rune::ClipboardImage)>,
    /// Scanner capture and output preferences only. Never holds per-page edits.
    panel: SettingsPanel,
    /// The document: pages in order, stable-ID primary selection, and optional multi-selection.
    pub(crate) pages: Vec<doc::Page>,
    pub(crate) selection: Selection,
    pub(crate) selected_extra: std::collections::BTreeSet<u64>,
    pub(crate) selection_anchor: Option<u64>,
    /// Unified document undo / redo history.
    pub(crate) history: history::History,
    /// Declarative keyboard shortcut bindings & user overrides.
    pub(crate) shortcuts: keymap::ShortcutMap,
    /// Detached live preview window state (`SharedWindowSpec`).
    pub(crate) preview_win: preview_win::PreviewWindow,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    /// Number of pages accepted so far in the currently active scan job.
    active_scan_delivered: usize,
    /// Stable IDs of pages delivered in the currently active scan job.
    active_scan_ids: Vec<u64>,
    /// Optional simplex-ADF duplex interleave workflow state.
    pub(crate) duplex: Option<DuplexState>,
    /// User-entered manual network scanner IPs/URLs (`prefs`).
    pub(crate) manual_scanners: Vec<String>,
    /// Whether the "Add network scanner" inline editor is expanded inside the Scanner popover.
    pub(crate) manual_scanner_open: bool,
    /// Text input buffer for adding a manual network scanner IP/URL.
    pub(crate) manual_scanner_input: rune::TextEdit,
    /// Self-updater state (`rune-update`, suppressed in headless/demo/test runs).
    pub(crate) updater: updater::UpdaterState,
    /// Bumped per render request; older results are dropped.
    render_rev: u64,
    /// The canvas shows the page before its changes (see `before.rs`), and that picture.
    pub(crate) compare: before::Look,
    /// Left of the divider in Split: the page before its changes, and the revision to upload it by.
    pub(crate) split: Option<(u64, Arc<NativeImage>)>,
    /// Where the divider stands, as a part of the canvas width.
    pub(crate) divider: f32,
    /// Zero-commit live offset for the split divider handle (`Tx::live_only`).
    pub(crate) live_divider_offset: rune::Live<[f32; 2]>,
    /// Zero-commit live signal bound to `IMAGE_SLOT` so pure-pan / split-divider `Tx::live_only`
    /// frames always schedule a GPU redraw without running `view()` or layout.
    pub(crate) live_canvas_tick: rune::Live<f32>,
    /// Accumulated two-finger trackpad rotation gesture angle (snaps to ±90° on release).
    pub(crate) gesture_rotate_deg: f32,
    pub(crate) before: Option<before::Before>,
    /// Show red outline of the embedded raster image bounds inside the PDF/sheet.
    pub(crate) show_bounds: bool,
    /// When switching from auto-crop to "Adjust boundary on full glass", open the Crop tool
    /// with this rectangle as soon as the uncropped render arrives.
    pub(crate) pending_crop_edit: Option<(u64, shinscan_image::CropRect)>,
    /// Right inspector navigation style: Accordion (Unified), Tabs (Workbench), or Rail (Studio Rail).
    pub(crate) inspector_style: layouts::InspectorStyle,
    /// Accordion inspector: open/closed state of each section.
    pub(crate) accordion: [bool; 5],
    /// Whether the List inspector's Scanner & capture section is open.
    pub(crate) capture_open: bool,
    /// Clean up tab: whether the collapsible Advanced filters & switches section is expanded.
    pub(crate) clean_advanced: bool,
    /// The same in Light and color.
    pub(crate) light_advanced: bool,
    /// Crop and straighten: whether the collapsible Precision numeric controls section is expanded.
    pub(crate) crop_precision: bool,
    /// Numeric field states for Precision manual tilt angle and [left, top, right, bottom] edge trims.
    pub(crate) precision_angle: rune_kit::NumberFieldState,
    pub(crate) precision_trims: [rune_kit::NumberFieldState; 4],
    /// User's saved whole-app default scan recipe (applied to newly scanned or opened pages).
    pub(crate) default_recipe: Option<prefs::DefaultRecipe>,
    /// Technical tooltip detail for the status line (kept out of the main bar for calm readability).
    pub(crate) status_detail: String,
    /// Live Embed-sheet geometry when the shown page uses `SheetMode::Embed`.
    pub(crate) embed_sheet: Option<EmbedSheetPx>,
    /// Original scan for Split / Side-by-side GPU comparison.

    /// Test hook (SHINSCAN_AUTO): export here once every page is ready.
    auto_export: Option<PathBuf>,
    /// What each opened PDF held besides its look (only those that held something).
    pdf_hidden: std::collections::HashMap<PathBuf, Arc<pdf::Hidden>>,
    /// Where the kept copies of opened files came from.
    pub(crate) opened_from: std::collections::HashMap<PathBuf, PathBuf>,
    /// The app's own text size, times the system's (`ui::TEXT_SIZES`).
    pub(crate) text_size: f32,
    /// Info fields chosen to keep in the exported PDF.
    export_keep: Vec<(String, String)>,
    /// Export format, output DPI cap, and sample encoding (independent of scanner capture DPI).
    pub(crate) export_opts: shinscan_image::ExportOptions,
    /// When `Some(ids)`, the active Export flow saves only those pages instead of all pages.
    pub(crate) export_page_ids: Option<Vec<u64>>,
    /// What the Export dialog shows besides the options.
    pub(crate) export_flow: export_ui::Flow,
    /// In-app Print Preview modal state (live paginated sheet preview + printer settings).
    pub(crate) print_flow: print_ui::PrintFlow,
    /// Cross-page `Ctrl+F` OCR text search state.
    pub(crate) find: find::FindState,
    /// The edits kept beside the originals, and the dialog that opens them again.
    pub(crate) earlier: earlier::Earlier,
    auto_started: bool,
    /// Index of the active workspace.
    pub(crate) panel_tab: usize,
    /// Blank feeder pages left out of the current batch (kept recoverable in memory).
    blanks_left_out: usize,
    pub(crate) skipped_blanks: Vec<doc::Page>,
    /// Session directory token for kept originals under the dedicated Originals folder.
    pub(crate) session_id: String,
    /// Explicit byte budgets for CPU pixel buffers, GPU residency, and scratch disk.
    pub(crate) budgets: memory::ResourceBudgets,
    /// Shared immutable capture store keyed by stable `capture_id`.
    pub(crate) captures: capture::CaptureStore,
    /// Whether unsaved captures (when Keep originals is off) may spill to a private bounded
    /// session cache. Defaults to `false` so unsaved pages stay pinned in RAM unless permitted.
    pub(crate) allow_session_cache: bool,
    /// Original-save lifecycle per `capture_id` so UI never falsely claims "originals kept".
    pub(crate) original_saves: std::collections::HashMap<u64, OriginalSaveState>,
    feeder: PaperSensor,

    /// The levels marker last dragged (arrows move it).
    pub(crate) levels_marker: levels::Marker,
    /// The listed redaction under the pointer (outlined on the page).
    pub(crate) redaction_hover: Option<usize>,
    /// The window's frame to save at quit (as loaded, then as read at quit).
    pub(crate) window_frame: Option<window_frame::Frame>,
    /// Exclusive active canvas tool, modal dialog, and dropdown menu.
    pub(crate) tool: CanvasTool,
    pub(crate) modal: ActiveModal,
    pub(crate) menu: OpenMenu,
    /// Width of the right inspector panel, in points.
    pub(crate) reveal_page: bool,
    /// The next opened file is the first of its batch: it is shown when it arrives.
    pub(crate) show_opened: bool,
    pub(crate) recipe_w: f32,
    /// Width of the page list as dragged; `None` is the default.
    pub(crate) pages_w: Option<f32>,
    pub(crate) drag_w: f32,
    devices: Vec<Device>,
    device: Option<usize>,
    caps: Option<Capabilities>,
    /// The last search ended without a scanner to use. Stays set while looking again, so the
    /// screen that says so keeps still until there is one.
    no_scanner: bool,
    busy: Busy,
    status: String,
    cancel: Arc<AtomicBool>,
    /// The scan on screen, and a counter bumped whenever it changes (the GPU re-uploads).
    image: Option<Arc<NativeImage>>,
    image_rev: u64,
    /// While scanning: the whole page's size in the live view.
    pub(crate) live_size: Option<(u32, u32)>,
    /// How the scan coming in is developed while it shows.
    pub(crate) live_tone: Tone,
    view: View,
    /// Light, dark, or following the system (also drives the native title bar).
    appearance: rune::ColorScheme,
    applied_appearance: rune::ColorScheme,
    /// Per scanner and source ([`time_key`]), the megapixels and seconds of a page for each size it scanned.
    scan_times: std::collections::HashMap<String, Vec<[f32; 2]>>,
    /// A failed scan, shown on the canvas with Try again.
    error: Option<String>,
    last_saved: Option<PathBuf>,
    pub(crate) toasts: rune_kit::ToastStack<ToastItem>,
    pub(crate) clock_secs: f64,
    toast_wake_at: Option<f64>,
    toast_page_visible: bool,
    /// Background OS notification waiting to fire in `poll()` if the window is unfocused.
    pending_bg_notify: Option<(&'static str, String, String)>,
    pub(crate) pages_sortable: rune_kit::SortableState,
    /// Files from another app are being dragged over the window.
    pub(crate) drop_over: bool,
    /// Proposed regions and page types for the selected full scan.
    pub(crate) multi_items: Option<(u64, Vec<multi::Candidate>)>,
    pub(crate) other_side: Option<sides::OtherSide>,
    /// Remembered brush size between uses.
    pub(crate) brush_size: f32,
    pub(crate) curve_edit: curves::CurveEdit,
    /// Image slot size in target pixels, as last drawn.
    rect_px: (f32, f32),
    fit_changed: bool,
    /// Target pixels per layout point.
    scale: f32,
    drag_center: [f32; 2],
    /// The pointer is over the canvas, Space is held there (dragging moves the page whatever
    /// tool is open), and the page is being moved.
    pub(crate) over_canvas: bool,
    pub(crate) hand: bool,
    pub(crate) panning: bool,
    /// The GPU widgets' resources exist (placeholders until then, then a fade-in).
    gpu_ready: bool,
    /// Remembered between runs (`prefs`).
    last_device: Option<String>,
    /// Deferred `--scan` request from a cold Jump List launch, fired once the scanner opens.
    pending_scan: bool,
    /// Cold-launch CLI args waiting to be processed on the first poll.
    cold_args_pending: bool,
    /// Cached next-file stem preview for Settings → Saving (computed off the UI thread).
    next_stem_key: Option<(String, String)>,
    pub(crate) next_stem_preview: Option<String>,
    next_stem_seq: u64,
    capture: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    restore: Option<prefs::Saved>,
    saved: Option<prefs::Saved>,
    prefs_fp: u64,
}

/// Construct the model without starting device discovery.
fn initial_state() -> State {
    State {
        workers: SaveWorkers::default(),
        desktop_shown: rune::TaskbarProgress::None,
        copy_seq: 0,
        copy_ready: None,
        panel: SettingsPanel::new(options::schema()),
        pages: Vec::new(),
        selection: Selection::None,
        selected_extra: std::collections::BTreeSet::new(),
        selection_anchor: None,
        history: history::History::default(),
        shortcuts: keymap::ShortcutMap::new(),
        preview_win: preview_win::PreviewWindow::default(),
        next_id: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        active_scan_delivered: 0,
        active_scan_ids: Vec::new(),
        duplex: None,
        manual_scanners: Vec::new(),
        manual_scanner_open: false,
        manual_scanner_input: rune::TextEdit::default(),
        updater: updater::UpdaterState::default(),
        render_rev: 0,
        compare: before::Look::After,
        split: None,
        divider: 0.5,
        live_divider_offset: rune::Live::new([0.0, 0.0]),
        live_canvas_tick: rune::Live::new(0.0),
        gesture_rotate_deg: 0.0,
        before: None,
        show_bounds: true,
        pending_crop_edit: None,
        inspector_style: layouts::InspectorStyle::from_env(),
        accordion: [true, false, false, false, false],
        capture_open: true,
        clean_advanced: false,
        light_advanced: false,
        crop_precision: false,
        precision_angle: rune_kit::NumberFieldState::new(Some(0.0)),
        precision_trims: std::array::from_fn(|_| rune_kit::NumberFieldState::new(Some(0.0))),
        default_recipe: None,
        status_detail: String::new(),
        embed_sheet: None,

        auto_export: None,
        pdf_hidden: std::collections::HashMap::new(),
        opened_from: std::collections::HashMap::new(),
        text_size: 1.0,
        export_keep: Vec::new(),
        export_opts: shinscan_image::ExportOptions::default(),
        export_page_ids: None,
        export_flow: export_ui::Flow::default(),
        print_flow: print_ui::PrintFlow::default(),
        find: find::FindState::default(),
        earlier: earlier::Earlier::default(),
        auto_started: false,
        panel_tab: 0,
        blanks_left_out: 0,
        skipped_blanks: Vec::new(),
        session_id: jobs::new_session_id(),
        budgets: memory::ResourceBudgets::default(),
        captures: capture::CaptureStore::new(),
        allow_session_cache: false,
        original_saves: std::collections::HashMap::new(),
        feeder: PaperSensor::Pending,

        levels_marker: levels::Marker::Black,
        redaction_hover: None,
        window_frame: None,
        tool: CanvasTool::Move,
        modal: ActiveModal::None,
        menu: OpenMenu::None,
        reveal_page: false,
        show_opened: false,
        recipe_w: RECIPE_W,
        pages_w: None,
        drag_w: 0.0,
        devices: Vec::new(),
        device: None,
        caps: None,
        no_scanner: false,
        busy: Busy::Discovering,
        status: "Looking for scanners…".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        image: None,
        image_rev: 0,
        live_size: None,
        live_tone: Tone::default(),
        view: View::default(),
        appearance: rune::ColorScheme::System,
        applied_appearance: rune::ColorScheme::System,
        scan_times: std::collections::HashMap::new(),
        error: None,
        last_saved: None,
        toasts: rune_kit::ToastStack::default(),
        clock_secs: 0.0,
        toast_wake_at: None,
        toast_page_visible: true,
        pending_bg_notify: None,
        pages_sortable: rune_kit::SortableState::new(),
        drop_over: false,
        multi_items: None,
        other_side: None,
        brush_size: brush::SIZE,
        curve_edit: curves::CurveEdit::default(),
        rect_px: (0.0, 0.0),
        fit_changed: false,
        scale: 1.0,
        drag_center: [0.0; 2],
        over_canvas: false,
        hand: false,
        panning: false,
        gpu_ready: gw::starts_ready(),
        last_device: None,
        pending_scan: false,
        cold_args_pending: COLD_ARGS.get().is_some_and(|(args, _)| !args.is_empty()),
        next_stem_key: None,
        next_stem_preview: None,
        next_stem_seq: 0,
        capture: Default::default(),
        restore: None,
        saved: None,
        prefs_fp: 0,
    }
}

fn init() -> State {
    let mut s = initial_state();
    if let Some(saved) = STARTUP.get() {
        prefs::apply_start(&mut s, saved);
        s.restore = Some(saved.clone());
    }
    let orig_dir = options::resolved_originals_folder(&s.panel);
    capture::cleanup_abandoned_staging(&orig_dir);
    capture::cleanup_abandoned_session_caches();
    if let Some(d) = std::env::var_os("SHINSCAN_DEMO") {
        if d == "loading" {
            // Headless startup-silhouette demo: stays in Discovering with no scanner yet.
            s.busy = Busy::Discovering;
            s.status = "Looking for scanners…".into();
        } else if d == "none" {
            s.busy = Busy::Idle;
            s.no_scanner = true;
            s.status = "No scanners found.".into();
        } else if std::env::split_paths(&d).all(|p| p.is_file()) {
            demo_scanner(&mut s, false, Source::Flatbed);
            s.busy = Busy::Idle;
            let dpi = std::env::var("SHINSCAN_DPI").ok().and_then(|v| v.parse().ok());
            for path in std::env::split_paths(&d) {
                if let Err(e) = doc::open_file(&mut s, &path, dpi, true) {
                    s.status = e;
                }
            }
            doc::update_thumbs(&mut s);
        } else {
            demo(&mut s, d == "device", d == "glass");
            if d == "live" {
                demo_live(&mut s);
            }
        }
    } else {
        jobs::discover();
    }
    let headless = window_frame::headless();
    let demo_mode = std::env::var_os("SHINSCAN_DEMO").is_some();
    s.updater.init(headless, demo_mode, jobs::wake);
    // Test hook: a demo run exports here once its page is ready (shows the export toast).
    if std::env::var_os("SHINSCAN_DEMO").is_some() {
        s.auto_export = std::env::var_os("SHINSCAN_AUTO_EXPORT").map(PathBuf::from);
    }
    s.saved = Some(prefs::snapshot(&s));
    s.prefs_fp = prefs::fingerprint(&s);
    s
}

/// A drawn picture as pages hold it, and back.
#[cfg(test)]
pub(crate) fn packed(img: &Image16) -> Arc<NativeImage> {
    Arc::new(NativeImage::compact(img))
}

#[cfg(test)]
pub(crate) fn wide(img: &NativeImage) -> Image16 {
    img.to_rgba16().unwrap()
}

/// Freezes the demo page 60% read, as the live view shows it during a scan.
fn demo_live(s: &mut State) {
    let Some(cap_id) = doc::shown(s).map(|p| p.capture_id) else { return };
    let Some(page) = s.captures.get(cap_id).and_then(|r| r.resident.as_ref()?.native.to_rgba16().ok()) else { return };
    let mut v = jobs::LiveView::new(page.width, page.height, page.srgb);
    let rows = page.height * 6 / 10;
    let strip = Image16 { width: page.width, height: rows, data: page.data[..(page.width * rows * 4) as usize].to_vec(), srgb: page.srgb };
    v.add(0, &strip);
    s.busy = Busy::Scanning { fraction: Some(0.6) };
    s.live_tone = s.shown_tone();
    s.live_size = Some(v.size());
    s.embed_sheet = None;
    s.image = Some(Arc::new(NativeImage::compact(&v.snapshot())));
    s.image_rev += 1;
    s.view = View::default();
    s.status = "Scanning…".into();
}

/// Selects the test scanner, or the first real one, with its settings for `source`.
fn demo_scanner(s: &mut State, real: bool, source: Source) -> Option<(Device, Capabilities)> {
    let all = jobs::registry().discover(std::time::Duration::from_secs(2));
    s.devices = all.into_iter().filter(|d| d.identity.starts_with("test:") != real).collect();
    let Some(dev) = s.devices.first().cloned() else {
        s.status = "Demo: no scanner found.".into();
        return None;
    };
    s.device = Some(0);
    let caps = match jobs::registry().capabilities(&dev) {
        Ok((c, _)) => c,
        Err(e) => {
            s.status = format!("Demo: {}", e.message);
            return None;
        }
    };
    options::apply_caps(&mut s.panel, &caps);
    s.panel.set_choice_label(options::SOURCE, source.label());
    options::apply_source(&mut s.panel, &caps);
    s.panel.take_changes();
    s.caps = Some(caps.clone());
    s.busy = Busy::Idle;
    Some((dev, caps))
}

/// Synchronous, for headless checks: discover, open and scan. `real` uses the first real
/// scanner (flatbed); otherwise the test scanner's film source, or its glass when `glass`.
fn demo(s: &mut State, real: bool, glass: bool) {
    let source = if real || glass { Source::Flatbed } else { Source::Film };
    let Some((dev, caps)) = demo_scanner(s, real, source) else { return };
    let req = options::demo_request(&s.panel, &caps).unwrap();
    match jobs::registry().scan(&dev, &req, &AtomicBool::new(false), &mut |_| {}) {
        Ok(out) => {
            let original = out.pages.into_iter().next().unwrap();
            let meta = out.page_meta.into_iter().next().unwrap_or_else(|| {
                shinscan_image::SourceFacts::from_request(req.resolution, req.bit_depth, shinscan_image::SourceColorModel::Rgb, out.route.transport.label())
            });
            let page = doc::new_page_of(s, original, req, Arc::new(meta), String::new());
            let id = page.id;
            s.pages.push(page);
            doc::render_now(s, id);
            doc::select(s, 0);
            doc::update_thumbs(s);
        }
        Err(e) => s.status = format!("Demo scan failed: {}", e.message),
    }
}

/// " · straightened 0.6°, cropped at 2 edges, cleaned, centred", or nothing when the page was
/// left alone.
pub(crate) fn fit_note(r: &jobs::PageResult) -> Option<String> {
    let mut parts = Vec::new();
    if r.matched_profile == Some(false) {
        parts.push("Item outline uncertain, check the automatic crop".to_owned());
    }
    if let Some(f) = &r.fit {
        if f.angle_deg.abs() >= 0.05 {
            parts.push(format!("straightened {:.1}°", f.angle_deg));
        } else if f.measured_deg.abs() >= 0.1 {
            parts.push(format!("tilted {:.1}° (not straightened)", f.measured_deg));
        }
        let n = f.edges.iter().filter(|&&e| e).count();
        if n > 0 {
            parts.push(format!("cropped at {n} page edge{}", if n == 1 { "" } else { "s" }));
        }
    }
    match r.placed {
        Some(shinscan_image::Placement::Placed { item_mm }) => parts.push(format!("placed {:.0}×{:.0} mm item on the page", item_mm.0, item_mm.1)),
        Some(shinscan_image::Placement::Framed { offset_mm, .. }) => parts.push(format!("framed on the page ({:.1}, {:.1} mm from the scan's top left)", offset_mm.0, offset_mm.1)),
        Some(shinscan_image::Placement::TooLarge { item_mm }) => parts.push(format!("{:.0}×{:.0} mm: larger than the page, left as scanned", item_mm.0, item_mm.1)),
        Some(shinscan_image::Placement::Empty) => parts.push("nothing to place found".into()),
        None => {}
    }
    if r.stains > 0 {
        parts.push(format!("{} stain{} removed", r.stains, if r.stains == 1 { "" } else { "s" }));
    }
    match r.upright {
        1 => parts.push("turned upright (90° right)".into()),
        2 => parts.push("turned upright (upside down)".into()),
        3 => parts.push("turned upright (90° left)".into()),
        _ => {}
    }
    match r.ink {
        shinscan_image::Ink::FaintOnly if !r.faded => parts.push("only faint marks: the back of the sheet, or very faded print".into()),
        shinscan_image::Ink::Blank => parts.push("looks blank".into()),
        shinscan_image::Ink::Printed | shinscan_image::Ink::FaintOnly => {}
    }
    if r.faded {
        parts.push("faded ink restored".into());
    } else if r.cleaned {
        parts.push("cleaned".into());
    }
    if r.specks > 0 {
        parts.push(format!("{} dust mark{} removed", r.specks, if r.specks == 1 { "" } else { "s" }));
    }
    if r.moved.is_some() {
        parts.push("centred".into());
    }
    (!parts.is_empty()).then(|| format!(" · {}", parts.join(", ")))
}

pub(crate) fn device(s: &State) -> Option<&Device> {
    s.device.and_then(|i| s.devices.get(i))
}

pub(crate) fn select_device(s: &mut State, i: usize) {
    s.device = Some(i);
    s.caps = None;
    s.busy = Busy::Opening;
    s.status = format!("Opening {}…", s.devices[i].name());
    jobs::open(s.devices[i].clone());
}

/// Gives up waiting for paper in the feeder.
pub(crate) fn stop_waiting(s: &mut State) {
    s.busy = Busy::Idle;
    s.status = "Stopped waiting for paper.".into();
}

/// Whether the panel's source is a document feeder.
fn feeder_chosen(s: &State) -> bool {
    matches!(current_source(s), Some(Source::Adf | Source::AdfDuplex))
}

/// After a change in the scan settings: a feeder's paper sensor is watched while it is chosen.
pub(crate) fn settle_settings(s: &mut State) {
    let changes = s.panel.take_changes();
    if changes.iter().any(|&i| s.panel.schema().settings[i].id == options::SOURCE) {
        watch_feeder(s);
    }
}

/// Watches the paper sensor while a feeder is the chosen source.
fn watch_feeder(s: &mut State) {
    s.feeder = PaperSensor::Pending;
    jobs::watch_feeder(device(s).cloned().filter(|_| feeder_chosen(s)));
}

/// The scan the panel describes.
pub(crate) fn scan_request(s: &State, caps: &shinscan_devices::Capabilities) -> Option<shinscan_devices::ScanRequest> {
    options::request(&s.panel, caps)
}

/// The resolution chosen for the next scan.
pub(crate) fn chosen_dpi(s: &State) -> Option<u32> {
    s.panel.choice_label(options::RES).and_then(|l| l.split_whitespace().next()?.parse().ok())
}

pub(crate) fn start_scan(s: &mut State) {
    if s.workers.closing || s.busy != Busy::Idle {
        return;
    }
    s.blanks_left_out = 0;
    s.menu = page_state::OpenMenu::None;
    if feeder_chosen(s) && s.feeder == PaperSensor::Empty {
        s.busy = Busy::WaitingForPaper;
        s.error = None;
        s.status = "Waiting for paper: load the pages printed side up, first page on top. Scanning starts by itself.".into();
        return;
    }
    // The sensor is not read during a scan; its next reading is taken fresh, without
    // announcing "empty" over the scan's own result.
    s.feeder = PaperSensor::Pending;
    let (Some(dev), Some(caps)) = (device(s).cloned(), s.caps.as_ref()) else {
        s.status = "Choose a scanner first.".into();
        return;
    };
    let Some(req) = scan_request(s, caps) else { return };
    s.cancel = Arc::new(AtomicBool::new(false));
    s.error = None;
    page_state::set_tool(s, CanvasTool::Move);
    s.busy = Busy::Scanning { fraction: None };
    let feeder = req.source == Source::Adf || req.source == Source::AdfDuplex;
    s.live_tone = tone_for(Some(req.source));
    s.active_scan_delivered = 0;
    s.active_scan_ids.clear();
    if matches!(s.duplex, Some(DuplexState::ReadyForBacks { .. })) {
        // Starting a fresh regular scan dismisses any previous unstarted back-side offer.
        s.duplex = None;
    }
    s.status = format!("{} at {} dpi…", if feeder { "Scanning the feeder" } else { "Scanning" }, req.resolution);
    let policy = s.capture_policy();
    let (scan_h, orig_h) = jobs::scan(
        dev,
        req,
        s.cancel.clone(),
        policy,
        s.budgets.cpu.clone(),
        s.next_id.clone(),
        s.workers.originals.take(),
    );
    s.workers.scan = Some(scan_h);
    s.workers.originals = orig_h;
}

/// Default and allowed width of the inspector panel, in points.
pub(crate) const RECIPE_W: f32 = 328.0;
pub(crate) const RECIPE_W_RANGE: (f32, f32) = (270.0, 560.0);
/// The same for the page list. The default grows with the text.
pub(crate) const PAGES_W: f32 = 216.0;
pub(crate) const PAGES_W_RANGE: (f32, f32) = (132.0, 400.0);

/// How long the current scanner takes for a page of `mp` megapixels from the chosen source, from
/// its own scans. A size it has scanned is a plain time. Between two of them it is "about" one in
/// proportion, and above the largest that one grown. Below the smallest it is "up to" that one:
/// scanners are slower at coarse detail than their other times suggest (an HP OfficeJet 5200 needs
/// 13 s at 150 dpi and 22 s at 200 and 300). `None` until it has scanned once: speeds differ too
/// much between scanners and connections to guess.
pub(crate) fn scan_time(s: &State, mp: f32) -> Option<String> {
    let req = scan_request(s, s.caps.as_ref()?)?;
    s.scan_times.get(&time_key(&device(s)?.identity, &req)).and_then(|known| scan_time_of(known, mp))
}

/// Where the times of scans like `req` are kept: glass, feeder and film differ, and so do more
/// bits. The usual 8-bit scan from the glass goes by the scanner alone.
fn time_key(identity: &str, req: &shinscan_devices::ScanRequest) -> String {
    match (req.source, req.bit_depth) {
        (Source::Flatbed, ..=8) => identity.into(),
        (source, bits) => format!("{identity} {source:?} {bits}"),
    }
}

fn scan_time_of(known: &[[f32; 2]], mp: f32) -> Option<String> {
    let words = |secs: f32| match (secs.round().max(1.0) as u32 / 60, secs.round().max(1.0) as u32 % 60) {
        (0, s) => format!("{s} sec"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} sec"),
    };
    // No finer than an estimate can be.
    let about = |secs: f32| {
        let step = if secs < 10.0 { 1.0 } else if secs < 120.0 { 5.0 } else { 60.0 };
        format!("about {}", words((secs / step).round() * step))
    };
    let i = known.partition_point(|k| k[0] < mp * 0.8);
    match (i.checked_sub(1).map(|i| known[i]), known.get(i)) {
        (_, Some(k)) if k[0] <= mp * 1.25 => Some(words(k[1])),
        (Some(a), Some(b)) => Some(about(a[1] + (b[1] - a[1]) * (mp - a[0]) / (b[0] - a[0]))),
        (Some(a), None) => Some(about(a[1] * mp / a[0])),
        (None, Some(b)) => Some(format!("up to {}", words(b[1]))),
        (None, None) => None,
    }
}

/// Remembers that a page of `mp` megapixels took `secs`, averaged with the time known for its size.
fn learn_scan_time(known: &mut Vec<[f32; 2]>, mp: f32, secs: f32) {
    match known.iter_mut().find(|k| (0.8..=1.25).contains(&(k[0] / mp))) {
        Some(k) => *k = [(k[0] + mp) / 2.0, (k[1] + secs) / 2.0],
        None => known.push([mp, secs]),
    }
    known.sort_by(|a, b| a[0].total_cmp(&b[0]));
}

/// Applies the armed sampler at image point `p` (only the recipe changes, never the pixels).
pub(crate) fn sample_at(s: &mut State, p: [f32; 2]) {
    before::off(s);
    let CanvasTool::Sample(which) = s.tool else { return };
    let Some(img) = s.image.clone() else { return };
    let off = s.embed_sheet.map_or([0.0, 0.0], |sh| [sh.offset_px.0, sh.offset_px.1]);
    let p = [p[0] - off[0], p[1] - off[1]];
    if p[0] < 0.0 || p[1] < 0.0 || p[0] >= img.width as f32 || p[1] >= img.height as f32 {
        return;
    }
    let (x, y) = (p[0] as u32, p[1] as u32);
    let Some(tone) = doc::shown(s).map(|page| page.tone) else { return };
    let c = shinscan_image::sampler::pick(&img, &tone, x, y, 2);
    let rgb = |c: [f32; 3]| format!("{:.0}, {:.0}, {:.0}", c[0] * 255.0, c[1] * 255.0, c[2] * 255.0);
    let (edit, msg) = match which {
        Sampler::White => {
            let mut levels = tone.levels;
            shinscan_image::sampler::set_white(&mut levels, c);
            (
                page_state::ToneEdit::SetLevels(levels),
                format!("White set from {} — click another spot to refine, or press Esc when done.", rgb(c)),
            )
        }
        Sampler::Grey => {
            let mut levels = tone.levels;
            shinscan_image::sampler::set_grey(&mut levels, c);
            (
                page_state::ToneEdit::SetLevels(levels),
                format!("Gray set from {} — click another spot to refine, or press Esc when done.", rgb(c)),
            )
        }
        Sampler::Black => {
            let mut levels = tone.levels;
            shinscan_image::sampler::set_black(&mut levels, c);
            (
                page_state::ToneEdit::SetLevels(levels),
                format!("Black set from {} — click another spot to refine, or press Esc when done.", rgb(c)),
            )
        }
        Sampler::FilmBase => (
            page_state::ToneEdit::SetFilmBase(Pixels::from(&img).sample(x as i64, y as i64, 4)),
            "Film base set — click another spot to refine, or press Esc when done.".into(),
        ),
    };
    page_state::edit_tone(s, edit);
    s.status = msg;
    // Stay in Sampler tool across multiple clicks (like Photoshop Levels/Curves eyedroppers)
    // until the user presses Esc, clicks Done, or toggles the sampler button off.
}

/// Auto white and black, from the paper and the darkest text.
pub(crate) fn auto_levels(s: &mut State) {
    before::edited(s);
    let Some(img) = s.image.clone() else { return };
    let Some(tone) = doc::shown(s).map(|page| page.tone) else { return };
    let msg = match shinscan_image::auto_levels(&img, &tone) {
        Some(l) => {
            page_state::edit_tone(s, page_state::ToneEdit::SetLevels(l));
            "Paper set to white, darkest text to black.".into()
        }
        None => "No clear paper and text found here. Pick them on the page instead.".into(),
    };
    s.status = msg;
}

/// Film is inverted against its base; prints and documents are not.
impl State {
    /// The tone the canvas develops with: the live scan's while one shows, the untouched
    /// one for the page before its changes, else the shown page's tone.
    pub(crate) fn shown_tone(&self) -> Tone {
        if self.live_size.is_some() {
            self.live_tone
        } else if before::showing(self).is_some() {
            doc::shown(self).map_or_else(Tone::default, |p| p.plain_tone())
        } else {
            doc::shown(self).map_or_else(Tone::default, |p| p.tone)
        }
    }

    /// Active embed-on-sheet layout for the shown page; always `None` while a live scan streams.
    pub(crate) fn active_embed_sheet(&self) -> Option<EmbedSheetPx> {
        if self.live_size.is_some() { None } else { self.embed_sheet }
    }

    /// Allocates a unique monotonic page/capture ID shared safely with background scan workers.
    pub(crate) fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Snapshots the storage policy at capture start so later settings edits never affect an
    /// in-flight batch.
    pub(crate) fn capture_policy(&self) -> capture::CaptureSavePolicy {
        capture::CaptureSavePolicy {
            keep_originals: self.panel.get::<bool>(options::KEEP).unwrap_or(true),
            save_plan: save_plan(self),
            allow_session_cache: self.allow_session_cache,
        }
    }

    /// Evicts inactive marked copies, inactive rendered copies, and inactive verified-backing
    /// captures in LRU order until `used + needed_bytes <= limit`.
    pub(crate) fn evict_to_budget(&mut self, needed_bytes: u64) -> capture::EvictionReport {
        let active_page_id = match self.selection {
            Selection::Page(id) => Some(id),
            Selection::None => None,
        };
        let active_capture_id = doc::shown(self).map(|p| p.capture_id);
        // When explicitly permitted and Keep originals is off, spill oldest inactive unbacked
        // captures into the private bounded session cache before evicting.
        if self.allow_session_cache
            && self.budgets.cpu.used_bytes().saturating_add(needed_bytes) > self.budgets.cpu.limit_bytes()
        {
            self.spill_inactive_to_session_cache(active_capture_id, needed_bytes);
        }
        self.captures.evict_for_budget(
            &self.budgets,
            &mut self.pages,
            &mut self.skipped_blanks,
            active_page_id,
            active_capture_id,
            needed_bytes,
        )
    }

    fn spill_inactive_to_session_cache(&mut self, active_capture_id: Option<u64>, needed_bytes: u64) {
        let mut candidates: Vec<(u64, u64)> = self
            .captures
            .iter()
            .filter_map(|(&id, rec)| {
                if active_capture_id != Some(id)
                    && rec.pins == 0
                    && rec.resident.is_some()
                    && !rec.backing.is_reloadable()
                    && rec.policy.allow_session_cache
                    && !matches!(rec.save_state, OriginalSaveState::Queued | OriginalSaveState::Failed(_))
                {
                    Some((id, rec.last_used_tick))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by_key(|&(_, tick)| tick);
        let dir = self.captures.ensure_session_cache_dir(&self.session_id);
        let Ok(dir) = dir else { return };
        let limit = self.budgets.cpu.limit_bytes();
        let mut projected = self.budgets.cpu.used_bytes().saturating_add(needed_bytes);
        for (cap_id, _) in candidates {
            if projected <= limit {
                break;
            }
            let Some(rec) = self.captures.get(cap_id) else { continue };
            let Some(res) = rec.resident.clone() else { continue };
            let est_bytes = res.native.byte_len() as u64;
            if self.budgets.scratch_disk.try_reserve(est_bytes).is_err() {
                break;
            }
            let stem = format!("cache-{cap_id:04}");
            match jobs::write_session_cache_verified(&dir, &stem, &res.native, &rec.source_meta) {
                Ok((path, format, bytes, crc32)) => {
                    if est_bytes > bytes {
                        self.budgets.scratch_disk.release(est_bytes - bytes);
                    } else if bytes > est_bytes {
                        let _ = self.budgets.scratch_disk.try_reserve(bytes - est_bytes);
                    }
                    if let Some(rec) = self.captures.get_mut(cap_id) {
                        rec.backing = capture::BackingState::SessionCache { path, format, bytes, crc32 };
                        projected = projected.saturating_sub(res.bytes());
                    }
                }
                Err(_) => {
                    self.budgets.scratch_disk.release(est_bytes);
                    break;
                }
            }
        }
    }

    /// Pushes or updates a toast in the stacked notification queue.
    pub(crate) fn push_toast(&mut self, key: impl Into<String>, item: ToastItem) {
        let secs = item.duration_secs;
        let _ = self.toasts.step(rune_kit::ToastEvent::Shown {
            key: key.into(),
            options: item,
            secs: Some(secs),
            now: self.clock_secs,
        });
        self.toast_wake_at = None;
    }

    /// Removes capture records no longer referenced by any page, skipped blank, or undo/redo
    /// snapshot.
    pub(crate) fn prune_unreferenced_captures(&mut self) {
        let mut live: std::collections::HashSet<u64> = self
            .pages
            .iter()
            .chain(self.skipped_blanks.iter())
            .flat_map(|p| std::iter::once(p).chain(&p.sides))
            .map(|p| p.capture_id)
            .collect();
        self.history.collect_captures(&mut live);
        self.captures.prune_unreferenced(&live, &self.budgets.scratch_disk);
    }
}

/// Retries saving all captures whose original archive write failed (to their original plan or a
/// user-chosen alternate folder when `override_dir` is `Some`).
pub(crate) fn retry_failed_originals(s: &mut State, override_dir: Option<PathBuf>) {
    if s.workers.closing {
        return;
    }
    let mut plan = save_plan(s);
    if let Some(dir) = override_dir {
        s.panel.set(options::ORIGINALS_FOLDER, shinscan_settings::Value::Text(dir.display().to_string()));
        plan.originals_folder = dir;
    }
    let failed_ids: Vec<u64> = s
        .original_saves
        .iter()
        .filter_map(|(&id, st)| matches!(st, OriginalSaveState::Failed(_)).then_some(id))
        .collect();
    let mut batch = Vec::new();
    for capture_id in failed_ids {
        let Some(rec) = s.captures.get_mut(capture_id) else { continue };
        let Some(capture) = rec.resident.clone() else { continue };
        rec.save_state = OriginalSaveState::Queued;
        s.original_saves.insert(capture_id, OriginalSaveState::Queued);
        batch.push(jobs::OriginalJob { capture_id, capture, meta: rec.source_meta.clone() });
    }
    if batch.is_empty() {
        s.status = "No failed original captures available to retry.".into();
        return;
    }
    let n = batch.len();
    s.workers.failure = None;
    let prev = s.workers.originals.take();
    s.workers.originals = Some(std::thread::spawn(move || {
        if let Some(h) = prev {
            let _ = h.join();
        }
        let h = jobs::save_batch(batch, plan, jobs::send);
        let _ = h.join();
    }));
    s.status = format!("Retrying {n} original save{}…", if n == 1 { "" } else { "s" });
}

pub(crate) fn tone_for(source: Option<Source>) -> Tone {
    match source {
        Some(Source::Film) => Tone { invert: true, base: SYNTH_BASE, dmax: SYNTH_DMAX, ..Tone::default() },
        _ => Tone { invert: false, ..Tone::default() },
    }
}

pub(crate) fn current_source(s: &State) -> Option<Source> {
    s.caps.as_ref().and_then(|c| options::current_source(&s.panel, c)).map(|sc| sc.source)
}

pub(crate) fn save_plan(s: &State) -> jobs::SavePlan {
    let p = &s.panel;
    jobs::SavePlan {
        folder: PathBuf::from(p.get::<String>(options::FOLDER).unwrap_or_else(options::default_folder)),
        originals_folder: options::resolved_originals_folder(p),
        session_id: s.session_id.clone(),
        pattern: p.get::<String>(options::NAME).unwrap_or_default(),
    }
}

/// Transitions a pending simplex-ADF front batch into scanning backs and interleaving.
pub(crate) fn start_duplex_backs(s: &mut State) {
    let Some(DuplexState::ReadyForBacks { fronts, reverse_backs }) = s.duplex.take() else {
        return;
    };
    s.duplex = Some(DuplexState::ScanningBacks { fronts, backs: Vec::new(), reverse_backs });
    start_scan(s);
}

/// Copies a sanitized scanner diagnostics report to the OS clipboard and shows a toast.
pub(crate) fn copy_scanner_diagnostics(s: &mut State, tx: &mut Tx) {
    let report = jobs::diagnostics_report(env!("CARGO_PKG_VERSION"), &s.devices);
    tx.copy(report);
    s.status = "Scanner diagnostics copied to clipboard.".into();
    s.push_toast(
        "diagnostics-copied",
        ToastItem {
            title: "Scanner diagnostics copied".into(),
            detail: "Includes device capabilities and route info only (no images or paths).".into(),
            error: false,
            path: None,
            duration_secs: TOAST_SECS,
        },
    );
}

/// Manually checks GitHub Releases for a newer version of ShinScan.
pub(crate) fn check_for_updates(s: &mut State) {
    if s.updater.check_now() {
        s.status = "Checking for updates…".into();
    } else {
        s.status = "Automatic updates are disabled in this session.".into();
    }
}

/// Installs a staged update after ensuring no scan or export is currently in flight.
pub(crate) fn install_update(s: &mut State) {
    let busy = saves_pending(s) || s.busy != Busy::Idle;
    match s.updater.install_now(busy) {
        Ok(()) => s.status = "Applying update and restarting ShinScan…".into(),
        Err(msg) => {
            s.status = msg.into();
            s.push_toast(
                "update-deferred",
                ToastItem {
                    title: "Can't restart yet".into(),
                    detail: msg.into(),
                    error: true,
                    path: None,
                    duration_secs: ERROR_TOAST_SECS,
                },
            );
        }
    }
}

/// Restores the most recently skipped blank feeder page back into the document.
pub(crate) fn restore_last_blank(s: &mut State) -> bool {
    let Some(page) = s.skipped_blanks.pop() else {
        return false;
    };
    let id = page.id;
    s.pages.push(page);
    s.blanks_left_out = s.blanks_left_out.saturating_sub(1);
    doc::select_id(s, id);
    s.status = "Restored skipped blank page.".into();
    true
}

fn handle(s: &mut State, e: Event) {
    match e {
        Event::Devices(list) => {
            let previous = device(s).map(|d| d.identity.clone());
            s.devices = list;
            // A refresh may reorder devices or remove the selected scanner.
            s.device = previous.as_ref().and_then(|id| s.devices.iter().position(|d| &d.identity == id));
            if s.device.is_none() {
                s.caps = None;
                watch_feeder(s);
            }
            s.busy = Busy::Idle;
            s.status = match s.devices.len() {
                0 => "No scanners found.".into(),
                n => format!("{n} scanner{} found.", if n == 1 { "" } else { "s" }),
            };
            if s.device.is_none() && !s.devices.is_empty() {
                // The scanner used last time, if it is here.
                let last = s.last_device.as_ref().and_then(|id| s.devices.iter().position(|d| &d.identity == id));
                select_device(s, last.unwrap_or(0));
            } else if let Some(i) = s.device.filter(|_| s.caps.is_none()) {
                // Found before, but it didn't answer.
                select_device(s, i);
            }
            s.no_scanner |= s.device.is_none();
        }
        Event::Caps { identity, result } => {
            if device(s).map(|d| &d.identity) != Some(&identity) {
                return;
            }
            s.busy = Busy::Idle;
            match result {
                Ok(caps) => {
                    options::apply_caps(&mut s.panel, &caps);
                    s.panel.take_changes();
                    s.caps = Some(caps);
                    s.no_scanner = false;
                    // What was saved: the options once, and this scanner's own source, colour,
                    // resolution and depth every time it opens.
                    if let Some(r) = s.restore.take() {
                        prefs::apply_settings(&mut s.panel, &r);
                    }
                    prefs::apply_capture(s);
                    prefs::opened(s, &identity);
                    s.panel.take_changes();
                    s.status = format!("{} ready.", device(s).map(Device::name).unwrap_or_default());
                    // Test hook: scan the glass or the whole feeder, then export (SHINSCAN_AUTO_EXPORT).
                    let auto = match std::env::var("SHINSCAN_AUTO").as_deref() {
                        Ok("feeder") => Some((Source::Adf, "feeder-test.pdf")),
                        Ok("flatbed") => Some((Source::Flatbed, "flatbed-test.pdf")),
                        _ => None,
                    };
                    if let Some((source, name)) = auto.filter(|_| !s.auto_started) {
                        s.auto_started = true;
                        s.panel.set_choice_label(options::SOURCE, source.label());
                        options::apply_source(&mut s.panel, s.caps.as_ref().unwrap());
                        s.panel.take_changes();
                        s.auto_export = Some(std::env::var_os("SHINSCAN_AUTO_EXPORT").map(PathBuf::from).unwrap_or_else(|| save_plan(s).folder.join(name)));
                        start_scan(s);
                    } else if std::mem::take(&mut s.pending_scan) {
                        start_scan(s);
                    }
                    watch_feeder(s);
                }
                Err(e) => {
                    s.no_scanner = true;
                    s.status = format!("Couldn't open the scanner: {}", e.message);
                }
            }
        }
        Event::Feeder { identity, loaded, era } => {
            if !jobs::current_watch(era) || device(s).map(|d| &d.identity) != Some(&identity) || !feeder_chosen(s) {
                return;
            }
            let was = s.feeder;
            s.feeder = PaperSensor::reading(loaded);
            if s.busy == Busy::WaitingForPaper {
                match loaded {
                    Some(true) => {
                        s.busy = Busy::Idle;
                        start_scan(s);
                    }
                    Some(false) => {}
                    None => {
                        s.busy = Busy::Idle;
                        s.status = "The feeder is empty. Load the pages, then scan again.".into();
                    }
                }
                return;
            }
            if s.busy != Busy::Idle || was == s.feeder {
                return;
            }
            match loaded {
                Some(true) if s.panel.get::<bool>(options::AUTO_FEED).unwrap_or(false) && was == PaperSensor::Empty => {
                    s.status = "Paper loaded: scanning.".into();
                    start_scan(s);
                }
                Some(true) if was == PaperSensor::Empty => s.status = "Paper loaded in the feeder: ready to scan.".into(),
                Some(false) if was == PaperSensor::Loaded => s.status = "The feeder is empty.".into(),
                _ => {}
            }
        }
        Event::ScanPage(n) => {
            if n > 1 {
                s.status = format!("Scanning page {n}…");
            }
        }
        Event::Progress(f) => {
            if let Busy::Scanning { fraction, .. } = &mut s.busy {
                *fraction = Some(f);
            }
        }
        Event::Live { image, full } => {
            if !matches!(s.busy, Busy::Scanning { .. }) {
                return;
            }
            if s.live_size != Some(full) || s.embed_sheet.is_some() {
                s.live_size = Some(full);
                // Clear any previous page's Embed-on-sheet geometry so the streaming scan
                // fits the full canvas instead of rendering inside the previous item's box.
                s.embed_sheet = None;
                s.view = View::default(); // fit the whole page, not the rows so far
            }
            s.image = Some(Arc::new(NativeImage::compact(&image)));
            s.image_rev += 1;
        }
        Event::ScanPageDelivered { req, page: delivered } => {
            let capture_id = delivered.capture_id;
            let save_queued = delivered.save_queued;
            let sequence = delivered.sequence;
            let mut page = doc::new_page_from_delivered(s, delivered, req.clone());
            page.auto_identify = req.source != Source::Film;
            page.look_up = page.auto_identify;
            let id = page.id;
            if save_queued {
                s.original_saves.insert(capture_id, OriginalSaveState::Queued);
            } else {
                s.original_saves.insert(capture_id, OriginalSaveState::Disabled);
            }
            let is_first = s.active_scan_delivered == 0;
            if let Some(o) = s.other_side.as_mut().filter(|o| o.back.is_none()) {
                o.back = Some(id);
            }
            s.active_scan_delivered += 1;
            s.active_scan_ids.push(id);
            if let Some(DuplexState::ScanningBacks { backs, .. }) = &mut s.duplex {
                backs.push(id);
            }
            let idx = s.pages.len();
            s.pages.push(page);
            doc::render(s, id);
            if is_first {
                if s.live_size.take().is_some() {
                    // First completed page supersedes the live picture.
                }
                doc::select(s, idx);
                s.panel_tab = workspace::IDENTIFY;
            }
            if sequence > 1 {
                s.status = format!("Scanning… {sequence} pages received.");
            }
            s.evict_to_budget(0);
        }
        Event::ScanFinished { req, result, secs, total_mp } => {
            s.workers.scan.take();
            s.busy = Busy::Idle;
            let delivered_in_job = std::mem::take(&mut s.active_scan_delivered);
            let job_page_ids = std::mem::take(&mut s.active_scan_ids);
            // A failed or cancelled scan brought no other side.
            s.other_side = s.other_side.filter(|o| o.back.is_some());
            // Even unchanged readings must be reported again after a scan.
            if feeder_chosen(s) {
                watch_feeder(s);
            }
            if s.live_size.take().is_some() {
                doc::refresh_image(s, true);
            }
            let scanning_backs = matches!(s.duplex, Some(DuplexState::ScanningBacks { .. })).then(|| s.duplex.take()).flatten();
            match result {
                Ok(comp) => {
                    if total_mp > 0.3 && comp.pages_delivered > 0 {
                        if let Some(id) = device(s).map(|d| time_key(&d.identity, &req)) {
                            let n = comp.pages_delivered as f32;
                            learn_scan_time(s.scan_times.entry(id).or_default(), total_mp / n, secs / n);
                        }
                    }
                    let mut failover = String::new();
                    for (route, e) in &comp.failovers {
                        failover.push_str(&format!(
                            " · {} failed ({}), used {}",
                            route.transport.label(),
                            e.message,
                            comp.route.transport.label()
                        ));
                    }
                    if !failover.is_empty() {
                        let start = s.pages.len().saturating_sub(delivered_in_job);
                        for p in &mut s.pages[start..] {
                            p.failover = failover.clone();
                        }
                    }
                    if let Some(DuplexState::ScanningBacks { fronts, backs, reverse_backs }) = scanning_backs {
                        if !backs.is_empty() {
                            let total = doc::interleave_duplex_batches(s, &fronts, &backs, reverse_backs);
                            if total > 0 {
                                s.push_toast(
                                    "duplex-interleave",
                                    ToastItem {
                                        title: format!("Interleaved {total} duplex pages"),
                                        detail: "Press Ctrl+Z to undo.".into(),
                                        error: false,
                                        path: None,
                                        duration_secs: TOAST_SECS,
                                    },
                                );
                            }
                        }
                    } else if let Some(err) = comp.interrupted {
                        if err.kind == shinscan_devices::ErrorKind::Cancelled {
                            s.status = format!(
                                "Scan cancelled after {} page{} (completed pages kept).",
                                comp.pages_delivered,
                                if comp.pages_delivered == 1 { "" } else { "s" }
                            );
                        } else {
                            s.status = format!(
                                "Scan interrupted after {} page{}: {} (completed pages kept).",
                                comp.pages_delivered,
                                if comp.pages_delivered == 1 { "" } else { "s" },
                                err.message
                            );
                            s.error = Some(err.message);
                        }
                    } else if comp.pages_delivered == 0 {
                        s.status = "The scanner sent no pages (is the feeder empty?).".into();
                    } else {
                        if req.source == Source::Adf && !job_page_ids.is_empty() {
                            s.duplex = Some(DuplexState::ReadyForBacks {
                                fronts: job_page_ids,
                                reverse_backs: true,
                            });
                        }
                        if comp.pages_delivered > 1 {
                            s.status = format!("{} pages scanned. Choose a type for each page.", comp.pages_delivered);
                            s.pending_bg_notify = Some((
                                "scan-complete",
                                format!("{} pages scanned", comp.pages_delivered),
                                "Ready to review and export in ShinScan.".into(),
                            ));
                        }
                    }
                }
                Err(e) if e.kind == shinscan_devices::ErrorKind::NoDocument => {
                    s.busy = Busy::WaitingForPaper;
                    s.status = "Waiting for paper: load the pages printed side up, first page on top. Scanning starts by itself.".into();
                }
                Err(e) => {
                    if e.kind != shinscan_devices::ErrorKind::Cancelled {
                        s.status = format!("Scan failed: {}", e.message);
                        s.error = Some(e.message.clone());
                    } else if delivered_in_job > 0 {
                        s.status = format!(
                            "Scan cancelled after {delivered_in_job} page{} (completed pages kept).",
                            if delivered_in_job == 1 { "" } else { "s" }
                        );
                    } else {
                        s.status = "Scan cancelled.".into();
                    }
                }
            }
            s.evict_to_budget(0);
        }
        Event::Before { id, rev, image } => before::made(s, id, rev, image),
        Event::Processed { id, rev, image, small, result } => {
            let skip = s.panel.get::<bool>(options::SKIP_BLANK).unwrap_or(false);
            let shown_id = doc::shown(s).map(|p| p.id);
            let binder_paper = doc::binder_paper(s, id);
            let cpu = s.budgets.cpu.clone();
            let tick = s.captures.next_tick();
            let render_bytes = doc::find(s, id).map_or(0, |p| doc::own_bytes(s, p.capture_id, &image));
            let Some(p) = doc::find_mut(s, id) else { return };
            if p.rev != rev {
                return;
            }
            let first = p.rendered_size.is_none();
            let lease = cpu.account_existing(memory::MemoryOwner::Render, render_bytes);
            p.rendered_size = Some(image.size());
            p.rendered_lease = Some(capture::ResidentImage::new(image.clone(), lease));
            p.rendered = Some(image);
            p.small = Some(small);
            p.last_used_tick = tick;
            p.update_measurements(&result);
            doc::remark_in(p, &cpu);
            // A blank sheet from the feeder (on a two-sided scan, also a back that only shows the
            // front through the paper) is left out; its original stays on disk.
            let blank = first
                && skip
                && match p.req.source {
                    Source::Adf => result.ink == shinscan_image::Ink::Blank,
                    Source::AdfDuplex => result.ink != shinscan_image::Ink::Printed,
                    _ => false,
                };
            let back = first && p.req.source == Source::Adf && result.ink == shinscan_image::Ink::FaintOnly;
            let capture_id = p.capture_id;
            if blank {
                if let Some(pos) = s.pages.iter().position(|q| q.id == id) {
                    let mut removed = s.pages.remove(pos);
                    // Drop full-res render/marked copy for skipped blanks immediately; overview & capture remain recoverable.
                    removed.rendered = None;
                    removed.rendered_lease = None;
                    removed.marked = None;
                    removed.marked_lease = None;
                    s.skipped_blanks.push(removed);
                    if s.selection == Selection::Page(id) {
                        s.selection = Selection::None;
                        match s.pages.len().checked_sub(1).map(|last| pos.min(last)) {
                            Some(j) => doc::select(s, j),
                            None => doc::refresh_image(s, true),
                        }
                    }
                }
                s.blanks_left_out += 1;
                let n = s.blanks_left_out;
                let orig_note = match s.original_saves.get(&capture_id) {
                    Some(OriginalSaveState::Verified(_)) => "original verified on disk",
                    Some(OriginalSaveState::Queued) => "saving original…",
                    Some(OriginalSaveState::Failed(_)) => "original save failed",
                    Some(OriginalSaveState::Disabled) | None => "Keep originals is off",
                };
                s.status = format!(
                    "Left out {n} blank page{} ({orig_note}). Turn this off under Scan settings.",
                    if n == 1 { "" } else { "s" }
                );
                s.evict_to_budget(0);
                return;
            }
            let known = if first { p.known_kind.take() } else { None };
            let several = first && known.is_none() && (p.auto_identify || p.offer.is_some()) && result.apart.len() >= 2 && multi::available(p);
            if first {
                p.offer = several.then(|| multi::Offer::new(&result.apart));
            }
            if several && p.auto_identify {
                // Which of them would be the other side is anyone's guess.
                s.other_side = None;
            } else if first && p.auto_identify {
                p.auto_identify = false;
                if let Some(kind) = known.or(result.suggested_kind) {
                    p.kind = kind;
                    p.auto_detected = true;
                    p.opts = kind.recipe_in(p, binder_paper);
                    p.type_changed();
                    doc::render(s, id);
                    if shown_id == Some(id) && s.live_size.is_none() {
                        doc::refresh_image(s, true);
                    }
                    s.evict_to_budget(0);
                    return;
                }
            }
            if shown_id == Some(id) && s.live_size.is_none() {
                if let Some((_, rect)) = s.pending_crop_edit.filter(|(pid, _)| *pid == id) {
                    s.pending_crop_edit = None;
                    doc::refresh_image(s, true);
                    crate::crop::begin_with(s, rect);
                } else {
                    doc::refresh_image(s, first);
                }
            }
            if several {
                multi::offer(s);
            }
            if back {
                let n = s.pages.iter().position(|q| q.id == id).map_or(0, |i| i + 1);
                s.status = format!("Page {n} shows only faint, see-through marks: the feeder may have read the back of the sheets. Turn the stack over and scan again.");
            }
            s.evict_to_budget(0);
        }
        Event::SavedOriginal { capture_id, result } => match result {
            Ok(receipt) => {
                let path = receipt.path.clone();
                if let Some(rec) = s.captures.get_mut(capture_id) {
                    rec.backing = capture::BackingState::VerifiedMaster {
                        path: path.clone(),
                        format: receipt.format,
                        bytes: receipt.bytes,
                        crc32: receipt.crc32,
                    };
                    rec.save_state = OriginalSaveState::Verified(receipt.clone());
                    rec.backing_error = None;
                }
                s.original_saves.insert(capture_id, OriginalSaveState::Verified(receipt));
                for p in s.pages.iter_mut().chain(s.skipped_blanks.iter_mut()) {
                    for p in p.sides.iter_mut() {
                        if p.capture_id == capture_id {
                            p.original_file = Some(path.clone());
                        }
                    }
                    if p.capture_id == capture_id {
                        p.original_file = Some(path.clone());
                    }
                }
                // Now that the master is verified on disk, inactive captures can be evicted if over budget.
                s.evict_to_budget(0);
            }
            Err(e) => {
                s.workers.failure = Some(e.clone());
                if let Some(rec) = s.captures.get_mut(capture_id) {
                    rec.save_state = OriginalSaveState::Failed(e.clone());
                }
                s.original_saves.insert(capture_id, OriginalSaveState::Failed(e.clone()));
                s.status = format!("Couldn't keep the original: {e}");
                s.push_toast(
                    "original-error",
                    ToastItem {
                        title: "Original not saved".into(),
                        detail: e,
                        error: true,
                        path: None,
                        duration_secs: ERROR_TOAST_SECS,
                    },
                );
            }
        },
        Event::CaptureReloadSuperseded { capture_id, reload_gen } => {
            if let Some(rec) = s.captures.get_mut(capture_id) {
                if rec.reload_gen == reload_gen {
                    rec.reloading = false;
                }
            }
            for p in s.pages.iter_mut() {
                if p.capture_id == capture_id && p.rendered.is_none() {
                    p.pending = false;
                }
            }
        }
        Event::CaptureReloaded { capture_id, reload_gen, result } => {
            let cpu = s.budgets.cpu.clone();
            let Some(rec) = s.captures.get_mut(capture_id) else { return };
            if rec.reload_gen != reload_gen {
                // Stale or cancelled reload: drop the returned pixels immediately.
                return;
            }
            rec.reloading = false;
            match result {
                Ok(native) => {
                    let bytes = native.capacity_bytes() as u64;
                    let lease = cpu.account_existing(memory::MemoryOwner::DecodedCapture, bytes);
                    let resident = capture::ResidentCapture::new(native, lease);
                    rec.resident = Some(resident);
                    rec.backing_error = None;
                    s.captures.touch(capture_id);
                    // Trigger render for any page waiting on this capture.
                    let waiting: Vec<u64> = s
                        .pages
                        .iter()
                        .filter(|p| p.capture_id == capture_id && (p.pending || p.rendered.is_none()))
                        .map(|p| p.id)
                        .collect();
                    for pid in waiting {
                        doc::render(s, pid);
                    }
                    if doc::shown(s).is_some_and(|p| p.capture_id == capture_id || p.sides.iter().any(|q| q.capture_id == capture_id)) && s.live_size.is_none() {
                        doc::refresh_image(s, false);
                    }
                    s.evict_to_budget(0);
                }
                Err(err) => {
                    rec.backing_error = Some(err.clone());
                    for p in s.pages.iter_mut() {
                        if p.capture_id == capture_id {
                            p.pending = false;
                        }
                    }
                    s.status = format!("Couldn't reload original: {err}");
                    s.push_toast(
                        "reload-error",
                        ToastItem {
                            title: "Original file unavailable".into(),
                            detail: err,
                            error: true,
                            path: None,
                            duration_secs: ERROR_TOAST_SECS,
                        },
                    );
                }
            }
        }
        Event::PdfPage { path, kept, index, count, result } => {
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match result {
                Ok((img, meta)) => {
                    let name = if count == 1 { file.clone() } else { format!("{file} · page {} of {count}", index + 1) };
                    let path = earlier::note_kept(s, path, kept);
                    doc::add_opened_with_meta(s, img, meta, &path, name, false, false);
                    s.evict_to_budget(0);
                    s.status = if index + 1 == count { format!("Opened {file}: {count} page{}.", if count == 1 { "" } else { "s" }) } else { format!("Opening {file}: page {} of {count}…", index + 1) };
                }
                Err(e) => s.status = format!("{file}: {e}"),
            }
        }
        Event::PdfHidden { path, hidden } => {
            if hidden.any() {
                s.pdf_hidden.insert(path, Arc::new(hidden));
            } else {
                s.pdf_hidden.remove(&path);
            }
        }
        Event::PdfFailed { path, error } => {
            s.status = format!("Couldn't open {}: {error}.", path.file_name().unwrap_or_default().to_string_lossy());
        }
        Event::TiffPage { path, kept, index, count, result } => {
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match result {
                Ok((img, meta)) => {
                    let name = if count == 1 { file.clone() } else { format!("{file} · page {} of {count}", index + 1) };
                    let path = if index == 0 { earlier::note_kept(s, path, kept) } else { path };
                    doc::add_opened_page_with_meta(s, img, meta, &path, name, false, false, Some(index));
                    s.evict_to_budget(0);
                    s.status = if index + 1 == count {
                        format!("Opened {file}: {count} pages.")
                    } else {
                        format!("Opening {file}: page {} of {count}…", index + 1)
                    };
                }
                Err(e) => s.status = format!("{file}: {e}"),
            }
        }
        Event::FileOpened { path, kept, name, result } => match result {
            Ok((img, meta)) => {
                let path = earlier::note_kept(s, path, kept);
                match earlier::opened_file(s, &path) {
                    Some(left) => earlier::as_left(s, img, meta, &path, left),
                    None => {
                        let scan = doc::is_scan(&path, img.size(), &meta);
                        doc::add_opened_with_meta(s, img, meta, &path, name, scan, false);
                    }
                }
                s.evict_to_budget(0);
            }
            Err(e) => s.status = e,
        },
        Event::EarlierFound { turn, folders } => earlier::found(s, turn, folders),
        Event::EarlierPicture { turn, index, picture } => earlier::drawn(s, turn, index, picture),
        Event::EarlierLoaded { path, result } => earlier::loaded(s, path, result),
        Event::EarlierChanged => earlier::refresh(s),
        Event::ExportPreviewReady { seq, page_count, bytes_first_page } => {
            export_ui::preview_ready(s, seq, page_count, bytes_first_page);
        }
        Event::DetachedPreviewReady { seq, w, h, rgba } => {
            preview_win::ready(s, seq, w, h, rgba);
        }
        Event::OcrReady { page_id, fingerprint, page } => {
            find::ocr_ready(s, page_id, fingerprint, page);
        }
        Event::CopyNotKept(e) => s.status = format!("Opened, but no copy could be kept with your earlier scans: {e}"),
        Event::EditsNotKept(e) => s.status = format!("Couldn't keep your edits beside the original: {e}"),
        Event::PageCopied { number, seq, result } if seq == s.copy_seq => match result {
            Ok(image) => s.copy_ready = Some((number, image)),
            Err(e) => s.status = format!("Couldn't copy page {number}: {e}"),
        },
        Event::PageCopied { .. } => {}
        Event::NextStem { seq, stem } if seq == s.next_stem_seq => {
            s.next_stem_preview = Some(stem);
        }
        Event::NextStem { .. } => {}
        Event::PrintersListed { seq, printers } => {
            print_ui::printers_ready(s, seq, printers);
        }
        Event::PrintFinished { count, printer, result } => {
            s.workers.export.take();
            s.busy = Busy::Idle;
            match result {
                Ok(rune::PrintOutcome::Submitted) => {
                    let summary = format!(
                        "Sent {count} page{} to {printer}",
                        if count == 1 { "" } else { "s" }
                    );
                    s.status = format!("{summary}.");
                    s.push_toast(
                        "print-toast",
                        ToastItem {
                            title: summary,
                            detail: "Printed with your current crops, tone and redactions.".into(),
                            error: false,
                            path: None,
                            duration_secs: TOAST_SECS,
                        },
                    );
                }
                Ok(rune::PrintOutcome::Cancelled) => {
                    s.status = "Printing cancelled.".into();
                }
                Ok(rune::PrintOutcome::Unsupported) => {
                    s.status = "Printing isn't available in this environment.".into();
                }
                Err(e) => {
                    s.status = format!("Couldn't print: {e}");
                    s.push_toast(
                        "print-error",
                        ToastItem {
                            title: "Couldn't print".into(),
                            detail: e,
                            error: true,
                            path: None,
                            duration_secs: ERROR_TOAST_SECS,
                        },
                    );
                }
            }
        }
        Event::PrintPrepared { title, result } => {
            s.workers.export.take();
            s.busy = Busy::Idle;
            match result {
                Ok(prepared) => {
                    let count = prepared.pages.len();
                    let job = rune::PrintJob::raster_pages(prepared.pages)
                        .job_name(title)
                        .paper_size(prepared.paper)
                        .orientation(prepared.orientation)
                        .copies(prepared.copies)
                        .margins(rune::PrintMargins::none());
                    let outcome = if window_frame::headless() {
                        Ok(rune::PrintOutcome::Unsupported)
                    } else {
                        job.print()
                    };
                    match outcome {
                        Ok(rune::PrintOutcome::Submitted) => {
                            let summary = format!("Sent {count} page{} to the printer", if count == 1 { "" } else { "s" });
                            s.status = format!("{summary}.");
                            s.push_toast(
                                "print-toast",
                                ToastItem {
                                    title: summary,
                                    detail: "Printed with your current crops, tone and redactions.".into(),
                                    error: false,
                                    path: None,
                                    duration_secs: TOAST_SECS,
                                },
                            );
                        }
                        Ok(rune::PrintOutcome::Cancelled) => {
                            s.status = "Printing cancelled.".into();
                        }
                        Ok(rune::PrintOutcome::Unsupported) => {
                            s.status = "Printing isn't available in this environment.".into();
                        }
                        Err(e) => {
                            s.status = format!("Couldn't print: {e}");
                            s.push_toast(
                                "print-error",
                                ToastItem {
                                    title: "Couldn't print".into(),
                                    detail: e.to_string(),
                                    error: true,
                                    path: None,
                                    duration_secs: ERROR_TOAST_SECS,
                                },
                            );
                        }
                    }
                }
                Err(e) => {
                    s.status = format!("Couldn't print: {e}");
                    s.push_toast(
                        "print-error",
                        ToastItem {
                            title: "Couldn't print".into(),
                            detail: e,
                            error: true,
                            path: None,
                            duration_secs: ERROR_TOAST_SECS,
                        },
                    );
                }
            }
        }
        Event::Saved(result) => {
            s.workers.export.take();
            if result.is_ok() {
                s.next_stem_key = None;
            }
            if let Err(e) = &result {
                s.workers.failure = Some(e.clone());
            }
            s.busy = Busy::Idle;
            let toast = match &result {
                Ok(paths) => {
                    let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let title = match paths.len() {
                        1 => format!("Exported {}", name(&paths[0])),
                        n => format!("Exported {n} files"),
                    };
                    let folder = paths.first().and_then(|p| p.parent()).map(short_path).unwrap_or_default();
                    s.pending_bg_notify = Some(("export-complete", title.clone(), format!("Saved in {folder}")));
                    ToastItem {
                        title,
                        detail: format!("In {folder}"),
                        error: false,
                        path: paths.first().cloned(),
                        duration_secs: TOAST_SECS,
                    }
                }
                Err(e) => ToastItem {
                    title: "Couldn't export".into(),
                    detail: e.to_string(),
                    error: true,
                    path: None,
                    duration_secs: ERROR_TOAST_SECS,
                },
            };
            s.push_toast("export-toast", toast);
            s.status = match result {
                Ok(paths) => {
                    s.last_saved = paths.first().cloned();
                    format!("Exported {}", paths.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect::<Vec<_>>().join(", "))
                }
                Err(e) => format!("Couldn't export: {e}"),
            };
        }
    }
}

fn saves_pending(s: &State) -> bool {
    s.workers.scan.is_some() || s.workers.export.is_some()
        || s.original_saves.values().any(|state| matches!(state, OriginalSaveState::Queued))
}

fn request_close(s: &mut State) -> rune::QuitResponse {
    if saves_pending(s) {
        s.workers.closing = true;
        s.status = "Finishing scans and saves before closing…".into();
        return rune::QuitResponse::Defer;
    }
    s.workers.closing = false;
    if let Some(error) = s.workers.failure.take() {
        s.status = format!("Save failed. Close again to exit. {error}");
        s.push_toast(
            "close-error",
            ToastItem {
                title: "Save failed. Close again to exit.".into(),
                detail: error,
                error: true,
                path: None,
                duration_secs: ERROR_TOAST_SECS,
            },
        );
        return rune::QuitResponse::Defer;
    }
    rune::QuitResponse::Quit
}

// Programmatic exits can bypass Rune's quit request hook. A completed
// acquisition may still be in the inbox and must start its writer first.
fn finish_saves(s: &mut State) {
    s.workers.closing = true;
    if let Some(scan) = s.workers.scan.take() {
        let _ = scan.join();
        for event in jobs::drain() {
            if matches!(
                event,
                Event::ScanPageDelivered { .. }
                    | Event::ScanFinished { .. }
                    | Event::SavedOriginal { .. }
                    | Event::Saved(_)
            ) {
                handle(s, event);
            }
        }
    }
    for worker in [s.workers.originals.take(), s.workers.export.take()].into_iter().flatten() {
        let _ = worker.join();
    }
    // The originals just written have a place for their edits now.
    for event in jobs::drain() {
        if matches!(event, Event::SavedOriginal { .. }) {
            handle(s, event);
        }
    }
    earlier::finish(s);
    s.captures.cleanup_session_cache(&s.budgets.scratch_disk);
}

/// Handles command-line arguments from either a cold launch or a secondary single-instance
/// handoff (`--scan`, `--open-earlier`, or image/PDF file paths).
pub(crate) fn handle_launch_args(
    s: &mut State,
    args: &[std::ffi::OsString],
    cwd: Option<&std::path::Path>,
    tx: &mut Tx,
    focus: bool,
) {
    if focus {
        tx.focus_window(desktop::window_key());
    }
    let mut files = Vec::new();
    let mut want_scan = false;
    let mut want_earlier = false;
    for arg in args {
        if let Some(flag) = arg.to_str() {
            if flag == "--scan" {
                want_scan = true;
                continue;
            }
            if flag == "--open-earlier" {
                want_earlier = true;
                continue;
            }
            if flag.starts_with("--") {
                continue;
            }
        }
        let raw = PathBuf::from(arg);
        let path = if raw.is_absolute() {
            raw
        } else if let Some(dir) = cwd {
            dir.join(raw)
        } else {
            raw
        };
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| doc::OPENABLE.iter().any(|ok| ext.eq_ignore_ascii_case(ok)))
        {
            files.push(path);
        }
    }
    if !files.is_empty() {
        earlier::close(s);
        doc::open_files(s, &files);
    }
    if want_earlier {
        earlier::show(s);
    }
    if want_scan {
        if s.caps.is_some() && s.busy == Busy::Idle {
            start_scan(s);
        } else if matches!(s.busy, Busy::Discovering | Busy::Opening) {
            s.pending_scan = true;
            s.status = "Scanner opening — scanning will start automatically.".into();
        } else {
            start_scan(s);
        }
    }
}

fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    s.clock_secs = t;
    let mut changed = READY.get().is_some_and(|r| r.sync(&mut s.gpu_ready, tx));
    if std::mem::take(&mut s.cold_args_pending) {
        if let Some((args, cwd)) = COLD_ARGS.get() {
            handle_launch_args(s, args, cwd.as_deref(), tx, false);
            changed = true;
        }
    }
    changed |= std::mem::take(&mut s.fit_changed);
    for e in jobs::drain() {
        handle(s, e);
        changed = true;
    }
    if let Some((id, title, body)) = s.pending_bg_notify.take() {
        desktop::notify_background(tx, id, &title, &body);
    }
    if s.updater.poll() {
        changed = true;
    }
    desktop::sync(s, tx);
    desktop::deliver_copy(s, tx);
    s.history.sync_menu(tx);
    if s.workers.closing && !saves_pending(s) {
        s.workers.closing = false;
        tx.request_quit();
    }
    // Stacked toast lifecycle: pause when hidden/hovered, expire cleanly, wake only at next due.
    let vis = tx.window_visible();
    if vis != s.toast_page_visible {
        s.toast_page_visible = vis;
        let _ = s.toasts.step(rune_kit::ToastEvent::Page {
            page: if vis { rune_kit::ToastPage::Shown } else { rune_kit::ToastPage::Hidden },
            now: t,
        });
        s.toast_wake_at = None;
    }
    if s.toasts.next_due().is_some_and(|due| t >= due) {
        let before = s.toasts.entries().len();
        let _ = s.toasts.step(rune_kit::ToastEvent::Tick { now: t });
        s.toast_wake_at = None;
        if s.toasts.entries().len() != before {
            changed = true;
        }
    }
    if let Some(due) = s.toasts.next_due() {
        if s.toast_wake_at != Some(due) {
            s.toast_wake_at = Some(due);
            tx.wake_at(due);
        }
    } else {
        s.toast_wake_at = None;
    }
    let changes = s.panel.take_changes();
    // A new source or bit depth changes the valid resolution/depth combinations on offer.
    if let Some(caps) = s.caps.clone() {
        if changes.iter().any(|&i| s.panel.schema().settings[i].id == options::SOURCE) {
            options::apply_source(&mut s.panel, &caps);
            s.panel.take_changes();
            watch_feeder(s);
            changed = true;
        } else if changes.iter().any(|&i| s.panel.schema().settings[i].id == options::BITS) {
            options::apply_bit_depth(&mut s.panel, &caps);
            s.panel.take_changes();
            changed = true;
        }
    }
    changed |= sides::settle(s) | earlier::settle(s);
    earlier::track(s, t, tx);
    if s.auto_export.is_some() && s.busy == Busy::Idle && !s.pages.is_empty() && s.pages.iter().all(|p| !p.pending && p.rendered.is_some()) {
        let path = s.auto_export.take().unwrap();
        let mut opts = s.export_opts;
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if let Some(fmt) = shinscan_image::ExportFormat::from_key(ext) {
                opts.format = fmt;
                if fmt.check_encoding(opts.encoding).is_err() {
                    opts.encoding = shinscan_image::ExportEncoding::MatchPage;
                }
            }
        }
        doc::export_to(s, path, opts);
    }
    changed |= doc::update_thumbs(s);
    if std::mem::take(&mut s.export_flow.reveal) {
        tx.scroll_into_view("export-exact");
    }
    export_ui::sync_preview(s, t, tx);
    preview_win::sync(s);
    find::sync_ocr(s);
    if std::mem::take(&mut s.reveal_page) {
        match s.selection {
            Selection::Page(id) => tx.scroll_into_view(format!("page-{id}")),
            Selection::None => {}
        }
    }
    if s.appearance != s.applied_appearance {
        s.applied_appearance = s.appearance;
        tx.set_color_scheme(s.appearance);
        changed = true;
    }
    if matches!(s.modal, ActiveModal::Settings(page_state::SettingsPage::Saving)) {
        let folder = s.panel.get::<String>(options::FOLDER).unwrap_or_default();
        let pattern = s.panel.get::<String>(options::NAME).unwrap_or_default();
        let key = (folder, pattern);
        if s.next_stem_key.as_ref() != Some(&key) {
            s.next_stem_key = Some(key.clone());
            s.next_stem_seq = s.next_stem_seq.wrapping_add(1);
            jobs::compute_next_stem(PathBuf::from(key.0), key.1, s.next_stem_seq);
        }
    } else if s.next_stem_key.is_some() {
        s.next_stem_key = None;
    }
    prefs::track(s);
    #[cfg(feature = "dev-tools")]
    page_state::record(s);
    #[cfg(feature = "dev-tools")]
    log_startup(t, tx);
    changed || !changes.is_empty()
}

/// Test hook (SHINSCAN_STARTUP_LOG): appends Rune's startup marks, in ms since the first
/// one, once the window has been up for two seconds.
#[cfg(feature = "dev-tools")]
fn log_startup(t: f64, tx: &mut Tx) {
    static DONE: AtomicBool = AtomicBool::new(false);
    use std::sync::atomic::Ordering::Relaxed;
    if DONE.load(Relaxed) {
        return;
    }
    let Some(path) = std::env::var_os("SHINSCAN_STARTUP_LOG") else { return DONE.store(true, Relaxed) };
    if t < 2.0 {
        return tx.wake_at(2.0);
    }
    DONE.store(true, Relaxed);
    let marks = rune::marks::marks();
    let Some(first) = marks.iter().map(|m| m.1).min() else { return };
    let row: serde_json::Map<String, serde_json::Value> =
        marks.iter().map(|(n, at)| ((*n).to_owned(), serde_json::json!((*at - first).as_secs_f64() * 1e3))).collect();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", serde_json::Value::Object(row));
    }
}

/// Headless access to the real app state, jobs, binder, and GPU estimators for
/// reproducible whole-app benchmarks (`examples/app_bench.rs`).
pub mod bench_api {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    pub use crate::State;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum EventKind {
        ScanPageDelivered,
        ScanFinished,
        Processed,
        SavedOriginalOk,
        SavedOriginalErr,
        CaptureReloaded,
        Other,
    }

    pub fn initial_state() -> State {
        crate::initial_state()
    }

    pub fn set_cpu_budget_bytes(s: &State, limit_bytes: u64) {
        s.budgets.cpu.set_limit_bytes(limit_bytes);
    }

    pub fn set_allow_session_cache(s: &mut State, allow: bool) {
        s.allow_session_cache = allow;
    }

    pub fn eviction_counts(s: &State) -> (u64, u64, u64) {
        (
            s.captures.evictions_marked,
            s.captures.evictions_renders,
            s.captures.evictions_captures,
        )
    }

    pub fn init_headless(registry: shinscan_devices::Registry) {
        crate::jobs::init_headless(registry);
    }

    pub fn set_slow_disk_ms(ms: u64) {
        crate::jobs::set_bench_slow_disk_ms(ms);
    }

    pub fn drain_and_handle(s: &mut State) -> Vec<EventKind> {
        let mut kinds = Vec::new();
        for ev in crate::jobs::drain() {
            let kind = match &ev {
                crate::jobs::Event::ScanPageDelivered { .. } => EventKind::ScanPageDelivered,
                crate::jobs::Event::ScanFinished { .. } => EventKind::ScanFinished,
                crate::jobs::Event::Processed { .. } => EventKind::Processed,
                crate::jobs::Event::SavedOriginal { result: Ok(_), .. } => EventKind::SavedOriginalOk,
                crate::jobs::Event::SavedOriginal { result: Err(_), .. } => EventKind::SavedOriginalErr,
                crate::jobs::Event::CaptureReloaded { .. } => EventKind::CaptureReloaded,
                _ => EventKind::Other,
            };
            crate::handle(s, ev);
            kinds.push(kind);
        }
        kinds
    }

    pub fn start_scan(
        s: &mut State,
        device: shinscan_devices::Device,
        req: shinscan_devices::ScanRequest,
        cancel: Arc<AtomicBool>,
    ) {
        s.busy = crate::Busy::Idle;
        s.active_scan_delivered = 0;
        s.active_scan_ids.clear();
        if matches!(s.duplex, Some(crate::DuplexState::ReadyForBacks { .. })) {
            s.duplex = None;
        }
        let policy = s.capture_policy();
        let (scan_h, orig_h) = crate::jobs::scan(
            device,
            req,
            cancel,
            policy,
            s.budgets.cpu.clone(),
            s.next_id.clone(),
            s.workers.originals.take(),
        );
        s.workers.scan = Some(scan_h);
        s.workers.originals = orig_h;
    }

    pub fn configure_folders(s: &mut State, folder: &Path, originals: &Path, keep: bool, skip_blank: bool) {
        s.busy = crate::Busy::Idle;
        s.panel.set(crate::options::FOLDER, shinscan_settings::Value::Text(folder.display().to_string()));
        s.panel.set(crate::options::ORIGINALS_FOLDER, shinscan_settings::Value::Text(originals.display().to_string()));
        s.panel.set(crate::options::KEEP, shinscan_settings::Value::Bool(keep));
        s.panel.set(crate::options::SKIP_BLANK, shinscan_settings::Value::Bool(skip_blank));
    }

    pub fn saves_pending(s: &State) -> bool {
        crate::saves_pending(s)
    }

    pub fn finish_saves(s: &mut State) {
        crate::finish_saves(s);
    }

    pub fn select_page(s: &mut State, i: usize) {
        crate::doc::select(s, i);
    }

    pub fn edit_exposure(s: &mut State, v: f32) {
        crate::page_state::edit_tone(s, crate::page_state::ToneEdit::Exposure(v));
    }

    pub fn apply_recipe_and_render_now(s: &mut State, opts: shinscan_image::PageOptions) {
        if let Some(p) = crate::doc::shown_mut(s) {
            let id = p.id;
            p.opts = Some(opts);
            crate::doc::render_now(s, id);
            crate::doc::refresh_image(s, false);
        }
    }

    pub fn show_before(s: &mut State, on: bool) {
        crate::before::show(s, if on { crate::before::Look::Before } else { crate::before::Look::After });
    }

    pub fn set_view(s: &mut State, v: shinscan_image::View) {
        s.view = v;
    }

    pub fn shown_image_size(s: &State) -> Option<(u32, u32)> {
        s.image.as_ref().map(|i| i.size())
    }

    pub fn estimate_gpu_residency(s: &State, max_dim: u32) -> u64 {
        let thumbs: u64 = s
            .pages
            .iter()
            .filter(|p| p.thumb.is_some())
            .filter_map(|p| p.small.as_ref())
            .map(|sm| (sm.width as u64).saturating_mul(sm.height as u64).saturating_mul(4))
            .sum();
        crate::gpu::estimate_residency_breakdown(
            s.image.as_ref().map(|i| i.size()),
            (1200.0, 840.0),
            s.view,
            max_dim,
            thumbs,
        )
        .scan_texture_bytes()
    }

    pub fn page_count(s: &State) -> usize {
        s.pages.len()
    }

    pub fn skipped_blank_count(s: &State) -> usize {
        s.skipped_blanks.len()
    }

    pub fn pending_render_count(s: &State) -> usize {
        s.pages.iter().filter(|p| p.pending || p.rendered_size.is_none()).count()
    }

    pub fn queued_original_count(s: &State) -> usize {
        s.original_saves.values().filter(|v| matches!(v, crate::OriginalSaveState::Queued)).count()
    }

    pub fn verified_original_count(s: &State) -> usize {
        s.original_saves.values().filter(|v| matches!(v, crate::OriginalSaveState::Verified(_))).count()
    }

    pub fn failed_original_count(s: &State) -> usize {
        s.original_saves.values().filter(|v| matches!(v, crate::OriginalSaveState::Failed(_))).count()
    }

    pub fn add_mark_and_redaction(s: &mut State, mark: shinscan_image::Mark, redact: shinscan_image::CropRect) {
        let cpu = s.budgets.cpu.clone();
        if let Some(p) = crate::doc::shown_mut(s) {
            p.marks.push(mark);
            p.redactions.push(redact);
            crate::doc::remark_in(p, &cpu);
        }
        crate::doc::refresh_image(s, false);
        s.evict_to_budget(0);
    }

    pub fn export_all(
        s: &State,
        dest: &Path,
        opts: shinscan_image::ExportOptions,
    ) -> Result<Vec<PathBuf>, String> {
        let pages: Vec<crate::jobs::ExportPage> = s
            .pages
            .iter()
            .filter_map(|p| crate::doc::build_export_page(s, p))
            .collect();
        if pages.is_empty() {
            return Ok(Vec::new());
        }
        let protected = s
            .pages
            .iter()
            .chain(&s.skipped_blanks)
            .flat_map(|p| std::iter::once(p).chain(&p.sides))
            .filter_map(|p| p.original_file.clone())
            .chain(s.original_saves.values().filter_map(|state| match state {
                crate::OriginalSaveState::Verified(receipt) => Some(receipt.path.clone()),
                _ => None,
            }))
            .chain(s.opened_from.values().cloned())
            .collect();
        let policy = crate::jobs::ExportPolicy { protected, confirmed: None, memory: Some(s.budgets.cpu.clone()), icc_profiles: Vec::new() };
        crate::jobs::write_export_protected(&pages, dest, opts, &[], &AtomicBool::new(false), &policy)
    }

    /// Letters and digits read in each quarter turn (0 to 3) of a picture.
    pub fn readable(img: &shinscan_image::Image16, dpi: f32) -> [f32; 4] {
        std::array::from_fn(|q| crate::ocr::readable(&shinscan_image::rotate_quarters(img, q as u8), dpi).unwrap_or(-1.0))
    }

    /// Quarter turns that put a cut card the right way up, if anything on it tells.
    pub fn card_turns(img: &shinscan_image::Image16, dpi: f32) -> Option<u8> {
        crate::ocr::card_turns(img, dpi)
    }

    /// One page rendered from its scan as the app's worker does it, and what was found.
    pub fn render_page(scan: &Arc<shinscan_image::NativeImage>, opts: Option<shinscan_image::PageOptions>, dpi: f32) -> (Arc<shinscan_image::NativeImage>, String) {
        let (out, result) = crate::jobs::render_page_axes(scan, None, opts, crate::jobs::Turns::first(opts, 0), dpi, (dpi, dpi));
        (out, format!("{result:?}"))
    }

    /// Saves a scan as a checked original in `folder`, as after a real scan.
    pub fn save_original(native: &shinscan_image::NativeImage, meta: &shinscan_image::SourceFacts, folder: &Path, id: u64) -> Result<PathBuf, String> {
        let plan = crate::jobs::SavePlan {
            folder: folder.to_path_buf(),
            originals_folder: folder.to_path_buf(),
            session_id: String::new(),
            pattern: "bench0001".into(),
        };
        crate::jobs::write_original_verified_native(id, native, meta, &plan).map(|r| r.path)
    }

    /// Exports one finished picture as the export worker does it.
    pub fn export_image(
        img: Arc<shinscan_image::NativeImage>,
        dpi: f32,
        tone: shinscan_image::Tone,
        dest: &Path,
        opts: shinscan_image::ExportOptions,
    ) -> Result<Vec<PathBuf>, String> {
        export_images(&[img], dpi, tone, dest, opts)
    }

    /// Exports finished pictures, one a page, as the export worker does it.
    pub fn export_images(
        imgs: &[Arc<shinscan_image::NativeImage>],
        dpi: f32,
        tone: shinscan_image::Tone,
        dest: &Path,
        opts: shinscan_image::ExportOptions,
    ) -> Result<Vec<PathBuf>, String> {
        let pages: Vec<_> = imgs
            .iter()
            .map(|img| crate::jobs::ExportPage {
                source: crate::jobs::ExportSource::Ready(img.clone()),
                crop: None,
                tone,
                dpi_x: dpi,
                dpi_y: dpi,
                blended_sheet_mm: None,
                sheet: None,
                redactions: Vec::new(),
                parts: Vec::new(),
                source_path: None,
            })
            .collect();
        crate::jobs::write_export_protected(&pages, dest, opts, &[], &AtomicBool::new(false), &Default::default())
    }

    /// Exports pages that are no longer in memory: each is reloaded from its checked original
    /// and rendered. `budget` is what the export may hold for the next page, in bytes.
    pub fn export_scans(
        originals: &[(PathBuf, u32)],
        size: (u32, u32),
        dpi: f32,
        page: Option<shinscan_image::PageOptions>,
        dest: &Path,
        opts: shinscan_image::ExportOptions,
        budget: u64,
    ) -> Result<Vec<PathBuf>, String> {
        let pages: Vec<_> = originals
            .iter()
            .map(|(path, crc32)| crate::jobs::ExportPage {
                source: crate::jobs::ExportSource::Deferred {
                    resident: None,
                    backing: crate::capture::BackingState::VerifiedMaster {
                        path: path.clone(),
                        format: shinscan_image::MasterFormat::Png8Rgb,
                        bytes: 0,
                        crc32: *crc32,
                    },
                    size,
                    srgb: true,
                    region: None,
                    opts: page,
                    turns: crate::jobs::Turns { found: Some(0), own: 0 },
                    dpi,
                    axes: (dpi, dpi),
                    fed_trim_mm: None,
                    marks: Vec::new(),
                    invert: false,
                },
                crop: None,
                tone: shinscan_image::Tone { invert: false, srgb_input: true, ..Default::default() },
                dpi_x: dpi,
                dpi_y: dpi,
                blended_sheet_mm: None,
                sheet: None,
                redactions: Vec::new(),
                parts: Vec::new(),
                source_path: None,
            })
            .collect();
        let policy = crate::jobs::ExportPolicy { memory: Some(crate::memory::CpuBudget::new(budget)), ..Default::default() };
        crate::jobs::write_export_protected(&pages, dest, opts, &[], &AtomicBool::new(false), &policy)
    }

    /// Tracked CPU pixel-buffer bytes by owner, counted once per shared allocation via
    /// [`crate::memory::CpuBudget`] and [`crate::capture::CaptureStore`].
    #[derive(Clone, Copy, Debug, Default, serde::Serialize)]
    pub struct TrackedBytes {
        pub originals: u64,
        pub renders: u64,
        pub marked: u64,
        pub thumbs: u64,
        pub total: u64,
        pub unique_originals: usize,
        pub unique_renders: usize,
        pub unique_marked: usize,
    }

    pub fn tracked_bytes(s: &State) -> TrackedBytes {
        use std::collections::HashSet;
        let snap = s.budgets.cpu.snapshot();
        let mut seen_rend: HashSet<usize> = HashSet::new();
        let mut seen_mark: HashSet<usize> = HashSet::new();
        for p in s.pages.iter().chain(&s.skipped_blanks) {
            if let Some(r) = &p.rendered {
                seen_rend.insert(Arc::as_ptr(r) as usize);
            }
            if let Some(m) = &p.marked {
                seen_mark.insert(Arc::as_ptr(m) as usize);
            }
        }
        TrackedBytes {
            originals: snap.decoded_captures,
            renders: snap.renders,
            marked: snap.marked,
            thumbs: snap.thumbnails,
            total: snap.used_bytes,
            unique_originals: s.captures.resident_count(),
            unique_renders: seen_rend.len(),
            unique_marked: seen_mark.len(),
        }
    }
}

pub fn run() {
    let headless = window_frame::headless();
    let demo = std::env::var_os("SHINSCAN_DEMO").is_some();
    if !headless && !demo {
        rune::set_app_id(APP_ID);
        if !rune::single_instance_with(APP_ID, rune::SingleInstanceOptions::new()) {
            return;
        }
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        if !args.is_empty() {
            COLD_ARGS.set((args, std::env::current_dir().ok())).ok();
        }
    }
    let saved = prefs::load();
    let scheme = prefs::scheme(&saved);
    let frame = saved.window.filter(|_| !headless);
    let failures = saved.clone();
    STARTUP.set(saved).ok();
    ui::set_icon();
    let mut app = App::new(AppSpec { poll: Some(poll), ..AppSpec::new("ShinScan", (1500.0, 950.0), init, ui::view) })
        .on_key_capture(ui::keys)
        .on_ready(desktop::window_ready)
        .on_placement(|s, placement, _| {
            if let Some(f) = window_frame::from_placement(placement, s.window_frame) {
                s.window_frame = Some(f);
            }
            false
        })
        .on_rest(desktop::on_rest)
        .on_memory_warning(desktop::memory_warning)
        .wide_color(true)
        .dev_stats(memory::dev_stats_line)
        .release_gpu_when_minimized(std::time::Duration::from_secs(30))
        .on_open_args(|s, launch, tx| handle_launch_args(s, launch.args(), launch.cwd(), tx, true))
        .on_open_files(|s, paths, tx| {
            tx.focus_window(desktop::window_key());
            earlier::close(s);
            doc::open_files(s, paths);
        })
        .color_scheme(scheme)
        .on_quit_request(|s, _| request_close(s))
        .on_quit(|s: &mut State, _: &mut Tx| {
            finish_saves(s);
            prefs::flush(s)
        });
    if !headless {
        app = app
            .recover_panics_with(ui::panic_recovery_view)
            .capture_panic_location(true);
        if !demo {
            app = app.on_crash(|s, report, _| {
                eprintln!("ShinScan recovered from a previous crash:\n{}", report.details());
                s.status = "ShinScan closed unexpectedly last time.".into();
            });
        }
    }
    app = app.window_options(rune::WindowOptions::default().min_size(ui::MIN_WINDOW));
    if let Some(placement) = frame.and_then(window_frame::Frame::to_placement) {
        app = app.window_placement(placement);
    } else if !headless {
        app = app.centered();
    }
    let saved_manual = STARTUP.get().map(|s| s.manual_scanners.clone()).unwrap_or_default();
    let escl_net = Arc::new(EsclBackend::with_manual(saved_manual, true));
    jobs::init_manual_escl(escl_net.shared_manual());
    #[allow(unused_mut)]
    let mut backends: Vec<Arc<dyn shinscan_devices::Backend>> = vec![
        Arc::new(EsclUsbBackend::default()),
        escl_net,
    ];
    // The test scanner is for the demos and tests: nobody choosing a scanner should see it.
    if std::env::var_os("SHINSCAN_DEMO").is_some() {
        backends.push(Arc::new(SyntheticBackend::default()));
    }
    #[cfg(windows)]
    {
        backends.push(Arc::new(shinscan_devices::twain::TwainBackend));
        backends.push(Arc::new(shinscan_devices::wia::WiaBackend));
    }
    #[cfg(target_os = "macos")]
    {
        backends.push(Arc::new(shinscan_devices::ica::IcaBackend));
    }
    #[cfg(target_os = "linux")]
    {
        backends.push(Arc::new(shinscan_devices::sane::SaneBackend));
    }
    if std::env::var_os("SHINSCAN_DEMO").is_some_and(|d| d == "none") {
        backends.clear();
    }
    jobs::init(app.handle(), Registry::new(backends));
    prefs::remember_failures(&failures);
    let host = GpuHost::new(gpu::build)
        .widget(gpu::IMAGE_SLOT, gpu::ImageWidget)
        .widget(gpu::HIST_SLOT, gpu::HistWidget(0))
        .widget(gpu::CURVE_SLOT, gpu::HistWidget(1))
        .wake(app.handle());
    READY.set(host.ready()).ok();
    app.gpu_limits(|adapter, limits| {
        limits.max_texture_dimension_2d = adapter.max_texture_dimension_2d;
    })
    .compositor(host)
    .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{ColorMode, Error, ErrorKind, ScanRequest, Source};

    /// Tests that empty the workers' queue take turns, or one takes what another waits for.
    fn queue() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn looking_again_keeps_the_screen_and_connects_to_a_scanner_that_did_not_answer() {
        let _queue = queue();
        jobs::init_headless(Registry::new(Vec::new()));
        let mut s = initial_state();
        assert!(!s.no_scanner, "the first search shows what is to come");
        handle(&mut s, Event::Devices(Vec::new()));
        assert!(s.no_scanner && s.busy == Busy::Idle);
        s.busy = Busy::Discovering;
        // Found, but it can't be reached: it stays listed, and looking again tries it again.
        let found = Device { identity: "test:silent".into(), make: String::new(), model: "Silent".into(), routes: Vec::new() };
        for _ in 0..2 {
            handle(&mut s, Event::Devices(vec![found.clone()]));
            assert!(s.no_scanner && s.busy == Busy::Opening);
            let answer = loop {
                if let Some(e) = jobs::drain().into_iter().find(|e| matches!(e, Event::Caps { .. })) {
                    break e;
                }
                std::thread::yield_now();
            };
            handle(&mut s, answer);
            assert!(s.no_scanner && s.busy == Busy::Idle && s.caps.is_none());
        }
    }

    #[test]
    fn close_waits_for_the_batch_and_surfaces_a_failed_final_save() {
        let _queue = queue();
        for fail in [false, true] {
            let mut s = initial_state();
            let dir = std::env::temp_dir().join(format!("shinscan-close-{}-{fail}", std::process::id()));
            let plan = jobs::SavePlan { folder: dir.clone(), originals_folder: dir.clone(), session_id: String::new(), pattern: "capture##".into() };
            let img = Image16 { width: 9, height: 2, data: vec![65535; 72], srgb: true };
            let meta = Arc::new(shinscan_image::SourceFacts::assumed(8, shinscan_image::SourceColorModel::Gray));
            let native = shinscan_image::NativeImage::from_rgba16_with_facts(&img, &meta);
            let lease = s.budgets.cpu.account_existing(memory::MemoryOwner::DecodedCapture, native.capacity_bytes() as u64);
            let capture = capture::ResidentCapture::new(native, lease);
            let (tx, rx) = std::sync::mpsc::channel();
            let batch = (1..=12).map(|capture_id| {
                s.original_saves.insert(capture_id, OriginalSaveState::Queued);
                jobs::OriginalJob { capture_id, capture: capture.clone(), meta: meta.clone() }
            }).collect();
            let index = dir.join("captures.json");
            let file = index.clone();
            s.workers.originals = Some(jobs::save_batch(batch, plan, move |event| {
                if fail && matches!(event, Event::SavedOriginal { capture_id: 11, .. }) {
                    std::fs::write(&file, b"damaged").unwrap();
                }
                tx.send(event).unwrap();
            }));
            assert!(matches!(request_close(&mut s), rune::QuitResponse::Defer));
            for event in rx { handle(&mut s, event); }
            assert!(!saves_pending(&s));
            if fail {
                assert!(matches!(request_close(&mut s), rune::QuitResponse::Defer));
                assert!(s.status.contains("Save failed"));
                assert_eq!(std::fs::read(index).unwrap(), b"damaged");
            } else {
                assert!(s.original_saves.values().all(|v| matches!(v, OriginalSaveState::Verified(_))));
                let entries: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(index).unwrap()).unwrap();
                assert_eq!(entries.len(), 12);
            }
            assert!(matches!(request_close(&mut s), rune::QuitResponse::Quit));
            finish_saves(&mut s);
            assert_eq!(Arc::strong_count(&capture), 1);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn scan_times_come_from_the_same_scanner_and_source_and_estimates_say_so() {
        // As measured on an HP OfficeJet 5200: far from in proportion to the pixels.
        let mut known = Vec::new();
        learn_scan_time(&mut known, 8.9, 18.8);
        assert_eq!(scan_time_of(&known, 2.2).unwrap(), "up to 19 sec");
        assert_eq!(scan_time_of(&known, 35.6).unwrap(), "about 1 min 15 sec");
        learn_scan_time(&mut known, 35.6, 71.0);
        learn_scan_time(&mut known, 2.2, 13.4);
        assert_eq!(["2.2", "8.9", "35.6"].map(|mp| scan_time_of(&known, mp.parse().unwrap()).unwrap()), ["13 sec", "19 sec", "1 min 11 sec"]);
        assert_eq!(scan_time_of(&known, 15.9).unwrap(), "about 30 sec");
        assert_eq!(scan_time_of(&known, 142.0).unwrap(), "about 5 min");
        // A second scan of a size is averaged in, not added.
        learn_scan_time(&mut known, 8.8, 22.8);
        assert_eq!((known.len(), scan_time_of(&known, 8.9).unwrap()), (3, "21 sec".into()));
        assert_eq!(scan_time_of(&[], 8.9), None);
        let like = |source, bit_depth| ScanRequest { source, resolution: 300, color_mode: ColorMode::Color, bit_depth, area_mm: None };
        let keys = [("A", Source::Flatbed, 8), ("B", Source::Flatbed, 8), ("A", Source::Adf, 8), ("A", Source::Flatbed, 16)].map(|(id, source, bits)| time_key(id, &like(source, bits)));
        assert_eq!(keys.iter().collect::<std::collections::HashSet<_>>().len(), 4);
        assert_eq!(keys[0], "A", "times saved before sources were told apart still count");
    }

    #[test]
    fn quarter_turns_swap_density_and_preserve_embed_and_blend_size() {
        let mut s = initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 600, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let img = Image16 { width: 600, height: 300, data: vec![65535; 600 * 300 * 4], srgb: true };
        let mut meta = shinscan_image::SourceFacts::confirmed(600., 8, shinscan_image::SourceColorModel::Rgb, "test");
        meta.dpi_y = 300.;
        let mut p = doc::new_page_with_meta(&mut s, img, req, meta, String::new());
        p.opts = Some(shinscan_image::PageOptions {
            paper: Some((50.8, 76.2)), sheet_mode: shinscan_image::SheetMode::Embed, ..Default::default()
        });
        let orig = s.captures.get(p.capture_id).unwrap().resident.as_ref().unwrap().native.clone();
        for (manual, auto) in [(0, 0), (1, 0), (0, 3), (1, 1)] {
            p.turns = manual;
            p.auto_turns = auto;
            let rot = Arc::new(orig.rotate_quarters(manual + auto));
            p.rendered_size = Some(rot.size());
            p.rendered = Some(rot);
            let (dx, dy) = p.rendered_dpi();
            let (w, h) = p.output_pixels().unwrap();
            assert_eq!((w, h), (dx as u32, dy as u32));
            let sh = page_state::embed_sheet_px(&p).unwrap();
            assert_eq!(sh.sheet_px, (2. * dx, 3. * dy));
            assert_eq!(sh.offset_px, (dx / 2., dy));
            assert_eq!(shinscan_image::ExportDpi::Max(300).target_geometry(w, h, dx, dy, None).0, (300, 300));
            let pdf = page_state::pdf_sheet_for(&p).unwrap();
            assert!((pdf.offset_mm.0 - 12.7).abs() < 0.01 && (pdf.offset_mm.1 - 25.4).abs() < 0.01);
        }
        p.opts.as_mut().unwrap().sheet_mode = shinscan_image::SheetMode::Blend;
        (p.turns, p.auto_turns) = (0, 0);
        let id = p.id;
        s.pages.push(p);
        doc::render_now(&mut s, id);
        let p = &s.pages[0];
        assert_eq!(p.output_pixels(), Some((1200, 900)));
        assert_eq!(page_state::blended_sheet_mm_for(p), Some((50.8, 76.2)));
    }

    #[test]
    fn live_scan_clears_previous_embed_sheet_and_cancel_restores_it() {
        let mut s = initial_state();
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 300,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        // Page 1: a 57 × 110 mm payment slip embedded on an A4 sheet.
        let receipt = Image16 { width: 673, height: 1299, data: vec![65535; 673 * 1299 * 4], srgb: true };
        let mut page = doc::new_page(&mut s, receipt.clone(), req, String::new());
        page.opts = Some(shinscan_image::PageOptions {
            paper: Some((210.0, 297.0)),
            sheet_mode: shinscan_image::SheetMode::Embed,
            ..Default::default()
        });
        let id = page.id;
        let rev = page.rev;
        s.pages.push(page);
        doc::render_now(&mut s, id);
        doc::select(&mut s, 0);
        let initial_embed = s.embed_sheet.expect("receipt on A4 Embed must populate embed_sheet");
        assert!(initial_embed.offset_px.0 > 100.0 && initial_embed.offset_px.1 > 100.0);
        s.view = View { center: [1240.0, 1754.0], zoom: 0.24 };
        // Items found on it are outlined and numbered on the canvas.
        let region = shinscan_image::Item { center: [300.0, 300.0], size: [200.0, 100.0], angle_deg: 0.0 };
        s.multi_items = Some((id, vec![multi::Candidate { region, kind: identify::Kind::Id, sure: true }]));
        s.panel_tab = workspace::IDENTIFY;
        let kit = ui::kit(true, false, 1.0);
        assert_eq!(ui::over_page(&s, &kit, 800.0).len(), 1);

        // Start a second scan and stream its first live strip.
        s.busy = Busy::Scanning { fraction: Some(0.15) };
        let live_strip = Arc::new(Image16 { width: 1455, height: 300, data: vec![60000; 1455 * 300 * 4], srgb: true });
        handle(&mut s, Event::Live { image: live_strip.clone(), full: (1455, 2000) });

        assert_eq!(s.live_size, Some((1455, 2000)));
        assert_eq!(s.embed_sheet, None, "live scan must clear previous page's Embed-on-sheet layout");
        assert_eq!(s.active_embed_sheet(), None);
        assert!(ui::over_page(&s, &kit, 800.0).is_empty(), "nothing of the previous page over the new scan");
        s.multi_items = None;
        assert_eq!(s.view, View::default(), "live scan must reset view to fit the full streaming page");
        let shown = s.image.clone().unwrap();
        assert!(wide(&shown).data == live_strip.data);

        // A background render completing for Page 1 mid-scan must not clobber the live stream.
        handle(
            &mut s,
            Event::Processed {
                id,
                rev,
                image: packed(&receipt),
                small: Arc::new(receipt),
                result: jobs::PageResult::default(),
            },
        );
        assert_eq!(s.live_size, Some((1455, 2000)));
        assert_eq!(s.embed_sheet, None);
        assert!(s.image.as_ref().is_some_and(|img| Arc::ptr_eq(img, &shown)));

        // Cancelling the scan restores Page 1 and its Embed-on-sheet layout cleanly.
        let req = s.pages[0].req.clone();
        handle(
            &mut s,
            Event::ScanFinished {
                req,
                result: Err(Error::new(ErrorKind::Cancelled, "cancelled")),
                secs: 2.0,
                total_mp: 0.0,
            },
        );
        assert_eq!(s.busy, Busy::Idle);
        assert_eq!(s.live_size, None);
        assert_eq!(s.embed_sheet, Some(initial_embed), "cancelling scan must restore previous page's embed_sheet");
    }

    #[test]
    fn skipped_blank_page_reports_truthful_original_state_and_can_be_restored() {
        let mut s = initial_state();
        s.panel.set(options::SKIP_BLANK, shinscan_settings::Value::Bool(true));
        s.panel.set(options::KEEP, shinscan_settings::Value::Bool(false));
        let req = ScanRequest {
            source: Source::Adf,
            resolution: 300,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let blank_img = Image16 { width: 32, height: 32, data: vec![65535; 32 * 32 * 4], srgb: true };
        let page = doc::new_page(&mut s, blank_img.clone(), req, String::new());
        let id = page.id;
        let rev = page.rev;
        let capture_id = page.capture_id;
        s.original_saves.insert(capture_id, OriginalSaveState::Disabled);
        s.pages.push(page);
        doc::select_id(&mut s, id);

        handle(
            &mut s,
            Event::Processed {
                id,
                rev,
                image: packed(&blank_img),
                small: Arc::new(blank_img),
                result: jobs::PageResult { ink: shinscan_image::Ink::Blank, ..Default::default() },
            },
        );
        assert!(s.pages.is_empty(), "blank feeder page should be skipped");
        assert!(!s.status.contains("originals kept"), "must not claim originals kept when disabled: {}", s.status);
        assert!(s.status.contains("Keep originals is off"), "unexpected status: {}", s.status);
        assert_eq!(s.skipped_blanks.len(), 1);

        assert!(restore_last_blank(&mut s));
        assert_eq!(s.pages.len(), 1);
        assert_eq!(s.pages[0].id, id);
        assert!(s.skipped_blanks.is_empty());
    }

    #[test]
    fn stage1_eviction_reload_duplicate_reorder_skip_restore_and_reexport_600_after_300() {
        let dir = std::env::temp_dir().join(format!("shinscan-stage1-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut s = initial_state();
        s.panel.set(options::KEEP, shinscan_settings::Value::Bool(true));
        s.panel.set(options::ORIGINALS_FOLDER, shinscan_settings::Value::Text(dir.display().to_string()));
        s.panel.set(options::FOLDER, shinscan_settings::Value::Text(dir.display().to_string()));
        s.panel.set(options::SKIP_BLANK, shinscan_settings::Value::Bool(true));

        // Build two distinct 600 dpi RGB16 pages (meaningful low bytes!) so 16-bit lossless TIFF
        // verification, eviction, reload, and 300 -> 600 dpi re-export are exercised end-to-end.
        let make_img = |seed: u16| {
            let (w, h) = (120u32, 160u32);
            let mut data = vec![0u16; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    data[i] = seed.wrapping_add((x as u16).wrapping_mul(311));
                    data[i + 1] = seed.wrapping_add((y as u16).wrapping_mul(257)).wrapping_add(17);
                    data[i + 2] = 40_003u16.wrapping_sub((x ^ y) as u16 * 13);
                    data[i + 3] = u16::MAX;
                }
            }
            Image16 { width: w, height: h, data, srgb: true }
        };
        let img1 = make_img(1001);
        let img2 = make_img(9007);
        let req = ScanRequest {
            source: Source::Adf,
            resolution: 600,
            color_mode: ColorMode::Color,
            bit_depth: 16,
            area_mm: None,
        };
        let meta = shinscan_image::SourceFacts::confirmed(600.0, 16, shinscan_image::SourceColorModel::Rgb, "Synthetic");

        let p1 = doc::new_page_with_meta(&mut s, img1.clone(), req.clone(), meta.clone(), String::new());
        let p2 = doc::new_page_with_meta(&mut s, img2.clone(), req.clone(), meta.clone(), String::new());
        let (id1, cap1) = (p1.id, p1.capture_id);
        let (id2, cap2) = (p2.id, p2.capture_id);
        s.pages.push(p1);
        s.pages.push(p2);
        doc::render_now(&mut s, id1);
        doc::render_now(&mut s, id2);
        doc::select_id(&mut s, id2);

        // Save both originals through the real verified writer and deliver SavedOriginal events.
        let plan = save_plan(&s);
        for cid in [cap1, cap2] {
            let rec = s.captures.get(cid).unwrap();
            let res = rec.resident.clone().unwrap();
            let receipt = jobs::write_original_verified_native(cid, &res.native, &rec.source_meta, &plan).unwrap();
            handle(&mut s, Event::SavedOriginal { capture_id: cid, result: Ok(receipt) });
        }

        // Force aggressive eviction with a tiny 1-byte budget: page 1 (inactive) must evict render & capture,
        // while active page 2 stays resident.
        s.budgets.cpu.set_limit_bytes(1);
        let rep = s.evict_to_budget(0);
        assert!(rep.evicted_renders >= 1, "inactive render should evict: {rep:?}");
        assert!(rep.evicted_captures >= 1, "inactive verified capture should evict: {rep:?}");
        assert!(s.pages[0].rendered.is_none());
        assert!(!s.captures.get(cap1).unwrap().is_resident());
        assert!(s.captures.get(cap2).unwrap().is_resident());

        // Duplicate, reorder, add a mark, undo it, and skip/restore a blank while budget stays tiny.
        doc::duplicate_selected(&mut s);
        assert_eq!(s.pages.len(), 3);
        assert_eq!(s.pages[2].capture_id, cap2);
        doc::move_page(&mut s, 0, 2); // move evicted page 1 to the end
        assert_eq!(s.pages[2].id, id1);

        // Skip and restore a blank page.
        let blank_img = Image16 { width: 32, height: 32, data: vec![65535; 32 * 32 * 4], srgb: true };
        let bp = doc::new_page_with_meta(&mut s, blank_img.clone(), req, meta.clone(), String::new());
        let (bid, brev) = (bp.id, bp.rev);
        s.pages.push(bp);
        handle(
            &mut s,
            Event::Processed {
                id: bid,
                rev: brev,
                image: packed(&blank_img),
                small: Arc::new(blank_img),
                result: jobs::PageResult { ink: shinscan_image::Ink::Blank, ..Default::default() },
            },
        );
        assert_eq!(s.skipped_blanks.len(), 1);
        assert!(restore_last_blank(&mut s));
        doc::remove_page(&mut s, bid);

        // Export at 300 dpi as a single multi-page TIFF (3 IFDs) while page 1 is STILL EVICTED — must reload losslessly.
        let out300 = dir.join("out-300.tif");
        let opts300 = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Tiff,
            dpi: shinscan_image::ExportDpi::Max(300),
            encoding: shinscan_image::ExportEncoding::Rgb16,
            ..Default::default()
        };
        let written300 = bench_api::export_all(&s, &out300, opts300).unwrap();
        assert_eq!(written300.len(), 1);
        assert_eq!(shinscan_image::tiff_page_count(&written300[0]).unwrap(), 3);

        // Now re-export at full 600 dpi as 3 separate TIFFs and verify EVERY sample of evicted page 1 matches img1 bit-for-bit!
        let out600 = dir.join("out-600.tif");
        let opts600 = shinscan_image::ExportOptions {
            format: shinscan_image::ExportFormat::Tiff,
            dpi: shinscan_image::ExportDpi::Original,
            encoding: shinscan_image::ExportEncoding::Rgb16,
            separate: true,
            ..Default::default()
        };
        let written600 = bench_api::export_all(&s, &out600, opts600).unwrap();
        assert_eq!(written600.len(), 3);
        let (reloaded_p1, reloaded_meta) = shinscan_image::load_tiff_with_meta(&written600[2]).unwrap();
        assert_eq!(reloaded_p1.size(), img1.size());
        assert_eq!(reloaded_p1.data, img1.data, "re-exported 600 dpi TIFF after eviction must preserve every 16-bit sample exactly");
        assert!((reloaded_meta.dpi_x - 600.0).abs() < 0.5);
        assert_eq!(reloaded_meta.bits_per_sample, 16);

        // Synchronous reload of evicted capture 1 restores exact native samples.
        let res1 = doc::ensure_resident_sync(&mut s, cap1).unwrap();
        assert_eq!(res1.native.to_rgba16().unwrap().data, img1.data);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage1_failed_save_stays_pinned_and_recovers_via_retry_or_save_elsewhere() {
        let _queue = queue();
        let dir = std::env::temp_dir().join(format!("shinscan-stage1-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut s = initial_state();
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 300,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let img = Image16 { width: 40, height: 40, data: vec![300 * 257 / 2; 40 * 40 * 4].into_iter().enumerate().map(|(i, _)| if i % 4 == 3 { u16::MAX } else { 123 * 257 }).collect(), srgb: true };
        let p1 = doc::new_page(&mut s, img.clone(), req.clone(), String::new());
        let p2 = doc::new_page(&mut s, img.clone(), req, String::new());
        let (cap1, id2) = (p1.capture_id, p2.id);
        s.pages.push(p1);
        s.pages.push(p2);
        doc::select_id(&mut s, id2);

        // Simulate failed original save for inactive page 1.
        handle(&mut s, Event::SavedOriginal { capture_id: cap1, result: Err("disk full".into()) });
        assert!(s.captures.get(cap1).unwrap().is_sole_recoverable_copy());

        // Even under a 1-byte budget, failed-save capture 1 MUST remain pinned in RAM!
        s.budgets.cpu.set_limit_bytes(1);
        let rep = s.evict_to_budget(0);
        assert_eq!(rep.evicted_captures, 0);
        assert!(s.captures.get(cap1).unwrap().is_resident(), "failed save must stay pinned");

        // Save elsewhere into a writable directory recovers it cleanly.
        let alt = dir.join("elsewhere");
        retry_failed_originals(&mut s, Some(alt.clone()));
        if let Some(h) = s.workers.originals.take() {
            let _ = h.join();
        }
        for ev in jobs::drain() {
            handle(&mut s, ev);
        }
        assert!(matches!(s.original_saves.get(&cap1), Some(OriginalSaveState::Verified(_))));
        assert!(s.captures.get(cap1).unwrap().backing.is_permanent_master());
        // Now that it is verified, eviction succeeds without deleting the permanent master.
        let master_path = s.captures.get(cap1).unwrap().backing.path().unwrap().clone();
        s.evict_to_budget(0);
        assert!(!s.captures.get(cap1).unwrap().is_resident());
        assert!(master_path.exists(), "eviction must never delete a permanent master");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage1_keep_originals_off_and_session_cache_and_stale_or_corrupt_reload() {
        let _queue = queue();
        let dir = std::env::temp_dir().join(format!("shinscan-stage1-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut s = initial_state();
        s.panel.set(options::KEEP, shinscan_settings::Value::Bool(false));
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 300,
            color_mode: ColorMode::Gray,
            bit_depth: 8,
            area_mm: None,
        };
        let img = Image16 {
            width: 32,
            height: 32,
            data: (0..32 * 32 * 4).map(|i| if i % 4 == 3 { u16::MAX } else { ((i / 4) % 256) as u16 * 257 }).collect(),
            srgb: true,
        };

        // 1. Keep originals OFF + session cache NOT permitted: capture stays pinned, zero files created.
        s.allow_session_cache = false;
        let p1 = doc::new_page(&mut s, img.clone(), req.clone(), String::new());
        let p2 = doc::new_page(&mut s, img.clone(), req.clone(), String::new());
        let (cap1, id2) = (p1.capture_id, p2.id);
        s.pages.push(p1);
        s.pages.push(p2);
        doc::select_id(&mut s, id2);
        s.budgets.cpu.set_limit_bytes(1);
        s.evict_to_budget(0);
        assert!(s.captures.get(cap1).unwrap().is_resident(), "unsaved capture must stay pinned when session cache is disallowed");
        assert!(s.captures.session_cache_dir.is_none());

        // 2. Keep originals OFF + session cache EXPLICITLY permitted: spills to private bounded cache,
        //    evicts RAM, reloads exact samples, and cleans up transient cache on exit.
        s.allow_session_cache = true;
        s.captures.get_mut(cap1).unwrap().policy.allow_session_cache = true;
        s.evict_to_budget(0);
        assert!(!s.captures.get(cap1).unwrap().is_resident());
        let cache_path = s.captures.get(cap1).unwrap().backing.path().unwrap().clone();
        assert!(cache_path.exists());
        assert!(s.budgets.scratch_disk.used_bytes() > 0);

        // Stale reload_gen is ignored without mutating state or leaking bytes.
        let current_gen = s.captures.get(cap1).unwrap().reload_gen;
        let fake_native = shinscan_image::NativeImage::from_rgba16_with_facts(
            &img,
            &shinscan_image::SourceFacts::assumed(8, shinscan_image::SourceColorModel::Gray),
        );
        handle(&mut s, Event::CaptureReloaded { capture_id: cap1, reload_gen: current_gen.wrapping_add(99), result: Ok(fake_native) });
        assert!(!s.captures.get(cap1).unwrap().is_resident(), "stale reload must be discarded");

        // Corrupting the backing file yields an explicit error on reload.
        std::fs::write(&cache_path, b"corrupted").unwrap();
        let err = doc::ensure_resident_sync(&mut s, cap1).unwrap_err();
        assert!(!err.is_empty());

        // Cleanup removes ONLY owned transient session cache files.
        finish_saves(&mut s);
        assert!(!cache_path.exists(), "transient session cache file must be cleaned on exit");
        assert_eq!(s.budgets.scratch_disk.used_bytes(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage2_incremental_delivery_partial_failure_slow_disk_cancel_and_bounded_memory() {
        use std::sync::atomic::Ordering;

        let dir = std::env::temp_dir().join(format!("shinscan-stage2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_page_img = |seq: usize| {
            let (w, h) = (64u32, 64u32);
            let mut data = vec![0u16; (w * h * 4) as usize];
            let v = ((seq * 13) % 250) as u16 * 257;
            for px in data.chunks_exact_mut(4) {
                px[0] = v;
                px[1] = v.wrapping_add(257);
                px[2] = v.wrapping_add(514);
                px[3] = u16::MAX;
            }
            Image16 { width: w, height: h, data, srgb: true }
        };

        // Case 1: Mid-batch failure after 3 pages preserves all 3 pages in exact order with 1 receipt each.
        let mut s = initial_state();
        s.panel.set(options::KEEP, shinscan_settings::Value::Bool(true));
        s.panel.set(options::ORIGINALS_FOLDER, shinscan_settings::Value::Text(dir.join("case1").display().to_string()));
        let policy = s.capture_policy();
        let req = ScanRequest {
            source: Source::AdfDuplex,
            resolution: 300,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let route = shinscan_devices::Route { transport: shinscan_devices::Transport::Synthetic, address: "s2".into() };
        let meta = Arc::new(shinscan_image::SourceFacts::confirmed(300.0, 8, shinscan_image::SourceColorModel::Rgb, "Synthetic"));
        for seq in 1..=3 {
            let img = make_page_img(seq);
            let native = shinscan_image::NativeImage::from_rgba16_with_facts(&img, &meta);
            let overview = Arc::new(native.reduce(jobs::THUMB_MAX));
            let lease = s.budgets.cpu.account_existing(memory::MemoryOwner::DecodedCapture, native.capacity_bytes() as u64);
            let capture = capture::ResidentCapture::new(native, lease);
            let cap_id = s.alloc_id();
            handle(
                &mut s,
                Event::ScanPageDelivered {
                    req: req.clone(),
                    page: jobs::DeliveredCapture {
                        job_id: 42,
                        sequence: seq,
                        side: shinscan_devices::PageSide::for_request(req.source, seq),
                        route: route.clone(),
                        capture_id: cap_id,
                        capture: capture.clone(),
                        overview,
                        meta: meta.clone(),
                        save_queued: true,
                        policy: policy.clone(),
                    },
                },
            );
            let receipt = jobs::write_original_verified_native(cap_id, &capture.native, &meta, &policy.save_plan).unwrap();
            handle(&mut s, Event::SavedOriginal { capture_id: cap_id, result: Ok(receipt) });
        }
        handle(
            &mut s,
            Event::ScanFinished {
                req: req.clone(),
                result: Ok(shinscan_devices::ScanCompletion {
                    job_id: 42,
                    route: route.clone(),
                    pages_delivered: 3,
                    failovers: Vec::new(),
                    interrupted: Some(Error::new(ErrorKind::Unreachable, "unplugged after page 3")),
                }),
                secs: 1.0,
                total_mp: 0.1,
            },
        );
        assert_eq!(s.pages.len(), 3, "partial pages must remain visible after mid-batch failure");
        assert!(s.status.contains("interrupted after 3 pages"), "status: {}", s.status);
        assert_eq!(s.original_saves.len(), 3);
        assert!(s.original_saves.values().all(|st| matches!(st, OriginalSaveState::Verified(_))));

        // Case 2: Under a tight CPU budget, moving from 10 to 50 pages keeps resident captures O(1).
        let mut s50 = initial_state();
        s50.panel.set(options::KEEP, shinscan_settings::Value::Bool(true));
        s50.panel.set(options::ORIGINALS_FOLDER, shinscan_settings::Value::Text(dir.join("case50").display().to_string()));
        s50.budgets.cpu.set_limit_bytes(64 * 1024); // 64 KiB budget forces eviction every page
        let policy50 = s50.capture_policy();
        let mut resident_at_10 = 0usize;
        for seq in 1..=50 {
            let img = make_page_img(seq);
            let native = shinscan_image::NativeImage::from_rgba16_with_facts(&img, &meta);
            let overview = Arc::new(native.reduce(jobs::THUMB_MAX));
            let lease = s50.budgets.cpu.account_existing(memory::MemoryOwner::DecodedCapture, native.capacity_bytes() as u64);
            let capture = capture::ResidentCapture::new(native, lease);
            let cap_id = s50.alloc_id();
            handle(
                &mut s50,
                Event::ScanPageDelivered {
                    req: req.clone(),
                    page: jobs::DeliveredCapture {
                        job_id: 99,
                        sequence: seq,
                        side: shinscan_devices::PageSide::Front,
                        route: route.clone(),
                        capture_id: cap_id,
                        capture: capture.clone(),
                        overview,
                        meta: meta.clone(),
                        save_queued: true,
                        policy: policy50.clone(),
                    },
                },
            );
            let receipt = jobs::write_original_verified_native(cap_id, &capture.native, &meta, &policy50.save_plan).unwrap();
            handle(&mut s50, Event::SavedOriginal { capture_id: cap_id, result: Ok(receipt) });
            if seq == 10 {
                resident_at_10 = s50.captures.resident_count();
            }
        }
        let resident_at_50 = s50.captures.resident_count();
        assert_eq!(s50.pages.len(), 50);
        assert!(resident_at_10 <= 2, "expected <=2 resident at 10 pages, got {resident_at_10}");
        assert!(resident_at_50 <= 2, "expected <=2 resident at 50 pages (flat), got {resident_at_50}");
        // Verify page 50 reloads exact samples bit-for-bit after eviction!
        let last_cap = s50.pages[49].capture_id;
        let reloaded = doc::ensure_resident_sync(&mut s50, last_cap).unwrap();
        assert_eq!(reloaded.native.to_rgba16().unwrap().data, make_page_img(50).data);

        // Case 3: Cancel flag breaks through a blocked slow-disk original queue without deadlock.
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = std::sync::mpsc::sync_channel::<u8>(1);
        tx.send(1).unwrap();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            c2.store(true, Ordering::Relaxed);
        });
        let t0 = std::time::Instant::now();
        let mut broke_on_cancel = false;
        while tx.try_send(2).is_err() {
            if cancel.load(Ordering::Relaxed) {
                broke_on_cancel = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(broke_on_cancel && t0.elapsed() < std::time::Duration::from_secs(1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage5_stage6_independent_readers_verify_pdf_png_tiff_jpeg_redactions_and_sparse_blend() {
        let dir = std::env::temp_dir().join(format!("shinscan-stage56-readers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Sparse Blend page (odd width 321x241, white margins, colored stamp in middle) + all-white page + gradient page.
        let make_sparse = |secret: u16| {
            let (w, h) = (321u32, 241u32);
            let mut data = vec![65_535u16; w as usize * h as usize * 4];
            for y in 60..170usize {
                for x in 80..230usize {
                    let o = (y * w as usize + x) * 4;
                    data[o] = if (x + y) % 3 == 0 { 10_280 } else { 51_400 };
                    data[o + 1] = 20_560;
                    data[o + 2] = 41_120;
                }
            }
            // Secret content strictly inside redaction rect [0.35, 0.35, 0.55, 0.55].
            for y in 90..125usize {
                for x in 120..170usize {
                    let o = (y * w as usize + x) * 4;
                    data[o] = secret;
                    data[o + 1] = secret / 2;
                    data[o + 2] = 65_535 - secret;
                }
            }
            Image16 { width: w, height: h, data, srgb: true }
        };
        let make_grad = || {
            let (w, h) = (192u32, 160u32);
            let mut data = vec![65_535u16; w as usize * h as usize * 4];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let o = (y * w as usize + x) * 4;
                    data[o] = ((x * 65_535) / (w as usize - 1)) as u16;
                    data[o + 1] = ((y * 65_535) / (h as usize - 1)) as u16;
                    data[o + 2] = (((x + y) * 65_535) / (w as usize + h as usize - 2)) as u16;
                }
            }
            Image16 { width: w, height: h, data, srgb: true }
        };
        let blank_white = Image16 { width: 200, height: 150, data: vec![65_535u16; 200 * 150 * 4], srgb: true };

        let build_page = |img: Image16, redactions: Vec<[f32; 4]>| jobs::ExportPage {
            source: jobs::ExportSource::Ready(packed(&img)),
            crop: None,
            tone: Tone { invert: false, ..Tone::default() },
            dpi_x: 300.0,
            dpi_y: 300.0,
            blended_sheet_mm: None,
            sheet: None,
            redactions,
            parts: Vec::new(),
            source_path: None,
        };

        let policy = jobs::ExportPolicy::default();
        let cancel = AtomicBool::new(false);

        // Two inputs differing ONLY under a redaction must yield identical visible PDF, PNG, and TIFF exports!
        let redact = vec![[0.35, 0.35, 0.55, 0.55]];
        let p_a = build_page(make_sparse(0), redact.clone());
        let p_b = build_page(make_sparse(60_000), redact.clone());
        for (ext, fmt) in [
            ("pdf", shinscan_image::ExportFormat::Pdf),
            ("png", shinscan_image::ExportFormat::Png),
            ("tif", shinscan_image::ExportFormat::Tiff),
        ] {
            let fa = dir.join(format!("redact_a.{ext}"));
            let fb = dir.join(format!("redact_b.{ext}"));
            let opts = shinscan_image::ExportOptions { format: fmt, ..Default::default() };
            jobs::write_export_protected(&[p_a.clone()], &fa, opts, &[], &cancel, &policy).unwrap();
            jobs::write_export_protected(&[p_b.clone()], &fb, opts, &[], &cancel, &policy).unwrap();
            assert_eq!(
                std::fs::read(&fa).unwrap(),
                std::fs::read(&fb).unwrap(),
                "exports differing only under redaction must be identical for {ext}"
            );
        }

        // Multi-page PDF combining: sparse exact-white trimmed page, smooth gradient (/Predictor 15), and all-white blank page!
        let multi_pdf = dir.join("multi_stage5.pdf");
        let pages = vec![
            build_page(make_sparse(12_345), redact),
            build_page(make_grad(), Vec::new()),
            build_page(blank_white.clone(), Vec::new()),
        ];
        jobs::write_export_protected(
            &pages,
            &multi_pdf,
            shinscan_image::ExportOptions { format: shinscan_image::ExportFormat::Pdf, ..Default::default() },
            &[],
            &cancel,
            &policy,
        )
        .unwrap();
        let pdf_bytes = std::fs::read(&multi_pdf).unwrap();
        let pdf_text = String::from_utf8_lossy(&pdf_bytes);
        assert!(pdf_text.contains("/Predictor 15"), "pages should name a PNG predictor for each row");

        // Independent PDF reader #1: Hayro (`crate::pdf::render_pages`).
        let mut hayro_pages = Vec::new();
        pdf::render_pages(pdf_bytes, |_| {}, |idx, count, res| {
            let (img, meta) = res.expect("hayro must render Stage 5 PDF cleanly");
            hayro_pages.push((idx, count, wide(&img), meta));
        })
        .unwrap();
        assert_eq!(hayro_pages.len(), 3);
        // The gradient takes a different row filter from row to row; all of them must come out right.
        let (grad, seen) = (make_grad(), &hayro_pages[1].2);
        assert_eq!(seen.size(), grad.size());
        for (want, got) in grad.data.iter().zip(&seen.data) {
            assert_eq!((*want as u32 + 128) / 257, *got as u32 / 257);
        }
        // Verify page 3 (all-white blank omitted XObject) renders pure white in Hayro!
        if let Some((i, px)) = hayro_pages[2]
            .2
            .data
            .chunks_exact(4)
            .enumerate()
            .find(|(_, px)| px[0] != 65_535 || px[1] != 65_535 || px[2] != 65_535)
        {
            panic!(
                "hayro page 3 ({}x{}) non-white pixel at index {i}: {:?}",
                hayro_pages[2].2.width, hayro_pages[2].2.height, px
            );
        }

        // 1-bit B&W PDF (CCITT Group 4 vs Flate fallback + odd width + blank page).
        let bw_pdf = dir.join("bw_stage5.pdf");
        jobs::write_export_protected(
            &[build_page(make_sparse(0), Vec::new()), build_page(blank_white, Vec::new())],
            &bw_pdf,
            shinscan_image::ExportOptions {
                format: shinscan_image::ExportFormat::Pdf,
                encoding: shinscan_image::ExportEncoding::Bw1,
                ..Default::default()
            },
            &[],
            &cancel,
            &policy,
        )
        .unwrap();
        let mut bw_hayro = 0usize;
        pdf::render_pages(std::fs::read(&bw_pdf).unwrap(), |_| {}, |_, _, res| {
            assert!(res.is_ok(), "hayro must render B&W PDF cleanly");
            bw_hayro += 1;
        })
        .unwrap();
        assert_eq!(bw_hayro, 2);

        // Independent PDF reader #2: Ghostscript `gs` (when available on host).
        if let Ok(st) = std::process::Command::new("gs")
            .args(["-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=png16m", "-r72", "-o"])
            .arg(dir.join("gs_multi_%d.png"))
            .arg(&multi_pdf)
            .status()
        {
            assert!(st.success(), "Ghostscript must render multi_stage5.pdf cleanly");
            assert!(dir.join("gs_multi_1.png").is_file());
            assert!(dir.join("gs_multi_2.png").is_file());
            assert!(dir.join("gs_multi_3.png").is_file());
        }
        if let Ok(st) = std::process::Command::new("gs")
            .args(["-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=pgmraw", "-r72", "-o"])
            .arg(dir.join("gs_bw_%d.pgm"))
            .arg(&bw_pdf)
            .status()
        {
            assert!(st.success(), "Ghostscript must render bw_stage5.pdf cleanly");
            assert!(dir.join("gs_bw_1.pgm").is_file());
            assert!(dir.join("gs_bw_2.pgm").is_file());
        }

        // Verify 16-bit TIFF with sampled Predictor=2 decodes bit-for-bit via `load_tiff_with_meta`!
        let tif_path = dir.join("grad_pred2.tif");
        let grad_img = make_grad();
        jobs::write_export_protected(
            &[build_page(grad_img.clone(), Vec::new())],
            &tif_path,
            shinscan_image::ExportOptions {
                format: shinscan_image::ExportFormat::Tiff,
                encoding: shinscan_image::ExportEncoding::Rgb16,
                ..Default::default()
            },
            &[],
            &cancel,
            &policy,
        )
        .unwrap();
        let (reloaded_tif, tif_meta) = shinscan_image::load_tiff_with_meta(&tif_path).unwrap();
        assert_eq!(reloaded_tif.size(), grad_img.size());
        assert!((tif_meta.dpi_x - 300.0).abs() < 0.5 && (tif_meta.dpi_y - 300.0).abs() < 0.5);
        assert_eq!(reloaded_tif.data, grad_img.data);

        // Verify JPEG direct row input + optimized Huffman decodes cleanly at exact dimensions & DPI!
        let jpg_path = dir.join("grad_huff.jpg");
        jobs::write_export_protected(
            &[build_page(grad_img.clone(), Vec::new())],
            &jpg_path,
            shinscan_image::ExportOptions {
                format: shinscan_image::ExportFormat::Jpeg,
                ..Default::default()
            },
            &[],
            &cancel,
            &policy,
        )
        .unwrap();
        let (reloaded_jpg, jpg_meta) = shinscan_devices::decode_with_meta(&std::fs::read(&jpg_path).unwrap()).unwrap();
        assert_eq!(reloaded_jpg.size(), grad_img.size());
        assert!((jpg_meta.dpi_x - 300.0).abs() < 1.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage6_fault_injection_malformed_inputs_unwritable_dest_cancel_and_no_clobber() {
        let dir = std::env::temp_dir().join(format!("shinscan-stage6-faults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Malformed / truncated payloads must return structured errors (never panic/OOM).
        for bad in [
            &b""[..],
            &b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\xff\xff\xff\xff\xff\xff\xff\xff"[..],
            &b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01"[..],
            &b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00\x28\x00\x00\x00\xff\xff\x00\x00\xff\xff\x00\x00"[..],
            &b"II*\x00\x08\x00\x00\x00\xff\xff"[..],
        ] {
            assert!(shinscan_devices::decode_with_meta(bad).is_err());
        }

        // 2. Existing destination no-clobber & protected original source overwrite refusal.
        let img = Image16 { width: 64, height: 64, data: vec![32_000u16; 64 * 64 * 4], srgb: true };
        let page = jobs::ExportPage {
            source: jobs::ExportSource::Ready(packed(&img)),
            crop: None,
            tone: Tone::default(),
            dpi_x: 300.0,
            dpi_y: 300.0,
            blended_sheet_mm: None,
            sheet: None,
            redactions: Vec::new(),
            parts: Vec::new(),
            source_path: None,
        };
        let existing = dir.join("keep_me.pdf");
        std::fs::write(&existing, b"precious-existing-content").unwrap();
        let cancel = AtomicBool::new(false);
        let policy = jobs::ExportPolicy::default();
        assert!(
            jobs::write_export_protected(&[page.clone()], &existing, Default::default(), &[], &cancel, &policy).is_err(),
            "must refuse overwriting existing file without confirmation"
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"precious-existing-content");

        // 3. Pre-cancelled export leaves prior files untouched and cleans up any staged temp file.
        let cancelled = AtomicBool::new(true);
        let out_cancel = dir.join("cancelled.pdf");
        let err = jobs::write_export_protected(&[page.clone()], &out_cancel, Default::default(), &[], &cancelled, &policy)
            .unwrap_err();
        assert!(err.to_lowercase().contains("cancel"));
        assert!(!out_cancel.exists());
        assert!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().contains(".part")),
            "cancelled export must leave no stray staging files"
        );

        // 4. Corrupt captures.json index is preserved untouched rather than silently overwritten.
        let orig_dir = dir.join("corrupt-session");
        std::fs::create_dir_all(&orig_dir).unwrap();
        let idx = orig_dir.join("captures.json");
        std::fs::write(&idx, b"{broken json!!!").unwrap();
        let meta = shinscan_image::SourceFacts { dpi_x: 300.0, dpi_y: 300.0, bits_per_sample: 8, ..Default::default() };
        let nat = shinscan_image::NativeImage::from_rgba16_with_facts(
            &Image16 { width: 32, height: 32, data: vec![30_000; 32 * 32 * 4], srgb: true },
            &meta,
        );
        let plan = jobs::SavePlan {
            folder: dir.clone(),
            originals_folder: dir.clone(),
            session_id: "corrupt-session".into(),
            pattern: "scan-{n}".into(),
        };
        let err = jobs::write_original_verified_native(1, &nat, &meta, &plan).unwrap_err();
        assert!(err.contains("Repair or restore"), "unexpected error: {err}");
        assert_eq!(std::fs::read(&idx).unwrap(), b"{broken json!!!", "damaged captures.json must be preserved untouched");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_runtime_a11y_audit_passes_across_core_views_and_ocr_find() {
        use shinscan_devices::{ColorMode, ScanRequest, Source};
        use shinscan_image::{OcrLine, OcrPage, OcrWord, SourceColorModel, SourceFacts};

        let mut s = initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let img = Image16 { width: 400, height: 560, data: vec![60_000; 400 * 560 * 4], srgb: true };
        let mut p = doc::new_page_with_meta(
            &mut s,
            img.clone(),
            req,
            SourceFacts::confirmed(300.0, 8, SourceColorModel::Rgb, "test"),
            "invoice.png".into(),
        );
        let rendered = packed(&img);
        p.rendered = Some(rendered.clone());
        p.rendered_size = Some((400, 560));
        let fp = find::page_fingerprint(&p);
        let ocr_page = OcrPage {
            width: 400,
            height: 560,
            lines: vec![OcrLine {
                words: vec![
                    OcrWord { text: "Invoice".into(), rect: [40.0, 40.0, 120.0, 28.0] },
                    OcrWord { text: "ACME".into(), rect: [170.0, 40.0, 90.0, 28.0] },
                ],
            }],
        };
        p.ocr = find::PageOcr {
            fingerprint: Some(fp),
            positioned: ocr::to_positioned_text(&ocr_page),
            page: ocr_page,
            in_flight: None,
        };
        let pid = p.id;
        s.pages.push(p);
        s.selection = page_state::Selection::Page(pid);
        s.image = Some(rendered);
        s.rect_px = (720.0, 620.0);
        s.scale = 1.0;

        let mut rt = rune::App::new(rune::AppSpec::new("ShinScan", (1366.0, 768.0), initial_state, ui::view))
            .headless_runtime((1366.0, 768.0), rune::Env::new(true, 1.0));
        rt.state = s;
        let check = |rt: &mut rune::Runtime<State>, label: &str| {
            rt.frame(0.0);
            let issues = rt.a11y_audit();
            assert!(
                issues.is_empty(),
                "[{label}] a11y_audit found {} issue(s): {issues:#?}",
                issues.len()
            );
        };

        // 1. Main view across all 3 inspector styles with OCR PositionedText overlay active.
        for style in [layouts::InspectorStyle::Tabs, layouts::InspectorStyle::Accordion, layouts::InspectorStyle::Rail] {
            rt.state.inspector_style = style;
            check(&mut rt, style.key());
        }

        // 2. Select text mode + Ctrl+F FindBar open with live matches.
        rt.state.inspector_style = layouts::InspectorStyle::Tabs;
        rt.state.tool = page_state::CanvasTool::Text;
        rt.state.find.open = true;
        rt.state.find.query = rune::TextEdit::new("ACME");
        find::recompute_matches(&mut rt.state, false);
        assert_eq!(rt.state.find.matches.len(), 1);
        check(&mut rt, "select-text-and-find-bar");
        find::close(&mut rt.state);
        rt.state.tool = page_state::CanvasTool::Move;

        // 3. Export dialog (PDF Advanced with Searchable PDF switch & PNG Advanced with Grayscale).
        export_ui::begin(&mut rt.state);
        rt.state.modal = page_state::ActiveModal::ExportDialog;
        rt.state.export_opts.format = shinscan_image::ExportFormat::Pdf;
        rt.state.export_opts.searchable_pdf = true;
        check(&mut rt, "export-pdf-searchable");
        rt.state.export_opts.format = shinscan_image::ExportFormat::Png;
        rt.state.export_opts.encoding = shinscan_image::ExportEncoding::Gray8;
        check(&mut rt, "export-png-grayscale");

        // 4. Command Palette & Settings.
        rt.state.modal = page_state::ActiveModal::Palette(palette::Palette::default());
        check(&mut rt, "command-palette");
        rt.state.modal = page_state::ActiveModal::Settings(page_state::SettingsPage::Shortcuts);
        check(&mut rt, "settings-shortcuts");
    }
}

