//! Manual cleanup on the rendered page. All tools share the same undo stack, and redactions
//! are burned after these edits. The original scan stays intact.

use crate::chrome::{Dress as _, Style};
use rune::{Drag, El, Phase, PointerEvent, Tx, LineCap, Shape, canvas_with, col, el::el, row, text};
use rune_kit::{Button, Kit, Slider};
use shinscan_image::{Mark, View, crop_pixels};

use crate::page_state::CanvasTool;
use crate::{State, doc};

/// Brush radius in points: default and range.
pub const SIZE: f32 = 12.0;
const SIZES: std::ops::RangeInclusive<f32> = 3.0..=80.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tool { Heal, Erase, Area }

/// The selected area while it is dragged: one of its corners, or all of it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hold { corner: Option<usize>, area: Area, from: [f32; 2] }

/// Four corners in order around an area, as fractions of the page.
type Area = [[f32; 2]; 4];

/// How near a corner has to be to take it, in points.
const REACH: f32 = 14.0;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Brush {
    tool: Tool,
    /// What is selected to be erased.
    area: Option<Area>,
    hold: Option<Hold>,
    /// Radius in points on screen (so it feels the same at any zoom).
    pub(crate) size: f32,
    /// The stroke being painted, in canvas points.
    stroke: Vec<[f32; 2]>,
    /// Where the pointer is over the canvas, for the ring.
    hover: Option<[f32; 2]>,
}

fn active_brush(s: &State) -> Option<&Brush> {
    match &s.tool {
        CanvasTool::Brush(b) => Some(b),
        _ => None,
    }
}

fn active_brush_mut(s: &mut State) -> Option<&mut Brush> {
    match &mut s.tool {
        CanvasTool::Brush(b) => Some(b),
        _ => None,
    }
}

pub fn available(s: &State) -> bool {
    s.live_size.is_none() && !matches!(s.busy, crate::Busy::Scanning { .. })
        && doc::shown(s).is_some_and(|p| p.rendered.is_some())
}

fn choose(s: &mut State, tool: Tool) {
    let same = active_brush(s).is_some_and(|b| b.tool == tool);
    end(s);
    if same || !available(s) {
        return;
    }
    s.panel_tab = crate::workspace::CLEAN;
    crate::page_state::set_tool(
        s,
        CanvasTool::Brush(Brush { tool, area: None, hold: None, size: s.brush_size, stroke: Vec::new(), hover: None }),
    );
}

pub fn end(s: &mut State) {
    if matches!(s.tool, CanvasTool::Brush(_)) {
        crate::page_state::set_tool(s, CanvasTool::Move);
    }
}

pub fn resize(s: &mut State, factor: f32) {
    if let Some(b) = active_brush_mut(s) {
        b.size = (b.size * factor).clamp(*SIZES.start(), *SIZES.end()).round();
    }
}

/// The view as drawn (before the first frame places it, the fit it will get).
fn view(s: &State) -> Option<View> {
    let extent = match s.embed_sheet {
        Some(sh) => (sh.sheet_px.0.max(1.0) as u32, sh.sheet_px.1.max(1.0) as u32),
        None => s.image.as_ref()?.size(),
    };
    let v = if s.view.zoom > 0.0 { s.view } else { View::fit(extent, s.rect_px) };
    (v.zoom > 0.0 && s.scale > 0.0).then_some(v)
}

/// Canvas points → a point on the page as fractions of the rendered page (undoing the crop and
/// any Embed-sheet offset).
pub(crate) fn to_page(s: &State, p: [f32; 2]) -> Option<[f32; 2]> {
    let v = view(s)?;
    let page = doc::shown(s)?;
    let r = page.rendered.as_ref()?;
    let [ox, oy, _, _] = page.crop.map_or([0, 0, r.width, r.height], |c| crop_pixels(c, r.width, r.height));
    let off = s.embed_sheet.map_or([0.0, 0.0], |sh| [sh.offset_px.0, sh.offset_px.1]);
    let i = v.to_image([p[0] * s.scale, p[1] * s.scale], s.rect_px);
    Some([(i[0] - off[0] + ox as f32) / r.width as f32, (i[1] - off[1] + oy as f32) / r.height as f32])
}

