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
use crate::{Busy, LENS, Sampler, State, device, doc, gpu, icons, jobs, options, select_device, start_scan, workspace};

/// ShinScan's text is this much larger than the kit's defaults (which suit dense tools), before
/// the system's own text size (Windows Settings > Accessibility > Text size) multiplies it.
const BASE_TEXT_SCALE: f32 = 1.15;
/// The app's own text sizes (times the system's): Small, Normal, Large, Larger.
pub(crate) const TEXT_SIZES: [(&str, f32); 4] = [("Small", 0.9), ("Normal", 1.0), ("Large", 1.15), ("Larger", 1.3)];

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
    // Short feedback for repeated clicks, with enough release time to see a quick tap.
    let ease = |seconds| rune::Curve::tween(seconds, rune::Easing::EASE_OUT);
    k.motion.control = rune::Spring::new(0.18, 0.0);
    k.motion.overlay = rune::Spring::new(0.21, 0.0);
    k.motion = k.motion.hover_motion(ease(0.075), ease(0.13)).press_motion(ease(0.045), k.motion.control);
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
    if s.size_gallery || s.picker.is_some() { return false; }
    let ctrl = e.mods.ctrl || e.mods.cmd;
    match (&e.key, ctrl) {
        (Key::Command('p'), true) | (Key::Text(_), true) if is_char(e, 'p') => start_scan(s, true),
        (Key::Enter, true) => start_scan(s, false),
        (Key::Command('e'), true) | (Key::Text(_), true) if is_char(e, 'e') => doc::export(s, tx),
        (Key::Command('s'), true) | (Key::Text(_), true) if is_char(e, 's') => doc::export(s, tx),
        (Key::Command('o'), true) | (Key::Text(_), true) if is_char(e, 'o') => doc::open_dialog(s, tx),
        (Key::Command('r'), true) | (Key::Text(_), true) if is_char(e, 'r') => doc::rotate(s, if e.mods.shift { -1 } else { 1 }),
        (Key::Command('d'), true) | (Key::Text(_), true) if is_char(e, 'd') => doc::duplicate_selected(s),
        (Key::PageUp, _) => step_page(s, -1),
        (Key::PageDown, _) => step_page(s, 1),
        (Key::Command('0'), true) | (Key::Text(_), true) if is_char(e, '0') => s.view.zoom = 0.0,
        (Key::Command('1'), true) | (Key::Text(_), true) if is_char(e, '1') => zoom_to(s, 1.0),
        (Key::Command('='), true) | (Key::Command('+'), true) => zoom_by(s, 1.25),
        (Key::Text(_), true) if is_char(e, '=') || is_char(e, '+') => zoom_by(s, 1.25),
        (Key::Command('-'), true) | (Key::Text(_), true) if is_char(e, '-') => zoom_by(s, 0.8),
        (Key::Enter, false) if s.crop_edit.is_some() => crate::crop::finish(s, true),
        (Key::Command('z'), true) | (Key::Text(_), true) if is_char(e, 'z') && s.redact.is_some() => return crate::redact::undo(s),
        (Key::Command('z'), true) | (Key::Text(_), true) if is_char(e, 'z') => return crate::brush::undo(s),
        (Key::Escape, _) if s.brush.is_some() => crate::brush::end(s),
        (Key::Escape, _) if s.redact.is_some() => crate::redact::end(s),
        (Key::Text(t), false) if s.brush.is_some() && t.as_str() == "[" => crate::brush::resize(s, 0.8),
        (Key::Text(t), false) if s.brush.is_some() && t.as_str() == "]" => crate::brush::resize(s, 1.25),
        (Key::Escape, _) if s.crop_edit.is_some() => crate::crop::finish(s, false),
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
// Top bar: the logo, and one bar holding Scan, the three adjust workspaces and Export
// ---------------------------------------------------------------------------------------------

/// One vector master for the workspace and the native taskbar.
const MARK: &[u8] = include_bytes!("../assets/shinscan.svg");

fn logo() -> rune::Pixels {
    thread_local! {
        static LOGO: rune::Pixels = {
            let (w, h, rgba) = rune::image::svg_rgba(MARK, 96).expect("ShinScan logo");
            rune::Pixels::from_rgba(w, h, rgba)
        };
    }
    LOGO.with(|p| p.clone())
}

pub(crate) fn set_icon() {
    let (w, h, rgba) = rune::image::svg_rgba(MARK, 256).expect("ShinScan icon");
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let Ok(mut writer) = encoder.write_header() else { return };
    if writer.write_image_data(&rgba).is_err() || writer.finish().is_err() { return; }
    let _ = rune::set_app_icon(bytes);
}

fn select_workspace(s: &mut State, index: usize) {
    if index != workspace::CLEAN { crate::brush::end(s); }
    if crate::multi::reviewing(s) && index != workspace::IDENTIFY {
        s.multi_items = None;
        doc::refresh_image(s, true);
    }
    s.panel_tab = index;
}

fn workspace_key(s: &mut State, e: &KeyEvent, tx: &mut Tx, i: usize) -> bool {
    if e.mods.alt || e.mods.ctrl || e.mods.cmd { return false; }
    let count = workspace::ALL.len();
    let index = match e.key {
        Key::Right => (i + 1) % count,
        Key::Left => (i + count - 1) % count,
        Key::Home => 0,
        Key::End => workspace::LIGHT,
        Key::Enter => i,
        Key::Text(ref t) if t.as_str() == " " => i,
        _ => return false,
    };
    select_workspace(s, index);
    tx.focus(workspace::ALL[index].key, true);
    true
}

fn top_bar(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, dark: bool) -> El {
    let ws = workspace::index(s.panel_tab);
    let compact = width < sz(560.0) + 136.0;
    // The tabs size their own grid columns. A single decoration can then follow both
    // edges of the selected cell without moving labels, focus rings or hit targets.
    let color = |hex: &str| rune::color::hex(hex).unwrap();
    let (bubble, rim, selected) = if dark {
        (color("#255ed8"), color("#477be7"), rune::Color::WHITE)
    } else {
        (color("#dbeafe"), color("#93b9f5"), color("#123f96"))
    };
    let mut bar = row()
        .grid_columns(&[rune::GridTrack::max_content(); workspace::ALL.len()])
        .gap(2.0)
        .padding(4.0)
        .radius(sz(20.0))
        .fill(k.c.bg_deep)
        .border(1.0, k.c.border_muted)
        .role("tablist")
        .label("Workspaces")
        .child(rune::el().key("workspace-indicator").grid_cell(ws)
            .h(sz(32.0)).radius(sz(16.0)).fill(bubble).border(1.0, rim)
            .lead(rune::Spring::new(0.23, 0.0), rune::Spring::new(0.28, 0.0))
            .a11y_hidden());

    // Keep typography, padding and stroke width constant through hover, press and selection.
    // Even a fractional change to one label would recenter the entire workspace bar.
    for (i, w) in workspace::tabs() {
        let active = ws == i;
        let scan = i == workspace::SCAN;
        let name = if compact { ["Scan", "Identify", "Crop", "Clean", "Color"][i] } else { w.name };
        let ink = if active { selected } else { k.c.text_muted };
        let hover = if active { selected } else { k.c.text_base };
        let help = if scan && s.caps.is_some() {
            format!("Next scan: {}. Ctrl+Enter scans from any workspace", options::summary(&s.panel))
        } else { w.help.to_owned() };
        let tab = row().h(sz(32.0)).px(12.0).center().radius(sz(16.0))
            .grid_cell(i).hover_group_pointer()
            .key(w.key).role("tab").checked(active).label(w.name).help(help).focusable(true)
            .on_key(move |s: &mut State, e: &KeyEvent, tx: &mut Tx| workspace_key(s, e, tx, i))
            .on_press(move |s: &mut State| select_workspace(s, i))
            .child(text(name).key("label").font(k.ty.ui_medium).color(ink).group_color(hover).a11y_hidden());
        bar = bar.child(k.focus_ring(tab, 2.0, 2.0));
    }
    // Export: white, the way pages go out. An action: it opens the save dialog.
    let export = Button::new("Export")
        .variant(ButtonVariant::Contrast)
        .trailing_with(|c| rune::icon(&icons::EXPORT, sz(14.0)).color(c))
        .shortcut("Ctrl+E")
        .help("Save the document: one PDF with every page, or a TIFF or PNG per page")
        .on_press(|s: &mut State, tx: &mut Tx| doc::export(s, tx))
        .build(k)
        .key("export")
        .radius(sz(9.0))
        .opacity(if s.pages.is_empty() { 0.5 } else { 1.0 });
    let controls = row().key("workspace-controls").gap(12.0).center_y().child(bar).child(export);
    let mut logo = row().gap(9.0).center_y()
        .child(rune::el().pixels(&logo()).w(sz(28.0)).h(sz(28.0)).label("ShinScan logo").role("img"));
    if width >= sz(690.0) + 180.0 {
        logo = logo.child(text("ShinScan").font(rune::TextStyle::new(sz(15.0), 650.0)).color(k.c.text_base));
    }
    // The bar sits in the middle of the window: equal-growing sides around it.
    row()
        .w_full()
        .h(sz(56.0))
        .px(14.0)
        .center_y()
        .fill(k.c.bg_base)
        .role("toolbar")
        .label("Workspaces")
        .child(row().w(0.0).grow(1.0).center_y().child(logo))
        .child(controls)
        .child(row().w(0.0).grow(1.0).center_y().justify_end().child(settings_menu(s, k, layer)))
}

/// The scanner choice and the search for scanners, at the top of the Scan workspace.
pub(crate) fn scanner_picker(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let names: Vec<String> = s.devices.iter().map(Device::name).collect();
    let picker = if names.is_empty() {
        placeholder(k, if s.busy == Busy::Discovering { "Scanner" } else { "No scanner found" }, 28.0)
    } else {
        Select::new("device", &names)
            .label("Scanner").appearance(rune_kit::SelectAppearance::Field)
            .current(device(s).map(|d| d.name()).as_deref())
            .fill()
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
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .label("Scanner")
        .child(col().grow(1.0).min_w(0.0).child(picker))
        .child(
            IconButton::new(&icons::REFRESH)
                .label("Refresh scanners")
                .help("Refresh the list of USB and network scanners")
                .on_press(|s: &mut State| {
                    if s.busy == Busy::Idle {
                        s.busy = Busy::Discovering;
                        s.status = "Looking for scanners…".into();
                        jobs::discover();
                    }
                })
                .build(k).key("refresh-scanners").disabled(s.busy != Busy::Idle),
        )
}

/// The Scan workspace's actions, under its settings: Scan page (or Cancel), Preview where it
/// pays, and Open for image files.
pub(crate) fn scan_actions(s: &State, k: &Kit) -> El {
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    let ready = s.caps.is_some() && s.busy == Busy::Idle;
    let feeder = crate::feeder_chosen(s);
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
            .disabled(!ready)
            .opacity(if ready { 1.0 } else { 0.5 })
    };
    let mut more = row().w_full().gap(8.0).child(
        Button::new("Open files")
            .variant(ButtonVariant::Ghost)
            .icon(&glyphs::FOLDER_OPEN)
            .shortcut("Ctrl+O")
            .help("Add image files as pages (they are never changed)")
            .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx))
            .build(k),
    );
    if crate::preview_pays(s) {
        // Only where it saves time (high resolutions, film): otherwise the scan itself is the
        // preview, cropped afterwards.
        more = more.child(col().grow(1.0)).child(
            Button::new("Preview")
                .shortcut("Ctrl+P")
                .help("A quick low-resolution scan to choose the area before a long scan (not added to the document)")
                .on_press(|s: &mut State| start_scan(s, true))
                .build(k)
                .opacity(if ready { 1.0 } else { 0.5 }),
        );
    }
    col().w_full().gap(8.0)
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden())
        .child(col().w_full().child(primary.w_full())).child(more)
}

