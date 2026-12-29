//! What the app remembers between runs (DESIGN §7c): appearance, panel widths, the last
//! scanner and its measured speed, and every scan and page option as last left.
//!
//! Kept with `rune::prefs` as `prefs.json` in `%APPDATA%\ShinScan` (`RUNE_PREFS_DIR` moves it, for
//! tests and headless runs). Read once before the window opens. Changes are noticed in `poll` and
//! written on a worker thread a moment after the last one (a panel drag writes once, at its end),
//! and once more, synchronously, when the app quits. Nothing is written on the UI thread while it
//! runs.
//!
//! Each scanner keeps its own source, colour, resolution and depth, by label rather than index:
//! the lists come from the device, so "600 dpi" is found again in whatever the scanner offers, or
//! skipped if it isn't there. The test scanner is never remembered as the last scanner unless
//! nothing else was, so a run with the real one switched off doesn't make it the default.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rune::prefs::{FromPrefsValue, Prefs, ToPrefsValue};
use rune::rune_json;
use serde::{Deserialize, Serialize};
use shinscan_settings::{Kind, OrdF32, SettingsPanel, Value};

use crate::{State, options};

/// The key the whole snapshot is stored under.
const KEY: &str = "state";
/// How long the writer waits for changes to settle before writing.
const SETTLE: Duration = Duration::from_millis(400);

static STORE: OnceLock<Mutex<Prefs>> = OnceLock::new();
static WRITER: OnceLock<Mutex<Sender<Saved>>> = OnceLock::new();

/// One option's value as saved: choices as their label.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Saved1 {
    Bool(bool),
    Num(f64),
    Text(String),
}


/// Saved whole-app default recipe applied to newly scanned or opened pages,
/// covering Crop & rotate, Clean up, Light & color, and Page layout together.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultRecipe {
    // Crop & rotate
    pub upright: bool,
    pub crop: bool,
    pub straighten: bool,
    pub center: bool,
    // Clean up
    pub clean: bool,
    pub despeckle: bool,
    pub stains: bool,
    /// "color", "gray", or "bw" (falls back to `grayscale` for older configs).
    pub color_mode: String,
    pub grayscale: bool,
    /// Not in defaults saved before it had its own switch, when `clean` did both.
    pub darken: Option<bool>,
    /// "gentle", "normal", or "strong".
    pub strength: String,
    pub descreen: bool,
    pub grain: u8,
    pub sharpen: u8,
    // Light & color
    pub exposure: f32,
    pub black: f32,
    pub white: f32,
    pub gamma: f32,
    // Page layout
    /// Output sheet size in mm (`None`: Item size).
    pub paper: Option<[f32; 2]>,
    /// "embed" or "blend".
    pub sheet_mode: String,
    /// "auto", "portrait", or "landscape".
    pub sheet_orientation: String,
    /// "center", "top", or "top-left".
    pub sheet_align: String,
}

impl DefaultRecipe {
    pub fn from_page(o: &shinscan_image::PageOptions, tone: &shinscan_image::Tone) -> Self {
        use shinscan_image::{SheetAlign, SheetMode, SheetOrientation, Strength};
        let name = |s: Strength| {
            match s {
                Strength::Gentle => "gentle",
                Strength::Normal => "normal",
                Strength::Strong => "strong",
            }
            .to_owned()
        };
        Self {
            upright: o.upright,
            crop: o.crop,
            straighten: o.straighten,
            center: o.center,
            clean: o.clean,
            darken: Some(o.darken),
            despeckle: o.despeckle,
            stains: o.stains,
            color_mode: match o.color {
                shinscan_image::OutputColor::Color => "color",
                shinscan_image::OutputColor::Gray | shinscan_image::OutputColor::BlackAndWhite => "gray",
            }
            .into(),
            grayscale: o.color != shinscan_image::OutputColor::Color,
            strength: name(o.strength),
            descreen: o.filters.descreen,
            grain: o.filters.grain,
            sharpen: o.filters.sharpen,
            exposure: tone.exposure,
            black: tone.black,
            white: tone.white,
            gamma: tone.gamma,
            paper: o.paper.map(|(w, h)| [w, h]),
            sheet_mode: match o.sheet_mode {
                SheetMode::Embed => "embed",
                SheetMode::Blend => "blend",
            }
            .into(),
            sheet_orientation: match o.sheet_orientation {
                SheetOrientation::Auto => "auto",
                SheetOrientation::Portrait => "portrait",
                SheetOrientation::Landscape => "landscape",
            }
            .into(),
            sheet_align: match o.sheet_align {
                SheetAlign::Center => "center",
                SheetAlign::TopCenter => "top",
                SheetAlign::TopLeft => "top-left",
            }
            .into(),
        }
    }

