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
use rune_kit::{Button, ButtonVariant, Callout, IconButton, Kit, PaletteFocus, PaletteSeed, Popover, Progress, Select, glyphs, root};
use shinscan_devices::Device;
use shinscan_gpu as gw;
use shinscan_image::View;
use shinscan_settings as settings;

use crate::page_state::{ActiveModal, CanvasTool, CompareMode, OpenMenu, set_compare, set_tool, toggle_compare};
use crate::{Busy, LENS, State, device, doc, gpu, icons, jobs, options, select_device, sides, start_scan, workspace};

/// ShinScan's text is this much larger than the kit's defaults (which suit dense tools), before
/// the system's own text size (Windows Settings > Accessibility > Text size) multiplies it.
const BASE_TEXT_SCALE: f32 = 1.15;
/// The app's own text sizes (times the system's): Small, Normal, Large, Larger.
pub(crate) const TEXT_SIZES: [(&str, f32); 4] = [("Small", 0.9), ("Normal", 1.0), ("Large", 1.15), ("Larger", 1.3)];

/// Pure neutral monochrome palette (Vercel/shadcn style) cached per (dark, contrast, text scale).
/// Uses upstream Rune `Kit::from_palette_focus` with `PaletteFocus::Ink` and contrasting switch knobs.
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
    let hex = |c: &str| rune::color::hex(c).unwrap();
    let base = if dark {
        D.get_or_init(|| {
            let mut k = Kit::from_palette_focus(
                PaletteSeed { bg: hex("#09090b"), fg: hex("#fafafa"), accent: hex("#fafafa") },
                PaletteFocus::Ink,
            );
            k.c.knob_on = k.c.bg_base;
            k
        })
    } else {
        L.get_or_init(|| {
            let mut k = Kit::from_palette_focus(
                PaletteSeed { bg: hex("#ffffff"), fg: hex("#09090b"), accent: hex("#18181b") },
                PaletteFocus::Ink,
            );
            k.c.knob_on = k.c.bg_base;
            k
        })
    };
    let mut k = base.with_text_scale(scale);
    if contrast {
        k = k.increased_contrast();
    }
    CACHE.with(|c| c.borrow_mut().push((key, k.clone())));
    k
}

thread_local! {
    /// Text scale of the current frame: fixed panel widths grow with the text.
    static SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
    /// Device pixels per point of the current frame.
    static DISPLAY_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// A layout size in points, grown with the text scale.
pub(crate) fn sz(v: f32) -> f32 {
    v * SCALE.with(|s| s.get())
}

/// Neutral grey behind the image, so its colours are judged fairly (as in Camera Raw).
const CANVAS_DARK: f32 = 0.17;
const CANVAS_LIGHT: f32 = 0.78;

static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub(crate) fn canvas_grey(dark: bool) -> rune::Color {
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
    if !matches!(s.modal, ActiveModal::None) { return false; }
    let ctrl = e.mods.ctrl || e.mods.cmd;
    match (&e.key, ctrl) {
        (Key::Command('p'), true) | (Key::Text(_), true) if is_char(e, 'p') => start_scan(s, true),
        (Key::Enter, true) => start_scan(s, false),
        (Key::Command('e'), true) | (Key::Text(_), true) if is_char(e, 'e') => {
            if e.mods.shift { doc::export_selected(s, tx) } else { doc::export(s, tx) }
        }
        (Key::Command('s'), true) | (Key::Text(_), true) if is_char(e, 's') => {
            if e.mods.shift { doc::export_selected(s, tx) } else { doc::export(s, tx) }
        }
        (Key::Command('o'), true) | (Key::Text(_), true) if is_char(e, 'o') => doc::open_dialog(s, tx),
        (Key::Command('r'), true) | (Key::Text(_), true) if is_char(e, 'r') => doc::rotate(s, if e.mods.shift { -1 } else { 1 }),
        (Key::Command('d'), true) | (Key::Text(_), true) if is_char(e, 'd') => doc::duplicate_selected(s),
        (Key::PageUp, _) => step_page(s, -1),
        (Key::PageDown, _) => step_page(s, 1),
        (Key::Command('0'), true) | (Key::Text(_), true) if is_char(e, '0') => { s.view.zoom = 0.0; tx.instant(); }
        (Key::Command('1'), true) | (Key::Text(_), true) if is_char(e, '1') => { zoom_to(s, 1.0); tx.instant(); }
        (Key::Command('='), true) | (Key::Command('+'), true) => { zoom_by(s, 1.25); tx.instant(); }
        (Key::Text(_), true) if is_char(e, '=') || is_char(e, '+') => { zoom_by(s, 1.25); tx.instant(); }
        (Key::Command('-'), true) | (Key::Text(_), true) if is_char(e, '-') => { zoom_by(s, 0.8); tx.instant(); }
        (Key::Enter, false) if matches!(s.tool, CanvasTool::Crop(_)) => crate::crop::finish(s, true),
        (Key::Command('z'), true) | (Key::Text(_), true) if is_char(e, 'z') && matches!(s.tool, CanvasTool::Redact(_)) => return crate::redact::undo(s),
        (Key::Command('z'), true) | (Key::Text(_), true) if is_char(e, 'z') => return crate::brush::undo(s),
        (Key::Escape, _) if matches!(s.tool, CanvasTool::Crop(_)) => crate::crop::finish(s, false),
        (Key::Escape, _) if !matches!(s.tool, CanvasTool::Move) => set_tool(s, CanvasTool::Move),
        (Key::Escape, _) if s.compare != CompareMode::Off => set_compare(s, CompareMode::Off),
        (Key::Text(t), false) if matches!(s.tool, CanvasTool::Brush(_)) && t.as_str() == "[" => crate::brush::resize(s, 0.8),
        (Key::Text(t), false) if matches!(s.tool, CanvasTool::Brush(_)) && t.as_str() == "]" => crate::brush::resize(s, 1.25),
        (Key::Escape, _) if matches!(s.busy, Busy::Scanning { .. } | Busy::Saving) => s.cancel.store(true, Ordering::Relaxed),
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
    let i = match doc::selected_index(s) {
        Some(i) => (i as i32 + d).clamp(0, s.pages.len() as i32 - 1) as usize,
        None if d > 0 => 0,
        None => s.pages.len() - 1,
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

/// The icon redrawn for small sizes: the master's rim is under half a pixel wide there.
const LOGO_SVG: &[u8] = include_bytes!("../assets/shinscan-small.svg");

/// The logo `size` points wide, drawn from its SVG at exactly the display's pixels: scaling a
/// larger picture down breaks the thin rim into dashes.
pub(crate) fn logo(size: f32) -> El {
    thread_local! {
        static LOGO: std::cell::RefCell<Option<(u32, rune::Pixels)>> = const { std::cell::RefCell::new(None) };
    }
    let scale = DISPLAY_SCALE.with(|s| s.get());
    let px = ((size * scale).round() as u32).max(16);
    let pixels = LOGO.with(|l| {
        let mut l = l.borrow_mut();
        if l.as_ref().is_none_or(|(at, _)| *at != px) {
            let (w, h, rgba) = rune::svg_rgba_with_options(LOGO_SVG, &rune::SvgRasterOptions::new(px)).expect("ShinScan logo SVG");
            *l = Some((px, rune::Pixels::from_rgba(w, h, rgba)));
        }
        l.as_ref().unwrap().1.clone()
    });
    let side = px as f32 / scale;
    rune::el().pixels(&pixels).w(side).h(side)
}

/// The window's icon. Windows takes the matching size from the program's own icon.
pub(crate) fn set_icon() {
    #[cfg(icon_resource)]
    rune::set_app_icon_resource(1);
    #[cfg(not(icon_resource))]
    let _ = rune::set_app_icon(include_bytes!("../assets/shinscan-icon.png").to_vec());
}

pub(crate) fn select_workspace(s: &mut State, index: usize) {
    if index != workspace::CLEAN { crate::brush::end(s); }
    if crate::multi::reviewing(s) && index != workspace::IDENTIFY {
        s.multi_items = None;
        doc::refresh_image(s, true);
    }
    s.panel_tab = index;
}

/// Unified Export control (Secondary button hierarchy so it never competes with Primary Scan).
/// 0–1 page: exports directly on click. 2+ pages: opens one clean scope menu (All pages vs Current page).
pub(crate) fn export_button(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let multi = s.pages.len() > 1;
    let label = if multi { "Export ▾" } else { "Export" };
    let trigger = Button::new(label)
        .variant(ButtonVariant::Neutral)
        .icon(&icons::EXPORT)
        .shortcut("Ctrl+E")
        .help(if multi {
            "Export all pages as one document, or export just the selected page"
        } else {
            "Save the document as PDF, TIFF, PNG or JPEG"
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if s.pages.len() > 1 {
                s.menu = if s.menu == OpenMenu::Export { OpenMenu::None } else { OpenMenu::Export };
            } else {
                doc::export(s, tx);
            }
        })
        .build(k)
        .key("export")
        .h(sz(32.0))
        .radius(sz(8.0))
        .opacity(if s.pages.is_empty() { 0.45 } else { 1.0 });
    if !multi {
        return trigger;
    }
    let page_num = doc::selected_index(s).map(|i| i + 1);
    let body = col()
        .w_full()
        .gap(8.0)
        .child(
            Button::new(format!("Export all {} pages", s.pages.len()))
                .variant(ButtonVariant::Contrast)
                .icon(&icons::EXPORT)
                .shortcut("Ctrl+E")
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.menu = OpenMenu::None;
                    doc::export(s, tx);
                })
                .build(k)
                .w_full()
                .key("export-all-menu"),
        )
        .child(
            Button::new(match page_num {
                Some(n) => format!("Export page {n} only"),
                None => "Export current page only".into(),
            })
            .variant(ButtonVariant::Neutral)
            .icon(&icons::EXPORT)
            .shortcut("Ctrl+Shift+E")
            .disabled(page_num.is_none())
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.menu = OpenMenu::None;
                doc::export_selected(s, tx);
            })
            .build(k)
            .w_full()
            .key("export-page-menu"),
        )
        .child(hint(k, "Choose PDF, PNG, TIFF or JPEG in the next dialog."));
    Popover::new("export-menu")
        .width(sz(248.0))
        .trigger(trigger)
        .title("Export")
        .open(s.menu == OpenMenu::Export)
        .on_close(|s: &mut State| {
            if s.menu == OpenMenu::Export {
                s.menu = OpenMenu::None;
            }
        })
        .child(body)
        .build(k, layer)
}

