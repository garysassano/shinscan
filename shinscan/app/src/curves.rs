//! The tone-curve editor (DESIGN §6, G6), ported from the spike `spikes/rune-curves-g6/`: a
//! square plot over a faint GPU histogram, the curve drawn as exact Béziers of the same spline
//! the shader evaluates (`shinscan_image::Curve`), and one drag that adds, moves and deletes:
//!
//! - press on the curve or empty space: a point is added there and follows the pointer;
//! - press a point: drag it (Shift: a quarter as fast); Esc while dragging puts it back;
//! - double-click a point, or drag it off the plot and let go: it goes (the ends stay);
//! - with the plot focused: arrows nudge the selected point (Shift: 10 steps), Delete removes it,
//!   `[` / `]` select the previous / next point.
//!
//! The readout says what the pointer or the selected point does, in 0–255 steps.
//!
//! A switch above the plot picks the curve edited: RGB (all channels, applied last) or the red,
//! green or blue channel's own (applied before it, as in Photoshop). The other curves that bend
//! show faintly in their colours.

use crate::chrome::{Dress as _, Style};
use rune::{Color, Cursor, Drag, El, Key, LineCap, Phase, PointerEvent, Shape, Tx, canvas_with, col, el, row, text};
use rune_kit::{Button, Kit};
use shinscan_gpu as gw;
use shinscan_image::{CURVE_MAX, Curve, Tone};

use crate::page_state::{ToneEdit, edit_tone, edit_tone_coalesced};
use crate::{State, gpu};

/// Smallest x gap between neighbouring points.
const GAP: f32 = 0.01;
/// Hit radius for a point, in points.
const HIT: f32 = 9.0;
/// Dragging an inner point this far outside the plot (points) deletes it on release.
const TEAR_OFF: f32 = 28.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CurveEdit {
    /// The curve edited: 0 the RGB curve, 1–3 the red, green, blue channel's.
    channel: usize,
    selected: Option<usize>,
    /// Pointer in curve units while over the plot.
    hover: Option<[f32; 2]>,
    grab: Option<Grab>,
}

#[derive(Clone, Debug, PartialEq)]
struct Grab {
    i: usize,
    start: [f32; 2],
    before: Curve,
    /// Dragged outside: the point goes on release.
    tearing: bool,
}

const CHANNELS: [&str; 4] = ["RGB", "Red", "Green", "Blue"];

fn curve_of(t: &Tone, ch: usize) -> Curve {
    match ch {
        0 => t.curve,
        c => t.channel_curves[c - 1],
    }
}

fn insert(pts: &mut Vec<[f32; 2]>, x: f32, y: f32) -> Option<usize> {
    if pts.len() >= CURVE_MAX {
        return None;
    }
    let i = pts.partition_point(|p| p[0] < x);
    let near = |j: usize| pts.get(j).is_some_and(|p| (p[0] - x).abs() < GAP);
    if near(i) || (i > 0 && near(i - 1)) {
        return None;
    }
    pts.insert(i, [x, y.clamp(0.0, 1.0)]);
    Some(i)
}

/// Moves point `i`, keeping x between its neighbours and both coordinates in 0..1.
fn set(pts: &mut [[f32; 2]], i: usize, p: [f32; 2]) {
    let lo = if i == 0 { 0.0 } else { pts[i - 1][0] + GAP };
    let hi = if i + 1 == pts.len() { 1.0 } else { pts[i + 1][0] - GAP };
    pts[i] = [p[0].clamp(lo, hi.max(lo)), p[1].clamp(0.0, 1.0)];
}

/// Removes an inner point (the ends stay). Whether it went.
fn remove(pts: &mut Vec<[f32; 2]>, i: usize) -> bool {
    if i == 0 || i + 1 >= pts.len() {
        return false;
    }
    pts.remove(i);
    true
}

