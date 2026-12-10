//! The window (docs/DESIGN.md §7b), left to right in the order of the work: the next scan in
//! the top bar · the document's pages · the shown page with its tools · that page's recipe ·
//! status bar.
//!
//! Like Camera Raw, everything on the right is a recipe over the page as acquired: the samplers
//! and sliders only change [`Tone`](shinscan_image::Tone), page options re-render from the
//! original.

use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use rune::{Cx, Drag, El, Key, KeyEvent, LiveRegion, Phase, Tx, WheelEvent, col, row, text};
use rune_kit::{Button, ButtonVariant, Callout, IconButton, Kit, PaletteSeed, Popover, Progress, Select, glyphs, root};
use shinscan_devices::Device;
use shinscan_gpu as gw;
use shinscan_image::View;
use shinscan_settings as settings;

use crate::panels::{pages_panel, recipe_panel};
use crate::{Busy, LENS, Sampler, State, device, doc, gpu, icons, jobs, options, select_device, start_scan};

/// ShinScan's text is this much larger than the kit's defaults (which suit dense tools), before
/// the system's own text size (Windows Settings > Accessibility > Text size) multiplies it.
const BASE_TEXT_SCALE: f32 = 1.15;

/// The theme for the system's light or dark mode, contrast setting and text size. One calm
/// blue accent, kept off the image. Built once per combination (palette derivation is too slow
/// to repeat per frame).
fn kit(dark: bool, contrast: bool, scale: f32) -> Kit {
    static D: OnceLock<Kit> = OnceLock::new();
    static L: OnceLock<Kit> = OnceLock::new();
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<((bool, bool, u32), Kit)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = (dark, contrast, (scale * 100.0).round() as u32);
    if let Some(k) = CACHE.with(|c| c.borrow().iter().find(|(k, _)| *k == key).map(|(_, k)| k.clone())) {
        return k;
    }
    // shadcn/ui's look (user's preference): Tailwind zinc neutrals, the primary colour is the
    // text colour (white on dark, near-black on light) rather than a hue, Tailwind control sizes.
    let hex = |c: &str| rune::color::hex(c).unwrap();
    let seed = |bg: &str, fg: &str, accent: &str| PaletteSeed { bg: hex(bg), fg: hex(fg), accent: hex(accent) };
    let base = if dark {
        D.get_or_init(|| shadcn_sizes(Kit::from_palette(seed("#09090b", "#fafafa", "#fafafa")), "#09090b", "#fafafa", "#fafafa", "#27272a"))
    } else {
        L.get_or_init(|| shadcn_sizes(Kit::from_palette(seed("#ffffff", "#09090b", "#18181b")), "#ffffff", "#ffffff", "#18181b", "#f4f4f5"))
    };
    let mut k = base.with_text_scale(scale);
    if contrast {
        k = k.increased_contrast();
    }
    CACHE.with(|c| c.borrow_mut().push((key, k.clone())));
    k
}

