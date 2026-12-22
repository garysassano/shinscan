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
use rune_kit::{Button, ButtonVariant, Callout, IconButton, Kit, PaletteFocus, PaletteSeed, Progress, glyphs, root};
use shinscan_gpu as gw;
use shinscan_image::View;

use crate::chrome::{self, Style, button, px};
use crate::page_state::{ActiveModal, CanvasTool, CompareMode, set_compare, set_tool, toggle_compare};
use crate::{Busy, State, doc, gpu, icons, options, sides, start_scan, workspace};

/// The kit's controls are drawn for 13-point text and ShinScan's for 14, before the system's own
/// text size (Windows Settings > Accessibility > Text size) multiplies it.
pub(crate) const BASE_TEXT_SCALE: f32 = 14.0 / 13.0;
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
    k.metrics.dialog = Some(rune_kit::DialogMetrics { radius: 16.0, ..rune_kit::DialogMetrics::kit(&k) });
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
    // Enter does what the dialog is for, unless a control in it has used the key.
    if matches!(e.key, Key::Enter) && !(e.mods.ctrl || e.mods.alt) {
        match s.modal {
            ActiveModal::ExportDialog => { crate::export_ui::proceed(s); return true; }
            ActiveModal::ExportHidden(_) => { crate::hidden::go(s); return true; }
            ActiveModal::Earlier => { crate::earlier::go(s); return true; }
            _ => {}
        }
    }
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
        (Key::Command('o'), true) | (Key::Text(_), true) if is_char(e, 'o') => {
            if e.mods.shift { crate::earlier::show(s) } else { doc::open_dialog(s, tx) }
        }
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

