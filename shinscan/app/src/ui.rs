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
use rune_kit::{Button, ButtonVariant, Callout, Kit, PaletteFocus, PaletteSeed, Progress, RollingText, glyphs, root};
use shinscan_gpu as gw;
use shinscan_image::View;

use crate::before::Look;
use crate::chrome::{self, px};
use crate::page_state::{ActiveModal, CanvasTool, set_tool};
use crate::{Busy, State, doc, gpu, icons, sides, start_scan, workspace};

/// The kit's controls are drawn for 13-point text and ShinScan's for 14, before the system's own
/// text size (Windows Settings > Accessibility > Text size) multiplies it.
pub(crate) const BASE_TEXT_SCALE: f32 = 14.0 / 13.0;
/// The app's own text sizes (times the system's): Small, Normal, Large, Larger.
pub(crate) const TEXT_SIZES: [(&str, f32); 4] = [("Small", 0.9), ("Normal", 1.0), ("Large", 1.15), ("Larger", 1.3)];

/// Pure neutral monochrome palette (Vercel/shadcn style) cached per (dark, contrast, text scale).
/// Uses upstream Rune `Kit::from_palette_focus` with `PaletteFocus::Ink` and contrasting switch knobs.
pub(crate) fn kit(dark: bool, contrast: bool, scale: f32) -> Kit {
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
    // Every list and popover has the fill of the scan menu, and an edge that shows on it.
    let l = chrome::look(&k);
    k.metrics.popup_backdrop = Some(rune_kit::PopupBackdrop { fill: Some(l.popover), ..rune_kit::PopupBackdrop::NONE });
    for s in k.elevation.floating.iter_mut().filter(|s| s.blur == 0.0) {
        *s = rune::Shadow { spread: 1.0, color: l.edge_strong, ..Default::default() };
    }
    // Dropdowns and text fields are outlined like buttons, instead of the kit's soft shadow.
    let ring = rune::Shadow { spread: 1.0, inset: true, color: l.edge, ..Default::default() };
    k.elevation = k.elevation.with_input(vec![ring]);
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
    if matches!(s.modal, ActiveModal::Earlier) && (e.mods.ctrl || e.mods.cmd) && is_char(e, 'o') {
        doc::open_dialog(s, tx);
        return true;
    }
    if matches!(s.modal, ActiveModal::PrintDialog) {
        return crate::print_ui::handle_key(s, e, tx);
    }
    if matches!(s.modal, ActiveModal::Palette(_)) {
        return crate::palette::handle_key(s, e, tx);
    }
    if !matches!(s.modal, ActiveModal::None) { return false; }
    if let Some(cmd) = s.shortcuts.match_key(e, tx) {
        return crate::keymap::execute(s, cmd, tx);
    }
    let ctrl = e.mods.ctrl || e.mods.cmd;
    match (&e.key, ctrl) {
        (Key::PageUp, _) => step_page(s, -1),
        (Key::PageDown, _) => step_page(s, 1),
        (Key::Enter, false) if matches!(s.tool, CanvasTool::Crop(_)) => crate::crop::finish(s, true),
        // Never the page behind it, also with nothing selected.
        (Key::Delete | Key::Backspace, false) if crate::brush::selecting(s) && !tx.text_focused() => crate::brush::erase_area(s),
        (Key::Escape, _) if s.find.open => crate::find::close(s),
        (Key::Escape, _) if crate::brush::unselect(s) => {}
        (Key::Escape, _) if matches!(s.tool, CanvasTool::Crop(_)) => crate::crop::finish(s, false),
        (Key::Escape, _) if !matches!(s.tool, CanvasTool::Move) => set_tool(s, CanvasTool::Move),
        (Key::Escape, _) if s.compare != Look::After => crate::before::off(s),
        (Key::Text(t), false) if t.as_str() == "\\" && !tx.text_focused() => crate::before::flip(s),
        // Space held over the page moves it, whatever tool is open. A control reached with the
        // keyboard keeps its Space.
        (Key::Text(t), false) if t.as_str() == " " && s.over_canvas && !tx.text_focused() && !tx.focus_visible() => s.hand = true,
        (Key::Text(t), false) if matches!(s.tool, CanvasTool::Brush(_)) && t.as_str() == "[" => crate::brush::resize(s, 0.8),
        (Key::Text(t), false) if matches!(s.tool, CanvasTool::Brush(_)) && t.as_str() == "]" => crate::brush::resize(s, 1.25),
        (Key::Escape, _) if matches!(s.busy, Busy::Scanning { .. } | Busy::Saving | Busy::Printing) => s.cancel.store(true, Ordering::Relaxed),
        (Key::Escape, _) if s.busy == Busy::WaitingForPaper => crate::stop_waiting(s),
        (Key::Escape, _) if doc::clear_multi_select(s) => {}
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

pub(crate) fn zoom_by(s: &mut State, f: f32) {
    if s.view.zoom > 0.0 {
        let c = (s.rect_px.0 / 2.0, s.rect_px.1 / 2.0);
        s.view.zoom_at([c.0, c.1], s.rect_px, f);
    }
}

/// `z` target pixels per image pixel, keeping the centre.
pub(crate) fn zoom_to(s: &mut State, z: f32) {
    if s.view.zoom > 0.0 {
        let f = z / s.view.zoom;
        zoom_by(s, f);
    }
}

// ---------------------------------------------------------------------------------------------
// The window's icon and the sections
// ---------------------------------------------------------------------------------------------

/// The logo `size` points wide, drawn from its SVG at exactly the display's pixels.
pub(crate) fn logo(size: f32) -> El {
    thread_local! {
        static LOGO: std::cell::RefCell<Option<(u32, rune::Pixels)>> = const { std::cell::RefCell::new(None) };
    }
    let scale = DISPLAY_SCALE.with(|s| s.get());
    let px = ((size * scale).round() as u32).max(16);
    let pixels = LOGO.with(|l| {
        let mut l = l.borrow_mut();
        if l.as_ref().is_none_or(|(at, _)| *at != px) {
            let svg = include_bytes!("../assets/shinscan.svg");
            let (w, h, rgba) = rune::svg_rgba_with_options(svg, &rune::SvgRasterOptions::new(px)).expect("ShinScan logo SVG");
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
        crate::multi::put_away(s);
        doc::refresh_image(s, true);
    }
    s.panel_tab = index;
    crate::multi::offer(s);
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
pub(crate) fn canvas_rect(s: &State, [x0, y0, x1, y1]: [f32; 4]) -> Option<[f32; 4]> {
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
    if s.rect_px.0 <= 0.0 || s.rect_px.1 <= 0.0 || s.scale <= 0.0 {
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

/// Whether the images in the PDF are anything else than the whole page.
fn has_bounds(s: &State) -> bool {
    s.embed_sheet.is_some() || doc::shown(s).is_some_and(|p| !sides::parts(p).is_empty())
}

/// Red outline showing the exact raster image bounds stored in the exported PDF.
/// Shown on all pages and workspaces while `Show image bounds` is enabled, and hidden
/// everywhere when disabled (or while an interactive canvas tool is active). Before and After lie
/// on each other, so it is the same in both; in Split the corners name the sides instead.
/// A page that is one image from edge to edge has nothing to outline.
fn bounds_overlay(s: &State, k: &Kit) -> Option<El> {
    if !s.show_bounds
        || !has_bounds(s)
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
    let (rect_px, (w, h)) = if let Some(sh) = s.embed_sheet {
        let item_rect = [
            sh.offset_px.0,
            sh.offset_px.1,
            sh.offset_px.0 + sh.item_px.0,
            sh.offset_px.1 + sh.item_px.1,
        ];
        (item_rect, sh.item_px)
    } else {
        let (w, h) = (img.width as f32, img.height as f32);
        ([0.0, 0.0, w, h], (w, h))
    };
    // Two items on one sheet are two images.
    let parts = sides::parts(page);
    let boxes: Vec<([f32; 4], String)> = if parts.is_empty() {
        vec![(rect_px, format!("PDF image · {:.0} × {:.0} mm", mm(w), mm(h)))]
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
        layer = layer.child(rune::el().key(format!("pdf-bounds-stroke-{n}")).absolute(x0, y0).w(cw).h(ch).border(2.0, red));
        if s.compare != Look::Split {
            layer = layer.child(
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

/// The line between before and after, as tall as the page, with a grip in its middle.
fn divider(s: &State, k: &Kit) -> Option<El> {
    s.split.as_ref().filter(|_| s.compare == Look::Split && s.live_size.is_none())?;
    let (w, h) = (s.rect_px.0 / s.scale, s.rect_px.1 / s.scale);
    let extent = s.active_embed_sheet().map_or_else(|| s.image.as_ref().map(|i| (i.width as f32, i.height as f32)), |sh| Some(sh.sheet_px))?;
    let [_, y, _, tall] = canvas_rect(s, [0.0, 0.0, extent.0, extent.1])?;
    let (top, end) = (y.clamp(0.0, h), (y + tall).clamp(0.0, h));
    if w < 1.0 || end - top < 1.0 {
        return None;
    }
    let (hit, line, grip) = (px(30.0), 2.0, px(30.0));
    let set = |s: &mut State, at: f32| s.divider = at.clamp(0.02, 0.98);
    let edge = rune::Color::BLACK.alpha(0.45);
    s.live_divider_offset.set([w * s.divider - hit / 2.0, 0.0]);
    Some(k.focus_ring(
        rune::el()
            .key("look-divider")
            .absolute(0.0, top)
            .live_offset(&s.live_divider_offset)
            .w(hit)
            .h(end - top)
            .hit_slop_xy(6.0, 4.0)
            .cursor(rune::Cursor::ResizeColumn)
            .instant_changes()
            .role("slider")
            .label("Divider between before and after")
            .focusable(true)
            .on_key(move |s: &mut State, e: &KeyEvent, tx: &mut Tx| {
                let step = match e.key { Key::Left => -0.02, Key::Right => 0.02, _ => return false };
                set(s, s.divider + step);
                let cur_w = s.rect_px.0 / s.scale.max(1e-3);
                s.live_divider_offset.set([cur_w * s.divider - hit / 2.0, 0.0]);
                tx.instant();
                true
            })
            .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                let cur_w = s.rect_px.0 / s.scale.max(1e-3);
                match d.phase {
                    Phase::Down if d.clicks == 2 => {
                        s.divider = 0.5;
                        s.live_divider_offset.set([cur_w * 0.5 - hit / 2.0, 0.0]);
                        s.live_canvas_tick.set(0.5);
                        tx.instant();
                    }
                    Phase::Down => {
                        d.data = s.divider;
                        tx.live_only();
                    }
                    Phase::Move => {
                        set(s, d.data + d.dx * s.scale / s.rect_px.0.max(1.0));
                        s.live_divider_offset.set([cur_w * s.divider - hit / 2.0, 0.0]);
                        s.live_canvas_tick.set(s.divider);
                        tx.live_only();
                    }
                    _ => {
                        s.live_divider_offset.set([cur_w * s.divider - hit / 2.0, 0.0]);
                        tx.instant();
                    }
                }
            })
            .child(rune::el().absolute((hit - line) / 2.0 - 1.0, 0.0).w(line + 2.0).h(end - top).fill(edge).inert().a11y_hidden())
            .child(rune::el().absolute((hit - line) / 2.0, 0.0).w(line).h(end - top).fill(rune::Color::WHITE).inert().a11y_hidden())
            .child(
                col().absolute((hit - grip) / 2.0, (end - top - grip) / 2.0).w(grip).h(grip).center().radius(grip / 2.0)
                    .fill(rune::Color::WHITE).border(1.0, edge).inert().a11y_hidden()
                    .child(rune::icon(&icons::DIVIDER, px(16.0)).color(rune::Color::BLACK)),
            ),
        2.0, 0.0,
    ))
}

fn attach_canvas_input(el: El, s: &State) -> El {
    let mut area = el
        .role("application")
        .label(if s.status.is_empty() { "Page preview".to_owned() } else { s.status.clone() })
        .focusable(true)
        .on_key(|s: &mut State, e: &KeyEvent, tx: &mut Tx| {
            let step = 64.0 / s.view.zoom.max(1e-3);
            match &e.key {
                Key::Left => { s.view.center[0] -= step; tx.instant(); }
                Key::Right => { s.view.center[0] += step; tx.instant(); }
                Key::Up => { s.view.center[1] -= step; tx.instant(); }
                Key::Down => { s.view.center[1] += step; tx.instant(); }
                _ => return false,
            }
            true
        })
        .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down {
                s.panning = s.hand || matches!(s.tool, CanvasTool::Move);
            }
            if s.panning {
                match d.phase {
                    Phase::Down if d.clicks == 2 => { s.view.zoom = 0.0; tx.instant(); }
                    Phase::Down => s.drag_center = s.view.center,
                    Phase::Move => {
                        s.view.center = [s.drag_center[0] - d.dx * s.scale / s.view.zoom, s.drag_center[1] - d.dy * s.scale / s.view.zoom];
                        let has_pan_overlay = s.active_embed_sheet().is_some()
                            || (s.show_bounds && has_bounds(s))
                            || s.find.open
                            || !matches!(s.tool, CanvasTool::Move)
                            || (s.compare == Look::Split && s.split.is_some());
                        if !has_pan_overlay {
                            s.live_canvas_tick.set(s.view.center[0] + s.view.center[1] * 0.001);
                            tx.live_only();
                        } else {
                            tx.instant();
                        }
                    }
                    _ => s.panning = false,
                }
                return;
            }
            match &s.tool {
                CanvasTool::Crop(_) => return crate::crop::drag(s, d),
                CanvasTool::Brush(_) => return crate::brush::drag(s, d),
                CanvasTool::Redact(_) => return crate::redact::drag(s, d),
                CanvasTool::Sample(_) => {
                    if d.phase == Phase::Down {
                        let p = [d.x * s.scale, d.y * s.scale];
                        crate::sample_at(s, s.view.to_image(p, s.rect_px));
                    }
                }
                CanvasTool::Move | CanvasTool::Text => {}
            }
        })
        .on_wheel(|s: &mut State, e: WheelEvent, tx: &mut Tx| {
            let p = [e.x * s.scale, e.y * s.scale];
            s.view.zoom_at(p, s.rect_px, (e.dy * 0.004).exp());
            // Keep image-space overlays (white sheet, red PDF bounds, crop/tool overlays)
            // locked frame-for-frame to the GPU shader view with zero layout-spring lag.
            tx.instant();
            true
        })
        .on_magnify(|s: &mut State, ev: rune::MagnifyEvent, tx: &mut Tx| {
            let factor = (1.0 + ev.delta).clamp(0.25, 4.0);
            if (factor - 1.0).abs() > 1e-4 {
                s.view.zoom_at([ev.x * s.scale, ev.y * s.scale], s.rect_px, factor);
                tx.instant();
            }
            true
        })
        .on_smart_magnify(|s: &mut State, x: f32, y: f32, tx: &mut Tx| {
            let fit_z = fit_zoom(s);
            let cur_z = shown_zoom(s);
            if cur_z > 0.0 && (s.view.zoom <= 0.0 || (fit_z > 0.0 && (cur_z - fit_z).abs() <= fit_z * 0.08)) {
                if s.view.zoom <= 0.0 {
                    s.view = fit_view(s);
                }
                s.view.zoom_at([x * s.scale, y * s.scale], s.rect_px, 1.0 / cur_z);
            } else {
                s.view.zoom = 0.0;
            }
            tx.instant();
            true
        })
        .on_rotate(|s: &mut State, ev: rune::RotateEvent, tx: &mut Tx| {
            match ev.phase {
                rune::GesturePhase::Began => {
                    s.gesture_rotate_deg = 0.0;
                }
                rune::GesturePhase::Moved => {
                    s.gesture_rotate_deg += ev.degrees;
                }
                rune::GesturePhase::Ended => {
                    let deg = std::mem::take(&mut s.gesture_rotate_deg);
                    if deg.abs() >= 30.0 {
                        doc::rotate(s, if deg > 0.0 { 1 } else { -1 });
                        tx.instant();
                    }
                }
            }
            true
        });
    if matches!(s.tool, CanvasTool::Brush(_)) {
        area = area.on_pointer_move_local(crate::brush::hover);
    } else if matches!(s.tool, CanvasTool::Crop(_)) {
        area = area.on_pointer_move_local(|s: &mut State, p: rune::PointerEvent, _: &mut Tx| crate::crop::hover(s, Some([p.x, p.y])));
    }
    area.cursor(if s.panning {
        rune::Cursor::Grabbing
    } else if s.hand || matches!(s.tool, CanvasTool::Move) {
        rune::Cursor::Grab
    } else if matches!(s.tool, CanvasTool::Text) {
        rune::Cursor::Text
    } else if let CanvasTool::Sample(which) = s.tool {
        rune::Cursor::Image(which.pointer())
    } else if matches!(s.tool, CanvasTool::Crop(_)) {
        crate::crop::cursor(s)
    } else {
        crate::brush::cursor(s)
    })
    .on_hover_change(|s: &mut State, inside, _| {
        s.over_canvas = inside;
        if !inside { crate::brush::leave(s); crate::crop::hover(s, None); }
    })
}

/// How the page is looked at: before or after its changes, its image bounds and the zoom, floating over
/// the bottom of the canvas in every style. What changes the page is in the panel.
/// `room` is the canvas width: with little of it, what the keyboard and the wheel also do goes.
pub(crate) fn tool_bar(s: &State, k: &Kit, room: f32, reduced: bool) -> Option<El> {
    if s.image.is_none() || s.error.is_some() {
        return None;
    }
    let l = chrome::look(k);
    let tiny = room < px(450.0);
    let side = if tiny { 28.0 } else { 36.0 };
    let can = s.compare != Look::After || crate::before::available(s);
    // Icon and name, then the name alone, then the icon alone.
    let (with_icon, names) = (room >= px(540.0) || room < px(250.0), room >= px(250.0));
    let choice = |on: bool, icon: &'static rune::Icon, name: &'static str, help: &'static str, keys: &'static str, key: &'static str, f: fn(&mut State)| {
        let ink = if on { k.c.text_base } else { l.soft };
        let fill = if on { l.selected } else { rune::Color::TRANSPARENT };
        let help = if can { help } else { "Nothing on this page has been cleaned or recolored" };
        let h = px(if tiny { 26.0 } else { 30.0 });
        let b = if names {
            let skin = rune_kit::ButtonSkin::for_variant(k, ButtonVariant::Ghost).fill(fill).hover(if on { l.selected } else { l.raised }).ink(ink).icon(ink);
            let mut b = Button::new(name).help(help).pressed(on).disabled(!can).on_press(move |s: &mut State| f(s)).skin(skin);
            if with_icon { b = b.icon(icon); }
            if !keys.is_empty() { b = b.shortcut(keys); }
            b.build(k).h(h).px(px(if tiny { 7.0 } else { 10.0 }))
        } else {
            chrome::icon_button(k, icon, name, 26.0, 26.0).help(help).pressed(on).disabled(!can).on_press(move |s: &mut State| f(s)).build(k).fill(fill)
        };
        b.radius(px(7.0)).key(key)
    };
    // One of two, in a frame of their own; the divider shows both, so then neither is chosen.
    let toggle = row().key("look-toggle").padding(px(2.0)).center_y().radius(px(9.0)).border(1.0, l.edge).role("group").label("Before or after")
        .child(choice(s.compare == Look::Before, &icons::BEFORE, "Before", "The page before cleanup and color changes", "\\", "look-before", |s| crate::before::show(s, Look::Before)))
        .child(choice(s.compare == Look::After, &icons::AFTER, "After", "The page as it will be saved", "", "look-after", |s| crate::before::show(s, Look::After)));
    let split = choice(s.compare == Look::Split, &icons::COMPARE, "Split", "Both at once, with a divider to drag", "", "look-split", crate::before::toggle_split);
    let zoom = |glyph: &'static rune::Icon, name: &'static str, keys: String, by: f32, key: &'static str| {
        chrome::icon_button(k, glyph, name, side - 4.0, side).shortcut(keys)
            .on_press(move |s: &mut State, tx: &mut Tx| { zoom_by(s, by); tx.instant(); }).build(k).radius(px(8.0)).key(key)
    };
    let rule = || col().w(1.0).h(px(20.0)).mx(px(if tiny { 1.0 } else { 5.0 })).fill(l.edge).a11y_hidden();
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
        .label("View")
        .child(toggle)
        .child(split.ml(px(if tiny { 1.0 } else { 4.0 })))
        .child(rule())
        .child(chrome::icon_button(k, &icons::BOUNDS, "Show image bounds", side, side)
            .help(if has_bounds(s) { "Outline exactly what is stored as an image in the PDF" } else { "The whole page is one image" })
            .disabled(!has_bounds(s))
            .pressed(s.show_bounds && has_bounds(s)).on_press(|s: &mut State| s.show_bounds = !s.show_bounds).build(k)
            .fill(if s.show_bounds && has_bounds(s) { l.selected } else { rune::Color::TRANSPARENT }).radius(px(8.0)).key("tool-bounds"));
    if room >= px(520.0) && crate::ocr::available() {
        let on = matches!(s.tool, CanvasTool::Text);
        let tip = if crate::find::current_page_has_text(s) {
            "Select and copy recognized text directly from the page (hold Space to pan, Esc to exit)"
        } else if crate::find::current_page_reading(s) {
            "Reading text on this page…"
        } else {
            "Select and copy text from the page"
        };
        bar = bar.child(
            chrome::icon_button(k, &icons::TEXT_SELECT, "Select text", side, side)
                .shortcut(s.shortcuts.display_label(crate::keymap::CommandId::SelectText))
                .help(tip)
                .pressed(on)
                .on_press(|s: &mut State| crate::find::toggle_select_text(s))
                .build(k)
                .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
                .radius(px(8.0))
                .key("tool-text"),
        );
    }
    bar = bar
        .child(rule())
        .child(zoom(&glyphs::MINUS, "Zoom out", s.shortcuts.display_label(crate::keymap::CommandId::ZoomOut), 0.8, "zoom-out"));
    if !tiny {
        let z = shown_zoom(s);
        let pct = if z > 0.0 { format!("{:.0}%", z * 100.0) } else { "–".into() };
        let readout = RollingText::new("zoom-readout", pct)
            .font(chrome::digits(13.0, 500.0))
            .color(l.soft)
            .duration(0.28)
            .reduced_motion(reduced)
            .build(k)
            .px(3.0);
        bar = bar.child(row().w(px(48.0)).center().label("Zoom").child(readout));
    }
    bar = bar.child(zoom(&glyphs::PLUS, "Zoom in", s.shortcuts.display_label(crate::keymap::CommandId::ZoomIn), 1.25, "zoom-in"));
    if !tiny {
        let fit = Button::new("Fit").shortcut(s.shortcuts.display_label(crate::keymap::CommandId::ZoomFit)).help("Fit the page in the window").on_press(|s: &mut State, tx: &mut Tx| { s.view.zoom = 0.0; tx.instant(); });
        bar = bar.child(chrome::button(k, fit, chrome::Style::Quiet, chrome::Size::Normal).radius(px(8.0)).key("zoom-fit"));
    }
    Some(chrome::floating(bar))
}

/// View that fits the current image or sheet inside the canvas slot.
fn fit_view(s: &State) -> View {
    match &s.image {
        Some(i) if s.rect_px.0 > 0.0 => {
            let extent = s.active_embed_sheet().map_or_else(
                || s.live_size.unwrap_or(i.size()),
                |sh| (sh.sheet_px.0.max(1.0) as u32, sh.sheet_px.1.max(1.0) as u32),
            );
            View::fit(extent, s.rect_px)
        }
        _ => View::default(),
    }
}

fn fit_zoom(s: &State) -> f32 {
    fit_view(s).zoom
}

/// Target pixels per image pixel as shown, also before the view has been touched.
fn shown_zoom(s: &State) -> f32 {
    if s.view.zoom > 0.0 {
        s.view.zoom
    } else {
        fit_zoom(s)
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

/// All that is drawn over the page and belongs to it. While a scan comes in, the canvas shows
/// that instead, and nothing of the page before lies over it.
pub(crate) fn over_page(s: &State, k: &Kit, available: f32) -> Vec<El> {
    if s.live_size.is_some() {
        return Vec::new();
    }
    [
        crate::find::canvas_overlay(s, k),
        bounds_overlay(s, k),
        crate::brush::overlay(s),
        crate::redact::overlay(s),
        crate::redact::bar(s, k, available),
        crate::multi::overlay(s, k),
        crate::crop::overlay(s, k),
        crate::crop::bar(s, k, available),
        crate::find::bar(s, k),
    ].into_iter().flatten().collect()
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
                                start_scan(s);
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
    } else {
        below = if short { 58.0 } else { 80.0 };
        let mut stage_box = col().w_full().grow(1.0).clip_x().clip_y();
        if let Some(bg) = embed_backdrop(s) {
            stage_box = stage_box.child(bg);
        }
        stage_box = stage_box.child(
            gw::slot(s.gpu_ready, gpu::IMAGE_SLOT, "image", || col().center().child(text("Preparing image…")))
                .live_effect_data(0, &s.live_canvas_tick)
                .w_full()
                .grow(1.0),
        );
        // The tool bar says which one is shown; only the two halves of Split need their names.
        if s.compare != Look::After && s.live_size.is_none() && s.split.is_none() && crate::before::showing(s).is_none() {
            stage_box = stage_box.child(canvas_badge(k, "Preparing…", Some(12.0), None).key("before-preparing"));
        }
        if let Some(d) = divider(s, k) {
            stage_box = stage_box.child(d).child(canvas_badge(k, "Before", Some(12.0), None).key("before-badge")).child(canvas_badge(k, "After", None, Some(12.0)).key("after-badge"));
        }
        attach_canvas_input(stage_box, s)
    };
    area = area.children(over_page(s, k, available));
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
        .hit_slop_xy(4.0, 0.0)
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

pub(crate) fn status_bar(s: &State, k: &Kit, width: f32, reduced: bool) -> El {
    let progress = match &s.busy {
        Busy::Scanning { fraction, .. } => Some(*fraction),
        Busy::Discovering | Busy::Opening | Busy::Saving | Busy::Printing => Some(None),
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
            let pct = RollingText::new("status-progress-pct", format!("{:.0}%", n * 100.0))
                .font(chrome::digits(12.0, 500.0))
                .color(k.c.text_base)
                .duration(0.22)
                .trailing()
                .reduced_motion(reduced)
                .build(k)
                .px(3.0);
            bar = bar.child(row().w(px(40.0)).justify_end().center_y().child(pct));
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
    let env_reduced = std::env::var_os("SHINSCAN_REDUCED_MOTION").is_some_and(|v| v == "1");
    if env_reduced {
        cx.reduced_motion(true);
    }
    let reduced = env_reduced || cx.system_reduced_motion();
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
    let body = crate::layouts::build(s, &k, &mut layer, width, height, dark, short, reduced)
        // Images and PDFs dropped anywhere on the window are added as pages.
        .on_drop_files(|s: &mut State, files: &[std::path::PathBuf], _: &mut Tx| {
            s.drop_over = false;
            doc::open_files(s, files);
        })
        .accepts_extensions(&doc::OPENABLE)
        .on_drop_hover(|s: &mut State, over: bool, _: &mut Tx| s.drop_over = over)
        .on_key_up(|s: &mut State, e: &KeyEvent, _: &mut Tx| {
            matches!(&e.key, Key::Text(t) if t.as_str() == " ") && std::mem::take(&mut s.hand)
        });
    if s.drop_over {
        layer.push(drop_hint(&k));
    }
    if !s.toasts.entries().is_empty() {
        layer.push(toast_region(s, &k));
    }
    // Before an export, whichever tab is showing.
    crate::panels::size_gallery(s, &k, &mut layer, width, height);
    crate::identify::gallery(s, &k, &mut layer, width, height);
    crate::export_ui::dialog(s, &k, &mut layer, width, height);
    crate::print_ui::dialog(s, &k, &mut layer, width, height);
    crate::hidden::dialog(s, &k, &mut layer);

    crate::settings_ui::dialog(s, &k, &mut layer, width, height);
    crate::earlier_ui::dialog(s, &k, &mut layer, width, height);
    crate::palette::dialog(s, &k, &mut layer, width, height);
    root(body, layer)
}

/// Stacked notifications above the status bar on the right (export, print, and error toasts
/// coexist cleanly with render-clock countdown bars and hover pause).
fn toast_region(s: &State, k: &Kit) -> El {
    let entries = s.toasts.entries();
    let start = entries.len().saturating_sub(rune_kit::headless::toast::VISIBLE);
    let mut region = rune_kit::ToastRegion::new()
        .pin(None, None, Some(px(16.0)), Some(px(crate::layouts::STATUS_H + 14.0)));
    for entry in &entries[start..] {
        let t = &entry.options;
        let id = entry.id;
        let glyph = if t.error { &glyphs::WARNING } else { &glyphs::CIRCLE_CHECK };
        let mut toast = rune_kit::Toast::new(entry.key.clone(), t.title.clone())
            .icon(k, glyph)
            .description(t.detail.clone())
            .role(if t.error { "alert" } else { "status" })
            .width(sz(360.0))
            .countdown(entry.timer, t.duration_secs, s.clock_secs)
            .on_hover_change(|s: &mut State, over: bool, _: &mut Tx| {
                let ev = if over {
                    rune_kit::ToastEvent::PointerOver { now: s.clock_secs }
                } else {
                    rune_kit::ToastEvent::PointerLeft { now: s.clock_secs }
                };
                let _ = s.toasts.step(ev);
                s.toast_wake_at = None;
            })
            .on_close(move |s: &mut State| {
                let _ = s.toasts.step(rune_kit::ToastEvent::Dismissed { id: Some(id), now: s.clock_secs });
                s.toast_wake_at = None;
            });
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
        region = region.toast(toast.build(k));
    }
    region.build(k)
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

/// Calm recovery screen shown if a window turn panics while opt-in panic recovery is enabled.
/// Keeps `State` (including in-memory scanned pages) intact so the user can reload without data loss.
pub(crate) fn panic_recovery_view(s: &State, report: &rune::PanicReport, cx: &mut Cx<State>) -> El {
    let dark = match s.appearance {
        rune::ColorScheme::Dark => true,
        rune::ColorScheme::Light => false,
        rune::ColorScheme::System => cx.system_dark(),
    };
    let scale = (cx.system_text_scale() * BASE_TEXT_SCALE * s.text_size).clamp(0.75, 2.0);
    SCALE.with(|c| c.set(scale));
    let k = kit(dark, cx.system_increased_contrast(), scale);
    let l = chrome::look(&k);
    let heading = if report.is_repeat() {
        "Something keeps going wrong in this window"
    } else {
        "Something went wrong in this window"
    };
    let pages_note = match s.pages.len() {
        0 => "Reload the window to continue scanning.".to_owned(),
        1 => "Your scanned page is still in memory. Reload the window to continue.".to_owned(),
        n => format!("Your {n} scanned pages are still in memory. Reload the window to continue."),
    };
    let details = report.details();
    let copy_details = details.clone();
    col()
        .key("shinscan-panic-recovery")
        .w_full()
        .h_full()
        .center()
        .padding(px(24.0))
        .fill(k.c.bg_base)
        .child(
            col()
                .max_w(px(520.0))
                .w_full()
                .padding(px(24.0))
                .gap(px(14.0))
                .radius(px(14.0))
                .fill(l.popover)
                .border(1.0, l.edge_strong)
                .child(text(heading).font(chrome::font(17.0, 600.0)).color(k.c.text_base).wrap().w_full())
                .child(text(pages_note).font(chrome::font(14.0, 400.0)).color(k.c.text_muted).wrap().w_full())
                .child(
                    col()
                        .w_full()
                        .padding(px(12.0))
                        .radius(px(8.0))
                        .fill(k.c.layer_01)
                        .border(1.0, l.edge)
                        .child(text(details).font(k.ty.small.mono()).color(k.c.text_muted).wrap().w_full()),
                )
                .child(
                    row()
                        .w_full()
                        .gap(px(8.0))
                        .justify_end()
                        .child(chrome::button(
                            &k,
                            Button::new("Copy details").on_press(move |_: &mut State, tx: &mut Tx| {
                                tx.copy(copy_details.clone());
                            }),
                            chrome::Style::Bordered,
                            chrome::Size::Normal,
                        ))
                        .child(chrome::button(
                            &k,
                            Button::new("Reload window").on_press(|s: &mut State, tx: &mut Tx| {
                                s.modal = ActiveModal::None;
                                s.menu = crate::page_state::OpenMenu::None;
                                set_tool(s, CanvasTool::Move);
                                tx.instant();
                                tx.recover_panic();
                            }),
                            chrome::Style::Primary,
                            chrome::Size::Normal,
                        )),
                ),
        )
}
