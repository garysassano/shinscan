//! Crop by hand (DESIGN §7b tool rail), as in Camera Raw: the crop is part of the page's recipe,
//! fractions of the page as rendered, applied when the page is shown, thumbnailed and exported.
//! The original and the rendered page are never cut, so a crop can be widened again later.
//!
//! In the tool the whole page shows with the crop as a box: drag an edge or corner to move it,
//! inside to move the box, outside to draw a new one. Enter or Done keeps it; Esc or Cancel
//! leaves the page as it was; Reset shows the whole page again.

use crate::chrome::{Dress as _, Style};
use rune::{Drag, El, Phase, el::el, row, text};
use rune_kit::{Button, Kit};
use shinscan_image::{CropRect, View, crop_pixels};

use crate::page_state::CanvasTool;
use crate::{State, doc};

const WHOLE: CropRect = [0.0, 0.0, 1.0, 1.0];
/// Smallest crop, as a fraction of the page each way.
const MIN: f32 = 0.01;
/// How close (points) the pointer must be to an edge to take it.
const REACH: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CropEdit {
    pub(crate) rect: CropRect,
    grab: Grab,
    /// The rect when the drag started, and the page point (fractions) under the press.
    start: CropRect,
    at: [f32; 2],
    /// Where the pointer is over the canvas.
    hover: Option<[f32; 2]>,
    /// The box goes around an item to add, and crops nothing.
    pub(crate) item: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    None,
    /// The whole box.
    Move,
    /// A new box from the press.
    New,
    /// The edges taken: left, top, right, bottom.
    Edges([bool; 4]),
}

/// Opens the Crop tool on the shown page pre-populated with `rect`.
pub fn begin_with(s: &mut State, rect: CropRect) {
    if matches!(s.busy, crate::Busy::Scanning { .. }) {
        return;
    }
    let Some(p) = doc::shown(s) else { return };
    if p.rendered.is_none() {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Crop(CropEdit { rect, grab: Grab::None, start: rect, at: [0.0; 2], hover: None, item: false }));
    doc::refresh_image(s, true);
}

/// Opens the tool to draw a box around an item the detection missed.
pub(crate) fn begin_item(s: &mut State) {
    begin_with(s, [0.3, 0.35, 0.7, 0.65]);
    if let CanvasTool::Crop(e) = &mut s.tool {
        e.item = true;
    }
}

/// Switches an auto-cropped flatbed page back to the full glass and opens the Crop tool
/// pre-loaded with the detected document boundary so any edge can be widened or fine-tuned.
pub fn adjust_on_full_glass(s: &mut State) {
    let Some(p) = doc::shown(s) else { return };
    let id = p.id;
    let rect = p.detected_rect.unwrap_or(WHOLE);
    if p.effective_opts().crop {
        if let Some(pm) = doc::shown_mut(s) {
            pm.crop = None;
            pm.crop_aside = None;
        }
        s.pending_crop_edit = Some((id, rect));
        crate::page_state::edit_page(s, crate::page_state::PageEdit::ToggleCrop);
    } else {
        begin_with(s, rect);
    }
}

/// Opens the tool on the shown page.
pub fn begin(s: &mut State) {
    let Some(p) = doc::shown(s) else { return };
    // On an uncut scan, around what was found on it.
    let found = p.detected_rect.filter(|_| p.region.is_none() && !p.effective_opts().crop && p.effective_opts().paper.is_none());
    let rect = p.crop.or(p.crop_aside).or(found).unwrap_or(WHOLE);
    begin_with(s, rect);
}

/// Closes the tool, keeping the box (`keep`) or leaving the page as it was.
pub fn finish(s: &mut State, keep: bool) {
    let CanvasTool::Crop(e) = std::mem::replace(&mut s.tool, CanvasTool::Move) else { return };
    if e.item {
        if keep {
            crate::multi::add(s, e.rect);
        }
    } else if keep {
        let whole = e.rect.iter().zip(WHOLE).all(|(a, b)| (a - b).abs() < 1e-4);
        let crop = (!whole).then_some(e.rect);
        let will_change = doc::shown(s).is_some_and(|p| p.crop != crop || p.crop_aside.is_some());
        if will_change {
            crate::history::transaction(s, "crop", |s| {
                if let Some(p) = doc::shown_mut(s) {
                    p.crop_aside = None;
                    if p.crop != crop {
                        p.crop = crop;
                        p.stale_thumb();
                    }
                }
            });
        }
    }
    doc::refresh_image(s, true);
}