/// Tailwind/shadcn control sizes: 32 pt buttons and fields (36 large), a 32 × 18 switch whose
/// knob, when on, is the background colour on the primary-coloured track; off, `knob` (white
/// in both themes, as shadcn's) on the muted track. Sliders as shadcn's: a 6 pt track in the
/// `muted` colour, a `primary` range, and a 16 pt background-filled thumb in a 1 pt primary ring.
fn shadcn_sizes(mut k: Kit, background: &str, knob: &str, primary: &str, muted: &str) -> Kit {
    use rune_kit::{BySize, ButtonMetrics, FieldMetrics, SliderLook, SliderMetrics, SwitchLook, SwitchMetrics};
    let hex = |c: &str| rune::color::hex(c).unwrap();
    k.c.knob_on = hex(background);
    k.c.knob = hex(knob);
    // Flat, like shadcn: no glossy sheen on switches, buttons or radios (rune-gaps G10).
    k.metrics.switch_look = Some(SwitchLook::flat(&k));
    k.metrics.sheen = Some(false);
    let sl = SliderMetrics { hit_height: 20.0, track_height: 6.0, thumb: 16.0 };
    k.metrics.slider = Some(BySize { mini: sl, small: sl, regular: sl, large: sl, extra_large: sl });
    k.metrics.slider_look = Some(SliderLook {
        track: hex(muted),
        range: hex(primary),
        thumb: hex(background),
        thumb_border: 1.0,
        thumb_border_color: hex(primary),
        thumb_shadow: true,
    });
    let b = |height, padding_x| ButtonMetrics { height, padding_x, radius: 8.0, icon: 16.0 };
    k.metrics.button = Some(BySize { mini: b(24.0, 8.0), small: b(28.0, 10.0), regular: b(32.0, 12.0), large: b(36.0, 14.0), extra_large: b(40.0, 16.0) });
    let sw = SwitchMetrics { track_width: 32.0, track_height: 18.0, knob_width: 14.0, knob_height: 14.0, inset: 2.0 };
    k.metrics.switch = Some(BySize { mini: sw, small: sw, regular: sw, large: sw, extra_large: sw });
    k.metrics.field = Some(FieldMetrics { height: 32.0, padding_x: 11.0, radius: 8.0, ..FieldMetrics::kit(&k) });
    k
}