    pub fn to_page_options(&self) -> Option<shinscan_image::PageOptions> {
        use shinscan_image::{Filters, PageOptions, SheetAlign, SheetMode, SheetOrientation, Strength};
        let strength = |s: &str| match s {
            "gentle" => Strength::Gentle,
            "strong" => Strength::Strong,
            _ => Strength::Normal,
        };
        let o = PageOptions {
            upright: self.upright,
            crop: self.crop,
            straighten: self.straighten,
            // It has no switch any more; saved pages that use it keep it.
            center: false,
            clean: self.clean,
            darken: self.darken.unwrap_or(self.clean),
            despeckle: self.despeckle,
            stains: self.stains,
            color: match self.color_mode.as_str() {
                "gray" | "bw" => shinscan_image::OutputColor::Gray,
                "color" => shinscan_image::OutputColor::Color,
                _ if self.grayscale => shinscan_image::OutputColor::Gray,
                _ => shinscan_image::OutputColor::Color,
            },
            strength: strength(&self.strength),
            filters: Filters {
                descreen: self.descreen,
                grain: self.grain,
                sharpen: self.sharpen,
                negative: false,
            },
            paper: self.paper.map(|[w, h]| (w, h)),
            sheet_mode: match self.sheet_mode.as_str() {
                "blend" => SheetMode::Blend,
                _ => SheetMode::Embed,
            },
            sheet_orientation: match self.sheet_orientation.as_str() {
                "portrait" => SheetOrientation::Portrait,
                "landscape" => SheetOrientation::Landscape,
                _ => SheetOrientation::Auto,
            },
            sheet_align: match self.sheet_align.as_str() {
                "top" => SheetAlign::TopCenter,
                "top-left" => SheetAlign::TopLeft,
                _ => SheetAlign::Center,
            },
            ..Default::default()
        };
        (o != PageOptions::default()).then_some(o)
    }

    pub fn apply_tone(&self, tone: &mut shinscan_image::Tone) {
        if self.white > self.black && self.gamma > 0.05 {
            tone.exposure = self.exposure;
            tone.black = self.black;
            tone.white = self.white;
            tone.gamma = self.gamma;
        }
    }

    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.crop || self.straighten {
            parts.push(if self.crop { "Auto-crop".into() } else { "Straighten".into() });
        }
        if self.clean {
            parts.push("Whiten paper".into());
        }
        if self.darken.unwrap_or(self.clean) {
            parts.push("Darker text".into());
        }
        match self.color_mode.as_str() {
            "gray" | "bw" => parts.push("Grayscale".into()),
            "" if self.grayscale => parts.push("Grayscale".into()),
            _ => {}
        }
        if self.descreen || self.grain > 0 || self.sharpen > 0 {
            parts.push("Filters".into());
        }
        if let Some([w, h]) = self.paper {
            let name = options::PAPERS[options::paper_index(Some((w, h)))];
            let mode = if self.sheet_mode == "blend" { "Blend" } else { "Embed" };
            parts.push(format!("{name} {mode}"));
        }
        if parts.is_empty() {
            "Raw scan defaults".into()
        } else {
            parts.join(" · ")
        }
    }
}

// Keep the existing Serde schema, including its defaults and untagged option values.
// Convert only on load and save so Rune still stores "state" as an object.
impl ToPrefsValue for Saved {
    fn to_prefs_value(&self) -> Result<rune_json::Value, String> {
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        rune_json::parse_owned(&json).map_err(|e| e.to_string())
    }
}

impl FromPrefsValue for Saved {
    fn from_prefs_value(value: &rune_json::Value) -> Option<Self> {
        serde_json::from_slice(&rune_json::to_vec(value).ok()?).ok()
    }
}

/// Everything remembered, as one JSON object. Fields missing from an older file take defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// "system", "light" or "dark".
    pub appearance: String,
    pub recipe_w: Option<f32>,
    /// Width of the page list, if it was changed.
    pub pages_w: Option<f32>,
    /// The scanner last used (its identity).
    pub device: Option<String>,
    /// Option id → value (all but the capture options).
    pub settings: BTreeMap<String, Saved1>,
    /// Per scanner identity: capture option id → label.
    pub capture: BTreeMap<String, BTreeMap<String, String>>,
    /// Per scanner and source (`time_key`): the megapixels and seconds of a page, for each size it has scanned.
    pub scan_times: BTreeMap<String, Vec<[f32; 2]>>,
    /// Older versions kept one speed (seconds per megapixel).
    #[serde(skip_serializing)]
    scan_rate: BTreeMap<String, f32>,

    /// The main window's size and place at the last quit.
    pub window: Option<crate::window_frame::Frame>,
    /// Routes that failed, so the next run tries them last (DESIGN §5; kept two weeks).
    pub failed_routes: Vec<FailedRoute>,
    /// The app's own text size factor (`None`: Normal).
    pub text_size: Option<f32>,
    /// Inspector navigation style ("accordion", "tabs", or "rail").
    pub inspector_style: String,
    /// Show red PDF image-bounds outline across all pages (`None` defaults to `true`).
    pub show_bounds: Option<bool>,
    /// Collapsible capture drawer open state (`None` defaults to `true`).
    pub capture_open: Option<bool>,
    /// Clean up Advanced disclosure expanded state.
    pub clean_advanced: bool,
    pub light_advanced: bool,
    /// Saved whole-app default scan recipe applied to newly scanned or opened pages.
    pub default_recipe: Option<DefaultRecipe>,
    /// Export format preference ("pdf", "tiff", "png", "jpeg"); empty defaults to "pdf".
    pub export_format: String,
    /// Export output resolution cap ("original" or integer DPI); empty defaults to "original".
    pub export_dpi: String,
    /// Export color/bit-depth preference ("match", "rgb8", "rgb16", "gray8", "gray16", "bw1").
    pub export_encoding: String,
    /// PDF images as JPEG for a smaller file; off by default.
    pub export_pdf_jpeg: bool,
    /// A PDF for each page instead of one for all.
    pub export_separate: bool,
    /// JPEG quality of one's own; `None` is what suits the file type.
    pub export_jpeg_quality: Option<u8>,
    /// Darkness of black and white of one's own.
    pub export_bw_threshold: Option<f32>,
    /// PDF only: embed an invisible offline OCR text layer (off by default).
    pub export_searchable_pdf: bool,
    /// PDF only: archival PDF/A-2b mode (off by default).
    pub export_pdf_a: bool,
    /// PDF only: Mixed Raster Content (MRC) compact 3-layer PDF (off by default).
    pub export_pdf_mrc: bool,
    /// Customized keyboard shortcuts (`command_id -> canonical shortcut`, or `""` for unbound).
    pub shortcuts: BTreeMap<String, String>,
    /// User-entered manual network scanner IPs/URLs (`192.168.1.50` or `https://.../eSCL`).
    pub manual_scanners: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FailedRoute {
    pub device: String,
    /// `Transport::key`.
    pub transport: String,
    pub address: String,
    /// Unix seconds.
    pub at: u64,
}