/// The crop drawn by hand off and on again; its box is kept.
pub(crate) fn switch(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    crate::history::transaction(s, "toggle manual crop", |s| {
        let Some(p) = doc::shown_mut(s) else { return };
        std::mem::swap(&mut p.crop, &mut p.crop_aside);
        p.stale_thumb();
        doc::refresh_image(s, true);
    });
}

pub fn toggle(s: &mut State) {
    if matches!(s.tool, CanvasTool::Crop(_)) { finish(s, true) } else { begin(s) }
}

/// The view as drawn: before the first frame places it, the fit it will get.
fn view(s: &State) -> Option<(View, (u32, u32))> {
    let size = s.image.as_ref()?.size();
    let v = if s.view.zoom > 0.0 { s.view } else { View::fit(size, s.rect_px) };
    (v.zoom > 0.0 && s.scale > 0.0).then_some((v, size))
}

/// A page point (fractions) → canvas point (points from its top-left).
pub(crate) fn to_screen(s: &State, f: [f32; 2]) -> Option<[f32; 2]> {
    let (v, (w, h)) = view(s)?;
    let px = |i: usize, n: u32, r: f32| ((f[i] * n as f32 - v.center[i]) * v.zoom + r / 2.0) / s.scale;
    Some([px(0, w, s.rect_px.0), px(1, h, s.rect_px.1)])
}

/// A canvas point (points) → page point (fractions, not clamped).
fn to_page(s: &State, p: [f32; 2]) -> Option<[f32; 2]> {
    let (v, (w, h)) = view(s)?;
    let i = v.to_image([p[0] * s.scale, p[1] * s.scale], s.rect_px);
    Some([i[0] / w as f32, i[1] / h as f32])
}

/// What a press at a canvas point takes.
fn grab_at(s: &State, rect: CropRect, [x, y]: [f32; 2]) -> Option<Grab> {
    let (a, b) = (to_screen(s, [rect[0], rect[1]])?, to_screen(s, [rect[2], rect[3]])?);
    let within_y = y > a[1] - REACH && y < b[1] + REACH;
    let within_x = x > a[0] - REACH && x < b[0] + REACH;
    let edges = [
        within_y && (x - a[0]).abs() < REACH,
        within_x && (y - a[1]).abs() < REACH,
        within_y && (x - b[0]).abs() < REACH,
        within_x && (y - b[1]).abs() < REACH,
    ];
    Some(if edges.iter().any(|&t| t) {
        Grab::Edges(edges)
    } else if x > a[0] && x < b[0] && y > a[1] && y < b[1] {
        Grab::Move
    } else {
        Grab::New
    })
}

pub(crate) fn hover(s: &mut State, p: Option<[f32; 2]>) {
    if let CanvasTool::Crop(e) = &mut s.tool {
        e.hover = p;
    }
}

/// The two-way arrow for a corner: down to the right, or up to the right.
pub(crate) fn diagonal(down: bool) -> rune::Cursor {
    if down { rune::Cursor::ResizeNwse } else { rune::Cursor::ResizeNesw }
}

/// What a drag from here does: pull an edge or a corner, move the box, or draw a new one.
pub(crate) fn cursor(s: &State) -> rune::Cursor {
    let CanvasTool::Crop(e) = s.tool else { return rune::Cursor::Crosshair };
    let grab = if e.grab == Grab::None { e.hover.and_then(|p| grab_at(s, e.rect, p)) } else { Some(e.grab) };
    match grab {
        Some(Grab::Edges([l, t, r, b])) => match (l || r, t || b) {
            (true, true) => diagonal((l && t) || (r && b)),
            (true, false) => rune::Cursor::ResizeEw,
            _ => rune::Cursor::ResizeNs,
        },
        Some(Grab::Move) => rune::Cursor::Move,
        _ => rune::Cursor::Crosshair,
    }
}

