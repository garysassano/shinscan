//! Tone-curve editor: a `Curve` model (control points), the editor's widget state, and the
//! `CurveEditor` element builder.
//!
//! Drawing: one `canvas_with` shape sized from layout (grid, ghost curves, the curve as exact
//! Béziers from the spline, points, hover crosshair). An optional GPU histogram sits underneath
//! as an effect slot (any `El` passed to `backdrop`). Input: one `on_drag` on the plot does add,
//! drag and delete; `on_pointer_move_local` drives the readout; keys nudge and delete.
//!
//! Undo: the editor never keeps history. When a gesture (or a key) changes the curve it calls
//! `on_commit(state, before)` once, with the curve as it was before the gesture, so the app pushes
//! one undo entry per drag, not per mouse move. Escape during a drag restores `before`.

use std::rc::Rc;

use rune::{Color, Cursor, Drag, El, Key, LineCap, Phase, Shape, Tx, canvas_with, col, el, row, text};
use rune_kit::Kit;

use crate::spline::Spline;

/// Smallest x gap between neighbouring points.
const GAP: f32 = 0.01;
/// Hit radius for a point, in points.
const HIT: f32 = 9.0;
/// Dragging an inner point this far outside the plot (points) deletes it on release.
const TEAR_OFF: f32 = 28.0;

/// Control points, sorted by x, values 0..1. The first and last can move but never go away.
#[derive(Clone, Debug, PartialEq)]
pub struct Curve {
    pub pts: Vec<[f32; 2]>,
}

impl Curve {
    pub fn identity() -> Curve {
        Curve { pts: vec![[0.0, 0.0], [1.0, 1.0]] }
    }
    pub fn spline(&self) -> Spline {
        Spline::new(&self.pts)
    }
    pub fn is_identity(&self) -> bool {
        self.pts.iter().all(|p| (p[0] - p[1]).abs() < 1e-6)
    }
    /// Inserts a point at x (y as given) and returns its index; refuses x too close to another.
    pub fn insert(&mut self, x: f32, y: f32) -> Option<usize> {
        let i = self.pts.partition_point(|p| p[0] < x);
        let near = |j: usize| self.pts.get(j).is_some_and(|p| (p[0] - x).abs() < GAP);
        if near(i) || (i > 0 && near(i - 1)) {
            return None;
        }
        self.pts.insert(i, [x, y.clamp(0.0, 1.0)]);
        Some(i)
    }
    /// Moves point `i`, keeping x between its neighbours and both coordinates in 0..1.
    pub fn set(&mut self, i: usize, p: [f32; 2]) {
        let lo = if i == 0 { 0.0 } else { self.pts[i - 1][0] + GAP };
        let hi = if i + 1 == self.pts.len() { 1.0 } else { self.pts[i + 1][0] - GAP };
        self.pts[i] = [p[0].clamp(lo, hi.max(lo)), p[1].clamp(0.0, 1.0)];
    }
    /// Removes an inner point (the ends stay). True if removed.
    pub fn remove(&mut self, i: usize) -> bool {
        if i == 0 || i + 1 >= self.pts.len() {
            return false;
        }
        self.pts.remove(i);
        true
    }
    pub fn is_end(&self, i: usize) -> bool {
        i == 0 || i + 1 == self.pts.len()
    }
}

/// Per-editor widget state the app keeps (behind the editor's lens).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CurveEdit {
    pub selected: Option<usize>,
    /// Pointer in curve units while over the plot.
    pub hover: Option<[f32; 2]>,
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