thread_local! {
    /// Text scale of the current frame: fixed panel widths grow with the text.
    static SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// A layout size in points, grown with the text scale.
pub(crate) fn sz(v: f32) -> f32 {
    v * SCALE.with(|s| s.get())
}

/// Neutral grey behind the image, so its colours are judged fairly (as in Camera Raw).
const CANVAS_DARK: f32 = 0.17;
const CANVAS_LIGHT: f32 = 0.78;

static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn canvas_grey(dark: bool) -> rune::Color {
    let g = if dark { CANVAS_DARK } else { CANVAS_LIGHT };
    rune::color::hex(&format!("#{0:02x}{0:02x}{0:02x}", (g * 255.0).round() as u8)).unwrap()
}

/// The canvas grey for the GPU pass (display-encoded), matching the current theme.
pub fn backdrop() -> f32 {
    if DARK.load(Ordering::Relaxed) { CANVAS_DARK } else { CANVAS_LIGHT }
}

pub(crate) fn hint(k: &Kit, t: impl Into<String>) -> El {
    text(t.into()).font(k.caption()).color(k.c.text_muted).wrap().w_full()
}

pub(crate) fn label(k: &Kit, t: &str) -> El {
    text(t.to_owned()).font(k.ty.text_small_medium).color(k.c.text_base).role("heading")
}

// ---------------------------------------------------------------------------------------------
// Keyboard
// ---------------------------------------------------------------------------------------------

/// App-wide shortcuts (see DESIGN §7b). Returns true when the key was used. Only Ctrl
/// combinations and keys text fields don't use, so typing in a field is never taken.
pub fn keys(s: &mut State, e: &KeyEvent, tx: &mut Tx) -> bool {
    let ctrl = e.mods.ctrl || e.mods.cmd;
    match (&e.key, ctrl) {
        (Key::Command('p'), true) | (Key::Text(_), true) if is_char(e, 'p') => start_scan(s, true),
        (Key::Enter, true) => start_scan(s, false),
        (Key::Command('e'), true) | (Key::Text(_), true) if is_char(e, 'e') => doc::export(s, tx),
        (Key::Command('s'), true) | (Key::Text(_), true) if is_char(e, 's') => doc::export(s, tx),
        (Key::Command('o'), true) | (Key::Text(_), true) if is_char(e, 'o') => doc::open_dialog(s, tx),
        (Key::Command('r'), true) | (Key::Text(_), true) if is_char(e, 'r') => doc::rotate(s, if e.mods.shift { -1 } else { 1 }),
        (Key::PageUp, _) => step_page(s, -1),
        (Key::PageDown, _) => step_page(s, 1),
        (Key::Command('0'), true) | (Key::Text(_), true) if is_char(e, '0') => s.view.zoom = 0.0,
        (Key::Command('1'), true) | (Key::Text(_), true) if is_char(e, '1') => zoom_to(s, 1.0),
        (Key::Command('='), true) | (Key::Command('+'), true) => zoom_by(s, 1.25),
        (Key::Text(_), true) if is_char(e, '=') || is_char(e, '+') => zoom_by(s, 1.25),
        (Key::Command('-'), true) | (Key::Text(_), true) if is_char(e, '-') => zoom_by(s, 0.8),
        (Key::Escape, _) if s.sampler.is_some() => s.sampler = None,
        (Key::Escape, _) if matches!(s.busy, Busy::Scanning { .. }) => s.cancel.store(true, Ordering::Relaxed),
        (Key::Escape, _) if s.busy == Busy::WaitingForPaper => crate::stop_waiting(s),
        _ => return false,
    }
    true
}

/// Shows the previous (−1) or next (+1) page.
pub(crate) fn step_page(s: &mut State, d: i32) {
    if s.pages.is_empty() {
        return;
    }
    let i = match (s.on_preview, s.sel) {
        (false, Some(i)) => (i as i32 + d).clamp(0, s.pages.len() as i32 - 1) as usize,
        _ if d > 0 => 0,
        _ => s.pages.len() - 1,
    };
    doc::select(s, i);
}

fn is_char(e: &KeyEvent, c: char) -> bool {
    match &e.key {
        Key::Command(k) => k.eq_ignore_ascii_case(&c),
        Key::Text(t) => t.chars().next().is_some_and(|k| k.eq_ignore_ascii_case(&c)),
        _ => false,
    }
}

fn zoom_by(s: &mut State, f: f32) {
    if s.view.zoom > 0.0 {
        let c = (s.rect_px.0 / 2.0, s.rect_px.1 / 2.0);
        s.view.zoom_at([c.0, c.1], s.rect_px, f);
    }
}

/// `z` target pixels per image pixel, keeping the centre.
fn zoom_to(s: &mut State, z: f32) {
    if s.view.zoom > 0.0 {
        let f = z / s.view.zoom;
        zoom_by(s, f);
    }
}

// ---------------------------------------------------------------------------------------------
// Top bar: the next scan
// ---------------------------------------------------------------------------------------------

fn top_bar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let names: Vec<String> = s.devices.iter().map(Device::name).collect();
    let picker = if names.is_empty() {
        text(if s.busy == Busy::Discovering { "Looking for scanners…" } else { "No scanner found" }).font(k.ty.text_small).color(k.c.text_muted)
    } else {
        Select::new("device", &names)
            .current(device(s).map(|d| d.name()).as_deref())
            .open(s.device_menu_open)
            .on_toggle(|s: &mut State| s.device_menu_open = !s.device_menu_open)
            .on_close(|s: &mut State| s.device_menu_open = false)
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                s.device_menu_open = false;
                if let Some(i) = s.devices.iter().position(|d| d.name() == picked) {
                    if s.device != Some(i) && s.busy == Busy::Idle {
                        select_device(s, i);
                    }
                }
            })
            .build(k, layer)
    };
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    let ready = s.caps.is_some() && s.busy == Busy::Idle;
    let feeder = s.panel.choice_label(options::SOURCE).is_some_and(|l| l.to_lowercase().contains("feeder"));
    let primary = if s.busy == Busy::WaitingForPaper {
        Button::new("Cancel").variant(ButtonVariant::Danger).shortcut("Esc").help("Stop waiting for paper").on_press(crate::stop_waiting).build(k)
    } else if scanning {
        Button::new("Cancel").variant(ButtonVariant::Danger).shortcut("Esc").help("Stop the scan").on_press(|s: &mut State| s.cancel.store(true, Ordering::Relaxed)).build(k)
    } else {
        Button::new(if feeder { "Scan pages" } else { "Scan page" })
            .variant(ButtonVariant::Submit)
            .icon(&icons::SCAN)
            .shortcut("Ctrl+Enter")
            .help(if feeder { "Scan every page in the feeder and add them to the document" } else { "Scan at full quality and add the page to the document (the original is kept)" })
            .on_press(|s: &mut State| start_scan(s, false))
            .build(k)
            .opacity(if ready { 1.0 } else { 0.5 })
    };
    let mut bar = row()
        .w_full()
        .h(sz(52.0))
        .gap(8.0)
        .px(12.0)
        .center_y()
        .fill(k.c.bg_base)
        .role("toolbar")
        .label("Next scan")
        .child(text("ShinScan").font(k.ty.body_medium).color(k.c.text_base))
        .child(col().w(8.0))
        .child(col().w(sz(230.0)).label("Scanner").child(picker))
        .child(
            IconButton::new(&glyphs::SEARCH)
                .label("Find scanners")
                .help("Look for scanners again (USB and network)")
                .on_press(|s: &mut State| {
                    if s.busy == Busy::Idle {
                        s.busy = Busy::Discovering;
                        s.status = "Looking for scanners…".into();
                        jobs::discover();
                    }
                })
                .build(k),
        );
    if s.caps.is_some() {
        let purpose = Select::new("purpose", &options::PURPOSES)
            .current(Some(options::PURPOSES[s.purpose]))
            .open(s.purpose_menu_open)
            .on_toggle(|s: &mut State| s.purpose_menu_open = !s.purpose_menu_open)
            .on_close(|s: &mut State| s.purpose_menu_open = false)
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                s.purpose_menu_open = false;
                if let (Some(i), Some(caps)) = (options::PURPOSES.iter().position(|p| *p == picked), s.caps.clone()) {
                    s.purpose = i;
                    options::apply_purpose(&mut s.panel, &caps, i);
                }
            })
            .build(k, layer);
        bar = bar
            .child(col().w(sz(150.0)).label("Purpose").help("What you are scanning: sets resolution, colour and how pages are cleaned and placed").child(purpose))
            .child(capture(s, k, layer));
    }
    bar.child(col().grow(1.0))
        .child(
            Button::new("Open")
                .variant(ButtonVariant::Ghost)
                .icon(&glyphs::FOLDER_OPEN)
                .shortcut("Ctrl+O")
                .help("Add image files as pages (they are never changed)")
                .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx))
                .build(k),
        )
        .child(
            Button::new("Preview")
                .shortcut("Ctrl+P")
                .help(if feeder { "Preview uses the glass; feeder pages are scanned directly" } else { "A quick low-resolution scan to check what's on the glass (not added to the document)" })
                .on_press(|s: &mut State| start_scan(s, true))
                .build(k)
                .opacity(if ready && !feeder { 1.0 } else { 0.5 }),
        )
        .child(col().w(sz(140.0)).child(primary))
        .child(
            Button::new("Export")
                .icon(&icons::EXPORT)
                .shortcut("Ctrl+E")
                .help("Save the document: one PDF with every page, or a TIFF or PNG per page")
                .on_press(|s: &mut State, tx: &mut Tx| doc::export(s, tx))
                .build(k)
                .opacity(if s.pages.is_empty() { 0.5 } else { 1.0 }),
        )
        .child(settings_menu(s, k, layer))
}