/// The scanner choice and the search for scanners.
pub(crate) fn scanner_picker(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let names: Vec<String> = s.devices.iter().map(Device::name).collect();
    let picker = if names.is_empty() && matches!(s.busy, Busy::Discovering | Busy::Opening) {
        row()
            .key("scanner-loading")
            .w_full()
            .h(sz(30.0))
            .px(10.0)
            .gap(8.0)
            .center_y()
            .radius(7.0)
            .fill(k.c.bg_deep)
            .border(1.0, k.c.border_muted)
            .child(rune_kit::Loader::new().size(sz(13.0)).essential(true).build(k))
            .child(text(if s.busy == Busy::Opening { "Connecting…" } else { "Finding scanners…" }).font(k.ty.text_small).color(k.c.text_muted).truncate())
    } else if names.is_empty() {
        row().w_full().h(sz(30.0)).center_y().px(10.0).radius(7.0)
            .fill(k.c.bg_deep).border(1.0, k.c.border_muted)
            .child(text("No scanner found").font(k.ty.text_small).color(k.c.text_muted))
    } else {
        Select::new("device", &names)
            .label("Scanner").appearance(rune_kit::SelectAppearance::Field)
            .current(device(s).map(|d| d.name()).as_deref())
            .fill()
            .open(s.menu == OpenMenu::Device)
            .on_toggle(|s: &mut State| s.menu = if s.menu == OpenMenu::Device { OpenMenu::None } else { OpenMenu::Device })
            .on_close(|s: &mut State| if s.menu == OpenMenu::Device { s.menu = OpenMenu::None })
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                s.menu = OpenMenu::None;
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

/// Pulsing skeleton silhouette reserving exact capture control heights while connecting.
fn skeleton_bar(k: &Kit, height: f32) -> El {
    rune_kit::Skeleton::new().height(sz(height)).radius(7.0).build(k)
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
        .help("Area read by the scanner. Set the output paper size in Page layout.");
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
            Busy::Discovering | Busy::Opening => col().key("capture-skeleton").w_full().gap(10.0)
                .child(skeleton_bar(k, 30.0))
                .child(rune_kit::Skeleton::new().width(sz(130.0)).height(sz(11.0)).radius(4.0).build(k))
                .child(skeleton_bar(k, 30.0))
                .child(skeleton_bar(k, 30.0))
                .child(skeleton_bar(k, 30.0)),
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
            .current(Some(&current)).fill().open(s.menu == OpenMenu::Purpose)
            .on_toggle(|s: &mut State| s.menu = if s.menu == OpenMenu::Purpose { OpenMenu::None } else { OpenMenu::Purpose })
            .on_close(|s: &mut State| if s.menu == OpenMenu::Purpose { s.menu = OpenMenu::None })
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| crate::purposes::choose(s, picked))
            .build(k, layer));
        if let Some(a) = crate::purposes::own_actions(s,k) {body=body.child(a);}
    }
    let mut body = body.child(hint(k, details));
    if crate::preview_pays(s) {
        let ready = s.caps.is_some() && s.busy == Busy::Idle;
        body = body.child(row().w_full().child(
            Button::new("Preview")
                .variant(ButtonVariant::Ghost)
                .shortcut("Ctrl+P")
                .help("Quick low-resolution preview scan before a high-DPI or film scan")
                .disabled(!ready)
                .on_press(|s: &mut State| start_scan(s, true))
                .build(k),
        ));
    }
    form.child(reveal_form(body))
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