impl FailedRoute {
    fn from(f: &shinscan_devices::RouteFailure) -> FailedRoute {
        FailedRoute { device: f.identity.clone(), transport: f.route.transport.key().into(), address: f.route.address.clone(), at: f.at }
    }

    fn to(&self) -> Option<shinscan_devices::RouteFailure> {
        let transport = shinscan_devices::Transport::from_key(&self.transport)?;
        Some(shinscan_devices::RouteFailure { identity: self.device.clone(), route: shinscan_devices::Route { transport, address: self.address.clone() }, at: self.at })
    }
}

/// Hands the saved route failures to the registry (once it exists).
pub fn remember_failures(saved: &Saved) {
    if let Some(r) = crate::jobs::registry_if_ready() {
        r.remember(saved.failed_routes.iter().filter_map(FailedRoute::to));
    }
}

/// Reads the saved state (before the window opens) and starts the writer.
pub fn load() -> Saved {
    // Demo and snapshot runs keep the user's settings out unless a folder is given for them.
    let demo = std::env::var_os("SHINSCAN_DEMO").is_some() && std::env::var_os("RUNE_PREFS_DIR").is_none();
    let prefs = if demo { Prefs::memory() } else { Prefs::open("ShinScan") };
    let saved = prefs.get::<Saved>(KEY).unwrap_or_default();
    STORE.set(Mutex::new(prefs)).ok();
    let (tx, rx) = channel();
    WRITER.set(Mutex::new(tx)).ok();
    std::thread::Builder::new().name("prefs".into()).spawn(move || writer(rx)).ok();
    saved
}

/// Writes the newest snapshot once changes have settled for `SETTLE`.
fn writer(rx: Receiver<Saved>) {
    while let Ok(mut latest) = rx.recv() {
        loop {
            match rx.recv_timeout(SETTLE) {
                Ok(newer) => latest = newer,
                Err(_) => break,
            }
        }
        write(&latest);
    }
}

fn write(saved: &Saved) {
    if let Some(store) = STORE.get() {
        if let Err(e) = store.lock().unwrap_or_else(|p| p.into_inner()).set(KEY, saved) {
            eprintln!("ShinScan: {e}");
        }
    }
}

pub fn scheme(saved: &Saved) -> rune::ColorScheme {
    match saved.appearance.as_str() {
        "light" => rune::ColorScheme::Light,
        "dark" => rune::ColorScheme::Dark,
        _ => rune::ColorScheme::System,
    }
}

fn scheme_name(c: rune::ColorScheme) -> &'static str {
    match c {
        rune::ColorScheme::Light => "light",
        rune::ColorScheme::Dark => "dark",
        _ => "system",
    }
}

/// The capture options, whose labels come from the scanner: restored once its list is known.
const CAPTURE: [&str; 3] = [options::SOURCE, options::RES, options::BITS];

/// What the app would save now.
/// One option's value as saved (choices by label); `None` when unset.
fn saved_value(p: &SettingsPanel, st: &shinscan_settings::Setting) -> Option<Saved1> {
    Some(match (p.value(&st.id), &st.kind) {
        (Some(Value::Bool(b)), _) => Saved1::Bool(*b),
        (Some(Value::Int(i)), _) => Saved1::Num(*i as f64),
        (Some(Value::Float(f)), _) => Saved1::Num(f.0 as f64),
        (Some(Value::Text(t)), _) => Saved1::Text(t.clone()),
        (Some(Value::Choice(_)), Kind::Choice(_)) => Saved1::Text(p.choice_label(&st.id)?.to_string()),
        _ => return None,
    })
}