/// A point on the page (fractions of the rendered page) → canvas points: `to_page` undone.
pub(crate) fn to_screen(s: &State, f: [f32; 2]) -> Option<[f32; 2]> {
    let v = view(s)?;
    let page = doc::shown(s)?;
    let r = page.rendered.as_ref()?;
    let [ox, oy, _, _] = page.crop.map_or([0, 0, r.width, r.height], |c| crop_pixels(c, r.width, r.height));
    let off = s.embed_sheet.map_or([0.0, 0.0], |sh| [sh.offset_px.0, sh.offset_px.1]);
    let i = [f[0] * r.width as f32 - ox as f32 + off[0], f[1] * r.height as f32 - oy as f32 + off[1]];
    let px = |k: usize, rect: f32| ((i[k] - v.center[k]) * v.zoom + rect / 2.0) / s.scale;
    Some([px(0, s.rect_px.0), px(1, s.rect_px.1)])
}

pub fn leave(s: &mut State) {
    if let Some(b) = active_brush_mut(s).filter(|b| b.stroke.is_empty()) {
        b.hover = None;
    }
}

pub fn hover(s: &mut State, p: PointerEvent, _: &mut Tx) {
    if let Some(b) = active_brush_mut(s) {
        b.hover = Some([p.x, p.y]);
    }
}

pub fn drag(s: &mut State, d: &Drag) {
    let Some(b) = active_brush_mut(s) else { return };
    let p = [d.x, d.y];
    b.hover = Some(p);
    let tool = b.tool;
    if tool == Tool::Area {
        select(s, d.phase, d.cancelled(), p);
        return;
    }
    match d.phase {
        Phase::Down => b.stroke = vec![p],
        Phase::Move => {
            let step = (b.size / 4.0).max(1.0);
            if b.stroke.last().is_none_or(|q| (q[0] - p[0]).hypot(q[1] - p[1]) >= step) {
                b.stroke.push(p);
            }
        }
        Phase::Up => {
            let mut stroke = std::mem::take(&mut b.stroke);
            if d.cancelled() || stroke.is_empty() { return; }
            let size = b.size;
            if stroke.last() != Some(&p) { stroke.push(p); }
            let Some(v) = view(s) else { return };
            let Some(r) = doc::shown(s).and_then(|page| page.rendered.as_ref()) else { return };
            let radius = size * s.scale / v.zoom / r.width.min(r.height) as f32;
            let Some(points) = stroke.iter().map(|&p| to_page(s, p)).collect::<Option<Vec<_>>>() else { return };
            commit(s, Mark::Stroke { points, radius, erase: tool == Tool::Erase });
        }
    }
}

/// Draws a box around an area, or changes the one there is: a corner by itself, or all of it.
fn select(s: &mut State, phase: Phase, cancelled: bool, p: [f32; 2]) {
    let Some(at) = to_page(s, p) else { return };
    let [l, t, r, b] = doc::shown(s).and_then(|page| page.crop).unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let inside = |[x, y]: [f32; 2]| [x.clamp(l, r), y.clamp(t, b)];
    match phase {
        Phase::Down => {
            let area = active_brush(s).and_then(|b| b.area);
            let hold = area.and_then(|area| {
                let near = corner_at(s, &area, p);
                (near.is_some() || holds(&area, at)).then_some(Hold { corner: near, area, from: at })
            });
            let Some(b) = active_brush_mut(s) else { return };
            b.hold = hold;
            if hold.is_none() {
                b.area = None;
                b.stroke = vec![p];
            }
        }
        Phase::Move => {
            let Some(brush) = active_brush_mut(s) else { return };
            let Some(Hold { corner, area, from }) = brush.hold else { return };
            let mut next = area;
            if let Some(i) = corner {
                next[i] = inside(at);
            } else {
                let room = |k: usize, lo: f32, hi: f32| {
                    let (least, most) = area.iter().fold((f32::MAX, f32::MIN), |(a, b), q| (a.min(q[k]), b.max(q[k])));
                    (at[k] - from[k]).clamp(lo - least, (hi - most).max(lo - least))
                };
                let by = [room(0, l, r), room(1, t, b)];
                next = area.map(|q| [q[0] + by[0], q[1] + by[1]]);
            }
            // A corner stops where the area would fold over itself.
            if convex(&next) {
                brush.area = Some(next);
            }
        }
        Phase::Up => {
            let Some(brush) = active_brush_mut(s) else { return };
            let start = std::mem::take(&mut brush.stroke).first().copied();
            if let Some(hold) = brush.hold.take() {
                if cancelled { brush.area = Some(hold.area); }
                return;
            }
            // A click beside the area only lets go of it.
            let Some(a) = start.filter(|a| !cancelled && (a[0] - p[0]).abs() >= 3.0 && (a[1] - p[1]).abs() >= 3.0) else { return };
            let Some(a) = to_page(s, a).map(inside) else { return };
            let c = inside(at);
            let (x0, x1, y0, y1) = (a[0].min(c[0]), a[0].max(c[0]), a[1].min(c[1]), a[1].max(c[1]));
            let area = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
            if let Some(brush) = active_brush_mut(s).filter(|_| convex(&area)) { brush.area = Some(area); }
        }
    }
}