/// The capture summary ("Glass · 300 dpi · Colour") opening every capture option.
fn capture(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let ctl = |id: &str, seg: bool, layer: &mut Vec<El>| settings::control(p, LENS, id, seg, k, layer);
    let mut body = col().w(sz(320.0)).gap(12.0).child(ctl(options::SOURCE, true, layer)).child(ctl(options::MODE, true, layer)).child(ctl(options::RES, false, layer));
    if p.schema().index_of(options::BITS).is_some_and(|i| matches!(&p.schema().settings[i].kind, settings::Kind::Choice(n) if n.len() > 1)) {
        body = body.child(ctl(options::BITS, true, layer));
    }
    if p.choice_label(options::SOURCE).is_some_and(|l| l.to_lowercase().contains("feeder")) {
        let sensor = match s.feeder {
            Some(true) => "Paper is loaded.",
            Some(false) => "The feeder is empty.",
            None => "This scanner doesn't report whether paper is loaded.",
        };
        body = body
            .child(hint(k, sensor))
            .child(ctl(options::AUTO_FEED, false, layer))
            .child(hint(k, "Scans as soon as you put pages in the feeder, like a copier."))
            .child(ctl(options::SKIP_BLANK, false, layer)).child(hint(k, "Blank sheets (and, on two-sided scans, empty backs) are left out of the document; their originals are still kept."));
    }
    let dpi = p.choice_label(options::RES).and_then(|l| l.split_whitespace().next()?.parse::<u32>().ok()).unwrap_or(0);
    let purpose = match dpi {
        0..=150 => "Screen and quick copies.",
        151..=300 => "Documents: sharp text, small files.",
        301..=600 => "Fine print and photos.",
        _ => "Small photos, stamps and film: very large files.",
    };
    let size = s.caps.as_ref().and_then(|c| options::current_source(p, c)).map(|sc| {
        let (w, h) = shinscan_devices::pixels(sc.max_area_mm, dpi);
        let mp = w as f32 * h as f32 / 1e6;
        let time = match crate::scan_estimate(s, mp) {
            Some(secs) if secs < 90.0 => format!(", about {:.0} s", secs.max(1.0)),
            Some(secs) => format!(", about {:.1} min", secs / 60.0),
            None => String::new(),
        };
        let mut t = format!("Full glass: {w} × {h} px ({mp:.0} MP){time}.");
        if time.is_empty() {
            t.push_str(" Scan time is shown after a first preview.");
        }
        if mp > 60.0 {
            t.push_str(&format!(" Needs about {:.1} GB of memory while editing.", mp * 8.0 * 2.0 / 1000.0));
        }
        t
    });
    body = body.child(hint(k, match size {
        Some(sz) => format!("{purpose} {sz}"),
        None => purpose.to_owned(),
    }));
    let feeder = match s.feeder.filter(|_| p.choice_label(options::SOURCE).is_some_and(|l| l.to_lowercase().contains("feeder"))) {
        Some(true) => " · paper loaded",
        Some(false) => " · empty",
        None => "",
    };
    let trigger = Button::new(format!("{}{feeder}", options::summary(p)))
        .variant(ButtonVariant::Ghost)
        .icon(&glyphs::CHEVRON_DOWN)
        .help("Scan settings: source, colour, resolution")
        .on_press(|s: &mut State| s.capture_open = !s.capture_open)
        .build(k);
    Popover::new("capture").trigger(trigger).title("Scan settings").open(s.capture_open).on_close(|s: &mut State| s.capture_open = false).child(body).build(k, layer)
}