impl CurveEdit {
    pub fn selecting(i: usize) -> CurveEdit {
        CurveEdit { selected: Some(i), ..CurveEdit::default() }
    }
    /// The point being torn off, which the view draws as about to go.
    fn tearing(&self) -> Option<usize> {
        self.grab.as_ref().filter(|g| g.tearing).map(|g| g.i)
    }
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> (&'a mut Curve, &'a mut CurveEdit)>;
type Commit<S> = Rc<dyn Fn(&mut S, Curve)>;

/// Builds the editor from plain values (memo-friendly: wrap it in `memo` keyed by the curve's
/// revision, the edit state and the colours).
pub struct CurveEditor<S> {
    key: String,
    lens: Lens<S>,
    commit: Option<Commit<S>>,
    side: f32,
    color: Color,
    ghosts: Vec<(Curve, Color)>,
    backdrop: Option<El>,
}

impl<S: 'static> CurveEditor<S> {
    pub fn new(key: impl Into<String>, lens: impl for<'a> Fn(&'a mut S) -> (&'a mut Curve, &'a mut CurveEdit) + 'static) -> Self {
        CurveEditor { key: key.into(), lens: Rc::new(lens), commit: None, side: 320.0, color: Color::WHITE, ghosts: Vec::new(), backdrop: None }
    }
    /// The plot's side in points (it is square).
    pub fn side(mut self, side: f32) -> Self {
        self.side = side;
        self
    }
    pub fn color(mut self, c: Color) -> Self {
        self.color = c;
        self
    }
    /// Other channels' curves, drawn faint underneath.
    pub fn ghost(mut self, c: &Curve, color: Color) -> Self {
        if !c.is_identity() {
            self.ghosts.push((c.clone(), color));
        }
        self
    }
    /// Drawn under the curve, filling the plot (a GPU histogram slot, or its placeholder).
    pub fn backdrop(mut self, e: El) -> Self {
        self.backdrop = Some(e);
        self
    }
    /// Called once per finished edit with the curve before it: the app's undo hook.
    pub fn on_commit(mut self, f: impl Fn(&mut S, Curve) + 'static) -> Self {
        self.commit = Some(Rc::new(f));
        self
    }

    pub fn build(self, k: &Kit, curve: &Curve, edit: &CurveEdit) -> El {
        let side = self.side;
        let lens = self.lens.clone();
        let commit = self.commit.clone();
        let readout = readout(k, curve, edit);

        // Drawing: everything the closure needs is copied in, so the element holds no app state.
        let pts = curve.pts.clone();
        let spline = curve.spline();
        let ghosts: Vec<(Spline, Color)> = self.ghosts.iter().map(|(c, col)| (c.spline(), *col)).collect();
        let (color, grid, diag, ring, bg) = (self.color, k.c.border_weak, k.c.border_base, k.c.text_strong, k.c.bg_deep);
        let (selected, hover, tearing) = (edit.selected, edit.hover, edit.tearing());
        let hot = hover.and_then(|h| nearest(&pts, h, side));
        let paint = canvas_with(move |[w, h], _| {
            let to = |p: [f32; 2]| [p[0] * w, (1.0 - p[1]) * h];
            let mut s = Shape::new();
            for q in 1..4 {
                let f = q as f32 / 4.0;
                s = s.line([f * w, 0.0], [f * w, h], 1.0, LineCap::Butt, grid);
                s = s.line([0.0, f * h], [w, f * h], 1.0, LineCap::Butt, grid);
            }
            s = s.line([0.0, h], [w, 0.0], 1.0, LineCap::Butt, diag);
            for (g, c) in &ghosts {
                s = s.stroke_path(&curve_path(g, &to), 1.25, LineCap::Round, c.alpha(0.55));
            }
            // The curve without a point being torn off, so the user sees the result before release.
            let shown = match tearing {
                Some(t) => {
                    let mut p = pts.clone();
                    p.remove(t);
                    Spline::new(&p)
                }
                None => spline.clone(),
            };
            s = s.stroke_path(&curve_path(&shown, &to), 2.0, LineCap::Round, color);
            if let Some(hv) = hover {
                let x = hv[0].clamp(0.0, 1.0);
                let at = to([x, shown.eval(x).clamp(0.0, 1.0)]);
                s = s.line([at[0], 0.0], [at[0], h], 1.0, LineCap::Butt, ring.alpha(0.25));
                s = s.fill_path(&circle(at, 2.5), ring.alpha(0.8));
            }
            for (i, p) in pts.iter().enumerate() {
                let at = to(*p);
                let r = if hot == Some(i) || selected == Some(i) { 6.0 } else { 4.5 };
                if tearing == Some(i) {
                    s = s.stroke_path(&circle(at, r), 1.5, LineCap::Round, ring.alpha(0.35));
                    continue;
                }
                s = s.fill_path(&circle(at, r + 1.5), bg);
                s = s.fill_path(&circle(at, r), if selected == Some(i) { color } else { bg });
                s = s.stroke_path(&circle(at, r), 1.5, LineCap::Round, if selected == Some(i) { ring } else { color });
            }
            s
        })
        .key("paint")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .a11y_hidden();

        let mut plot = el()
            .key(format!("{}-plot", self.key))
            .w(side)
            .h(side)
            .radius(6.0)
            .fill(k.c.bg_deep)
            .role("slider")
            .label("Tone curve")
            .focusable(true)
            .cursor(if hot.is_some() { Cursor::Grab } else { Cursor::Default });
        if let Some(b) = self.backdrop {
            plot = plot.child(b.absolute(0.0, 0.0).w_full().h_full());
        }
        plot = plot.child(paint);

        let (l1, l2, l3) = (lens.clone(), lens.clone(), lens.clone());
        let (c1, c2) = (commit.clone(), commit);
        let plot = plot
            .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                let done = drag(&*l1, s, d, side);
                if let (Some(before), Some(c)) = (done, &c1) {
                    c(s, before);
                }
            })
            .on_pointer_move_local(move |s: &mut S, p, _tx: &mut Tx| {
                let (_, e) = l2(s);
                e.hover = Some([p.x / side, 1.0 - p.y / side]);
            })
            .on_hover_change(move |s: &mut S, inside, _tx: &mut Tx| {
                if !inside {
                    l3(s).1.hover = None;
                }
            })
            .on_key(move |s: &mut S, ev, _tx: &mut Tx| {
                let (c, e) = lens(s);
                let before = c.clone();
                let Some(i) = e.selected else { return false };
                let step = if ev.mods.shift { 10.0 / 255.0 } else { 1.0 / 255.0 };
                let p = c.pts[i];
                match &ev.key {
                    Key::Left => c.set(i, [p[0] - step, p[1]]),
                    Key::Right => c.set(i, [p[0] + step, p[1]]),
                    Key::Up => c.set(i, [p[0], p[1] + step]),
                    Key::Down => c.set(i, [p[0], p[1] - step]),
                    Key::Delete | Key::Backspace => {
                        if c.remove(i) {
                            e.selected = Some(i - 1);
                        }
                    }
                    Key::Text(t) if t == "[" || t == "]" => {
                        let n = c.pts.len();
                        e.selected = Some(if t == "]" { (i + 1) % n } else { (i + n - 1) % n });
                    }
                    _ => return false,
                }
                if *c != before
                    && let Some(f) = &c2
                {
                    f(s, before);
                }
                true
            });

        col().key(self.key).gap(6.0).child(readout).child(plot)
    }
}