/// Unified app settings popover: Tools panel style,
/// Appearance, Text size, whole-app Default scan settings, and Export folder / originals.
pub(crate) fn settings_menu(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let ctl = |id: &str, layer: &mut Vec<El>| settings::control(p, LENS, id, false, k, layer);
    let next = jobs::next_stem(std::path::Path::new(&p.get::<String>(options::FOLDER).unwrap_or_default()), &p.get::<String>(options::NAME).unwrap_or_default());

    let inspector_row = settings::segments(
        k,
        "Tools panel",
        &["List", "Tabs", "Icon bar"],
        Some(match s.inspector_style {
            crate::layouts::InspectorStyle::Accordion => 0,
            crate::layouts::InspectorStyle::Tabs => 1,
            crate::layouts::InspectorStyle::Rail => 2,
        }),
        &[
            Some("Collapsible list of all editing sections"),
            Some("Compact tabs across the top of the right panel"),
            Some("Vertical icon rail along the far right edge"),
        ],
        |s: &mut State, i| {
            s.inspector_style = match i {
                1 => crate::layouts::InspectorStyle::Tabs,
                2 => crate::layouts::InspectorStyle::Rail,
                _ => crate::layouts::InspectorStyle::Accordion,
            };
            s.view.zoom = 0.0;
        },
    )
    .key("inspector-style-picker");

    let appearance_row = {
        use rune::ColorScheme::*;
        settings::segments(
            k,
            "Appearance",
            &["System", "Light", "Dark"],
            Some(match s.appearance {
                System => 0,
                Light => 1,
                Dark => 2,
            }),
            &[],
            |s: &mut State, i| {
                s.appearance = match i {
                    1 => Light,
                    2 => Dark,
                    _ => System,
                };
            },
        )
        .key("appearance-picker")
    };

    // Whole-app default scan recipe (covers Crop, Clean up, Light & color, and Page layout together).
    let current_page = doc::shown(s).map(|page| {
        let o = page.effective_opts();
        crate::prefs::DefaultRecipe::from_page(&o, &page.tone)
    });
    let saved_rec = s.default_recipe.as_ref();
    let matches_saved = current_page.as_ref().is_some_and(|cur| saved_rec == Some(cur));
    let mut defaults_row = row().w_full().gap(6.0).center_y().child(
        Button::new(if matches_saved { "Saved as default" } else { "Save current as default" })
            .control_size(rune_kit::ControlSize::Small)
            .variant(if matches_saved { ButtonVariant::Ghost } else { ButtonVariant::default() })
            .disabled(current_page.is_none() || matches_saved)
            .help("Save this page's Crop, Clean up, Light & color, and Page layout settings to app config for all future scans")
            .on_press(|s: &mut State| {
                if let Some(page) = doc::shown(s) {
                    let o = page.effective_opts();
                    s.default_recipe = Some(crate::prefs::DefaultRecipe::from_page(&o, &page.tone));
                }
            })
            .build(k)
            .key("save-default-recipe"),
    );
    if saved_rec.is_some() {
        defaults_row = defaults_row.child(
            Button::new("Reset")
                .control_size(rune_kit::ControlSize::Small)
                .variant(ButtonVariant::Ghost)
                .help("Clear saved default scan settings")
                .on_press(|s: &mut State| s.default_recipe = None)
                .build(k)
                .key("clear-default-recipe"),
        );
    }
    let defaults_hint = match saved_rec {
        Some(d) => format!("New scans start with: {}. App UI, scanner & export settings auto-save.", d.summary()),
        None => "App UI, view overlays, scanner & export settings auto-save. Save a page's settings here to make them the default for new scans.".into(),
    };

    let body = col()
        .w_full()
        .gap(12.0)
        .child(col().w_full().gap(6.0).child(label(k, "Tools panel")).child(inspector_row))
        .child(col().w_full().gap(6.0).child(label(k, "Appearance")).child(appearance_row))
        .child(col().w_full().gap(6.0).child(label(k, "Text size")).child(text_size(s, k)))
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden())
        .child(col().w_full().gap(6.0).child(label(k, "Default scan settings")).child(defaults_row).child(hint(k, defaults_hint)))
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden())
        .child(col().w_full().gap(6.0).child(label(k, "Folder")).child(row().w_full().gap(8.0).items_end().child(col().grow(1.0).min_w(0.0).child(ctl(options::FOLDER, layer))).child(browse_folder(k))))
        .child(col().w_full().gap(6.0).child(label(k, "File name")).child(ctl(options::NAME, layer)))
        .child(hint(k, format!("Next: {next}")))
        .child(ctl(options::KEEP, layer))
        .child(originals_settings_block(s, k, layer))
        .child(hint(k, "Keep a lossless original of each page in a dedicated folder. Originals contain unredacted scans; exports save separate copies with your edits."));
    let trigger = IconButton::new(&icons::SETTINGS).label("Settings").help("Layout, appearance, default scan settings and files").on_press(|s: &mut State| {
        s.menu = if s.menu == OpenMenu::Settings { OpenMenu::None } else { OpenMenu::Settings };
    }).build(k);
    Popover::new("settings").width(sz(390.0)).trigger(trigger).title("Settings").open(s.menu == OpenMenu::Settings).on_close(|s: &mut State| {
        if s.menu == OpenMenu::Settings { s.menu = OpenMenu::None; }
    }).child(rune_kit::popover::fit_scroll(body)).build(k, layer)
}

/// Text size scale switcher inside Settings.
fn text_size(s: &State, k: &Kit) -> El {
    let names: Vec<&str> = TEXT_SIZES.iter().map(|(n, _)| *n).collect();
    let i = TEXT_SIZES.iter().position(|(_, f)| (*f - s.text_size).abs() < 0.01);
    settings::segments(k, "Text size", &names, i, &[], |s: &mut State, i| s.text_size = TEXT_SIZES[i].1)
}

// ---------------------------------------------------------------------------------------------
// Canvas, tools and status bar
// ---------------------------------------------------------------------------------------------

/// Converts a rectangle in canvas-space pixels `[x0, y0, x1, y1]` to logical slot coordinates `[x, y, w, h]`.
fn canvas_rect(s: &State, [x0, y0, x1, y1]: [f32; 4]) -> Option<[f32; 4]> {
    if s.rect_px.0 <= 0.0 || s.rect_px.1 <= 0.0 || s.scale <= 0.0 {
        return None;
    }
    let extent = match s.active_embed_sheet() {
        Some(sh) => (sh.sheet_px.0.max(1.0) as u32, sh.sheet_px.1.max(1.0) as u32),
        None => s.live_size.or_else(|| s.image.as_ref().map(|i| i.size()))?,
    };
    let v = if s.view.zoom > 0.0 { s.view } else { View::fit(extent, s.rect_px) };
    if v.zoom <= 0.0 {
        return None;
    }
    let sx = |x: f32| ((x - v.center[0]) * v.zoom + s.rect_px.0 / 2.0) / s.scale;
    let sy = |y: f32| ((y - v.center[1]) * v.zoom + s.rect_px.1 / 2.0) / s.scale;
    let (l, t, r, b) = (sx(x0), sy(y0), sx(x1), sy(y1));
    Some([l, t, (r - l).max(0.0), (b - t).max(0.0)])
}