/// Reserve the same field heights while device capabilities are pending.
fn placeholder(k: &Kit, name: &str, height: f32) -> El {
    row().w_full().h(sz(height)).center_y().px(10.0).radius(7.0)
        .fill(k.c.bg_deep).border(1.0, k.c.border_muted).a11y_hidden()
        .child(text(name.to_owned()).font(k.ty.text_small).color(k.c.text_muted))
}

/// Capture extent comes from the scanner or preview, never from a detected page edge.
pub(crate) fn scan_area(s: &State) -> Option<String> {
    use shinscan_devices::Source;
    let caps = s.caps.as_ref()?;
    let source = options::current_source(&s.panel, caps)?;
    if matches!(source.source, Source::Adf | Source::AdfDuplex) {
        return Some("Full sheet".into());
    }
    let (label, w, h) = match crate::crop::area_for(s, source.source) {
        Some(a) => ("Selected area", a.mm[2], a.mm[3]),
        None => (if source.source == Source::Film { "Film holder" } else { "Full flatbed" },
                 source.max_area_mm.0, source.max_area_mm.1),
    };
    let mm = |v: f32| (v * 10.0).round() / 10.0;
    Some(format!("{label} · {} × {} mm", mm(w), mm(h)))
}

/// Fade in a replacement once. Two forms crossfading in the same space
/// superimpose unrelated labels and look like flickering text.
pub(crate) fn reveal_form(form: El) -> El {
    form.transition(rune::Transition::opacity())
        .transition_motion(rune::Curve::tween(0.15, rune::Easing::EASE_OUT), rune::Anim::INSTANT)
}