/// The canvas's drag while the tool is open.
pub fn drag(s: &mut State, d: &Drag) {
    let CanvasTool::Crop(mut e) = s.tool else { return };
    let Some(f) = to_page(s, [d.x, d.y]) else { return };
    e.hover = Some([d.x, d.y]);
    match d.phase {
        Phase::Down => {
            let Some(grab) = grab_at(s, e.rect, [d.x, d.y]) else { return };
            e.grab = grab;
            e.start = e.rect;
            e.at = [f[0].clamp(0.0, 1.0), f[1].clamp(0.0, 1.0)];
        }
        Phase::Move => {
            let c = [f[0].clamp(0.0, 1.0), f[1].clamp(0.0, 1.0)];
            let r = e.start;
            e.rect = match e.grab {
                Grab::None => r,
                Grab::Move => {
                    let (w, h) = (r[2] - r[0], r[3] - r[1]);
                    let x = (r[0] + f[0] - e.at[0]).clamp(0.0, 1.0 - w);
                    let y = (r[1] + f[1] - e.at[1]).clamp(0.0, 1.0 - h);
                    [x, y, x + w, y + h]
                }
                Grab::New => {
                    let (x0, x1) = (e.at[0].min(c[0]), e.at[0].max(c[0]).max(e.at[0].min(c[0]) + MIN));
                    let (y0, y1) = (e.at[1].min(c[1]), e.at[1].max(c[1]).max(e.at[1].min(c[1]) + MIN));
                    [x0, y0, x1.min(1.0), y1.min(1.0)]
                }
                Grab::Edges([l, t, rt, b]) => [
                    if l { c[0].min(r[2] - MIN) } else { r[0] },
                    if t { c[1].min(r[3] - MIN) } else { r[1] },
                    if rt { c[0].max(r[0] + MIN) } else { r[2] },
                    if b { c[1].max(r[1] + MIN) } else { r[3] },
                ],
            };
        }
        _ => {
            if d.cancelled() {
                e.rect = e.start;
            }
            e.grab = Grab::None;
        }
    }
    s.tool = CanvasTool::Crop(e);
}

/// The box over the page: the rest dimmed, edge and corner handles, thirds while dragging,
/// and the size the crop will have.
pub fn overlay(s: &State, k: &Kit) -> Option<El> {
    let CanvasTool::Crop(e) = s.tool else { return None };
    let a = to_screen(s, [e.rect[0], e.rect[1]])?;
    let b = to_screen(s, [e.rect[2], e.rect[3]])?;
    let (w, h) = (s.rect_px.0 / s.scale, s.rect_px.1 / s.scale);
    let (bw, bh) = (b[0] - a[0], b[1] - a[1]);
    let shade = rune::Color::BLACK.alpha(0.55);
    let block = |x: f32, y: f32, ww: f32, hh: f32| el().absolute(x, y).w(ww.max(0.0)).h(hh.max(0.0)).fill(shade);
    let line = rune::Color::WHITE.alpha(0.9);
    let mut o = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        // Drawn only: presses reach the canvas below, which moves the box.
        .inert()
        .clip_x()
        .clip_y()
        .child(block(0.0, 0.0, w, a[1]))
        .child(block(0.0, b[1], w, h - b[1]))
        .child(block(0.0, a[1], a[0], bh))
        .child(block(b[0], a[1], w - b[0], bh))
        .child(el().absolute(a[0], a[1]).w(bw).h(bh).border(1.0, line));
    if e.grab != Grab::None {
        let third = rune::Color::WHITE.alpha(0.45);
        for i in 1..3 {
            let t = i as f32 / 3.0;
            o = o
                .child(el().absolute(a[0] + bw * t, a[1]).w(1.0).h(bh).fill(third))
                .child(el().absolute(a[0], a[1] + bh * t).w(bw).h(1.0).fill(third));
        }
    }
    // Corner brackets and edge bars, as in photo editors: easy to find, easy to grab.
    let (len, thick) = (16.0_f32.min(bw / 2.0).min(bh / 2.0), 3.0);
    let bar = |x: f32, y: f32, ww: f32, hh: f32| el().absolute(x, y).w(ww).h(hh).fill(rune::Color::WHITE);
    for (cx, cy, sx, sy) in [(a[0], a[1], 1.0, 1.0), (b[0], a[1], -1.0, 1.0), (a[0], b[1], 1.0, -1.0), (b[0], b[1], -1.0, -1.0)] {
        let x0 = if sx > 0.0 { cx - thick } else { cx - len };
        let y0 = if sy > 0.0 { cy - thick } else { cy - len };
        o = o.child(bar(x0, if sy > 0.0 { cy - thick } else { cy }, len + thick, thick)).child(bar(if sx > 0.0 { cx - thick } else { cx }, y0, thick, len + thick));
    }
    let mid = 20.0_f32.min(bw / 3.0).min(bh / 3.0);
    o = o
        .child(bar(a[0] + bw / 2.0 - mid / 2.0, a[1] - thick, mid, thick))
        .child(bar(a[0] + bw / 2.0 - mid / 2.0, b[1], mid, thick))
        .child(bar(a[0] - thick, a[1] + bh / 2.0 - mid / 2.0, thick, mid))
        .child(bar(b[0], a[1] + bh / 2.0 - mid / 2.0, thick, mid));
    // The size it will have, in mm at the page's resolution, and in pixels.
    if let (Some(img), Some(p)) = (&s.image, doc::shown(s)) {
        let [x0, y0, x1, y1] = crop_pixels(e.rect, img.width, img.height);
        let (pw, ph) = (x1 - x0, y1 - y0);
        let mm = |n: u32| n as f32 / p.dpi() * 25.4;
        let label = format!("{:.0} × {:.0} mm · {pw} × {ph} px", mm(pw), mm(ph));
        // In the box's lower corner: the bar with Done floats over the upper edge.
        let (lx, ly) = (a[0].max(0.0) + 8.0, (b[1].min(s.rect_px.1 / s.scale) - 34.0).max(a[1] + 6.0));
        o = o.child(
            row()
                .absolute(lx, ly)
                .px(8.0)
                .py(3.0)
                .radius(6.0)
                .fill(k.c.bg_base.alpha(0.9))
                .child(text(label).font(k.ty.text_small).color(k.c.text_base)),
        );
    }
    Some(o)
}

