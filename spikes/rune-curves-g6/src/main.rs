//! G6 spike: an interactive GPU histogram with levels markers, and a tone-curve editor, in rune.
//!
//! - Histogram bars: a fragment shader over a GPU bins buffer, through G4's `rune-gpu-widget`
//!   (placeholder on frame 1, then a fade-in: G3's rule). Markers and lines: a rune shape above.
//! - Curve editor: per channel plus master, add/drag/delete points, a monotone spline, readout,
//!   keyboard nudging, one undo entry per gesture. The same GPU bins sit under it as a backdrop.
//!
//! `--snap out.png` renders one frame headless; `--script s.json` replays input first.

mod curve;
mod hist;
mod spline;

use std::sync::OnceLock;

use curve::{Curve, CurveEdit, CurveEditor};
use hist::{HistRes, HistView, HistWidget, Histogram, Levels, LevelsEdit};
use rune::{App, AppSpec, Color, Cx, El, Key, KeyEvent, Tx, col, memo, row, text};
use rune_gpu_widget::{self as gw, GpuHost, Ready};
use rune_kit::{Button, Kit, SegmentedControl, Switch, root};

const HIST_SLOT: u32 = 1;
const CURVE_BG_SLOT: u32 = 2;

static READY: OnceLock<Ready> = OnceLock::new();

thread_local! {
    static KIT: Kit = Kit::neutral(true);
}

/// One undo step: what a finished gesture replaced.
#[derive(Clone, Debug)]
enum Undo {
    Curve(usize, Curve),
    Levels(Levels),
}

struct State {
    gpu_ready: bool,
    levels: Levels,
    levels_edit: LevelsEdit,
    hist_channel: usize,
    log: bool,
    /// Master, red, green, blue.
    curves: [Curve; 4],
    channel: usize,
    edit: CurveEdit,
    undo: Vec<Undo>,
    redo: Vec<Undo>,
}

fn init() -> State {
    // A starting point that exercises the drawing: an S-curve on master, a lifted red channel.
    let s_curve = Curve { pts: vec![[0.0, 0.0], [0.25, 0.18], [0.5, 0.5], [0.75, 0.84], [1.0, 1.0]] };
    let red = Curve { pts: vec![[0.0, 0.04], [0.55, 0.62], [1.0, 1.0]] };
    State {
        gpu_ready: gw::starts_ready(),
        levels: Levels { black: 0.06, white: 0.93, gamma: 1.15 },
        levels_edit: LevelsEdit::default(),
        hist_channel: 0,
        log: false,
        curves: [s_curve, red, Curve::identity(), Curve::identity()],
        channel: 0,
        edit: CurveEdit::selecting(3),
        undo: Vec::new(),
        redo: Vec::new(),
    }
}

impl State {
    fn push(&mut self, u: Undo) {
        self.undo.push(u);
        self.redo.clear();
    }
    /// Swaps the current value with the step's, so undo and redo share one path.
    fn swap(&mut self, u: Undo) -> Undo {
        match u {
            Undo::Curve(ch, mut c) => {
                std::mem::swap(&mut self.curves[ch], &mut c);
                self.channel = ch;
                self.edit.selected = None;
                Undo::Curve(ch, c)
            }
            Undo::Levels(mut l) => {
                std::mem::swap(&mut self.levels, &mut l);
                Undo::Levels(l)
            }
        }
    }
    fn undo(&mut self) {
        if let Some(u) = self.undo.pop() {
            let r = self.swap(u);
            self.redo.push(r);
        }
    }
    fn redo(&mut self) {
        if let Some(u) = self.redo.pop() {
            let r = self.swap(u);
            self.undo.push(r);
        }
    }
}

const CHANNEL_NAMES: [&str; 4] = ["Master", "Red", "Green", "Blue"];

fn channel_color(k: &Kit, ch: usize) -> Color {
    match ch {
        1 => Color { r: 0.95, g: 0.35, b: 0.32, a: 1.0 },
        2 => Color { r: 0.35, g: 0.85, b: 0.42, a: 1.0 },
        3 => Color { r: 0.38, g: 0.58, b: 1.0, a: 1.0 },
        _ => k.c.text_strong,
    }
}

fn placeholder(k: &Kit, words: &str) -> El {
    col().fill(k.c.bg_deep).center().child(text(words.to_owned()).font(k.caption()).color(k.c.text_muted))
}

fn card(k: &Kit, title: &str, body: El) -> El {
    col()
        .w(440.0)
        .padding(16.0)
        .gap(10.0)
        .radius(10.0)
        .fill(k.c.surface_raised)
        .child(text(title.to_owned()).font(k.ty.body).color(k.c.text_strong))
        .child(body)
}