/// The point within the hit radius of `p` (curve units) on a `w`×`h` plot, nearest first.
fn nearest(pts: &[[f32; 2]], p: [f32; 2], w: f32, h: f32) -> Option<usize> {
    pts.iter()
        .enumerate()
        .map(|(i, q)| (i, ((q[0] - p[0]) * w).hypot((q[1] - p[1]) * h)))
        .filter(|(_, d)| *d <= HIT)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

fn drag(s: &mut State, d: &Drag) {
    let (w, h) = (d.w.max(1.0), d.h.max(1.0));
    let p = [d.x / w, 1.0 - d.y / h];
    let ch = s.curve_edit.channel;
    let tone = s.shown_tone();
    let mut pts = curve_of(&tone, ch).points();
    match d.phase {
        Phase::Down => {
            let before = curve_of(&tone, ch);
            let hit = nearest(&pts, p, w, h);
            if d.clicks == 2 {
                if let Some(i) = hit
                    && remove(&mut pts, i)
                {
                    s.curve_edit.selected = Some(i - 1);
                    s.curve_edit.grab = None;
                    edit_tone(s, ToneEdit::SetCurve { channel: ch, curve: Curve::new(&pts) });
                }
                return;
            }
            let i = match hit {
                Some(i) => i,
                None => {
                    let x = p[0].clamp(0.0, 1.0);
                    let on = before.eval(x);
                    // Near the curve: on it, so a click doesn't kink it.
                    let y = if ((on - p[1]) * h).abs() < 12.0 { on } else { p[1] };
                    let Some(i) = insert(&mut pts, x, y) else { return };
                    i
                }
            };
            s.curve_edit.selected = Some(i);
            s.curve_edit.grab = Some(Grab { i, start: pts[i], before, tearing: false });
        }
        Phase::Move => {
            let Some(g) = s.curve_edit.grab.as_mut() else { return };
            let fine = if d.press_mods().shift { 0.25 } else { 1.0 };
            let to = [g.start[0] + d.dx * fine / w, g.start[1] - d.dy * fine / h];
            let end = g.i == 0 || g.i + 1 == pts.len();
            g.tearing = !end && (d.y < -TEAR_OFF || d.y > h + TEAR_OFF || d.x < -TEAR_OFF || d.x > w + TEAR_OFF);
            set(&mut pts, g.i, to);
        }
        Phase::Up => {
            let Some(g) = s.curve_edit.grab.take() else { return };
            if d.cancelled() {
                edit_tone_coalesced(s, ToneEdit::SetCurve { channel: ch, curve: g.before }, true);
                return;
            }
            if g.tearing && remove(&mut pts, g.i) {
                s.curve_edit.selected = None;
            }
        }
    }
    edit_tone_coalesced(s, ToneEdit::SetCurve { channel: ch, curve: Curve::new(&pts) }, d.phase == Phase::Up);
}

fn key(s: &mut State, ev: &rune::KeyEvent) -> bool {
    let Some(i) = s.curve_edit.selected else { return false };
    let ch = s.curve_edit.channel;
    let tone = s.shown_tone();
    let mut pts = curve_of(&tone, ch).points();
    if i >= pts.len() {
        return false;
    }
    let step = if ev.mods.shift { 10.0 / 255.0 } else { 1.0 / 255.0 };
    let p = pts[i];
    match &ev.key {
        Key::Left => set(&mut pts, i, [p[0] - step, p[1]]),
        Key::Right => set(&mut pts, i, [p[0] + step, p[1]]),
        Key::Up => set(&mut pts, i, [p[0], p[1] + step]),
        Key::Down => set(&mut pts, i, [p[0], p[1] - step]),
        Key::Delete | Key::Backspace => {
            if remove(&mut pts, i) {
                s.curve_edit.selected = Some(i - 1);
            }
        }
        Key::Text(t) if t.as_str() == "[" || t.as_str() == "]" => {
            let n = pts.len();
            s.curve_edit.selected = Some(if t.as_str() == "]" { (i + 1) % n } else { (i + n - 1) % n });
        }
        _ => return false,
    }
    edit_tone(s, ToneEdit::SetCurve { channel: ch, curve: Curve::new(&pts) });
    true
}

/// The curve over the whole plot: flat to the first point, the spline's Béziers, flat after.
fn curve_path(c: &Curve, to: &dyn Fn([f32; 2]) -> [f32; 2]) -> rune::Path {
    let segs = c.beziers();
    if segs.is_empty() {
        return rune::Path::new().move_to(to([0.0, 0.0])).line_to(to([1.0, 1.0]));
    }
    let (first, last) = (segs[0][0], segs[segs.len() - 1][3]);
    let clamp = |p: [f32; 2]| [p[0], p[1].clamp(0.0, 1.0)];
    let mut path = rune::Path::new().move_to(to([0.0, first[1]])).line_to(to(first));
    for [_, c1, c2, p1] in segs {
        path = path.cubic_to(to(clamp(c1)), to(clamp(c2)), to(p1));
    }
    path.line_to(to([1.0, last[1]]))
}

fn circle(c: [f32; 2], r: f32) -> rune::Path {
    let k = 0.552_284_8 * r;
    let [x, y] = c;
    rune::Path::new()
        .move_to([x + r, y])
        .cubic_to([x + r, y + k], [x + k, y + r], [x, y + r])
        .cubic_to([x - k, y + r], [x - r, y + k], [x - r, y])
        .cubic_to([x - r, y - k], [x - k, y - r], [x, y - r])
        .cubic_to([x + k, y - r], [x + r, y - k], [x + r, y])
        .close()
}

/// The Curve section: readout, the plot over the histogram, Reset.
pub fn group(s: &State, k: &Kit, side: f32) -> El {
    let e = &s.curve_edit;
    let ch = e.channel;
    let tone = s.shown_tone();
    let curve = curve_of(&tone, ch);
    let pts = curve.points();
    let v = |f: f32| (f * 255.0).round() as i32;
    let words = match (e.hover, e.selected) {
        (Some(h), _) if (0.0..=1.0).contains(&h[0]) => format!("In {}  →  Out {}", v(h[0]), v(curve.eval(h[0]).clamp(0.0, 1.0))),
        (_, Some(i)) if i < pts.len() => format!("Point {} of {}  ·  In {}  ·  Out {}", i + 1, pts.len(), v(pts[i][0]), v(pts[i][1])),
        _ => "Click to add a point".to_owned(),
    };
    let tearing = e.grab.as_ref().filter(|g| g.tearing).map(|g| g.i);
    let (selected, hover) = (e.selected, e.hover);
    let tint = |c: usize| match c {
        1 => rune::color::hex("#e5484d").unwrap_or(k.c.text_base),
        2 => rune::color::hex("#30a46c").unwrap_or(k.c.text_base),
        3 => rune::color::hex("#3e63dd").unwrap_or(k.c.text_base),
        _ => k.c.text_base,
    };
    let (color, grid, diag, ring, bg) = (tint(ch), k.c.border_weak, k.c.border_base, k.c.text_strong, k.c.bg_deep);
    // The other curves that bend, faintly behind the edited one.
    let others: Vec<(Curve, Color)> = (0..4).filter(|&c| c != ch).map(|c| (curve_of(&tone, c), tint(c))).filter(|(c, _)| !c.is_identity()).collect();
    let hot = hover.and_then(|h| nearest(&pts, h, side, side));
    let paint = canvas_with(move |[w, h], _| {
        let to = |p: [f32; 2]| [p[0] * w, (1.0 - p[1]) * h];
        let mut sh = Shape::new();
        for q in 1..4 {
            let f = q as f32 / 4.0;
            sh = sh.line([f * w, 0.0], [f * w, h], 1.0, LineCap::Butt, grid);
            sh = sh.line([0.0, f * h], [w, f * h], 1.0, LineCap::Butt, grid);
        }
        sh = sh.line([0.0, h], [w, 0.0], 1.0, LineCap::Butt, diag);
        for (c, col) in &others {
            sh = sh.stroke_path(&curve_path(c, &to), 1.5, LineCap::Round, col.alpha(0.35));
        }
        // Without a point being torn off, so the result shows before release.
        let shown = match tearing {
            Some(t) => {
                let mut p = pts.clone();
                p.remove(t);
                Curve::new(&p)
            }
            None => curve,
        };
        sh = sh.stroke_path(&curve_path(&shown, &to), 2.0, LineCap::Round, color);
        if let Some(hv) = hover {
            let x = hv[0].clamp(0.0, 1.0);
            let at = to([x, shown.eval(x).clamp(0.0, 1.0)]);
            sh = sh.line([at[0], 0.0], [at[0], h], 1.0, LineCap::Butt, ring.alpha(0.25));
            sh = sh.fill_path(&circle(at, 2.5), ring.alpha(0.8));
        }
        for (i, p) in pts.iter().enumerate() {
            let at = to(*p);
            let r = if hot == Some(i) || selected == Some(i) { 6.0 } else { 4.5 };
            if tearing == Some(i) {
                sh = sh.stroke_path(&circle(at, r), 1.5, LineCap::Round, ring.alpha(0.35));
                continue;
            }
            sh = sh.fill_path(&circle(at, r + 1.5), bg);
            sh = sh.fill_path(&circle(at, r), if selected == Some(i) { color } else { bg });
            sh = sh.stroke_path(&circle(at, r), 1.5, LineCap::Round, if selected == Some(i) { ring } else { color });
        }
        sh
    })
    .key("curve-paint")
    .absolute(0.0, 0.0)
    .w_full()
    .h_full()
    .a11y_hidden();
    let backdrop = if s.image.is_some() { gw::slot(s.gpu_ready, gpu::CURVE_SLOT, "curve-hist", col) } else { col().fill(Color::TRANSPARENT) };
    let plot = el()
        .key("curve-plot")
        .w(side)
        .h(side)
        .hit_slop(6.0)
        .radius(6.0)
        .fill(k.c.bg_deep)
        .role("slider")
        .label(match ch {
            0 => "Tone curve",
            1 => "Red curve",
            2 => "Green curve",
            _ => "Blue curve",
        })
        .help("Tone curve: click to add a point and drag it; drag a point off or double-click it to remove it. Arrows nudge the selected point")
        .focusable(true)
        .cursor(if hot.is_some() || e.grab.is_some() { Cursor::Grab } else { Cursor::Crosshair })
        .child(backdrop.absolute(0.0, 0.0).w_full().h_full())
        .child(paint)
        .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| drag(s, d))
        .on_pointer_move_local(|s: &mut State, p: PointerEvent, _: &mut Tx| {
            s.curve_edit.hover = Some([p.x / p.w.max(1.0), 1.0 - p.y / p.h.max(1.0)]);
        })
        .on_hover_change(|s: &mut State, inside: bool, _: &mut Tx| {
            if !inside {
                s.curve_edit.hover = None;
            }
        })
        .on_key(|s: &mut State, ev: &rune::KeyEvent, _: &mut Tx| key(s, ev));
    let channels = shinscan_settings::segments(k, "Curve for", &CHANNELS, Some(ch), &[], |s: &mut State, c| {
        s.curve_edit = CurveEdit { channel: c, ..CurveEdit::default() };
    });
    col()
        .w_full()
        .gap(6.0)
        .child(channels)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text(words).font(k.ty.text_small).color(k.c.text_muted).truncate().grow(1.0).min_w(0.0)
                    .help("Drag a point off the curve, or double-click it, to remove it"))
                .child(
                    Button::new("Reset")
                        .disabled(curve.is_identity())
                        .help("Straighten this curve")
                        .on_press(|s: &mut State| {
                            let ch = s.curve_edit.channel;
                            edit_tone(s, ToneEdit::ResetCurve { channel: ch });
                            s.curve_edit = CurveEdit { channel: ch, ..CurveEdit::default() };
                        })
                        .dress(k, Style::Text),
                ),
        )
        .child(plot)
}