pub fn snapshot(s: &State) -> Saved {
    let p = &s.panel;
    let mut settings = BTreeMap::new();
    for st in &p.schema().settings {
        // Capture options are kept per scanner; the test hook's folder is not the user's choice.
        if st.id.starts_with("page.") || CAPTURE.contains(&st.id.as_str()) || (st.id == options::FOLDER && std::env::var_os("SHINSCAN_FOLDER").is_some()) {
            continue;
        }
        let Some(v) = saved_value(p, st) else { continue };
        settings.insert(st.id.clone(), v);
    }
    let mut capture = s.capture.clone();
    if let (Some(d), Some(_)) = (crate::device(s), s.caps.as_ref()) {
        let labels: BTreeMap<String, String> = CAPTURE.iter().filter_map(|id| p.choice_label(id).map(|l| (id.to_string(), l.to_string()))).collect();
        capture.insert(d.identity.clone(), labels);
    }
    Saved {
        appearance: scheme_name(s.appearance).into(),

        recipe_w: Some(s.recipe_w),
        pages_w: s.pages_w,
        device: s.last_device.clone(),
        settings,
        capture,
        scan_times: s.scan_times.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        scan_rate: BTreeMap::new(),

        window: s.window_frame,
        text_size: (s.text_size != 1.0).then_some(s.text_size),
        inspector_style: s.inspector_style.key().into(),
        show_bounds: Some(s.show_bounds),
        capture_open: Some(s.capture_open),
        clean_advanced: s.clean_advanced,
        light_advanced: s.light_advanced,
        default_recipe: s.default_recipe.clone(),
        export_format: s.export_opts.format.key().into(),
        export_dpi: s.export_opts.dpi.key(),
        export_encoding: s.export_opts.encoding.key().into(),
        export_pdf_jpeg: s.export_opts.pdf_jpeg,
        export_separate: s.export_opts.separate,
        export_jpeg_quality: Some(s.export_opts.jpeg_quality).filter(|q| *q != s.export_opts.format.jpeg_quality()),
        export_bw_threshold: Some(s.export_opts.bw_threshold).filter(|t| *t != shinscan_image::ExportOptions::BW_THRESHOLD),
        export_searchable_pdf: s.export_opts.searchable_pdf,
        export_pdf_a: s.export_opts.pdf_a,
        export_pdf_mrc: s.export_opts.pdf_mrc,
        shortcuts: s.shortcuts.overrides().clone(),
        manual_scanners: s.manual_scanners.clone(),
        failed_routes: match crate::jobs::registry_if_ready() {
            Some(r) => r.failures().iter().map(FailedRoute::from).collect(),
            None => s.saved.as_ref().map_or(Vec::new(), |p| p.failed_routes.clone()),
        },
    }
}

/// Applies the parts that need no scanner, before the first frame.
pub fn apply_start(s: &mut State, saved: &Saved) {
    s.appearance = scheme(saved);

    s.window_frame = saved.window;
    if let Some(f) = saved.text_size.filter(|f| crate::ui::TEXT_SIZES.iter().any(|(_, g)| (f - g).abs() < 0.01)) {
        s.text_size = f;
    }

    if let Some(w) = saved.recipe_w {
        s.recipe_w = w.clamp(crate::RECIPE_W_RANGE.0, crate::RECIPE_W_RANGE.1);
    }
    s.pages_w = saved.pages_w.map(|w| w.clamp(crate::PAGES_W_RANGE.0, crate::PAGES_W_RANGE.1));
    if crate::layouts::InspectorStyle::from_env_override().is_none() && !saved.inspector_style.is_empty() {
        s.inspector_style = crate::layouts::InspectorStyle::from_name(&saved.inspector_style);
    }
    if let Some(b) = saved.show_bounds {
        s.show_bounds = b;
    }
    if let Some(b) = saved.capture_open {
        s.capture_open = b;
    }
    s.clean_advanced = saved.clean_advanced;
    s.light_advanced = saved.light_advanced;
    s.default_recipe = saved.default_recipe.clone();
    let export_format = shinscan_image::ExportFormat::from_key(&saved.export_format).unwrap_or(shinscan_image::ExportFormat::Pdf);
    use shinscan_image::ExportOptions;
    let export_dpi = shinscan_image::ExportDpi::from_key(&saved.export_dpi);
    let mut export_encoding = shinscan_image::ExportEncoding::from_key(&saved.export_encoding);
    if export_format.check_encoding(export_encoding).is_err() {
        export_encoding = shinscan_image::ExportEncoding::MatchPage;
    }
    s.export_opts = shinscan_image::ExportOptions {
        format: export_format,
        dpi: export_dpi,
        encoding: export_encoding,
        pdf_jpeg: saved.export_pdf_jpeg,
        separate: saved.export_separate,
        jpeg_quality: saved.export_jpeg_quality.filter(|q| ExportOptions::JPEG_QUALITIES.contains(q)).unwrap_or(export_format.jpeg_quality()),
        bw_threshold: saved.export_bw_threshold.filter(|t| ExportOptions::BW_THRESHOLDS.contains(t)).unwrap_or(ExportOptions::BW_THRESHOLD),
        searchable_pdf: saved.export_searchable_pdf,
        pdf_a: saved.export_pdf_a,
        pdf_mrc: saved.export_pdf_mrc,
    };
    // An old speed was mostly measured on whole pages at 300 dpi.
    let old = saved.scan_rate.iter().map(|(k, v)| (k.clone(), vec![[8.9, 1.5 + 8.9 * v]]));
    s.scan_times = old.chain(saved.scan_times.iter().map(|(k, v)| (k.clone(), v.clone()))).collect();
    s.capture = saved.capture.clone();
    s.last_device = saved.device.clone();
    s.shortcuts.load_overrides(&saved.shortcuts);
    s.manual_scanners = saved.manual_scanners.clone();
    apply_settings(&mut s.panel, saved);
    s.panel.take_changes();
}