fn histogram_card(s: &State, k: &Kit) -> El {
    let lv = s.levels;
    let pick = SegmentedControl::new(&["RGB", "R", "G", "B", "Luma"], Some(s.hist_channel))
        .label("Histogram channel")
        .fit()
        .on_pick(|s: &mut State, i, _tx: &mut Tx| s.hist_channel = i)
        .build(k);
    let log = Switch::new(s.log).label("Log scale").on_toggle(|s: &mut State| s.log = !s.log).build(k);
    let bars = gw::slot(s.gpu_ready, HIST_SLOT, "hist-bars", || placeholder(k, "Preparing histogram…"));
    // memo: the histogram rebuilds only when its inputs change (G1).
    let version = (s.gpu_ready, lv.black.to_bits(), lv.white.to_bits(), lv.gamma.to_bits());
    let hist = memo("levels", version, || {
        Histogram::new("levels", |s: &mut State| (&mut s.levels, &mut s.levels_edit))
            .height(130.0)
            .on_commit(|s: &mut State, before| s.push(Undo::Levels(before)))
            .build(k, lv, bars)
    });
    let readout = text(format!("Black {}  ·  Gamma {:.2}  ·  White {}", (lv.black * 255.0).round(), lv.gamma, (lv.white * 255.0).round()))
        .font(k.caption())
        .color(k.c.text_muted);
    card(k, "Histogram & levels", col().gap(10.0).child(row().gap(12.0).center_y().child(pick).child(log)).child(hist).child(readout))
}

fn curve_card(s: &State, k: &Kit) -> El {
    let ch = s.channel;
    let pick = SegmentedControl::new(&CHANNEL_NAMES, Some(ch))
        .label("Curve channel")
        .fit()
        .on_pick(|s: &mut State, i, _tx: &mut Tx| {
            s.channel = i;
            s.edit = CurveEdit::default();
        })
        .build(k);
    let mut editor = CurveEditor::new("curve", |s: &mut State| {
        let ch = s.channel;
        (&mut s.curves[ch], &mut s.edit)
    })
    .side(408.0)
    .color(channel_color(k, ch))
    .backdrop(gw::slot(s.gpu_ready, CURVE_BG_SLOT, "curve-bg", || placeholder(k, "")))
    .on_commit(|s: &mut State, before| {
        let ch = s.channel;
        s.push(Undo::Curve(ch, before))
    });
    for (i, c) in s.curves.iter().enumerate() {
        if i != ch {
            editor = editor.ghost(c, channel_color(k, i));
        }
    }
    let actions = row()
        .gap(8.0)
        .child(Button::new(format!("Undo ({})", s.undo.len())).on_press(|s: &mut State| s.undo()).build(k))
        .child(Button::new(format!("Redo ({})", s.redo.len())).on_press(|s: &mut State| s.redo()).build(k))
        .child(
            Button::new("Reset channel")
                .on_press(|s: &mut State| {
                    let ch = s.channel;
                    if !s.curves[ch].is_identity() {
                        let before = std::mem::replace(&mut s.curves[ch], Curve::identity());
                        s.push(Undo::Curve(ch, before));
                        s.edit = CurveEdit::default();
                    }
                })
                .build(k),
        );
    card(k, "Tone curve", col().gap(10.0).child(pick).child(editor.build(k, &s.curves[ch], &s.edit)).child(actions))
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = KIT.with(|k| k.clone());
    let body = row()
        .w_full()
        .h_full()
        .padding(20.0)
        .gap(20.0)
        .items_start()
        .fill(k.c.page)
        .child(histogram_card(s, &k))
        .child(curve_card(s, &k));
    root(body, Vec::new())
}

/// Window-level shortcuts: undo and redo work wherever focus is.
fn on_key(s: &mut State, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Command('z') if ev.mods.shift => s.redo(),
        Key::Command('z') => s.undo(),
        Key::Command('y') => s.redo(),
        _ => return false,
    }
    true
}

fn poll(s: &mut State, _t: f64, tx: &mut Tx) -> bool {
    READY.get().is_some_and(|r| r.sync(&mut s.gpu_ready, tx))
}

fn hist_view(s: &State) -> (HistView, Levels) {
    (HistView { channel: s.hist_channel as u32, log: s.log }, s.levels)
}

/// Under the curve: the bins of the channel being edited (master shows luminance), no levels.
fn curve_bg_view(s: &State) -> (HistView, Levels) {
    let channel = if s.channel == 0 { 4 } else { s.channel as u32 };
    (HistView { channel, log: s.log }, Levels::default())
}

fn main() {
    let app = App::new(AppSpec { poll: Some(poll), on_key: Some(on_key), ..AppSpec::new("SCAN-LAB G6 — histogram & curves", (940.0, 640.0), init, view) });
    let bins = hist::synthetic_bins();
    let host = GpuHost::new(move |b| HistRes::new(b, 2, &bins))
        .widget(HIST_SLOT, HistWidget { index: 0, backdrop: false, read: hist_view })
        .widget(CURVE_BG_SLOT, HistWidget { index: 1, backdrop: true, read: curve_bg_view })
        .wake(app.handle());
    READY.set(host.ready()).ok();
    app.compositor(host).run();
}