fn area_readout(s: &State, k: &Kit) -> El {
    let area = text(scan_area(s).unwrap_or_default()).key("scan-area")
        .font(k.caption()).color(k.c.text_muted)
        .help("Area read by the scanner. Set the output paper size in Crop and rotate.");
    // Only the right edge changes when the sensor responds. The area label
    // keeps the line at its final height even before the first reading.
    let mut line = row().w_full().center_y().child(area).child(col().grow(1.0));
    if let Some(message) = s.feeder.label().filter(|_| crate::feeder_chosen(s)) {
        line = line.child(text(message).key("feeder-status").font(k.caption()).color(k.c.text_base)
            .live_region(rune::LiveRegion::Polite));
    }
    // The old ADF status must disappear on the same frame as the source changes.
    line.instant_changes()
}

pub(crate) fn scan_body(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    if s.caps.is_none() {
        return match s.busy {
            Busy::Discovering | Busy::Opening => col().w_full().gap(10.0)
                .child(placeholder(k, "Source", 28.0))
                .child(hint(k, "Checking scan area…"))
                .child(placeholder(k, "Color mode", 28.0))
                .child(placeholder(k, "Resolution", 28.0)),
            _ => hint(k, "Check the connection and refresh the scanner list, or open images and PDFs."),
        };
    }
    let ctl = |id: &str, seg: bool, layer: &mut Vec<El>| settings::control(p, LENS, id, seg, k, layer);
    crate::purposes::dialog(s, k, layer);
    let form = col().w_full().gap(10.0)
        .child(short_switch(s, k, options::SOURCE, "Source", layer))
        .child(area_readout(s, k));
    let source = p.choice_label(options::SOURCE).unwrap_or_default();
    let mut body = col().key(format!("source-{source}")).w_full().gap(10.0)
        .child(short_switch(s, k, options::MODE, "Color mode", layer))
        .child(ctl(options::RES, false, layer));
    if p.schema().index_of(options::BITS).is_some_and(|i| matches!(&p.schema().settings[i].kind, settings::Kind::Choice(n) if n.len() > 1)) {
        body = body.child(short_switch(s, k, options::BITS, "Bit depth", layer));
    }
    if crate::feeder_chosen(s) {
        body = body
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
    let size = s.caps.as_ref().and_then(|c| options::current_source(p, c).map(|sc| (c, sc))).map(|(caps, sc)| {
        let extent = crate::scan_request(s, caps)
            .and_then(|r| r.area_mm).map_or(sc.max_area_mm, |a| (a[2], a[3]));
        let (w, h) = shinscan_devices::pixels(extent, dpi);
        let mp = w as f32 * h as f32 / 1e6;
        let time = match crate::scan_estimate(s, mp) {
            Some(secs) if secs < 90.0 => format!(", about {:.0} s", secs.max(1.0)),
            Some(secs) => format!(", about {:.1} min", secs / 60.0),
            None => String::new(),
        };
        let mut t = format!("{w} × {h} px ({mp:.1} MP){time}.");
        if mp > 60.0 {
            t.push_str(&format!(" Needs about {:.1} GB of memory while editing.", mp * 8.0 * 2.0 / 1000.0));
        }
        t
    });
    let details = match size {
        Some(sz) => format!("{purpose} {sz}"),
        None => purpose.to_owned(),
    };
    if !s.own_purposes.is_empty() {
        let names = crate::purposes::names(s);
        let current = crate::purposes::current_name(s);
        body = body.child(label(k,"Saved capture settings")).child(Select::new("purpose", &names)
            .label("Saved capture settings").appearance(rune_kit::SelectAppearance::Field)
            .current(Some(&current)).fill().open(s.purpose_menu_open)
            .on_toggle(|s: &mut State| s.purpose_menu_open = !s.purpose_menu_open)
            .on_close(|s: &mut State| s.purpose_menu_open = false)
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| crate::purposes::choose(s, picked))
            .build(k, layer));
        if let Some(a) = crate::purposes::own_actions(s,k) {body=body.child(a);}
    }
    let save = Button::new("Save as preset…").variant(ButtonVariant::Ghost)
        .help("Reuse these scan settings later")
        .on_press(|s: &mut State| s.purpose_name = Some(rune::TextEdit::new("")))
        .build(k).key("save-scan-preset");
    form.child(reveal_form(body.child(hint(k, details)).child(row().child(save))))
}