/// The gesture: press near a point grabs it, double-press deletes it, press elsewhere adds one
/// (on the curve when the press is near it, else at the pointer) and drags it. Shift drags at
/// quarter speed. Returns the curve before the gesture when a finished gesture changed it.
fn drag<S>(lens: &dyn for<'a> Fn(&'a mut S) -> (&'a mut Curve, &'a mut CurveEdit), s: &mut S, d: &Drag, side: f32) -> Option<Curve> {
    let (c, e) = lens(s);
    let p = [d.x / side, 1.0 - d.y / side];
    match d.phase {
        Phase::Down => {
            let before = c.clone();
            let hit = nearest(&c.pts, p, side);
            if d.clicks == 2 {
                if let Some(i) = hit
                    && c.remove(i)
                {
                    e.selected = Some(i - 1);
                    e.grab = None;
                    return Some(before);
                }
                return None;
            }
            let i = match hit {
                Some(i) => i,
                None => {
                    let x = p[0].clamp(0.0, 1.0);
                    let on = c.spline().eval(x);
                    let y = if ((on - p[1]) * side).abs() < 12.0 { on } else { p[1] };
                    match c.insert(x, y) {
                        Some(i) => i,
                        None => return None,
                    }
                }
            };
            e.selected = Some(i);
            e.grab = Some(Grab { i, start: c.pts[i], before, tearing: false });
            None
        }
        Phase::Move => {
            let Some(g) = e.grab.as_mut() else { return None };
            let fine = if d.press_mods().shift { 0.25 } else { 1.0 };
            let to = [g.start[0] + d.dx * fine / side, g.start[1] - d.dy * fine / side];
            g.tearing = !c.is_end(g.i) && (d.y < -TEAR_OFF || d.y > side + TEAR_OFF || d.x < -TEAR_OFF || d.x > side + TEAR_OFF);
            c.set(g.i, to);
            None
        }
        Phase::Up => {
            let g = e.grab.take()?;
            if d.cancelled() {
                *c = g.before;
                return None;
            }
            if g.tearing && c.remove(g.i) {
                e.selected = None;
            }
            (*c != g.before).then_some(g.before)
        }
    }
}

/// The point within the hit radius of `p` (curve units), nearest first.
fn nearest(pts: &[[f32; 2]], p: [f32; 2], side: f32) -> Option<usize> {
    pts.iter()
        .enumerate()
        .map(|(i, q)| (i, ((q[0] - p[0]) * side).hypot((q[1] - p[1]) * side)))
        .filter(|(_, d)| *d <= HIT)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// The curve over the whole plot: flat to the first point, the spline's Béziers, flat after.
fn curve_path(s: &Spline, to: &dyn Fn([f32; 2]) -> [f32; 2]) -> rune::Path {
    let segs = s.beziers();
    let first = segs.first().map(|b| b[0]).unwrap_or([0.0, s.eval(0.0)]);
    let last = segs.last().map(|b| b[3]).unwrap_or([1.0, s.eval(1.0)]);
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

/// "Point 2 of 4 · In 64 · Out 80", or the hovered input and output, in 0–255 steps.
fn readout(k: &Kit, c: &Curve, e: &CurveEdit) -> El {
    let v = |f: f32| (f * 255.0).round() as i32;
    let words = match (e.hover, e.selected) {
        (Some(h), _) if (0.0..=1.0).contains(&h[0]) => {
            let x = h[0].clamp(0.0, 1.0);
            format!("In {}  →  Out {}", v(x), v(c.spline().eval(x).clamp(0.0, 1.0)))
        }
        (_, Some(i)) if i < c.pts.len() => format!("Point {} of {}  ·  In {}  ·  Out {}", i + 1, c.pts.len(), v(c.pts[i][0]), v(c.pts[i][1])),
        _ => format!("{} points  ·  click to add, drag off or double-click to delete", c.pts.len()),
    };
    row().key("readout").h(18.0).child(text(words).font(k.caption()).color(k.c.text_muted).single_line())
}