/// App settings: appearance, where files go, originals.
fn settings_menu(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let ctl = |id: &str, layer: &mut Vec<El>| settings::control(p, LENS, id, false, k, layer);
    let next = jobs::next_stem(std::path::Path::new(&p.get::<String>(options::FOLDER).unwrap_or_default()), &p.get::<String>(options::NAME).unwrap_or_default());
    let body = col()
        .w(sz(340.0))
        .gap(12.0)
        .child(appearance(s, k))
        .child(ctl(options::FOLDER, layer))
        .child(ctl(options::NAME, layer))
        .child(hint(k, format!("Next: {next}")))
        .child(ctl(options::KEEP, layer))
        .child(hint(k, "Originals are saved as scanned (lossless) the moment each page is scanned; Export makes the copies."));
    let trigger = IconButton::new(&icons::SETTINGS).label("Settings").help("Appearance, folders and file names").on_press(|s: &mut State| s.settings_open = !s.settings_open).build(k);
    Popover::new("settings").trigger(trigger).title("Settings").open(s.settings_open).on_close(|s: &mut State| s.settings_open = false).child(body).build(k, layer)
}

/// Light / Dark / System, as rune's `ColorScheme` (the title bar follows too).
fn appearance(s: &State, k: &Kit) -> El {
    use rune::ColorScheme;
    const SCHEMES: [ColorScheme; 3] = [ColorScheme::System, ColorScheme::Light, ColorScheme::Dark];
    let i = SCHEMES.iter().position(|&c| c == s.appearance).unwrap_or(0);
    rune_kit::SegmentedControl::new(&["System", "Light", "Dark"], Some(i))
        .label("Appearance")
        .on_pick(|s: &mut State, i: usize, tx: &mut Tx| {
            s.appearance = SCHEMES[i.min(2)];
            tx.set_color_scheme(s.appearance);
        })
        .build(k)
}