/// The corner a press at `p` (canvas points) takes.
fn corner_at(s: &State, area: &Area, p: [f32; 2]) -> Option<usize> {
    let far = |i: usize| to_screen(s, area[i]).map_or(f32::MAX, |q| (q[0] - p[0]).hypot(q[1] - p[1]));
    (0..4).min_by(|&i, &j| far(i).total_cmp(&far(j))).filter(|&i| far(i) <= REACH)
}

/// The corner that is dragged, or that a press would take now.
fn lit_corner(s: &State, b: &Brush) -> Option<usize> {
    match b.hold {
        Some(hold) => hold.corner,
        None => b.area.as_ref().zip(b.hover).filter(|_| b.stroke.is_empty()).and_then(|(area, p)| corner_at(s, area, p)),
    }
}

/// What a drag from here does: pull a corner, move the area, or draw.
pub(crate) fn cursor(s: &State) -> rune::Cursor {
    let Some((b, area)) = active_brush(s).and_then(|b| Some((b, b.area?))) else { return rune::Cursor::Crosshair };
    if let Some(i) = lit_corner(s, b) {
        // Along the line from the middle of the area through its corner.
        let mid = |k: usize| area.iter().map(|q| q[k]).sum::<f32>() / 4.0;
        return crate::crop::diagonal((area[i][0] > mid(0)) == (area[i][1] > mid(1)));
    }
    let inside = b.hold.is_some() || b.hover.and_then(|p| to_page(s, p)).is_some_and(|p| holds(&area, p));
    if inside { rune::Cursor::Move } else { rune::Cursor::Crosshair }
}

/// On which side of each edge `at` lies.
fn sides(q: &Area, at: impl Fn(usize) -> [f32; 2]) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| {
        let ([a, b], [c, d], [e, f]) = (q[i], q[(i + 1) % 4], at(i));
        (c - a) * (f - b) - (d - b) * (e - a)
    })
}

/// Clockwise all around, as every new area is.
fn convex(q: &Area) -> bool {
    sides(q, |i| q[(i + 2) % 4]).iter().all(|&v| v > 0.0)
}

fn holds(q: &Area, p: [f32; 2]) -> bool {
    sides(q, |_| p).iter().all(|&v| v >= 0.0)
}

pub(crate) fn selecting(s: &State) -> bool {
    active_brush(s).is_some_and(|b| b.tool == Tool::Area)
}

/// Erases what is selected. Nothing on the page changes before this.
pub(crate) fn erase_area(s: &mut State) {
    if let Some(area) = active_brush_mut(s).and_then(|b| b.area.take()) {
        commit(s, Mark::WhiteArea(area));
    }
}

/// Lets go of the selected area. Whether there was one.
pub(crate) fn unselect(s: &mut State) -> bool {
    active_brush_mut(s).is_some_and(|b| b.area.take().is_some())
}

fn commit(s: &mut State, mark: Mark) {
    let label = match &mark {
        Mark::Stroke { erase: true, .. } => "eraser stroke",
        Mark::Stroke { erase: false, .. } => "spot removal",
        Mark::WhiteArea(_) => "erase area",
    };
    crate::history::transaction(s, label, |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return };
        // Switched off before: a new edit is seen together with the others.
        p.marks.splice(0..0, std::mem::take(&mut p.marks_aside));
        p.marks.push(mark);
        doc::remark_in(p, &cpu);
        let n = p.marks.len();
        doc::refresh_image(s, false);
        s.evict_to_budget(0);
        s.status = format!("{n} manual edit{} on this page. Ctrl+Z to undo.", if n == 1 { "" } else { "s" });
    });
}