/// White paper sheet painted behind `IMAGE_SLOT` when Embed-on-sheet mode is active.
/// Clamped strictly to the logical canvas slot bounds `[0..sw, 0..sh]` so zooming in never
/// paints over adjacent panels or docks.
fn embed_backdrop(s: &State) -> Option<El> {
    if s.compare == CompareMode::Flip || s.rect_px.0 <= 0.0 || s.rect_px.1 <= 0.0 || s.scale <= 0.0 {
        return None;
    }
    let sh = s.active_embed_sheet()?;
    let [x, y, w, h] = canvas_rect(s, [0.0, 0.0, sh.sheet_px.0, sh.sheet_px.1])?;
    let (sw, sh_pt) = (s.rect_px.0 / s.scale, s.rect_px.1 / s.scale);
    let (x0, y0) = (x.clamp(0.0, sw), y.clamp(0.0, sh_pt));
    let (x1, y1) = ((x + w).clamp(0.0, sw), (y + h).clamp(0.0, sh_pt));
    let (cw, ch) = (x1 - x0, y1 - y0);
    if cw <= 0.5 || ch <= 0.5 {
        return None;
    }
    Some(
        rune::el()
            .key("embed-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .clip_x()
            .clip_y()
            .instant_changes()
            .inert()
            .a11y_hidden()
            .child(
                rune::el()
                    .key("embed-sheet")
                    .absolute(x0, y0)
                    .w(cw)
                    .h(ch)
                    .fill(rune::Color::WHITE)
                    .border(1.0, rune::Color::BLACK.alpha(0.22)),
            ),
    )
}

/// Dashed blue outline showing the detected document boundary on an uncropped flatbed scan,
/// with quick 1-click "Adjust" (opens Crop on the full glass) and "Crop" actions.
fn detected_bounds_overlay(s: &State, k: &Kit) -> Option<El> {
    if !s.show_detected
        || !matches!(s.panel_tab, workspace::IDENTIFY | workspace::CROP)
        || s.compare != CompareMode::Off
        || !matches!(s.tool, CanvasTool::Move)
        || s.live_size.is_some()
        || doc::on_preview(s)
        || s.embed_sheet.is_some()
    {
        return None;
    }
    let page = doc::shown(s)?;
    if page.req.source != shinscan_devices::Source::Flatbed
        || page.region.is_some()
        || page.effective_opts().crop
        || page.crop.is_some()
    {
        return None;
    }
    let r = page.detected_rect?;
    let img = s.image.as_ref()?;
    let (iw, ih) = (img.width as f32, img.height as f32);
    let [x, y, w, h] = canvas_rect(s, [r[0] * iw, r[1] * ih, r[2] * iw, r[3] * ih])?;
    if w < 12.0 || h < 12.0 {
        return None;
    }
    let dpi = page.dpi().max(1.0);
    let mw = (r[2] - r[0]) * iw * 25.4 / dpi;
    let mh = (r[3] - r[1]) * ih * 25.4 / dpi;
    let red = rune::color::hex("#ef4444").unwrap();
    let tag_title = match page.suggested_kind {
        Some(kind) => format!("{} · {mw:.0} × {mh:.0} mm", kind.title()),
        None => format!("Detected · {mw:.0} × {mh:.0} mm"),
    };
    let (a, b) = ([x, y], [x + w, y + h]);
    let paint = rune::canvas_with(move |_, _| {
        let mut sh = rune::Shape::new();
        let side = |mut sh: rune::Shape, p: [f32; 2], q: [f32; 2]| {
            let len = (q[0] - p[0]).hypot(q[1] - p[1]);
            let n = (len / 9.0).floor().max(1.0) as usize;
            for i in (0..n).step_by(2) {
                let (t0, t1) = (i as f32 / n as f32, ((i + 1) as f32 / n as f32).min(1.0));
                let at = |t: f32| [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t];
                sh = sh.line(at(t0), at(t1), 2.0, rune::LineCap::Butt, red);
            }
            sh
        };
        sh = side(sh, a, [b[0], a[1]]);
        sh = side(sh, [b[0], a[1]], b);
        sh = side(sh, b, [a[0], b[1]]);
        sh = side(sh, [a[0], b[1]], a);
        sh
    })
    .absolute(0.0, 0.0)
    .w_full()
    .h_full()
    .inert()
    .a11y_hidden();
    let chip = row()
        .key("detected-bounds-chip")
        .gap(4.0)
        .padding(4.0)
        .center_y()
        .radius(8.0)
        .fill(k.c.bg_base.alpha(0.94))
        .border(1.0, red.alpha(0.85))
        .child(
            text(tag_title)
                .font(k.ty.text_xsmall_medium)
                .color(k.c.text_base)
                .px(6.0),
        )
        .child(
            Button::new("Adjust")
                .control_size(rune_kit::ControlSize::Small)
                .variant(ButtonVariant::Ghost)
                .help("Open Crop on the full flatbed glass with handles on this detected boundary")
                .on_press(crate::crop::adjust_on_full_glass)
                .build(k)
                .key("detected-adjust"),
        )
        .child(
            Button::new("Crop")
                .control_size(rune_kit::ControlSize::Small)
                .variant(ButtonVariant::Submit)
                .help("Turn on Crop to page edges")
                .on_press(|s: &mut State| { crate::page_state::edit_page(s, crate::page_state::PageEdit::ToggleCrop); })
                .build(k)
                .key("detected-crop"),
        );
    let top = if y >= 40.0 { y - 36.0 } else { y + 8.0 };
    Some(
        rune::el()
            .key("detected-bounds-overlay")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .clip_x()
            .clip_y()
            .instant_changes()
            .child(paint)
            .child(chip.absolute(x.max(6.0), top)),
    )
}

/// Red outline showing the exact raster image bounds stored in the exported PDF.
/// Shown on all pages and workspaces while `Show image bounds` is enabled, and hidden
/// everywhere when disabled (or while an interactive canvas tool / compare mode is active).
fn bounds_overlay(s: &State, k: &Kit) -> Option<El> {
    if !s.show_bounds
        || s.compare != CompareMode::Off
        || !matches!(s.tool, CanvasTool::Move)
        || s.live_size.is_some()
    {
        return None;
    }
    let page = doc::shown(s)?;
    let img = s.image.as_ref()?;
    let dpi = page.dpi().max(1.0);
    let mm = |px: f32| px * 25.4 / dpi;
    let red = rune::color::hex("#ef4444").unwrap();
    let (rect_px, tag, sheet_tag) = if let Some(sh) = s.embed_sheet {
        let item_rect = [
            sh.offset_px.0,
            sh.offset_px.1,
            sh.offset_px.0 + sh.item_px.0,
            sh.offset_px.1 + sh.item_px.1,
        ];
        let tag = format!("PDF image · {:.0} × {:.0} mm", mm(sh.item_px.0), mm(sh.item_px.1));
        let sheet_name = options::PAPERS[options::paper_index(page.effective_opts().paper)];
        let sheet_rect = canvas_rect(s, [0.0, 0.0, sh.sheet_px.0, sh.sheet_px.1]);
        let stag = sheet_rect.map(|r| (r, format!("{sheet_name} sheet · {:.0} × {:.0} mm", mm(sh.sheet_px.0), mm(sh.sheet_px.1))));
        (item_rect, tag, stag)
    } else {
        let (w, h) = (img.width as f32, img.height as f32);
        let tag = if page.effective_opts().paper.is_some() {
            format!("Merged PDF image · {:.0} × {:.0} mm", mm(w), mm(h))
        } else {
            format!("PDF image · {:.0} × {:.0} mm", mm(w), mm(h))
        };
        ([0.0, 0.0, w, h], tag, None)
    };
    // Two items on one sheet are two images.
    let parts = sides::parts(page);
    let boxes: Vec<([f32; 4], String)> = if parts.is_empty() {
        vec![(rect_px, tag)]
    } else {
        let [l, t, r, b] = rect_px;
        let at = |f: shinscan_image::CropRect| [l + f[0] * (r - l), t + f[1] * (b - t), l + f[2] * (r - l), t + f[3] * (b - t)];
        parts
            .into_iter()
            .map(at)
            .enumerate()
            .map(|(n, q)| (q, format!("PDF image {} · {:.0} × {:.0} mm", n + 1, mm(q[2] - q[0]), mm(q[3] - q[1]))))
            .collect()
    };
    let (sw, sh_pt) = (s.rect_px.0 / s.scale, s.rect_px.1 / s.scale);
    let mut layer = rune::el()
        .key("pdf-bounds-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_x()
        .clip_y()
        .instant_changes()
        .inert()
        .a11y_hidden();
    if let Some(([sx, sy, _, _], label_text)) = sheet_tag {
        let sx = sx.clamp(6.0, (sw - 120.0).max(6.0));
        let ty = if sy >= 24.0 { sy - 22.0 } else { sy.max(0.0) + 6.0 };
        layer = layer.child(
            row()
                .absolute(sx, ty.clamp(4.0, (sh_pt - 24.0).max(4.0)))
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(k.c.bg_base.alpha(0.9))
                .border(1.0, k.c.border_base)
                .child(text(label_text).font(k.ty.text_xsmall_medium).color(k.c.text_muted)),
        );
    }
    let mut seen = false;
    for (n, (rect, tag)) in boxes.into_iter().enumerate() {
        let [x, y, w, h] = canvas_rect(s, rect)?;
        let (x0, y0) = (x.clamp(0.0, sw), y.clamp(0.0, sh_pt));
        let (x1, y1) = ((x + w).clamp(0.0, sw), (y + h).clamp(0.0, sh_pt));
        let (cw, ch) = (x1 - x0, y1 - y0);
        if cw <= 0.5 || ch <= 0.5 {
            continue;
        }
        seen = true;
        let tag_y = (if y0 >= 24.0 { y0 - 22.0 } else { y0 + 6.0 }).clamp(4.0, (sh_pt - 24.0).max(4.0));
        let tag_x = (if y0 >= 24.0 { x0 } else { x0 + 6.0 }).clamp(6.0, (sw - 120.0).max(6.0));
        layer = layer
            .child(rune::el().key(format!("pdf-bounds-stroke-{n}")).absolute(x0, y0).w(cw).h(ch).border(2.0, red))
            .child(
                row()
                    .key(format!("pdf-bounds-tag-{n}"))
                    .absolute(tag_x, tag_y)
                    .px(6.0)
                    .py(2.0)
                    .radius(4.0)
                    .fill(red.alpha(0.92))
                    .child(text(tag).font(k.ty.text_xsmall_medium).color(rune::Color::WHITE)),
            );
    }
    seen.then_some(layer)
}

fn canvas_badge(k: &Kit, label: &str, left: Option<f32>, right: Option<f32>) -> El {
    row()
        .pin(left, Some(12.0), right, None)
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(k.c.bg_base.alpha(0.86))
        .border(1.0, k.c.border_base)
        .inert()
        .a11y_hidden()
        .child(text(label.to_owned()).font(k.ty.text_xsmall_medium).color(k.c.text_base))
}

/// Floating A/B compare pill at the bottom of the canvas: Split | Side by side | Before | After | ×.
fn compare_bar(s: &State, k: &Kit) -> Option<El> {
    if s.compare == CompareMode::Off || s.image.is_none() {
        return None;
    }
    let active_fill = if k.dark { k.c.layer_02 } else { k.c.layer_01 };
    let btn = |mode: CompareMode, title: &'static str, key: &'static str, help: &'static str| {
        let on = s.compare == mode;
        row()
            .key(key)
            .px(8.0)
            .h(sz(26.0))
            .center()
            .radius(6.0)
            .fill(if on { active_fill } else { rune::Color::TRANSPARENT })
            .border(1.0, if on { k.c.border_strong } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { active_fill } else { k.c.hover })
            .focusable(true)
            .role("button")
            .checked(on)
            .label(title)
            .help(help)
            .on_press(move |s: &mut State| set_compare(s, mode))
            .child(text(title).font(k.ty.text_xsmall_medium).color(if on { k.c.text_base } else { k.c.text_muted }))
    };
    let bottom_pad = if s.inspector_style == crate::layouts::InspectorStyle::Rail { 60.0 } else { 14.0 };
    Some(
        row()
            .pin(None, None, None, Some(bottom_pad))
            .w_full()
            .justify_center()
            .child(
                row()
                    .key("compare-bar")
                    .gap(2.0)
                    .padding(4.0)
                    .center_y()
                    .radius(10.0)
                    .fill(k.c.bg_base.alpha(0.96))
                    .border(1.0, k.c.border_base)
                    .role("toolbar")
                    .label("Compare")
                    .child(btn(CompareMode::Split, "Split", "compare-split", "Drag the divider between before (left) and after (right)"))
                    .child(btn(CompareMode::SideBySide, "Side by side", "compare-side", "View before and after side by side"))
                    .child(btn(CompareMode::Flip, "Before", "compare-flip", "Show the untouched original scan"))
                    .child(btn(CompareMode::Edited, "After", "compare-after", "Show the edited result"))
                    .child(col().w(1.0).h(sz(16.0)).fill(k.c.border_muted).a11y_hidden())
                    .child(
                        IconButton::new(&glyphs::CLOSE)
                            .label("Close compare")
                            .shortcut("Esc")
                            .help("Exit compare mode (Esc)")
                            .on_press(|s: &mut State| set_compare(s, CompareMode::Off))
                            .build(k)
                            .key("compare-done"),
                    ),
            ),
    )
}

fn attach_canvas_input(el: El, s: &State) -> El {
    let mut area = el
        .role("img")
        .label(s.status.clone())
        .focusable(true)
        .on_key(|s: &mut State, e: &KeyEvent, tx: &mut Tx| {
            let step = 64.0 / s.view.zoom.max(1e-3);
            match &e.key {
                Key::Left => { s.view.center[0] -= step; tx.instant(); }
                Key::Right => { s.view.center[0] += step; tx.instant(); }
                Key::Up => { s.view.center[1] -= step; tx.instant(); }
                Key::Down => { s.view.center[1] += step; tx.instant(); }
                Key::Text(t) if t.as_str() == "\\" => toggle_compare(s),
                _ => return false,
            }
            true
        })
        .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| {
            match &s.tool {
                CanvasTool::Crop(_) => return crate::crop::drag(s, d),
                CanvasTool::Brush(_) => return crate::brush::drag(s, d),
                CanvasTool::Redact(_) => return crate::redact::drag(s, d),
                CanvasTool::Sample(_) => {
                    if d.phase == Phase::Down {
                        let p = [d.x * s.scale, d.y * s.scale];
                        crate::sample_at(s, s.view.to_image(p, s.rect_px));
                    }
                    return;
                }
                CanvasTool::Move => {}
            }
            match d.phase {
                Phase::Down if d.clicks == 2 => { s.view.zoom = 0.0; tx.instant(); }
                Phase::Down => s.drag_center = s.view.center,
                Phase::Move => {
                    s.view.center = [s.drag_center[0] - d.dx * s.scale / s.view.zoom, s.drag_center[1] - d.dy * s.scale / s.view.zoom];
                }
                _ => {}
            }
        })
        .on_wheel(|s: &mut State, e: WheelEvent, tx: &mut Tx| {
            let p = [e.x * s.scale, e.y * s.scale];
            s.view.zoom_at(p, s.rect_px, (e.dy * 0.004).exp());
            // Keep image-space overlays (white sheet, red PDF bounds, crop/tool overlays)
            // locked frame-for-frame to the GPU shader view with zero layout-spring lag.
            tx.instant();
            true
        });
    if !matches!(s.tool, CanvasTool::Move) {
        area = area.cursor(rune::Cursor::Crosshair);
    }
    if matches!(s.tool, CanvasTool::Brush(_)) {
        area = area.on_pointer_move_local(crate::brush::hover)
            .on_hover_change(|s: &mut State, inside, _| {
                if !inside { crate::brush::leave(s); }
            });
    }
    area
}

