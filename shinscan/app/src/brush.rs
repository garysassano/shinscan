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
enum Tool { Heal, Erase, Box, Corners }

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Brush {
    tool: Tool,
    corners: Vec<[f32; 2]>,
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
        CanvasTool::Brush(Brush { tool, corners: Vec::new(), size: s.brush_size, stroke: Vec::new(), hover: None }),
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
    if tool == Tool::Corners {
        if d.phase == Phase::Up && !d.cancelled() {
            let Some(point) = to_page(s, p) else { return };
            let b = active_brush_mut(s).unwrap();
            b.corners.push(point);
            if let [a, b, c, d] = b.corners.as_slice() {
                let area = [*a, *b, *c, *d];
                active_brush_mut(s).unwrap().corners.clear();
                commit_area(s, area);
            }
        }
        return;
    }
    match d.phase {
        Phase::Down => b.stroke = vec![p],
        Phase::Move => {
            let step = (b.size / 4.0).max(1.0);
            if tool != Tool::Box && b.stroke.last().is_none_or(|q| (q[0] - p[0]).hypot(q[1] - p[1]) >= step) {
                b.stroke.push(p);
            }
        }
        Phase::Up => {
            let mut stroke = std::mem::take(&mut b.stroke);
            if d.cancelled() || stroke.is_empty() { return; }
            let size = b.size;
            if tool == Tool::Box {
                let [x, y] = stroke[0];
                if (x - p[0]).abs() < 1.0 || (y - p[1]).abs() < 1.0 { return; }
                let (Some([l, t]), Some([r, b])) = (to_page(s, [x, y]), to_page(s, p)) else { return };
                commit_area(s, [[l, t], [r, t], [r, b], [l, b]]);
            } else {
                if stroke.last() != Some(&p) { stroke.push(p); }
                let Some(v) = view(s) else { return };
                let Some(r) = doc::shown(s).and_then(|page| page.rendered.as_ref()) else { return };
                let radius = size * s.scale / v.zoom / r.width.min(r.height) as f32;
                let Some(points) = stroke.iter().map(|&p| to_page(s, p)).collect::<Option<Vec<_>>>() else { return };
                commit(s, Mark::Stroke { points, radius, erase: tool == Tool::Erase });
            }
        }
    }
}

fn commit_area(s: &mut State, mut q: [[f32; 2]; 4]) {
    let Some(page) = doc::shown(s) else { return };
    let [l, t, r, b] = page.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    for point in &mut q {
        point[0] = point[0].clamp(l, r);
        point[1] = point[1].clamp(t, b);
    }
    // A user picking opposite corners out of order should never get a bow-tie fill.
    let turns = [0, 1, 2, 3].map(|i| {
        let [a, b] = q[i];
        let [c, d] = q[(i+1)%4];
        let [e, f] = q[(i+2)%4];
        (c-a)*(f-b) - (d-b)*(e-a)
    });
    if turns.iter().all(|&x| x > 0.0) || turns.iter().all(|&x| x < 0.0) {
        commit(s, Mark::WhiteArea(q));
    } else {
        s.status = "Choose four different corners in order around the area.".into();
    }
}

fn commit(s: &mut State, mark: Mark) {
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
}

/// Takes the last stroke back (Ctrl+Z). Whether there was one.
pub fn undo(s: &mut State) -> bool {
    if active_brush_mut(s).is_some_and(|b| b.corners.pop().is_some()) { return true; }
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
    let cpu = s.budgets.cpu.clone();
    let Some(p) = doc::shown_mut(s) else { return };
    std::mem::swap(&mut p.marks, &mut p.marks_aside);
    doc::remark_in(p, &cpu);
    crate::before::edited(s);
    doc::refresh_image(s, false);
}

pub fn clear(s: &mut State) {
    if let Some(b) = active_brush_mut(s) { b.corners.clear(); }
    let cpu = s.budgets.cpu.clone();
    let Some(p) = doc::shown_mut(s) else { return };
    p.marks.clear();
    p.marks_aside.clear();
    doc::remark_in(p, &cpu);
    doc::refresh_image(s, false);
}