// ---------------------------------------------------------------------------------------------
// Canvas, tools and status bar
// ---------------------------------------------------------------------------------------------

fn toggle_before(s: &mut State) {
    s.before = !s.before;
    doc::refresh_image(s, false);
}

/// Tools for the canvas: move, the three samplers, before / after.
fn tool_rail(s: &State, k: &Kit) -> El {
    let tool = |icon: &'static rune::Icon, name: &str, help: &str, on: bool, f: fn(&mut State)| {
        IconButton::new(icon).label(name.to_owned()).help(help.to_owned()).pressed(on).on_press(move |s: &mut State| f(s)).build(k)
    };
    fn pick(s: &mut State, w: Sampler) {
        s.sampler = if s.sampler == Some(w) { None } else { Some(w) };
    }
    col()
        .gap(4.0)
        .padding(4.0)
        .fill(k.c.bg_base)
        .radius(8.0)
        .role("toolbar")
        .label("Tools")
        .child(tool(&icons::HAND, "Move", "Drag to move around the page; scroll to zoom", s.sampler.is_none(), |s| s.sampler = None))
        .child(tool(&glyphs::EYEDROPPER, "White sampler", "Click paper: that colour becomes pure white", s.sampler == Some(Sampler::White), |s| pick(s, Sampler::White)))
        .child(tool(&glyphs::EYEDROPPER, "Grey sampler", "Click something neutral: its tint is removed", s.sampler == Some(Sampler::Grey), |s| pick(s, Sampler::Grey)))
        .child(tool(&glyphs::EYEDROPPER, "Black sampler", "Click text: that colour becomes pure black", s.sampler == Some(Sampler::Black), |s| pick(s, Sampler::Black)))
        .child(col().h(8.0))
        .child(tool(&icons::COMPARE, "Before and after", "Show the page as scanned, without this page's adjustments (\\ when the page has focus)", s.before, toggle_before))
}