/// Horizontal toolbar of the same canvas tools (Move, Brush, Redact, Crop, Compare)
/// used by floating/top-bar layout prototypes.
pub(crate) fn tool_strip(s: &State, k: &Kit) -> El {
    let side = sz(26.0);
    let tool = |icon: &'static rune::Icon, name: &str, help: &str, on: bool, f: fn(&mut State)| {
        IconButton::new(icon)
            .label(name.to_owned())
            .help(help.to_owned())
            .pressed(on)
            .on_press(move |s: &mut State| f(s))
            .build(k)
            .w(side)
            .h(side)
    };
    row()
        .gap(4.0)
        .center_y()
        .role("toolbar")
        .label("Tools")
        .child(tool(&icons::HAND, "Move", "Drag to move around the page; scroll to zoom", matches!(s.tool, CanvasTool::Move), |s| {
            set_tool(s, CanvasTool::Move);
        }))
        .child(tool(&icons::BRUSH, "Manual cleanup", "Heal or erase marks on a scanned page", matches!(s.tool, CanvasTool::Brush(_)), crate::brush::toggle).disabled(!crate::brush::available(s)))
        .child(tool(&icons::REDACT, "Redact", "Black out sensitive areas", matches!(s.tool, CanvasTool::Redact(_)), crate::redact::toggle))
        .child(tool(&icons::CROP, "Crop", "Crop the page by hand", matches!(s.tool, CanvasTool::Crop(_)), crate::crop::toggle))
        .child(col().w(1.0).h(sz(16.0)).fill(k.c.border_muted).a11y_hidden())
        .child(tool(&icons::BOUNDS, "Show image bounds", "Toggle red outline showing exact raster image bounds stored in the exported PDF", s.show_bounds, |s| s.show_bounds = !s.show_bounds).key("tool-bounds"))
        .child(tool(&icons::COMPARE, "Before and after", "Compare original and edited (\\)", s.compare != CompareMode::Off, toggle_compare).key("tool-compare"))
}