/// Takes the last stroke back (Ctrl+Z). Whether there was one.
pub fn undo(s: &mut State) -> bool {
    if unselect(s) { return true; }
    let cpu = s.budgets.cpu.clone();
    let Some(p) = doc::shown_mut(s) else { return false };
    if p.marks.pop().is_none() {
        return false;
    }
    doc::remark_in(p, &cpu);
    doc::refresh_image(s, false);
    true
}

/// All edits by hand off, and on again as they were.
pub(crate) fn switch(s: &mut State) {
    end(s);
    crate::history::transaction(s, "toggle manual cleanup", |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return };
        std::mem::swap(&mut p.marks, &mut p.marks_aside);
        doc::remark_in(p, &cpu);
        crate::before::edited(s);
        doc::refresh_image(s, false);
    });
}

pub fn clear(s: &mut State) {
    unselect(s);
    crate::history::transaction(s, "clear manual cleanup", |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return };
        p.marks.clear();
        p.marks_aside.clear();
        doc::remark_in(p, &cpu);
        doc::refresh_image(s, false);
    });
}

/// The ring under the pointer and the stroke being painted.
pub fn overlay(s: &State) -> Option<El> {
    let b = active_brush(s)?;
    let r = b.size;
    let mut o = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).inert().clip_x().clip_y();
    if b.tool == Tool::Area {
        return Some(shape_preview(s, b, o));
    }
    let mut paint = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).opacity(0.45);
    for p in &b.stroke {
        paint = paint.child(el().absolute(p[0] - r, p[1] - r).w(2.0 * r).h(2.0 * r).radius(r).fill(rune::color::hex("#ff4050").unwrap_or(rune::Color::WHITE)));
    }
    o = o.child(paint);
    if let Some(p) = b.hover {
        // Two rings, dark and light, so it shows on paper and on ink.
        o = o
            .child(el().absolute(p[0] - r - 1.0, p[1] - r - 1.0).w(2.0 * r + 2.0).h(2.0 * r + 2.0).radius(r + 1.0).border(1.0, rune::Color::BLACK.alpha(0.6)))
            .child(el().absolute(p[0] - r, p[1] - r).w(2.0 * r).h(2.0 * r).radius(r).border(1.0, rune::Color::WHITE));
    }
    Some(o)
}

/// The selected area stays on its place of the page when the view zooms.
fn shape_preview(s: &State, brush: &Brush, overlay: El) -> El {
    let ink = rune::color::hex("#18181b").unwrap();
    let blue = rune::color::hex("#2563eb").unwrap();
    let pts: Vec<[f32; 2]> = match (brush.stroke.first(), brush.hover, brush.area) {
        (Some(&[x, y]), Some(p), _) => vec![[x, y], [p[0], y], p, [x, p[1]]],
        (_, _, Some(area)) => area.iter().filter_map(|&p| to_screen(s, p)).collect(),
        _ => return overlay,
    };
    let mut handles = Vec::new();
    if brush.stroke.is_empty() {
        let lit = lit_corner(s, brush);
        for (i, &[x, y]) in pts.iter().enumerate() {
            // Blue in white in a dark line: found on paper and on ink. Larger once it can be taken.
            let r = if lit == Some(i) { 11.0 } else { 7.0 };
            let disc = |r: f32| el().absolute(x - r, y - r).w(2.0 * r).h(2.0 * r).radius(r);
            handles.push(disc(r + 1.0).fill(ink.alpha(0.55)));
            handles.push(disc(r).fill(blue).border(2.0, rune::Color::WHITE));
        }
    }
    let paint = canvas_with(move |_, _| {
        let mut path = rune::Path::new().move_to(pts[0]);
        for &p in &pts[1..] { path = path.line_to(p); }
        let path = path.close();
        // Dark on light, so it shows on paper and on ink.
        Shape::new().fill_path(&path, blue.alpha(0.18))
            .stroke_path(&path, 3.0, LineCap::Round, rune::Color::WHITE)
            .stroke_path(&path, 1.5, LineCap::Round, ink)
    });
    overlay.child(paint.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))).children(handles)
}