/// A scanner choice as a switch with short names ("Flatbed", "ADF", "B&W"), so its segments
/// fit the popover; the full names are each segment's hover text. More than 4 choices: a list.
fn short_switch(s: &State, k: &Kit, id: &'static str, title: &str, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let names: Vec<String> = match p.schema().index_of(id).map(|i| &p.schema().settings[i].kind) {
        Some(settings::Kind::Choice(n)) => n.clone(),
        _ => Vec::new(),
    };
    let short = |n: &str| -> String {
        match n {
            "Film / transparency" => "Film".into(),
            "Black & white" => "B&W".into(),
            n if id == options::BITS => format!("{n}-bit"),
            n => n.into(),
        }
    };
    if names.len() > 4 || (id == options::SOURCE && names.len() > 2) {
        return settings::control(p, LENS, id, false, k, layer);
    }
    let shown: Vec<String> = names.iter().map(|n| short(n)).collect();
    let tips: Vec<_> = names.iter().zip(&shown).map(|(name, label)| match name.as_str() {
        "ADF" => Some("Automatic document feeder"),
        "ADF (2-sided)" => Some("Automatic document feeder, both sides"),
        "Flatbed" => Some("Place the original on the scanner glass"),
        _ if label != name => Some(name.as_str()),
        _ => None,
    }).collect();
    settings::segments(k, title, &shown, p.get::<usize>(id), &tips, move |s: &mut State, x| {
        // Re-clicking the current source must not reset dpi or restart its sensor.
        if s.panel.get::<usize>(id) != Some(x) {
            s.panel.set(id, settings::Value::Choice(x));
        }
    }).key(id)
}

/// Settings for page layout, text size, files and originals.
fn settings_menu(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let ctl = |id: &str, layer: &mut Vec<El>| settings::control(p, LENS, id, false, k, layer);
    let next = jobs::next_stem(std::path::Path::new(&p.get::<String>(options::FOLDER).unwrap_or_default()), &p.get::<String>(options::NAME).unwrap_or_default());
    let body = col()
        .w_full()
        .gap(12.0)
        .child(col().w_full().gap(6.0).child(label(k, "Pages position")).child(
            settings::segments(k, "Pages position", &["Bottom", "Left"], Some(usize::from(s.pages_left)), &[], |s: &mut State, i| {
                s.pages_left = i == 1;
                s.page_drag = None;
                s.reveal_page = true;
            })))
        .child(col().w_full().gap(6.0).child(label(k, "Text size")).child(text_size(s, k)).child(hint(k, "On top of the size set for the whole system.")))
        .child(col().w_full().gap(6.0).child(label(k, "Folder")).child(row().w_full().gap(8.0).items_end().child(col().grow(1.0).min_w(0.0).child(ctl(options::FOLDER, layer))).child(browse_folder(k))))
        .child(col().w_full().gap(6.0).child(label(k, "File name")).child(ctl(options::NAME, layer)))
        .child(hint(k, format!("Next: {next}")))
        .child(ctl(options::KEEP, layer))
        .child(hint(k, "Keep a lossless original of each page. Export saves a separate copy with your edits."));
    let trigger = IconButton::new(&icons::SETTINGS).label("Settings").help("Page layout, text size and files").on_press(|s: &mut State| s.settings_open = !s.settings_open).build(k);
    Popover::new("settings").width(sz(380.0)).trigger(trigger).title("Settings").open(s.settings_open).on_close(|s: &mut State| s.settings_open = false).child(rune_kit::popover::fit_scroll(body)).build(k, layer)
}