/// Minimal centered loading state on the empty canvas while discovering/connecting to a scanner
/// or preparing a page.
fn loading_silhouette(k: &Kit, title: &str, subtitle: &str, show_open: bool) -> El {
    let badge = col()
        .key("loading-silhouette")
        .w(sz(48.0))
        .h(sz(48.0))
        .radius(12.0)
        .center()
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_base)
        .child(rune_kit::Loader::new().size(sz(20.0)).essential(true).build(k));

    let mut stack = col()
        .w_full()
        .grow(1.0)
        .center()
        .gap(14.0)
        .child(badge)
        .child(
            col()
                .items_center()
                .gap(5.0)
                .child(text(title.to_owned()).font(rune::TextStyle::new(sz(15.0), 600.0)).color(k.c.text_base))
                .child(text(subtitle.to_owned()).font(k.ty.text_small).color(k.c.text_muted).align(rune::Align::Center)),
        );
    if show_open {
        stack = stack.child(
            Button::new("Open files…")
                .control_size(rune_kit::ControlSize::Small)
                .variant(ButtonVariant::Neutral)
                .icon(&glyphs::FOLDER_OPEN)
                .shortcut("Ctrl+O")
                .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx))
                .build(k),
        );
    }
    stack
}

pub(crate) fn canvas_stage(s: &State, k: &Kit, dark: bool, stage: f32) -> El {
    let available = stage - 32.0;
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
            (Busy::Scanning { .. }, _, _) => loading_silhouette(k, "Scanning page…", "The image will stream in as the scanner reads it.", false),
            (Busy::WaitingForPaper, _, _) => empty("Load the ADF", "Place pages face up, first page on top. Scanning starts automatically."),
            (_, _, true) => loading_silhouette(k, "Preparing page…", "Applying your adjustments.", false),
            (Busy::Discovering, _, _) => loading_silhouette(k, "Looking for scanners…", "Drop images or PDFs anywhere to start right away.", true),
            (Busy::Opening, _, _) => loading_silhouette(k, "Connecting to scanner…", "Reading scanner capabilities.", true),
            (_, true, _) => empty("Ready to scan", "Press Scan (Ctrl+Enter) or drop images and PDFs here."),
            _ => empty("No scanner available", "Connect a scanner or press Ctrl+O to open files."),
        }
    } else if s.compare == CompareMode::SideBySide && s.live_size.is_none() {
        let left_pane = col()
            .key("compare-left")
            .w(0.0)
            .grow(1.0)
            .h_full()
            .clip_x()
            .clip_y()
            .child(gw::slot(s.gpu_ready, gpu::BEFORE_SLOT, "before", || col().center().child(text("Preparing original…"))).w_full().grow(1.0))
            .child(canvas_badge(k, "Original", Some(12.0), None));
        let mut right_pane = col()
            .key("compare-right")
            .w(0.0)
            .grow(1.0)
            .h_full()
            .clip_x()
            .clip_y();
        if let Some(bg) = embed_backdrop(s) {
            right_pane = right_pane.child(bg);
        }
        right_pane = right_pane
            .child(gw::slot(s.gpu_ready, gpu::IMAGE_SLOT, "image", || col().center().child(text("Preparing image…"))).w_full().grow(1.0))
            .child(canvas_badge(k, "Edited", None, Some(12.0)));
        let right_pane = attach_canvas_input(right_pane, s);
        col()
            .w_full()
            .grow(1.0)
            .child(row().w_full().grow(1.0).gap(8.0).child(left_pane).child(right_pane))
    } else {
        let mut stage_box = col().w_full().grow(1.0).clip_x().clip_y();
        if let Some(bg) = embed_backdrop(s) {
            stage_box = stage_box.child(bg);
        }
        stage_box = stage_box.child(
            gw::slot(s.gpu_ready, gpu::IMAGE_SLOT, "image", || col().center().child(text("Preparing image…")))
                .w_full()
                .grow(1.0),
        );
        if s.compare == CompareMode::Split && s.live_size.is_none() {
            let slot_w = if s.rect_px.0 > 0.0 && s.scale > 0.0 { s.rect_px.0 / s.scale } else { available.max(100.0) };
            let split_x = (slot_w * s.compare_split).clamp(16.0, (slot_w - 16.0).max(16.0));
            let before_clip = gw::slot(s.gpu_ready, gpu::BEFORE_SLOT, "before", || col().fill(grey))
                .pin(Some(0.0), Some(0.0), None, Some(0.0))
                .w(split_x)
                .inert();
            let divider = col()
                .key("compare-divider")
                .absolute(split_x - 10.0, 0.0)
                .w(20.0)
                .h_full()
                .center()
                .cursor(rune::Cursor::ResizeColumn)
                .role("slider")
                .label("Compare split divider")
                .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| {
                    match d.phase {
                        Phase::Down => d.data = s.compare_split,
                        Phase::Move => {
                            let w = if s.rect_px.0 > 0.0 && s.scale > 0.0 { s.rect_px.0 / s.scale } else { 1.0 };
                            s.compare_split = (d.data + d.dx / w.max(1.0)).clamp(0.05, 0.95);
                        }
                        _ => {}
                    }
                })
                .child(col().w(2.0).h_full().fill(rune::Color::WHITE.alpha(0.95)).border(0.5, rune::Color::BLACK.alpha(0.35)).inert().a11y_hidden())
                .child(
                    col()
                        .absolute(2.0, (if s.rect_px.1 > 0.0 && s.scale > 0.0 { s.rect_px.1 / s.scale * 0.5 } else { 160.0 }) - 14.0)
                        .w(16.0)
                        .h(28.0)
                        .radius(8.0)
                        .fill(k.c.bg_contrast)
                        .border(1.5, k.c.bg_base)
                        .inert()
                        .a11y_hidden(),
                );
            stage_box = stage_box
                .child(before_clip)
                .child(divider)
                .child(canvas_badge(k, "Original", Some(12.0), None))
                .child(canvas_badge(k, "Edited", None, Some(12.0)));
        } else if s.compare == CompareMode::Flip {
            stage_box = stage_box.child(canvas_badge(k, "Original", Some(12.0), None));
        } else if s.compare == CompareMode::Edited {
            stage_box = stage_box.child(canvas_badge(k, "Edited", None, Some(12.0)));
        }
        attach_canvas_input(stage_box, s)
    };
    if let Some(o) = detected_bounds_overlay(s, k) {
        area = area.child(o);
    }
    if let Some(o) = bounds_overlay(s, k) {
        area = area.child(o);
    }
    if let Some(b) = compare_bar(s, k) {
        area = area.child(b);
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
    row()
        .key("canvas-stage")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(grey)
        .child(col().key("canvas-slot").grow(1.0).h_full().min_w(0.0).padding(16.0).instant_changes().child(area))
}