/// The ring under the pointer and the stroke being painted.
pub fn overlay(s: &State) -> Option<El> {
    let b = active_brush(s)?;
    let r = b.size;
    let mut o = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).inert().clip_x().clip_y();
    if matches!(b.tool, Tool::Corners | Tool::Box) {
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

/// Retain the picked corners in page coordinates when the view zooms.
fn shape_preview(s: &State, brush: &Brush, mut overlay: El) -> El {
    let mut pts: Vec<_> = brush.corners.iter().filter_map(|&p| to_screen(s, p)).collect();
    let ink = rune::color::hex("#18181b").unwrap();
    for &[x, y] in &pts {
        overlay = overlay.child(el().absolute(x-4.0, y-4.0).w(8.0).h(8.0).radius(4.0)
            .fill(ink).border(1.0, rune::Color::WHITE));
    }
    if let Some(p) = brush.hover {
        if let Some(&[x, y]) = brush.stroke.first() {
            pts = vec![[x,y], [p[0],y], p, [x,p[1]]];
        } else {
            pts.push(p);
        }
    }
    if pts.len() < 2 { return overlay; }
    let paint = canvas_with(move |_, _| {
        let mut path = rune::Path::new().move_to(pts[0]);
        for &p in &pts[1..] { path = path.line_to(p); }
        let mut shape = Shape::new();
        if pts.len() >= 3 {
            path = path.close();
            shape = shape.fill_path(&path, rune::Color::WHITE.alpha(0.28));
        }
        shape.stroke_path(&path, 1.5, LineCap::Round, ink)
    });
    overlay.child(paint.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
}

/// Keep the canvas clear all the way to its edges. The controls live in Clean up.
pub fn controls(s: &State, k: &Kit) -> El {
    use crate::{icons, ui::hint};
    let (marks, aside) = doc::shown(s).map_or((0, 0), |p| (p.marks.len(), p.marks_aside.len()));
    let active = active_brush(s).map(|b| b.tool);
    let tools = [
        (Tool::Heal, "Heal", "tool-heal", &icons::BRUSH),
        (Tool::Erase, "Eraser", "tool-erase", &icons::ERASER),
        (Tool::Box, "Rectangle", "tool-box", &icons::RECTANGLE),
        (Tool::Corners, "4 corners", "tool-corners", &icons::CORNERS),
    ];
    let film = doc::shown(s).is_some_and(|p| p.film());
    let mut grid = row().w_full().equal_columns(if film { 1 } else { 2 }).gap(8.0);
    if let Some(i) = tools.iter().position(|t| Some(t.0) == active) {
        grid = grid.child(shinscan_settings::selection(k).key("brush-indicator").grid_place(i % 2, 1, i / 2, 1));
    }
    for (i, (which, name, key, icon)) in tools.into_iter().take(if film { 1 } else { 4 }).enumerate() {
        let button = Button::new(name).icon(icon)
            .pressed(active == Some(which)).on_press(move |s: &mut State| choose(s, which))
            .dress(k, Style::Quiet).key(key).grid_place(i % 2, 1, i / 2, 1).w_full().h(crate::chrome::px(36.0)).radius(crate::chrome::px(8.0)).border(1.0, crate::chrome::look(k).edge);
        grid = grid.child(button);
    }
    // Reveal the new controls inside the space being opened for them. Stable
    // keys keep the action row alive when the radius slider comes and goes.
    let mut body = col().w_full().gap(8.0).clip_y().child(grid);
    if let Some(b) = active_brush(s) {
        let help = match b.tool {
            Tool::Heal => "Brush over a mark to fill it from nearby paper.".to_owned(),
            Tool::Erase => "Brush over unwanted marks to paint them white.".to_owned(),
            Tool::Box => "Drag across a border or mark to erase it to white.".to_owned(),
            Tool::Corners => format!("Click four corners in order around the area to erase it to white. {} of 4 selected.", b.corners.len()),
        };
        body = body.child(crate::ui::reveal_form(hint(k, help).key(format!("help-{:?}", b.tool))));
        if matches!(b.tool, Tool::Erase | Tool::Heal) {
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
            1 => "One spot healed or erased".to_owned(),
            n => format!("{n} spots healed or erased"),
        };
        body = body.child(crate::chrome::switch_row(k, "Edits by hand", &note, marks > 0, switch).key("marks-switch"));
    }
    let pending = active_brush(s).is_some_and(|b| !b.corners.is_empty());
    let mut actions = row().key("brush-actions").w_full().center_y().gap(4.0)
        .child(Button::new("Undo").disabled(!pending && marks == 0)
            .help("Undo a corner or the last edit (Ctrl+Z)").on_press(|s: &mut State| { undo(s); }).dress(k, Style::Quiet).key("undo-mark"))
        .child(Button::new("Clear all").disabled(marks + aside == 0)
            .help("Remove all manual cleanup on this page").on_press(clear).dress(k, Style::Quiet).key("clear-marks"));
    if active.is_some() {
        actions = actions.child(col().grow(1.0)).child(Button::new("Done")
            .help("Return to moving the page (Esc)").on_press(end).dress(k, Style::Primary).key("finish-tool"));
    }
    body.child(crate::ui::reveal_form(actions))
}