/// Keep the canvas clear all the way to its edges. The controls live in Clean up.
pub fn controls(s: &State, k: &Kit) -> El {
    use crate::{icons, ui::hint};
    let (marks, aside) = doc::shown(s).map_or((0, 0), |p| (p.marks.len(), p.marks_aside.len()));
    let active = active_brush(s).map(|b| b.tool);
    let tools = [
        (Tool::Heal, "Spot remover", "tool-heal", &icons::BANDAGE),
        (Tool::Erase, "Eraser", "tool-erase", &icons::ERASER),
        (Tool::Area, "Select an area", "tool-area", &icons::CORNERS),
    ];
    let film = doc::shown(s).is_some_and(|p| p.film());
    let mut grid = row().w_full().equal_columns(if film { 1 } else { 2 }).gap(8.0);
    let span = |i: usize| if i == 2 { 2 } else { 1 };
    if let Some(i) = tools.iter().position(|t| Some(t.0) == active) {
        grid = grid.child(shinscan_settings::selection(k).key("brush-indicator").grid_place(i % 2, span(i), i / 2, 1));
    }
    for (i, (which, name, key, icon)) in tools.into_iter().take(if film { 1 } else { 3 }).enumerate() {
        let button = Button::new(name).icon(icon)
            .pressed(active == Some(which)).on_press(move |s: &mut State| choose(s, which))
            .dress(k, Style::Quiet).key(key).grid_place(i % 2, span(i), i / 2, 1).w_full().border(1.0, crate::chrome::look(k).edge);
        grid = grid.child(button);
    }
    // Reveal the new controls inside the space being opened for them. Stable
    // keys keep the action row alive when the radius slider comes and goes.
    let mut body = col().w_full().gap(8.0).clip_y().child(grid);
    if let Some(b) = active_brush(s) {
        let help = match b.tool {
            Tool::Heal => "Brush over a mark. The paper around it fills the spot.",
            Tool::Erase => "Brush over anything to paint it white.",
            Tool::Area if b.area.is_some() => "Drag a blue corner to fit a slanted edge, or drag inside to move it all.",
            Tool::Area => "Drag a box around what should go, then press Delete.",
        };
        body = body.child(crate::ui::reveal_form(hint(k, help).key(format!("help-{:?}", b.tool))));
        if b.tool == Tool::Area {
            body = body.children(b.area.map(|_| crate::ui::reveal_form(Button::new("Erase area").icon(&icons::ERASER)
                .shortcut("Delete").help("Makes the selected area white").on_press(erase_area).dress(k, Style::Bordered).key("erase-area").w_full())));
        } else {
            let size = Slider::new("brush-size", b.size).range(SIZES)
                .label("Brush radius".to_owned()).hide_label().value_text(format!("{:.0} pt", b.size)).fill()
                .on_change(|s: &mut State, v, _| {
                    if let Some(b) = active_brush_mut(s) { b.size = v.round(); }
                }).build(k);
            body = body.child(crate::ui::reveal_form(row().key("brush-radius").w_full().center_y().gap(8.0)
                .child(text(format!("Radius  {:.0}", b.size)).font(k.ty.text_small).color(k.c.text_base))
                .child(col().w(0.0).grow(1.0).child(size).help("Use [ and ] to resize the brush"))));
        }
    } else if marks + aside == 0 {
        let help = if film { "Brush away small marks on the frame." } else { "Remove marks or erase a dark page edge." };
        return body.child(crate::ui::reveal_form(hint(k, help).key("brush-idle")));
    }
    if marks + aside > 0 {
        let note = match marks + aside {
            1 => "One spot cleaned".to_owned(),
            n => format!("{n} spots cleaned"),
        };
        body = body.child(crate::chrome::switch_row(k, "Edits by hand", &note, marks > 0, switch).key("marks-switch"));
    }
    let pending = active_brush(s).is_some_and(|b| b.area.is_some());
    let mut actions = row().key("brush-actions").w_full().center_y().gap(crate::chrome::px(20.0))
        .child(Button::new("Undo").disabled(!pending && marks == 0)
            .shortcut("Ctrl+Z").help("Takes the last edit back").on_press(|s: &mut State| { undo(s); }).dress(k, Style::Text).key("undo-mark"))
        .child(Button::new("Clear all").disabled(marks + aside == 0)
            .help("Remove all manual cleanup on this page").on_press(clear).dress(k, Style::Text).key("clear-marks"));
    if active.is_some() {
        actions = actions.child(col().grow(1.0)).child(Button::new("Done")
            .shortcut("Esc").help("Return to moving the page").on_press(end).dress(k, Style::Primary).key("finish-tool"));
    }
    body.child(crate::ui::reveal_form(actions))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{ColorMode, ScanRequest, Source};
    use shinscan_image::Image16;

    #[test]
    fn a_selected_area_changes_nothing_until_it_is_erased() {
        let mut s = crate::initial_state();
        let gray = Image16 { width: 100, height: 100, data: vec![20_000; 100 * 100 * 4], srgb: true };
        let req = ScanRequest { source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let mut page = doc::new_page(&mut s, gray.clone(), req, String::new());
        let id = page.id;
        page.opts = None;
        s.pages.push(page);
        doc::render_now(&mut s, id);
        doc::select(&mut s, 0);
        // One canvas point is one pixel of the page.
        (s.scale, s.rect_px) = (1.0, (100.0, 100.0));
        s.view = View { center: [50.0, 50.0], zoom: 1.0 };
        let drag = |s: &mut State, from: [f32; 2], to: [f32; 2], cancelled: bool| {
            select(s, Phase::Down, false, from);
            select(s, Phase::Move, false, to);
            select(s, Phase::Up, cancelled, to);
        };
        let area = |s: &State| active_brush(s).unwrap().area.map(|q| q.map(|p| p.map(|v| (v * 100.0).round() as i32)));
        let pixels = |s: &State| crate::wide(&doc::shown(s).unwrap().image().unwrap()).data;
        choose(&mut s, Tool::Area);

        drag(&mut s, [60.0, 70.0], [20.0, 30.0], false);
        assert_eq!(area(&s), Some([[20, 30], [60, 30], [60, 70], [20, 70]]), "drawn from any corner");
        // The pointer tells what a drag from there does.
        use rune::Cursor::{Crosshair, Move, ResizeNesw, ResizeNwse};
        for (at, corner, shape) in [([20.0, 30.0], Some(0), ResizeNwse), ([60.0, 31.0], Some(1), ResizeNesw), ([61.0, 72.0], Some(2), ResizeNwse),
            ([40.0, 50.0], None, Move), ([90.0, 90.0], None, Crosshair)] {
            active_brush_mut(&mut s).unwrap().hover = Some(at);
            assert_eq!((lit_corner(&s, active_brush(&s).unwrap()), cursor(&s)), (corner, shape), "{at:?}");
        }
        drag(&mut s, [60.0, 31.0], [60.0, 41.0], false);
        let slanted = Some([[20, 30], [60, 41], [60, 70], [20, 70]]);
        assert_eq!(area(&s).map(|q| q[0]), slanted.map(|q| q[0]));
        assert_eq!(area(&s).map(|q| q[1]), slanted.map(|q| q[1]), "one corner by itself");
        drag(&mut s, [60.0, 41.0], [5.0, 95.0], false);
        assert_eq!(area(&s), slanted, "never folded over itself");
        drag(&mut s, [40.0, 60.0], [90.0, 60.0], true);
        assert_eq!(area(&s), slanted, "a cancelled drag puts it back");
        drag(&mut s, [40.0, 60.0], [99.0, 60.0], false);
        assert_eq!(area(&s).map(|q| q[2]), Some([100, 70]), "moved whole, and stays on the page");
        assert!(doc::shown(&s).unwrap().marks.is_empty() && pixels(&s) == gray.data);

        erase_area(&mut s);
        let data = pixels(&s);
        let white = |x: usize, y: usize| data[(y * 100 + x) * 4] == u16::MAX;
        assert!(white(80, 60) && white(62, 35) && !white(97, 33) && !white(50, 60));
        assert_eq!(area(&s), None);
        erase_area(&mut s);
        assert_eq!((s.pages.len(), s.pages[0].marks.len()), (1, 1), "nothing selected, nothing erased");
        assert!(undo(&mut s));
        assert_eq!(pixels(&s), gray.data);

        // Beside the area, a click only lets go of it.
        drag(&mut s, [20.0, 20.0], [40.0, 40.0], false);
        drag(&mut s, [80.0, 80.0], [80.0, 80.0], false);
        assert_eq!(area(&s), None);

        // The crop box has the same pointers.
        crate::crop::begin_with(&mut s, [0.2, 0.2, 0.8, 0.8]);
        s.view = View { center: [50.0, 50.0], zoom: 1.0 };
        for (at, shape) in [([21.0, 79.0], ResizeNesw), ([80.0, 81.0], ResizeNwse), ([20.0, 50.0], rune::Cursor::ResizeEw),
            ([50.0, 80.0], rune::Cursor::ResizeNs), ([50.0, 50.0], Move), ([5.0, 5.0], Crosshair)] {
            crate::crop::hover(&mut s, Some(at));
            assert_eq!(crate::crop::cursor(&s), shape, "{at:?}");
        }
    }
}