/// Inspector resize grip (double-click resets to the default width).
pub(crate) fn grip(k: &Kit, key: &'static str, label: &'static str, shown_width: f32) -> El {
    use crate::{RECIPE_W, RECIPE_W_RANGE};
    rune::el::el()
        .key(key)
        .w(5.0)
        .h_full()
        .fill(k.c.bg_base)
        .cursor(rune::Cursor::ResizeColumn)
        .label(label)
        .help(format!("{label}: drag, or double-click for the default width"))
        .on_drag(move |s: &mut State, d: &mut Drag, _: &mut Tx| match d.phase {
            Phase::Down if d.clicks == 2 => s.recipe_w = RECIPE_W,
            Phase::Down => s.drag_w = shown_width,
            Phase::Move => s.recipe_w = (s.drag_w - d.dx).clamp(RECIPE_W_RANGE.0, RECIPE_W_RANGE.1).round(),
            _ => {}
        })
}

pub(crate) fn status_bar(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32) -> El {
    let progress = match &s.busy {
        Busy::Scanning { fraction, .. } => Some(*fraction),
        Busy::Discovering | Busy::Opening | Busy::Saving => Some(None),
        Busy::Idle | Busy::WaitingForPaper => None,
    };
    let color = if s.error.is_some() { "#ef4444" } else if progress.is_some() { "#a1a1aa" }
        else if s.caps.is_some() || s.image.is_some() { "#10b981" } else { "#71717a" };
    let tip = if s.status_detail.is_empty() { s.status.clone() } else { s.status_detail.clone() };
    let mut bar = row().key("status-bar").w_full().h(sz(34.0)).gap(8.0).px(10.0).center_y().fill(k.c.bg_base)
        .child(settings_menu(s, k, layer))
        .child(col().w(1.0).h(sz(14.0)).fill(k.c.border_muted).a11y_hidden())
        .child(col().w(7.0).h(7.0).radius(4.0).fill(rune::color::hex(color).unwrap()).a11y_hidden())
        .child(row().grow(1.0).min_w(0.0).center_y().role("status")
            .child(text(s.status.clone()).font(k.ty.text_xsmall).color(k.c.text_base)
                .truncate().grow(1.0).min_w(0.0).help(tip).live_region(LiveRegion::Polite)));
    if let Some(f) = progress.filter(|_| width >= sz(420.0) + 120.0) {
        let w = if width < sz(760.0) { 80.0 } else { 142.0 };
        let pct = f.map(|n| format!("{:.0}%", n * 100.0)).unwrap_or_default();
        bar = bar.child(col().key("status-progress").w(w).child(Progress::new(f).build(k)))
            .child(text(pct).key("status-progress-pct").font(k.ty.text_xsmall_medium).color(k.c.text_base).w(sz(40.0)));
    }
    let mut zoom = row().key("status-zoom").w(sz(158.0)).gap(7.0).center_y().justify_end();
    if s.image.is_some() {
        let z = match (s.view.zoom, &s.image) {
            (z, _) if z > 0.0 => z,
            (_, Some(i)) if s.rect_px.0 > 0.0 => {
                let extent = s.active_embed_sheet().map_or_else(
                    || s.live_size.unwrap_or(i.size()),
                    |sh| (sh.sheet_px.0.max(1.0) as u32, sh.sheet_px.1.max(1.0) as u32),
                );
                View::fit(extent, s.rect_px).zoom
            }
            _ => 0.0,
        };
        let pct = if z > 0.0 { format!("{:.0}%", z * 100.0) } else { "–".into() };
        zoom = zoom
            .child(IconButton::new(&glyphs::MINUS).label("Zoom out").shortcut("Ctrl+-").on_press(|s: &mut State, tx: &mut Tx| { zoom_by(s, 0.8); tx.instant(); }).build(k).key("zoom-out"))
            .child(text(pct).font(k.ty.text_small).color(k.c.text_base).w(sz(44.0)).align(rune::Align::Center).label("Zoom"))
            .child(IconButton::new(&glyphs::PLUS).label("Zoom in").shortcut("Ctrl+=").on_press(|s: &mut State, tx: &mut Tx| { zoom_by(s, 1.25); tx.instant(); }).build(k).key("zoom-in"))
            .child(Button::new("Fit").variant(ButtonVariant::Ghost).shortcut("Ctrl+0").help("Fit the page in the window").on_press(|s: &mut State, tx: &mut Tx| { s.view.zoom = 0.0; tx.instant(); }).build(k));
    }
    if s.image.is_some() || progress.is_some() {
        bar = bar.child(zoom);
    }
    col().w_full().child(col().w_full().h(1.0).fill(k.c.border_muted)).child(bar)
}