fn canvas(s: &State, k: &Kit, dark: bool) -> El {
    let grey = canvas_grey(dark);
    let empty = |title: &str, body: &str| {
        col()
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .fill(grey)
            .child(text(title.to_owned()).font(k.ty.body_medium).color(k.c.text_base))
            .child(text(body.to_owned()).font(k.ty.text_small).color(k.c.text_muted))
    };
    let mut area = if let Some(err) = &s.error {
        col().w_full().grow(1.0).center().fill(grey).child(
            col().w(420.0).child(
                Callout::danger()
                    .title("The scan didn't complete")
                    .description(err.clone())
                    .action(
                        Button::new("Try again")
                            .on_press(|s: &mut State| {
                                s.error = None;
                                start_scan(s, false);
                            })
                            .build(k),
                    )
                    .build(k),
            ),
        )
    } else if s.image.is_none() {
        match (&s.busy, s.caps.is_some(), doc::shown(s).is_some()) {
            (Busy::Scanning { .. }, _, _) => empty("Scanning…", "The page appears here as the scanner reads it."),
            (Busy::WaitingForPaper, _, _) => empty("Waiting for paper", "Load the pages in the feeder, printed side up, first page on top. Scanning starts by itself."),
            (_, _, true) => empty("Preparing the page…", "Cleaning and placing it; this takes a moment."),
            (_, true, _) => empty("Put a page on the glass", "Preview (Ctrl+P) to check it, then Scan page (Ctrl+Enter). Or Open (Ctrl+O) image files."),
            (Busy::Discovering | Busy::Opening, _, _) => empty("Getting the scanner ready…", "This takes a few seconds."),
            _ => empty("No scanner yet", "Connect a scanner by USB or network, then press the search button. Or Open (Ctrl+O) image files."),
        }
    } else {
        gw::slot(s.gpu_ready, gpu::IMAGE_SLOT, "image", || col().center().child(text("Preparing image…")))
            .w_full()
            .grow(1.0)
            .role("img")
            .label(s.status.clone())
            .focusable(true)
            .on_key(|s: &mut State, e: &KeyEvent, _: &mut Tx| {
                let step = 64.0 / s.view.zoom.max(1e-3);
                match &e.key {
                    Key::Left => s.view.center[0] -= step,
                    Key::Right => s.view.center[0] += step,
                    Key::Up => s.view.center[1] -= step,
                    Key::Down => s.view.center[1] += step,
                    Key::Text(t) if t.as_str() == "\\" => toggle_before(s),
                    _ => return false,
                }
                true
            })
            .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| {
                let p = [d.x * s.scale, d.y * s.scale];
                match d.phase {
                    Phase::Down if d.clicks == 2 && s.sampler.is_none() => s.view.zoom = 0.0,
                    Phase::Down if s.sampler.is_some() => crate::sample_at(s, s.view.to_image(p, s.rect_px)),
                    Phase::Down => s.drag_center = s.view.center,
                    Phase::Move if s.sampler.is_none() => {
                        s.view.center = [s.drag_center[0] - d.dx * s.scale / s.view.zoom, s.drag_center[1] - d.dy * s.scale / s.view.zoom];
                    }
                    _ => {}
                }
            })
            .on_wheel(|s: &mut State, e: WheelEvent, _: &mut Tx| {
                let p = [e.x * s.scale, e.y * s.scale];
                s.view.zoom_at(p, s.rect_px, (e.dy * 0.004).exp());
                true
            })
    };
    if s.sampler.is_some() {
        area = area.cursor(rune::Cursor::Crosshair);
    }
    let rail = if s.image.is_some() && !matches!(s.busy, Busy::Scanning { .. }) { col().padding(8.0).child(tool_rail(s, k)) } else { col() };
    row().w_full().grow(1.0).min_h(0.0).fill(grey).child(rail).child(col().grow(1.0).h_full().min_w(0.0).padding(16.0).child(area))
}

/// A panel edge the user drags to resize it (double-click: back to the default width).
/// `left`: the pages list, which grows as the edge moves right; else the recipe panel.
fn grip(k: &Kit, key: &'static str, label: &'static str, left: bool) -> El {
    use crate::{PAGES_W, PAGES_W_RANGE, RECIPE_W, RECIPE_W_RANGE};
    rune::el::el()
        .key(key)
        .w(5.0)
        .h_full()
        .fill(k.c.bg_base)
        .cursor(rune::Cursor::ResizeColumn)
        .label(label)
        .help(format!("{label}: drag, or double-click for the default width"))
        .on_drag(move |s: &mut State, d: &mut Drag, _: &mut Tx| {
            let (w, def, (lo, hi), sign) = if left { (&mut s.pages_w, PAGES_W, PAGES_W_RANGE, 1.0) } else { (&mut s.recipe_w, RECIPE_W, RECIPE_W_RANGE, -1.0) };
            match d.phase {
                Phase::Down if d.clicks == 2 => *w = def,
                Phase::Down => s.drag_w = *w,
                Phase::Move => *w = (s.drag_w + sign * d.dx).clamp(lo, hi).round(),
                _ => {}
            }
        })
}