/// Sets saved option values (not the capture options) on the panel. Unknown ids, labels no longer
/// offered and values of the wrong kind are skipped.
pub fn apply_settings(p: &mut SettingsPanel, saved: &Saved) {
    for (id, v) in &saved.settings {
        // Framing and adjustments belong to a completed page.
        if id.starts_with("page.") {
            continue;
        }
        if !CAPTURE.contains(&id.as_str()) {
            set_one(p, id, v);
        }
    }
}

/// Once a scanner's options are known: sets the source, colour, resolution and depth it was last
/// used with (source first, since it decides which of the others are on offer).
pub fn apply_capture(s: &mut State) {
    let (Some(id), Some(caps)) = (crate::device(s).map(|d| d.identity.clone()), s.caps.clone()) else { return };
    let Some(labels) = s.capture.get(&id).cloned() else { return };
    if let Some(src) = labels.get(options::SOURCE) {
        if s.panel.set_choice_label(options::SOURCE, src) {
            options::apply_source(&mut s.panel, &caps);
        }
    }
    for id in &CAPTURE[1..] {
        if let Some(l) = labels.get(*id) {
            s.panel.set_choice_label(id, l);
        }
    }
}

/// Remembers the scanner just opened as the last one, unless it is the built-in test scanner
/// and a real one was remembered.
pub fn opened(s: &mut State, identity: &str) {
    if !identity.starts_with("test:") || s.last_device.is_none() {
        s.last_device = Some(identity.to_string());
    }
}

fn set_one(p: &mut SettingsPanel, id: &str, v: &Saved1) {
    if id == options::FOLDER && std::env::var_os("SHINSCAN_FOLDER").is_some() {
        return;
    }
    let Some(i) = p.schema().index_of(id) else { return };
    let kind = p.schema().settings[i].kind.clone();
    match (&kind, v) {
        (Kind::Bool, Saved1::Bool(b)) => p.set(id, Value::Bool(*b)),
        (Kind::Int { min, max }, Saved1::Num(n)) => p.set(id, Value::Int((*n as i64).clamp(*min, *max))),
        (Kind::Float { min, max, .. }, Saved1::Num(n)) => p.set(id, Value::Float(OrdF32((*n as f32).clamp(*min, *max)))),
        (Kind::Text { .. }, Saved1::Text(t)) => p.set(id, Value::Text(t.clone())),
        (Kind::Choice(_), Saved1::Text(l)) => {
            p.set_choice_label(id, l);
        }
        _ => {}
    }
}