/// Reset, Cancel and Done, floating at the top of the canvas while the tool is open.
pub fn bar(s: &State, k: &Kit, available: f32) -> Option<El> {
    let narrow = available < crate::ui::sz(215.0);
    if !matches!(s.tool, CanvasTool::Crop(_)) { return None; }
    let item = matches!(s.tool, CanvasTool::Crop(e) if e.item);
    let (name, hint, reset, cancel, done) = if item {
        ("Add an item", "Drag a box around it", "The whole glass", "Add nothing", "Add what is in the box")
    } else {
        ("Crop", "Drag the edges, or draw a new box", "Show the whole page", "Leave the page as it was", "Keep this crop")
    };
    Some(
        row()
            .pin(None, Some(12.0), None, None)
            .w_full()
            .justify_center()
            .child(
                row()
                    .gap(6.0)
                    .padding(6.0)
                    .center_y()
                    .radius(crate::chrome::px(11.0))
                    .fill(k.c.bg_base)
                    .border(1.0, crate::chrome::look(k).edge_strong)
                    .role("toolbar")
                    .label(name)
                    .help(hint)
                    .children((available >= crate::ui::sz(485.0)).then(|| text(hint).font(k.ty.text_small).color(k.c.text_muted).px(6.0)))
                    .child(Button::new("Reset").help(reset).on_press(|s: &mut State| {
                        if let CanvasTool::Crop(e) = &mut s.tool {
                            e.rect = WHOLE;
                            e.start = WHOLE;
                        }
                    }).dress_small(k, Style::Quiet))
                    .child(if narrow {
                        rune_kit::IconButton::new(&rune_kit::glyphs::CLOSE).label("Cancel").shortcut("Esc").help(cancel)
                            .on_press(|s: &mut State| finish(s, false)).build(k)
                    } else { Button::new("Cancel").shortcut("Esc").help(cancel).on_press(|s: &mut State| finish(s, false)).dress(k, Style::Quiet) })
                    .child(Button::new("Done").shortcut("Enter").help(done).on_press(|s: &mut State| finish(s, true)).dress(k, Style::Primary).key("crop-done")),
            ),
    )
}