/// Fade in a replacement once. Two forms crossfading in the same space
/// superimpose unrelated labels and look like flickering text.
pub(crate) fn reveal_form(form: El) -> El {
    form.transition(rune::Transition::opacity())
        .transition_motion(rune::Curve::tween(0.15, rune::Easing::EASE_OUT), rune::Anim::INSTANT)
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
    // In a narrow canvas the buttons say enough; the outline shows what they are about.
    let room = s.rect_px.0 / s.scale - 12.0;
    let named = px(150.0 + 7.2 * tag_title.chars().count() as f32) <= room;
    let act = |b: Button, style: Style| button(k, b, style, 28.0, 10.0);
    let chip = row()
        .key("detected-bounds-chip")
        .gap(4.0)
        .padding(4.0)
        .center_y()
        .radius(8.0)
        .fill(k.c.bg_base.alpha(0.94))
        .border(1.0, red.alpha(0.85))
        .children(named.then(|| text(tag_title).font(crate::chrome::font(12.0, 500.0)).color(k.c.text_base).px(6.0)))
        .child(
            act(Button::new("Adjust")
                .help("Open Crop on the full flatbed glass with handles on this detected boundary")
                .on_press(crate::crop::adjust_on_full_glass), Style::Quiet)
                .key("detected-adjust"),
        )
        .child(
            act(Button::new("Crop")
                .help("Turn on Crop to page edges")
                .on_press(|s: &mut State| { crate::page_state::edit_page(s, crate::page_state::PageEdit::ToggleCrop); }), Style::Primary)
                .key("detected-crop"),
        );
    // Above the page when there is room, and never under the image outline's own label.
    let outlined = s.show_bounds;
    let top = if y >= 40.0 && !outlined { y - 36.0 } else { y + if outlined { 32.0 } else { 8.0 } };
    let left = (x + if outlined { 6.0 } else { 0.0 }).min(room - px(260.0)).max(6.0);
    Some(
        rune::el()
            .key("detected-bounds-overlay")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .clip_x()
            .clip_y()
            .instant_changes()
            .child(paint)
            .child(chip.absolute(left, top)),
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
    let l = chrome::look(k);
    let btn = |mode: CompareMode, title: &'static str, key: &'static str, help: &'static str| {
        let on = s.compare == mode;
        row()
            .key(key)
            .px(px(10.0))
            .h(px(28.0))
            .center()
            .radius(px(7.0))
            .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { l.selected } else { l.raised })
            .focusable(true)
            .role("button")
            .checked(on)
            .label(title)
            .help(help)
            .on_press(move |s: &mut State| set_compare(s, mode))
            .child(text(title).font(chrome::font(12.0, 500.0)).color(if on { k.c.text_base } else { k.c.text_muted }))
    };
    Some(
        row()
            .pin(None, None, None, Some(8.0))
            .w_full()
            .justify_center()
            .child(chrome::floating(
                row()
                    .key("compare-bar")
                    .gap(px(2.0))
                    .padding(px(4.0))
                    .center_y()
                    .radius(px(11.0))
                    .fill(k.c.bg_base)
                    .border(1.0, l.edge_strong)
                    .role("toolbar")
                    .label("Compare")
                    .child(btn(CompareMode::Split, "Split", "compare-split", "Drag the divider between before (left) and after (right)"))
                    .child(btn(CompareMode::SideBySide, "Side by side", "compare-side", "View before and after side by side"))
                    .child(btn(CompareMode::Flip, "Before", "compare-flip", "Show the untouched original scan"))
                    .child(btn(CompareMode::Edited, "After", "compare-after", "Show the edited result"))
                    .child(col().w(1.0).h(px(16.0)).fill(l.edge).a11y_hidden())
                    .child(
                        IconButton::new(&glyphs::CLOSE)
                            .label("Close compare")
                            .shortcut("Esc")
                            .help("Exit compare mode (Esc)")
                            .on_press(|s: &mut State| set_compare(s, CompareMode::Off))
                            .build(k)
                            .key("compare-done"),
                    ),
            )),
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

/// The page's tools and its zoom, floating over the bottom of the canvas in every style.
/// `room` is the canvas width: the names go first, then what the keyboard and the wheel also do.
pub(crate) fn tool_bar(s: &State, k: &Kit, room: f32) -> Option<El> {
    if s.image.is_none() || s.error.is_some() {
        return None;
    }
    let l = chrome::look(k);
    let (named, tiny) = (room >= px(690.0), room < px(440.0));
    // Eight buttons, the rule and the padding always fit.
    let side = if tiny { ((room / px(1.0) - 16.0) / 8.0).clamp(20.0, 28.0) } else { 36.0 };
    let tool = |icon: &'static rune::Icon, name: &'static str, help: &'static str, keys: &'static str, on: bool, key: &'static str, f: fn(&mut State)| {
        let mut b = Button::new(name).icon(icon).help(help).pressed(on).on_press(move |s: &mut State| f(s));
        if !keys.is_empty() {
            b = b.shortcut(keys);
        }
        let ink = if on { k.c.text_base } else { l.soft };
        let skin = rune_kit::ButtonSkin::for_variant(k, ButtonVariant::Ghost)
            .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
            .hover(if on { l.selected } else { l.raised })
            .ink(ink).icon(ink);
        if named {
            b.skin(skin).build(k).h(px(36.0)).px(px(12.0)).radius(px(8.0)).key(key)
        } else {
            chrome::icon_button(k, icon, name, side, side).help(help).pressed(on).on_press(move |s: &mut State| f(s)).build(k)
                .fill(if on { l.selected } else { rune::Color::TRANSPARENT }).radius(px(8.0)).key(key)
        }
    };
    let icon = |icon: &'static rune::Icon, name: &'static str, help: &'static str, on: bool, key: &'static str, f: fn(&mut State)| {
        chrome::icon_button(k, icon, name, side, side).help(help).pressed(on).on_press(move |s: &mut State| f(s)).build(k)
            .fill(if on { l.selected } else { rune::Color::TRANSPARENT }).radius(px(8.0)).key(key)
    };
    let zoom = |glyph: &'static rune::Icon, name: &'static str, keys: &'static str, by: f32, key: &'static str| {
        chrome::icon_button(k, glyph, name, side - 4.0, side).shortcut(keys)
            .on_press(move |s: &mut State, tx: &mut Tx| { zoom_by(s, by); tx.instant(); }).build(k).radius(px(8.0)).key(key)
    };
    let rule = || col().w(1.0).h(px(20.0)).mx(px(if tiny { 1.0 } else { 5.0 })).fill(l.edge).a11y_hidden();
    let brush = crate::brush::available(s) || matches!(s.tool, CanvasTool::Brush(_));
    let mut bar = row()
        .key("canvas-tools")
        .h(px(if tiny { 40.0 } else { 48.0 }))
        .px(px(if tiny { 4.0 } else { 6.0 }))
        .gap(px(if tiny { 0.0 } else { 2.0 }))
        .center_y()
        .radius(px(13.0))
        .fill(k.c.bg_base)
        .border(1.0, l.edge_strong)
        .role("toolbar")
        .label("Tools")
        .child(tool(&icons::HAND, "Move", "Drag to move around the page, scroll to zoom", "", matches!(s.tool, CanvasTool::Move), "tool-move", |s| set_tool(s, CanvasTool::Move)))
        .child(tool(&icons::CROP, "Crop", "Crop the page by hand", "", matches!(s.tool, CanvasTool::Crop(_)), "tool-crop", crate::crop::toggle))
        .child(tool(&icons::BRUSH, "Heal", "Heal or erase marks on the page", "", matches!(s.tool, CanvasTool::Brush(_)), "tool-brush", crate::brush::toggle).disabled(!brush).opacity(if brush { 1.0 } else { 0.4 }))
        .child(tool(&icons::REDACT, "Redact", "Black out what others should not read", "", matches!(s.tool, CanvasTool::Redact(_)), "tool-redact", crate::redact::toggle))
        .child(tool(&icons::COMPARE, "Compare", "See the page beside its original", "\\", s.compare != CompareMode::Off, "tool-compare", toggle_compare))
        .child(icon(&icons::BOUNDS, "Show image bounds", "Outline exactly what is stored as an image in the PDF", s.show_bounds, "tool-bounds", |s| s.show_bounds = !s.show_bounds))
        .child(rule())
        .child(zoom(&glyphs::MINUS, "Zoom out", "Ctrl+-", 0.8, "zoom-out"));
    if !tiny {
        let z = shown_zoom(s);
        let pct = if z > 0.0 { format!("{:.0}%", z * 100.0) } else { "–".into() };
        bar = bar.child(text(pct).font(chrome::digits(13.0, 500.0)).color(l.soft).w(px(46.0)).align(rune::Align::Center).label("Zoom"));
    }
    bar = bar.child(zoom(&glyphs::PLUS, "Zoom in", "Ctrl+=", 1.25, "zoom-in"));
    if !tiny {
        let fit = Button::new("Fit").shortcut("Ctrl+0").help("Fit the page in the window").on_press(|s: &mut State, tx: &mut Tx| { s.view.zoom = 0.0; tx.instant(); });
        bar = bar.child(chrome::button(k, fit, chrome::Style::Quiet, 36.0, 10.0).radius(px(8.0)).key("zoom-fit"));
    }
    Some(chrome::floating(bar))
}