/// Zero-allocation fingerprint of every persisted preference in `State`, so idle and animating
/// `poll()` ticks skip cloning a full [`Saved`] snapshot unless something actually changed.
pub fn fingerprint(s: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    scheme_name(s.appearance).hash(&mut h);
    s.recipe_w.to_bits().hash(&mut h);
    s.pages_w.map(f32::to_bits).hash(&mut h);
    s.last_device.as_deref().hash(&mut h);
    let p = &s.panel;
    let skip_folder = std::env::var_os("SHINSCAN_FOLDER").is_some();
    for st in &p.schema().settings {
        if st.id.starts_with("page.") || CAPTURE.contains(&st.id.as_str()) || (st.id == options::FOLDER && skip_folder) {
            continue;
        }
        st.id.hash(&mut h);
        match (p.value(&st.id), &st.kind) {
            (Some(Value::Bool(b)), _) => { 1u8.hash(&mut h); b.hash(&mut h); }
            (Some(Value::Int(i)), _) => { 2u8.hash(&mut h); i.hash(&mut h); }
            (Some(Value::Float(f)), _) => { 3u8.hash(&mut h); f.0.to_bits().hash(&mut h); }
            (Some(Value::Text(t)), _) => { 4u8.hash(&mut h); t.hash(&mut h); }
            (Some(Value::Choice(_)), Kind::Choice(_)) => { 5u8.hash(&mut h); p.choice_label(&st.id).hash(&mut h); }
            _ => { 0u8.hash(&mut h); }
        }
    }
    s.capture.len().hash(&mut h);
    for (id, labels) in &s.capture {
        id.hash(&mut h);
        labels.len().hash(&mut h);
        for (k, v) in labels {
            k.hash(&mut h);
            v.hash(&mut h);
        }
    }
    if let (Some(d), Some(_)) = (crate::device(s), s.caps.as_ref()) {
        d.identity.hash(&mut h);
        for id in CAPTURE {
            id.hash(&mut h);
            p.choice_label(id).hash(&mut h);
        }
    }
    s.scan_times.len().hash(&mut h);
    let mut scan_xor = 0u64;
    for (k, v) in &s.scan_times {
        let mut kh = std::collections::hash_map::DefaultHasher::new();
        k.hash(&mut kh);
        for [a, b] in v {
            a.to_bits().hash(&mut kh);
            b.to_bits().hash(&mut kh);
        }
        scan_xor ^= kh.finish();
    }
    scan_xor.hash(&mut h);
    if let Some(w) = s.window_frame {
        (1u8, w.x, w.y, w.w, w.h, w.maximized, w.scale.to_bits(), w.full_screen).hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    s.text_size.to_bits().hash(&mut h);
    s.inspector_style.key().hash(&mut h);
    (s.show_bounds, s.capture_open, s.clean_advanced, s.light_advanced).hash(&mut h);
    if let Some(d) = &s.default_recipe {
        (1u8, d.upright, d.crop, d.straighten, d.center, d.clean, d.darken, d.despeckle, d.stains).hash(&mut h);
        (d.color_mode.as_str(), d.grayscale, d.strength.as_str(), d.descreen, d.grain, d.sharpen).hash(&mut h);
        (
            d.exposure.to_bits(), d.black.to_bits(), d.white.to_bits(), d.gamma.to_bits(),
            d.paper.map(|[a, b]| (a.to_bits(), b.to_bits())),
            d.sheet_mode.as_str(), d.sheet_orientation.as_str(), d.sheet_align.as_str(),
        ).hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    (
        s.export_opts.format.key(),
        s.export_opts.dpi,
        s.export_opts.encoding.key(),
        s.export_opts.pdf_jpeg,
        s.export_opts.separate,
        s.export_opts.jpeg_quality,
        s.export_opts.bw_threshold.to_bits(),
        s.export_opts.searchable_pdf,
        s.export_opts.pdf_a,
        s.export_opts.pdf_mrc,
    ).hash(&mut h);
    s.shortcuts.overrides().len().hash(&mut h);
    for (k, v) in s.shortcuts.overrides() {
        k.hash(&mut h);
        v.hash(&mut h);
    }
    s.manual_scanners.len().hash(&mut h);
    for m in &s.manual_scanners {
        m.hash(&mut h);
    }
    if let Some(r) = crate::jobs::registry_if_ready() {
        let failures = r.failures();
        failures.len().hash(&mut h);
        for f in failures {
            (f.identity.as_str(), f.route.transport.key(), f.route.address.as_str(), f.at).hash(&mut h);
        }
    }
    h.finish()
}

/// Called every poll: skips allocation when nothing persisted changed; otherwise hands a changed
/// snapshot to the writer.
pub fn track(s: &mut State) {
    let fp = fingerprint(s);
    if s.saved.is_some() && fp == s.prefs_fp {
        return;
    }
    s.prefs_fp = fp;
    let now = snapshot(s);
    if s.saved.as_ref() != Some(&now) {
        if let Some(w) = WRITER.get() {
            w.lock().unwrap_or_else(|p| p.into_inner()).send(now.clone()).ok();
        }
        s.capture = now.capture.clone();
        s.saved = Some(now);
    }
}

/// On quit: writes the final state at once (the process may end right after).
pub fn flush(s: &State) {
    write(&snapshot(s));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_preferences_remain_a_json_object_after_save() {
        let old = r#"{"appearance":"dark","recipe_w":305.5,"settings":{"skip":true,"title":"Résumé"},"capture":{"usb":{"dpi":"600"}}}"#;
        let value = rune_json::parse_owned(old).unwrap();
        let saved = Saved::from_prefs_value(&value).unwrap();
        assert_eq!(saved.appearance, "dark");
        assert_eq!(saved.recipe_w, Some(305.5));
        assert_eq!(saved.capture["usb"]["dpi"], "600");
        let encoded = rune_json::to_vec(&saved.to_prefs_value().unwrap()).unwrap();
        let back: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(back["settings"]["title"], "Résumé");
        assert_eq!(back["settings"]["skip"], true);
    }

    #[test]
    fn route_failures_survive_a_round_trip() {
        let f = shinscan_devices::RouteFailure { identity: "uuid:1".into(), route: shinscan_devices::Route { transport: shinscan_devices::Transport::EsclNetwork, address: "http://10.0.0.5/eSCL".into() }, at: 1_700_000_000 };
        let saved = Saved { failed_routes: vec![FailedRoute::from(&f)], ..Default::default() };
        let dir = std::env::temp_dir().join(format!("shinscan-routes-{}", std::process::id()));
        let file = dir.join("prefs.json");
        Prefs::at(&file).set(KEY, &saved).unwrap();
        let back: Saved = Prefs::at(&file).get(KEY).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(back.failed_routes[0].to(), Some(f));
        // A transport this build doesn't know is skipped, not misread.
        assert_eq!(FailedRoute { transport: "carrier-pigeon".into(), ..back.failed_routes[0].clone() }.to(), None);
    }

    #[test]
    fn saved_scan_settings_exclude_framing() {
        let mut s = crate::initial_state();
        let mut saved = Saved::default();
        saved.settings.insert("page.paper".into(), Saved1::Text("A4".into()));
        apply_start(&mut s, &saved);
        assert!(s.panel.value("page.paper").is_none());
        assert!(!snapshot(&s).settings.keys().any(|k| k.starts_with("page.")));
    }

    #[test]
    fn a_file_from_before_with_scan_presets_still_opens() {
        let back: Saved = serde_json::from_str(r#"{"appearance":"dark","purpose":"Mine","own_purposes":[{"name":"Mine","settings":{"input.resolution":"600 dpi"}}],"pages_w":250.0}"#).unwrap();
        assert_eq!(back, Saved { appearance: "dark".into(), pages_w: Some(250.0), ..Default::default() });
    }

    #[test]
    fn options_survive_a_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!("shinscan-prefs-{}", std::process::id()));
        let file = dir.join("prefs.json");
        let mut p = SettingsPanel::new(options::schema());
        p.set(options::SKIP_BLANK, Value::Bool(true));
        p.set(options::NAME, Value::Text("receipt####".into()));
        let mut saved = Saved { appearance: "dark".into(), recipe_w: Some(360.0), pages_w: Some(250.0), ..Saved::default() };
        for id in [options::SKIP_BLANK, options::NAME] {
            let v = match p.value(id).unwrap() {
                Value::Bool(b) => Saved1::Bool(*b),
                Value::Text(t) => Saved1::Text(t.clone()),
                _ => unreachable!(),
            };
            saved.settings.insert(id.into(), v);
        }
        saved.settings.insert("page.paper".into(), Saved1::Text("A5".into()));
        saved.settings.insert("input.gone".into(), Saved1::Bool(true));
        saved.settings.insert(options::AUTO_FEED.into(), Saved1::Text("yes".into()));
        Prefs::at(&file).set(KEY, &saved).unwrap();

        let back: Saved = Prefs::at(&file).get(KEY).unwrap();
        assert_eq!(back, saved);
        assert_eq!(scheme(&back), rune::ColorScheme::Dark);
        let mut fresh = SettingsPanel::new(options::schema());
        apply_settings(&mut fresh, &back);
        assert_eq!(fresh.get::<bool>(options::SKIP_BLANK), Some(true));
        assert_eq!(fresh.get::<bool>(options::AUTO_FEED), Some(false), "wrong kind: default kept");
        assert_eq!(fresh.get::<String>(options::NAME).as_deref(), Some("receipt####"));
        assert!(fresh.value("page.paper").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_from_an_older_version_loads_with_defaults() {
        let dir = std::env::temp_dir().join(format!("shinscan-prefs-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prefs.json");
        std::fs::write(&file, r#"{"state":{"appearance":"light","future_field":3}}"#).unwrap();
        let back: Saved = Prefs::at(&file).get(KEY).unwrap();
        assert_eq!(back.appearance, "light");
        assert!(back.settings.is_empty() && back.recipe_w.is_none());
        assert!(back.show_bounds.is_none() && back.inspector_style.is_empty() && back.default_recipe.is_none());
        assert!(back.export_format.is_empty() && back.export_dpi.is_empty() && back.export_encoding.is_empty());
        let mut s = crate::initial_state();
        apply_start(&mut s, &back);
        assert_eq!(s.export_opts.format, shinscan_image::ExportFormat::Pdf);
        assert_eq!(s.export_opts.dpi, shinscan_image::ExportDpi::Original);
        assert_eq!(s.export_opts.encoding, shinscan_image::ExportEncoding::MatchPage);
        assert!(!s.export_opts.pdf_jpeg, "a PDF is lossless unless asked otherwise");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn export_prefs_round_trip_and_sanitize_incompatible_combinations() {
        let mut s = crate::initial_state();
        s.export_opts.format = shinscan_image::ExportFormat::Png;
        s.export_opts.dpi = shinscan_image::ExportDpi::Max(300);
        s.export_opts.encoding = shinscan_image::ExportEncoding::Gray16;
        s.export_opts.pdf_jpeg = true;
        s.export_opts.separate = true;
        (s.export_opts.jpeg_quality, s.export_opts.bw_threshold) = (75, 0.5);
        let snap = snapshot(&s);
        assert_eq!(snap.export_format, "png");
        assert_eq!(snap.export_dpi, "300");
        assert_eq!(snap.export_encoding, "gray16");

        let mut s2 = crate::initial_state();
        apply_start(&mut s2, &snap);
        assert_eq!(s2.export_opts.format, shinscan_image::ExportFormat::Png);
        assert_eq!(s2.export_opts.dpi, shinscan_image::ExportDpi::Max(300));
        assert_eq!(s2.export_opts.encoding, shinscan_image::ExportEncoding::Gray16);
        assert!(s2.export_opts.pdf_jpeg && s2.export_opts.separate);
        assert_eq!((s2.export_opts.jpeg_quality, s2.export_opts.bw_threshold), (75, 0.5));

        // Incompatible saved pair (e.g. JPEG + B&W 1) falls back cleanly to MatchPage.
        let bad = Saved { export_format: "jpeg".into(), export_dpi: "300".into(), export_encoding: "bw1".into(), export_jpeg_quality: Some(3), export_bw_threshold: Some(7.0), ..Default::default() };
        apply_start(&mut s2, &bad);
        assert_eq!(s2.export_opts.format, shinscan_image::ExportFormat::Jpeg);
        assert_eq!((s2.export_opts.jpeg_quality, s2.export_opts.bw_threshold), (shinscan_image::JPEG_QUALITY, 0.64));
        assert_eq!(s2.export_opts.dpi, shinscan_image::ExportDpi::Max(300));
        assert_eq!(s2.export_opts.encoding, shinscan_image::ExportEncoding::MatchPage);
    }

    #[test]
    fn layout_and_view_prefs_round_trip() {
        use shinscan_image::{Filters, PageOptions, SheetAlign, SheetMode, SheetOrientation, Strength, Tone};
        let dir = std::env::temp_dir().join(format!("shinscan-prefs-layout-{}", std::process::id()));
        let file = dir.join("prefs.json");
        let opts = PageOptions {
            crop: true,
            straighten: true,
            clean: true,
            despeckle: true,
            color: shinscan_image::OutputColor::Gray,
            strength: Strength::Strong,
            filters: Filters { descreen: true, grain: 2, sharpen: 1, negative: false },
            paper: Some((210.0, 297.0)),
            sheet_mode: SheetMode::Blend,
            sheet_orientation: SheetOrientation::Landscape,
            sheet_align: SheetAlign::TopLeft,
            ..Default::default()
        };
        let mut tone = Tone::default();
        tone.exposure = 0.25;
        let def = DefaultRecipe::from_page(&opts, &tone);
        let saved = Saved {
            inspector_style: "tabs".into(),
            show_bounds: Some(false),
            capture_open: Some(false),
            clean_advanced: true,
            light_advanced: true,
            default_recipe: Some(def.clone()),
            ..Default::default()
        };
        Prefs::at(&file).set(KEY, &saved).unwrap();
        let back: Saved = Prefs::at(&file).get(KEY).unwrap();
        assert_eq!(back, saved);
        assert_eq!(crate::layouts::InspectorStyle::from_name(&back.inspector_style), crate::layouts::InspectorStyle::Tabs);
        let rec = back.default_recipe.unwrap();
        let restored = rec.to_page_options().unwrap();
        assert!(restored.crop && restored.straighten && restored.clean && restored.color == shinscan_image::OutputColor::Gray);
        assert_eq!(restored.strength, Strength::Strong);
        assert!(restored.filters.descreen && restored.filters.grain == 2 && restored.filters.sharpen == 1);
        assert_eq!(restored.paper, Some((210.0, 297.0)));
        assert_eq!(restored.sheet_mode, SheetMode::Blend);
        assert_eq!(restored.sheet_orientation, SheetOrientation::Landscape);
        assert_eq!(restored.sheet_align, SheetAlign::TopLeft);
        let mut t2 = Tone::default();
        rec.apply_tone(&mut t2);
        assert!((t2.exposure - 0.25).abs() < 1e-5);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fingerprint_detects_preference_changes_without_false_skips() {
        let mut s = crate::initial_state();
        let base = fingerprint(&s);
        assert_eq!(base, fingerprint(&s));

        s.appearance = rune::ColorScheme::Dark;
        let f1 = fingerprint(&s);
        assert_ne!(f1, base);

        s.recipe_w += 10.0;
        let f2 = fingerprint(&s);
        assert_ne!(f2, f1);

        s.window_frame = Some(crate::window_frame::Frame { x: 10, y: 20, w: 1200, h: 800, maximized: false, scale: 1.0, full_screen: false });
        let f3 = fingerprint(&s);
        assert_ne!(f3, f2);

        s.export_opts.pdf_jpeg = !s.export_opts.pdf_jpeg;
        let f4 = fingerprint(&s);
        assert_ne!(f4, f3);

        s.panel.set(options::NAME, Value::Text("invoice####".into()));
        let f5 = fingerprint(&s);
        assert_ne!(f5, f4);

        let custom: rune::Shortcut = "ctrl+alt+p".parse().unwrap();
        s.shortcuts.set_binding(crate::keymap::CommandId::Print, Some(&custom)).unwrap();
        let f6 = fingerprint(&s);
        assert_ne!(f6, f5);
        let snap = snapshot(&s);
        assert_eq!(snap.shortcuts.get("print").map(String::as_str), Some("ctrl+alt+p"));

        let mut s2 = crate::initial_state();
        apply_start(&mut s2, &snap);
        assert_eq!(s2.shortcuts.shortcut(crate::keymap::CommandId::Print), Some(custom));
    }
}