/// Light / Dark / System, as rune's `ColorScheme` (the title bar follows too).
fn text_size(s: &State, k: &Kit) -> El {
    let names: Vec<&str> = TEXT_SIZES.iter().map(|(n, _)| *n).collect();
    let i = TEXT_SIZES.iter().position(|(_, f)| (*f - s.text_size).abs() < 0.01);
    settings::segments(k, "Text size", &names, i, &[], |s: &mut State, i| s.text_size = TEXT_SIZES[i].1)
}

fn appearance(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    use rune::ColorScheme::*;
    let (name, icon) = match s.appearance {
        Dark => ("Dark", &icons::MOON),
        Light => ("Light", &icons::SUN),
        System => ("System", &icons::DISPLAY),
    };
    Select::new("appearance", &["System", "Light", "Dark"])
        .label("Appearance").current(Some(name)).icon(icon)
        .menu_width(sz(132.0)).placement(rune_kit::Placement::TopEnd)
        .open(s.theme_open)
        .on_toggle(|s: &mut State| s.theme_open = !s.theme_open)
        .on_close(|s: &mut State| s.theme_open = false)
        .on_choose(|s: &mut State, value: &str, tx: &mut Tx| {
            s.theme_open = false;
            s.appearance = match value { "Dark" => Dark, "Light" => Light, _ => System };
            tx.set_color_scheme(s.appearance);
        }).build(k, layer)
}

// ---------------------------------------------------------------------------------------------
// Canvas, tools and status bar
// ---------------------------------------------------------------------------------------------

fn toggle_before(s: &mut State) {
    crate::brush::end(s);
    s.before = !s.before;
    doc::refresh_image(s, false);
}

/// Tools for the canvas: move, the three samplers, before / after.
fn tool_rail(s: &State, k: &Kit, height: f32) -> El {
    // Eight buttons, eight gaps and a spacer. Tighten spacing before shrinking targets.
    let gap = ((height - 24.0 - 8.0 * sz(23.0)) / 10.0).clamp(2.0, 4.0);
    let side = ((height - 24.0 - 10.0 * gap) / 8.0).max(24.0).min(sz(23.0));
    let tool = |icon: &'static rune::Icon, name: &str, help: &str, on: bool, f: fn(&mut State)| {
        IconButton::new(icon).label(name.to_owned()).help(help.to_owned()).pressed(on).on_press(move |s: &mut State| f(s)).build(k).w(side).h(side).press_scale(0.93).motion(k.motion.control)
    };
    fn pick(s: &mut State, w: Sampler) {
        crate::crop::commit(s);
        s.brush = None;
        s.redact = None;
        s.sampler = if s.sampler == Some(w) { None } else { Some(w) };
    }
    // Follow the active tool. Before/after is independent of the editing tool.
    let active = match (s.brush.is_some(), s.redact.is_some(), s.crop_edit.is_some(), s.sampler) {
        (true, ..) => Some(1),
        (_, true, ..) => Some(2),
        (_, _, true, _) => Some(3),
        (_, _, _, Some(Sampler::White)) => Some(4),
        (_, _, _, Some(Sampler::Grey)) => Some(5),
        (_, _, _, Some(Sampler::Black)) => Some(6),
        (_, _, _, Some(Sampler::FilmBase)) => None,
        _ => Some(0),
    };
    let mut rail = col()
        .gap(gap)
        .padding(4.0)
        .center()
        .fill(k.c.bg_base)
        .radius(8.0)
        .role("toolbar")
        .label("Tools");
    if let Some(i) = active {
        let accent = rune::color::hex("#438fff").unwrap();
        rail = rail.child(rune::el().key("tool-indicator").absolute(4.0, 4.0 + i as f32 * (side + gap))
            .size(side, side).radius(6.0).fill(accent.alpha(0.14)).border(1.0, accent.alpha(0.7))
            .paint_order(1).motion(k.motion.control).inert().a11y_hidden());
    }
    rail.child(tool(&icons::HAND, "Move", "Drag to move around the page; scroll to zoom", s.sampler.is_none() && s.crop_edit.is_none() && s.brush.is_none() && s.redact.is_none(), |s| {
            crate::crop::commit(s);
            s.brush = None;
            s.redact = None;
            s.sampler = None;
        }))
        .child(tool(&icons::BRUSH, "Manual cleanup", "Open Clean up to heal or erase marks on a scanned page", s.brush.is_some(), crate::brush::toggle).disabled(!crate::brush::available(s)))
        .child(tool(&icons::REDACT, "Redact", "Black out an area (a number, a name, a signature): burned into exports, nothing of it is left", s.redact.is_some(), crate::redact::toggle))
        .child(if s.on_preview {
            tool(&icons::CROP, "Scan area", "Draw the part of the glass to scan: the next scan asks the scanner for that area only", s.crop_edit.is_some(), crate::crop::toggle)
        } else {
            tool(&icons::CROP, "Crop", "Crop the page by hand: drag the edges, Enter to keep. The page itself is never cut", s.crop_edit.is_some(), crate::crop::toggle)
        })
        .child(tool(&glyphs::EYEDROPPER, "White sampler", "Click paper: that colour becomes pure white", s.sampler == Some(Sampler::White), |s| pick(s, Sampler::White)))
        .child(tool(&glyphs::EYEDROPPER, "Grey sampler", "Click something neutral: its tint is removed", s.sampler == Some(Sampler::Grey), |s| pick(s, Sampler::Grey)))
        .child(tool(&glyphs::EYEDROPPER, "Black sampler", "Click text: that colour becomes pure black", s.sampler == Some(Sampler::Black), |s| pick(s, Sampler::Black)))
        .child(col().h(2.0 * gap))
        .child(tool(&icons::COMPARE, "Before and after", "Show the original page without adjustments (\\ when the page has focus)", s.before, toggle_before))
}