/// Target pixels per image pixel as shown, also before the view has been touched.
fn shown_zoom(s: &State) -> f32 {
    match (s.view.zoom, &s.image) {
        (z, _) if z > 0.0 => z,
        (_, Some(i)) if s.rect_px.0 > 0.0 => {
            let extent = s.active_embed_sheet().map_or_else(
                || s.live_size.unwrap_or(i.size()),
                |sh| (sh.sheet_px.0.max(1.0) as u32, sh.sheet_px.1.max(1.0) as u32),
            );
            View::fit(extent, s.rect_px).zoom
        }
        _ => 0.0,
    }
}

/// What the empty canvas says while the first picture is on its way.
fn waiting(k: &Kit, title: &str, subtitle: &str, spin: bool) -> El {
    let mut stack = col().w_full().grow(1.0).center().gap(px(14.0));
    if spin {
        stack = stack.child(rune_kit::Loader::new().size(px(22.0)).essential(true).build(k));
    }
    stack.child(
        col()
            .w_full()
            .items_center()
            .gap(px(4.0))
            .child(text(title.to_owned()).font(chrome::font(17.0, 600.0)).color(k.c.text_base).align(rune::Align::Center).wrap().w_full())
            .child(text(subtitle.to_owned()).font(chrome::font(13.0, 400.0)).color(chrome::look(k).soft).align(rune::Align::Center).wrap().w_full()),
    )
}

pub(crate) fn canvas_stage(s: &State, k: &Kit, layer: &mut Vec<El>, dark: bool, stage: f32, short: bool) -> El {
    let available = stage - 32.0;
    let grey = canvas_grey(dark);
    // The page ends above the tool bar that floats over the bottom.
    let mut below = 16.0;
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
        match (&s.busy, doc::shown(s).is_some() || !s.pages.is_empty()) {
            (Busy::Scanning { .. }, _) => waiting(k, "Scanning…", "The page appears here as the scanner reads it.", true),
            (Busy::WaitingForPaper, _) => waiting(k, "Load pages in the feeder", "Printed side up, first page on top. Scanning starts by itself.", false),
            (_, true) => waiting(k, "Preparing the page…", "Applying its settings.", true),
            _ => crate::scan_ui::first_scan(s, k, layer),
        }
    } else if s.compare == CompareMode::SideBySide && s.live_size.is_none() {
        below = if short { 58.0 } else { 80.0 };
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
        below = if short { 58.0 } else { 80.0 };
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
        .child(col().key("canvas-slot").grow(1.0).h_full().min_w(0.0).padding(16.0).pb(px(below)).instant_changes().child(area))
}