/// Minimum usable desktop client area, in logical points.
pub(crate) const MIN_WINDOW: (f32, f32) = (720.0, 500.0);

/// Budget inspector width from the current window without mutating saved preferences.
fn layout_budget(width: f32, height: f32, scale: f32, recipe: f32) -> (f32, bool) {
    let minimum = 254.0 * scale + 32.0;
    let canvas = (width * 0.36).clamp(290.0, 480.0);
    let room = width - 5.0;
    (recipe.clamp(minimum, (room - canvas).max(minimum)), height < 360.0 + 175.0 * scale)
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
    let (recipe_w, short) = layout_budget(width, height, scale, s.recipe_w);
    SCALE.with(|s| s.set(scale));
    DISPLAY_SCALE.with(|s| s.set(cx.env().scale));
    let k = kit(dark, cx.system_increased_contrast(), scale);
    let mut layer = Vec::new();
    let body = crate::layouts::build(s, &k, &mut layer, width, height, dark, recipe_w, short)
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
    crate::export_ui::dialog(s, &k, &mut layer);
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

/// Dedicated Originals folder configuration, resolved path, Reveal action, and live verification summary.
fn originals_settings_block(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let resolved = options::resolved_originals_folder(p);
    let reveal_path = resolved.clone();
    let mut verified = 0usize;
    let mut queued = 0usize;
    let mut failed = 0usize;
    let mut total_bytes = 0u64;
    for st in s.original_saves.values() {
        match st {
            crate::OriginalSaveState::Verified(r) => {
                verified += 1;
                total_bytes += r.bytes;
            }
            crate::OriginalSaveState::Queued => queued += 1,
            crate::OriginalSaveState::Failed(_) => failed += 1,
            crate::OriginalSaveState::Disabled => {}
        }
    }
    let status = if verified + queued + failed == 0 {
        format!("Originals path: {}", crate::short_path(&resolved))
    } else {
        let mb = total_bytes as f64 / (1024.0 * 1024.0);
        let mut parts = vec![format!("{verified} verified ({mb:.1} MB)")];
        if queued > 0 {
            parts.push(format!("{queued} saving"));
        }
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        format!("{} · {}", crate::short_path(&resolved), parts.join(" · "))
    };
    let browse_orig = Button::new("Browse…")
        .icon(&glyphs::FOLDER_OPEN)
        .help("Choose a separate folder for lossless scan originals")
        .on_press(|s: &mut State, tx: &mut Tx| {
            let current = options::resolved_originals_folder(&s.panel);
            let dir = current.is_dir().then_some(current);
            let o = rune::FileDialogOptions { title: "Originals folder".into(), directory: dir, ..Default::default() };
            tx.open_folder(o, |s: &mut State, r, _: &mut Tx| match r {
                Ok(Some(dir)) => s.panel.set(options::ORIGINALS_FOLDER, settings::Value::Text(dir.display().to_string())),
                Ok(None) => {}
                Err(e) => s.status = format!("Couldn't open the folder picker: {e}"),
            });
        })
        .build(k);
    let reveal_btn = Button::new("Reveal originals")
        .control_size(rune_kit::ControlSize::Small)
        .variant(ButtonVariant::Ghost)
        .disabled(!reveal_path.exists())
        .on_press(move |_: &mut State, tx: &mut Tx| {
            let _ = tx.reveal_path(&reveal_path);
        })
        .build(k)
        .key("reveal-originals");
    let mut blk = col()
        .w_full()
        .gap(6.0)
        .child(label(k, "Originals folder"))
        .child(row().w_full().gap(8.0).items_end().child(col().grow(1.0).min_w(0.0).child(settings::control(p, LENS, options::ORIGINALS_FOLDER, false, k, layer))).child(browse_orig))
        .child(row().w_full().center_y().gap(6.0).child(col().grow(1.0).min_w(0.0).child(hint(k, status))).child(reveal_btn));
    if failed > 0 {
        blk = blk.child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    Button::new(format!("Retry failed ({failed})"))
                        .control_size(rune_kit::ControlSize::Small)
                        .variant(ButtonVariant::Contrast)
                        .help("Retry writing failed original files to the current Originals folder")
                        .on_press(|s: &mut State| {
                            crate::retry_failed_originals(s, None);
                        })
                        .build(k)
                        .key("retry-originals"),
                )
                .child(
                    Button::new("Save elsewhere…")
                        .control_size(rune_kit::ControlSize::Small)
                        .variant(ButtonVariant::Neutral)
                        .help("Choose another folder to save the failed original files")
                        .on_press(|_s: &mut State, tx: &mut Tx| {
                            let o = rune::FileDialogOptions { title: "Save failed originals in…".into(), ..Default::default() };
                            tx.open_folder(o, |s: &mut State, r, _: &mut Tx| match r {
                                Ok(Some(dir)) => crate::retry_failed_originals(s, Some(dir)),
                                Ok(None) => {}
                                Err(e) => s.status = format!("Couldn't open the folder picker: {e}"),
                            });
                        })
                        .build(k)
                        .key("save-originals-elsewhere"),
                ),
        );
    }
    if !s.skipped_blanks.is_empty() {
        blk = blk.child(
            Button::new(format!("Restore skipped blank page ({})", s.skipped_blanks.len()))
                .control_size(rune_kit::ControlSize::Small)
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut State| {
                    crate::restore_last_blank(s);
                })
                .build(k)
                .key("restore-blank-page"),
        );
    }
    blk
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