fn canvas(s: &State, k: &Kit, dark: bool, stage: f32, height: f32) -> El {
    let available = stage - sz(23.0) - 56.0;
    let grey = canvas_grey(dark);
    let empty = |title: &str, body: &str| {
        col()
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .fill(grey)
            .child(text(title.to_owned()).font(rune::TextStyle::new(sz(17.0), 620.0)).color(k.c.text_base).align(rune::Align::Center).wrap().w_full())
            .child(text(body.to_owned()).font(k.ty.text_small).color(k.c.text_base.mix(k.c.text_muted, 0.6)).align(rune::Align::Center).wrap().w_full())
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
            (Busy::Scanning { .. }, _, _) => empty("Waiting for the first image", "The page will appear here as it is read."),
            (Busy::WaitingForPaper, _, _) => empty("Load the ADF", "Place pages face up, first page on top. Scanning starts automatically."),
            (_, _, true) => empty("Preparing the page", "Applying your adjustments…"),
            (_, true, _) | (Busy::Discovering | Busy::Opening, _, _) =>
                empty("Start a document", "Scan a page or drop images and PDFs here."),
            _ => empty("No scanner available", "Connect a scanner or press Ctrl+O to open files."),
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
                if s.crop_edit.is_some() {
                    return crate::crop::drag(s, d);
                }
                if s.brush.is_some() {
                    return crate::brush::drag(s, d);
                }
                if s.redact.is_some() {
                    return crate::redact::drag(s, d);
                }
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
    if s.sampler.is_some() || s.crop_edit.is_some() || s.redact.is_some() {
        area = area.cursor(rune::Cursor::Crosshair);
    }
    if s.brush.is_some() {
        area = area.cursor(rune::Cursor::Crosshair).on_pointer_move_local(crate::brush::hover)
            .on_hover_change(|s: &mut State, inside, _| {
                if !inside { crate::brush::leave(s); }
            });
    }
    if let Some(o) = crate::brush::overlay(s) {
        area = area.child(o);
    }
    if let Some(o) = crate::redact::overlay(s) {
        area = area.child(o);
    }
    if let Some(b) = crate::redact::bar(s, k, available) {
        area = area.child(b);
    }
    if let Some(o) = crate::multi::overlay(s, k) {
        area = area.child(o);
    }
    if let Some(o) = crate::area_hint::overlay(s, k) {
        area = area.child(o);
    }
    if let Some(o) = crate::crop::overlay(s, k) {
        area = area.child(o);
    }
    if let Some(b) = crate::crop::bar(s, k, available) {
        area = area.child(b);
    }
    // The live and finished image use the same canvas bounds.
    let rail_width = sz(23.0) + 24.0;
    let rail = if s.image.is_some() && !matches!(s.busy, Busy::Scanning { .. }) {
        col().key("tools-scroll").w(rail_width).h_full().min_h(0.0).padding(8.0)
            .scroll(rune::ScrollSpec::default()).child(tool_rail(s, k, height))
    } else if matches!(s.busy, Busy::Scanning { .. }) {
        col().w(rail_width)
    } else { col() };
    row().w_full().grow(1.0).min_h(0.0).fill(grey).child(rail).child(col().grow(1.0).h_full().min_w(0.0).padding(16.0).child(area))
}

/// A panel edge the user drags to resize it (double-click: back to the default width).
/// `left`: the pages list, which grows as the edge moves right; else the recipe panel.
fn grip(k: &Kit, key: &'static str, label: &'static str, left: bool, shown_width: f32) -> El {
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
                Phase::Down => s.drag_w = shown_width,
                Phase::Move => *w = (s.drag_w + sign * d.dx).clamp(lo, hi).round(),
                _ => {}
            }
        })
}