/// The edge of a side panel: dragged it sets the width, double-clicked it goes back to the
/// default. `set` gets the new width before its limits, or `None` for the default.
pub(crate) fn grip(k: &Kit, key: &'static str, label: &'static str, shown_width: f32, right: bool, set: fn(&mut State, Option<f32>)) -> El {
    rune::el::el()
        .key(key)
        .w(5.0)
        .h_full()
        .fill(k.c.bg_base)
        .cursor(rune::Cursor::ResizeColumn)
        .label(label)
        .help(format!("{label}: drag, or double-click for the default width"))
        .on_drag(move |s: &mut State, d: &mut Drag, _: &mut Tx| match d.phase {
            Phase::Down if d.clicks == 2 => set(s, None),
            Phase::Down => s.drag_w = shown_width,
            Phase::Move => set(s, Some((s.drag_w + if right { -d.dx } else { d.dx }).round())),
            _ => {}
        })
}

pub(crate) fn status_bar(s: &State, k: &Kit, width: f32) -> El {
    let progress = match &s.busy {
        Busy::Scanning { fraction, .. } => Some(*fraction),
        Busy::Discovering | Busy::Opening | Busy::Saving => Some(None),
        Busy::Idle | Busy::WaitingForPaper => None,
    };
    let l = chrome::look(k);
    let small = chrome::font(12.0, 400.0);
    let tip = if s.status_detail.is_empty() { s.status.clone() } else { s.status_detail.clone() };
    let ink = if s.error.is_some() { k.c.danger.fg } else { l.soft };
    let mut bar = row().key("status-bar").w_full().h(px(crate::layouts::STATUS_H)).gap(px(10.0)).pl(px(8.0)).pr(px(14.0)).center_y().fill(k.c.bg_base)
        .child(crate::settings_ui::trigger(k))
        .child(col().w(1.0).h(px(16.0)).fill(l.edge).a11y_hidden())
        .child(row().w(0.0).grow(1.0).min_w(0.0).center_y().role("status")
            .child(text(s.status.clone()).font(small.clone()).color(ink)
                .truncate().grow(1.0).min_w(0.0).help(tip).live_region(LiveRegion::Polite)));
    if let Some(f) = progress {
        if let Some(n) = f {
            bar = bar.child(text(format!("{:.0}%", n * 100.0)).key("status-progress-pct").font(chrome::digits(12.0, 500.0)).color(k.c.text_base).align(rune::Align::End).w(px(36.0)));
        }
        bar = bar.child(col().key("status-progress").w(px(if width < px(900.0) { 80.0 } else { 160.0 })).child(Progress::new(f).build(k)));
    } else if width >= px(900.0) {
        let originals = crate::settings_ui::OriginalsSummary::of(s);
        if let Some(note) = originals.short() {
            let bad = originals.failed > 0;
            bar = bar.child(text(note).key("status-originals").font(small).color(if bad { k.c.danger.fg } else { k.c.text_muted })
                .help(if bad { "Open Settings, Originals to try again or save them elsewhere" } else { "An untouched copy of each scan was written and read back" }));
        }
    }
    col().w_full().child(chrome::hline(k)).child(bar)
}

/// Minimum usable desktop client area, in logical points.
pub(crate) const MIN_WINDOW: (f32, f32) = (720.0, 500.0);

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
    let scale = (BASE_TEXT_SCALE * cx.system_text_scale() * own).min(width / 545.0).min(height / 380.0);
    let short = height < 360.0 + 188.0 * scale;
    SCALE.with(|s| s.set(scale));
    DISPLAY_SCALE.with(|s| s.set(cx.env().scale));
    let contrast = cx.system_increased_contrast();
    chrome::set_contrast(contrast);
    let k = kit(dark, contrast, scale);
    let mut layer = Vec::new();
    let body = crate::layouts::build(s, &k, &mut layer, width, height, dark, short)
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
    crate::export_ui::dialog(s, &k, &mut layer, width, height);
    crate::hidden::dialog(s, &k, &mut layer);
    crate::purposes::dialog(s, &k, &mut layer);
    crate::settings_ui::dialog(s, &k, &mut layer, width, height);
    crate::earlier_ui::dialog(s, &k, &mut layer, width, height);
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
    rune_kit::ToastRegion::new().pin(None, None, Some(px(16.0)), Some(px(crate::layouts::STATUS_H + 14.0))).toast(toast.build(k)).build(k)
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