fn status_bar(s: &State, k: &Kit) -> El {
    let progress = match &s.busy {
        Busy::Scanning { fraction, .. } => Some(*fraction),
        Busy::Discovering | Busy::Opening | Busy::Saving => Some(None),
        Busy::Idle | Busy::WaitingForPaper => None,
    };
    let mut bar = row()
        .w_full()
        .h(sz(32.0))
        .gap(10.0)
        .px(12.0)
        .center_y()
        .fill(k.c.bg_base)
        .role("status")
        .child(text(s.status.clone()).font(k.ty.text_small).color(k.c.text_muted).truncate().grow(1.0).min_w(0.0).help(s.status.clone()).live_region(LiveRegion::Polite));
    if let Some(f) = progress {
        bar = bar.child(col().w(140.0).child(Progress::new(f).build(k)));
    }
    if let Some(path) = s.last_saved.clone() {
        bar = bar.child(
            Button::new("Show in folder")
                .variant(ButtonVariant::Ghost)
                .icon(&glyphs::FOLDER_OPEN)
                .help(path.display().to_string())
                .on_press(move |_: &mut State| {
                    rune::reveal_path(&path).ok();
                })
                .build(k),
        );
    }
    if s.image.is_some() {
        let z = match (s.view.zoom, &s.image) {
            (z, _) if z > 0.0 => z,
            (_, Some(i)) if s.rect_px.0 > 0.0 => View::fit(s.live_size.unwrap_or(i.size()), s.rect_px).zoom,
            _ => 0.0,
        };
        let pct = if z > 0.0 { format!("{:.0}%", z * 100.0) } else { "–".into() };
        bar = bar
            .child(IconButton::new(&glyphs::MINUS).label("Zoom out").shortcut("Ctrl+-").on_press(|s: &mut State| zoom_by(s, 0.8)).build(k))
            .child(text(pct).font(k.ty.text_small).color(k.c.text_base).w(sz(44.0)).label("Zoom"))
            .child(IconButton::new(&glyphs::PLUS).label("Zoom in").shortcut("Ctrl+=").on_press(|s: &mut State| zoom_by(s, 1.25)).build(k))
            .child(Button::new("Fit").variant(ButtonVariant::Ghost).shortcut("Ctrl+0").help("Fit the page in the window").on_press(|s: &mut State| s.view.zoom = 0.0).build(k));
    }
    bar
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = match (std::env::var("SHINSCAN_THEME").ok().as_deref(), s.appearance) {
        (Some(t), _) => t == "dark",
        (None, rune::ColorScheme::Dark) => true,
        (None, rune::ColorScheme::Light) => false,
        (None, rune::ColorScheme::System) => cx.system_dark(),
    };
    DARK.store(dark, Ordering::Relaxed);
    let scale = BASE_TEXT_SCALE * cx.system_text_scale();
    SCALE.with(|s| s.set(scale));
    let k = kit(dark, cx.system_increased_contrast(), scale);
    let mut layer = Vec::new();
    let body = col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top_bar(s, &k, &mut layer))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(pages_panel(s, &k))
                .child(grip(&k, "pages-grip", "Resize the pages list", true))
                .child(col().grow(1.0).h_full().min_w(0.0).child(canvas(s, &k, dark)))
                .child(grip(&k, "recipe-grip", "Resize the settings panel", false))
                .child(recipe_panel(s, &k, &mut layer)),
        )
        .child(status_bar(s, &k));
    root(body, layer)
}