fn status_bar(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32) -> El {
    let progress = match &s.busy {
        Busy::Scanning { fraction, .. } => Some(*fraction),
        Busy::Discovering | Busy::Opening | Busy::Saving => Some(None),
        Busy::Idle | Busy::WaitingForPaper => None,
    };
    let color = if s.error.is_some() { "#ef5555" } else if progress.is_some() { "#4895f5" }
        else if s.caps.is_some() || s.image.is_some() { "#15ab79" } else { "#888890" };
    let mut bar = row().key("status-bar").w_full().h(sz(35.0)).gap(10.0).px(14.0).center_y().fill(k.c.bg_base)
        .child(col().w(7.0).h(7.0).radius(4.0).fill(rune::color::hex(color).unwrap()).a11y_hidden())
        .child(row().grow(1.0).min_w(0.0).center_y().role("status")
            .child(text(s.status.clone()).font(k.ty.text_xsmall).color(k.c.text_base)
                .truncate().grow(1.0).min_w(0.0).help(s.status.clone()).live_region(LiveRegion::Polite)));
    if let Some(f) = progress.filter(|_| width >= sz(420.0) + 120.0) {
        let w = if width < sz(760.0) { 80.0 } else { 142.0 };
        let pct = f.map(|n| format!("{:.0}%", n * 100.0)).unwrap_or_default();
        bar = bar.child(col().w(w).child(Progress::new(f).build(k)))
            .child(text(pct).font(k.ty.text_xsmall_medium).color(k.c.text_base).w(sz(40.0)));
    }
    if let Some(path) = s.last_saved.clone().filter(|_| progress.is_none() && width >= sz(520.0)) {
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
    let mut zoom = row().w(sz(158.0)).gap(7.0).center_y().justify_end();
    if s.image.is_some() {
        let z = match (s.view.zoom, &s.image) {
            (z, _) if z > 0.0 => z,
            (_, Some(i)) if s.rect_px.0 > 0.0 => View::fit(s.live_size.unwrap_or(i.size()), s.rect_px).zoom,
            _ => 0.0,
        };
        let pct = if z > 0.0 { format!("{:.0}%", z * 100.0) } else { "–".into() };
        zoom = zoom
            .child(IconButton::new(&glyphs::MINUS).label("Zoom out").shortcut("Ctrl+-").on_press(|s: &mut State| zoom_by(s, 0.8)).build(k))
            .child(text(pct).font(k.ty.text_small).color(k.c.text_base).w(sz(44.0)).align(rune::Align::Center).label("Zoom"))
            .child(IconButton::new(&glyphs::PLUS).label("Zoom in").shortcut("Ctrl+=").on_press(|s: &mut State| zoom_by(s, 1.25)).build(k))
            .child(Button::new("Fit").variant(ButtonVariant::Ghost).shortcut("Ctrl+0").help("Fit the page in the window").on_press(|s: &mut State| s.view.zoom = 0.0).build(k));
    }
    // Reserve room for zoom before the first image so progress stays anchored.
    if s.image.is_some() || progress.is_some() {
        bar = bar.child(zoom);
    }
    bar = bar.child(col().w(1.0).h(sz(15.0)).fill(k.c.border_muted)).child(row().w(sz(104.0)).justify_end().child(appearance(s, k, layer)));
    col().w_full().child(col().w_full().h(1.0).fill(k.c.border_muted)).child(bar)
}

/// Minimum usable desktop client area, in logical points.
pub(crate) const MIN_WINDOW: (f32, f32) = (720.0, 500.0);

/// Budget widths from the current window, without writing temporary limits to preferences.
#[derive(Clone, Copy, Debug)]
struct Layout {
    recipe: f32,
    left: Option<f32>,
    stage: f32,
    short: bool,
}

impl Layout {
    fn new(width: f32, height: f32, scale: f32, recipe: f32, pages: Option<f32>) -> Self {
        let minimum = 254.0 * scale + 32.0;
        let canvas = (width * 0.36).clamp(290.0, 480.0);
        let budget = width - canvas - 5.0;
        let min_left = 150.0 * scale + 22.0;
        let left = pages.filter(|_| budget >= minimum + min_left + 5.0)
            .map(|w| w.clamp(min_left, (budget - minimum - 5.0).max(min_left)));
        let room = width - 5.0 - left.map_or(0.0, |w| w + 5.0);
        let recipe = recipe.clamp(minimum, (room - canvas).max(minimum));
        Self { recipe, left, stage: room - recipe, short: height < 360.0 + 175.0 * scale }
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;
    #[test]
    fn panelling_preserves_canvas_and_recovers_saved_widths() {
        for (_, text) in TEXT_SIZES {
            let scale = BASE_TEXT_SCALE * text;
            for pages in [None, Some(130.0), Some(460.0)] {
                for recipe in [270.0, 340.0, 560.0] {
                    let wide = Layout::new(1920.0, 1080.0, scale, recipe, pages);
                    for w in (720..=1920).chain((720..=1920).rev()) {
                        let l = Layout::new(w as f32, 500.0, scale, recipe, pages);
                        assert!(l.stage >= 289.9 && l.recipe >= 254.0 * scale + 32.0);
                        if let Some(left) = l.left { assert!(left >= 150.0 * scale + 22.0); }
                        let used = l.stage + l.recipe + 5.0 + l.left.map_or(0.0, |v| v + 5.0);
                        assert!((used - w as f32).abs() < 0.01);
                    }
                    assert_eq!(wide.left, pages.map(|w| w.max(150.0 * scale + 22.0)));
                    assert_eq!(wide.recipe, recipe.max(254.0 * scale + 32.0));
                }
            }
        }
    }
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    // For checks: what a system asking for reduced motion gets (rune follows the system's own).
    if std::env::var_os("SHINSCAN_REDUCED_MOTION").is_some_and(|v| v == "1") {
        cx.reduced_motion(true);
    }
    let dark = match (std::env::var("SHINSCAN_THEME").ok().as_deref(), s.appearance) {
        (Some(t), _) => t == "dark",
        (None, rune::ColorScheme::Dark) => true,
        (None, rune::ColorScheme::Light) => false,
        (None, rune::ColorScheme::System) => cx.system_dark(),
    };
    DARK.store(dark, Ordering::Relaxed);
    let own = std::env::var("SHINSCAN_TEXT_SIZE").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(s.text_size);
    let (width, height) = cx.window_size();
    // Only constrain combined OS + app magnification when the minimum controls would overflow.
    let scale = (BASE_TEXT_SCALE * cx.system_text_scale() * own).min(width / 470.0).min(height / 330.0);
    let layout = Layout::new(width, height, scale, s.recipe_w, s.pages_left.then_some(s.pages_w));
    SCALE.with(|s| s.set(scale));
    let k = kit(dark, cx.system_increased_contrast(), scale);
    let mut layer = Vec::new();
    let mut content = row().w_full().grow(1.0).min_h(0.0);
    let body_height = height - sz(56.0 + 35.0) - 1.0;
    if let Some(w) = layout.left {
        content = content.child(pages_panel(s, &k, layout.left, layout.stage, body_height))
            .child(grip(&k, "pages-grip", "Resize the pages list", true, w));
    }
    let strip = if layout.left.is_none() { 96.0 + sz(20.0) } else { 0.0 };
    let canvas_height = body_height - strip;
    let mut stage = col().grow(1.0).h_full().min_w(0.0).child(canvas(s, &k, dark, layout.stage, canvas_height));
    if layout.left.is_none() {
        stage = stage.child(pages_panel(s, &k, None, layout.stage, body_height));
    }
    let body = col().w_full().h_full().fill(k.c.page)
        .child(top_bar(s, &k, &mut layer, width, dark))
        .child(content.child(stage)
            .child(grip(&k, "recipe-grip", "Resize the settings panel", false, layout.recipe))
            .child(recipe_panel(s, &k, &mut layer, layout.recipe, layout.short || (s.panel_tab == workspace::SCAN && height < sz(500.0)))))
        .child(status_bar(s, &k, &mut layer, width))
        // Images and PDFs dropped anywhere on the window are added as pages.
        .on_drop_files(|s: &mut State, files: &[std::path::PathBuf], _: &mut Tx| {
            s.drop_over = false;
            doc::open_files(s, files);
        })
        .accepts_extensions(&doc::OPENABLE)
        .on_drop_hover(|s: &mut State, over: bool, _: &mut Tx| s.drop_over = over);
    if s.drop_over {
        layer.push(drop_hint(&k));
    }
    if let Some(t) = &s.toast {
        layer.push(toast(t, &k));
    }
    // Before an export, whichever tab is showing.
    crate::panels::size_gallery(s, &k, &mut layer, width, height);
    crate::identify::gallery(s, &k, &mut layer, width, height);
    crate::hidden::dialog(s, &k, &mut layer);
    root(body, layer)
}

/// The export toast, above the status bar on the right (a polite live region, like the status).
fn toast(t: &crate::Toast, k: &Kit) -> El {
    let glyph = if t.error { &glyphs::WARNING } else { &glyphs::CIRCLE_CHECK };
    let mut toast = rune_kit::Toast::new("export-toast", t.title.clone())
        .icon(k, glyph)
        .description(t.detail.clone())
        .width(sz(360.0))
        .on_hover_change(|s: &mut State, over: bool, _: &mut Tx| {
            if let Some(t) = &mut s.toast {
                t.hovered = over;
                if !over {
                    t.until = 0.0; // poll gives it a fresh few seconds
                }
            }
        })
        .on_close(|s: &mut State| s.toast = None);
    if let Some(path) = t.path.clone() {
        let reveal = path.clone();
        toast = toast
            .action(k, "Open", true, move |_: &mut State, tx: &mut Tx| {
                tx.open_path(&path).ok();
            })
            .action(k, "Show in folder", false, move |_: &mut State, tx: &mut Tx| {
                tx.reveal_path(&reveal).ok();
            });
    }
    rune_kit::ToastRegion::new().pin(None, None, Some(sz(16.0)), Some(sz(40.0))).toast(toast.build(k)).build(k)
}

/// Browse… beside the folder field: a native folder picker starting at the current folder.
fn browse_folder(k: &Kit) -> El {
    Button::new("Browse…")
        .icon(&glyphs::FOLDER_OPEN)
        .help("Choose the folder scans and exports go to")
        .on_press(|s: &mut State, tx: &mut Tx| {
            let current = s.panel.get::<String>(options::FOLDER).map(std::path::PathBuf::from).filter(|d| d.is_dir());
            let o = rune::FileDialogOptions { title: "Folder for scans".into(), directory: current, ..Default::default() };
            tx.open_folder(o, |s: &mut State, r, _: &mut Tx| match r {
                Ok(Some(dir)) => s.panel.set(options::FOLDER, settings::Value::Text(dir.display().to_string())),
                Ok(None) => {}
                Err(e) => s.status = format!("Couldn't open the folder picker: {e}"),
            });
        })
        .build(k)
}

/// Shown while files are dragged over the window: where they will go.
fn drop_hint(k: &Kit) -> El {
    col()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .padding(sz(24.0))
        .child(
            col()
                .w_full()
                .h_full()
                .center()
                .gap(8.0)
                .radius(12.0)
                .fill(k.c.page.alpha(0.82))
                .border(2.0, k.c.border_focus)
                .child(rune::icon(&icons::SCAN, k.text_size(32.0)).color(k.c.text_base))
                .child(text("Drop to add pages").font(k.ty.body_medium).color(k.c.text_base))
                .child(text("Images and PDFs are added after the last page.").font(k.ty.text_small).color(k.c.text_muted)),
        )
        .role("status")
        .label("Drop files to add them as pages")
}
