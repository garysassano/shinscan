//! Levels markers under the panel histogram (DESIGN §6): black, grey and white triangles, as in
//! Photoshop's Levels. The histogram shows the page *before* the black point, white point,
//! midtones and curves (after brightness, film inversion and the samplers), so the markers sit
//! on the tones they act on, and the shader dims and tints in amber what falls outside them
//! (clipped to black or white).
//!
//! - drag a marker: black and white move the Black point and White point sliders; grey moves
//!   Midtones (the input level that becomes middle grey);
//! - press anywhere on the strip: the nearest marker jumps there and follows;
//! - double-click a marker: it goes back to its default;
//! - with the strip focused, arrows move the last marker used (Shift: 10 steps).

use rune::{Drag, El, Key, LineCap, Phase, Shape, Tx, canvas_with, el};
use rune_kit::Kit;

use crate::State;

/// The slider ranges, so markers and sliders agree.
const BLACK: (f32, f32) = (0.0, 0.5);
const WHITE: (f32, f32) = (0.5, 1.0);
const GAMMA: (f32, f32) = (0.3, 3.0);
/// Smallest gap between the black and white points.
const GAP: f32 = 0.02;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Marker {
    #[default]
    Black,
    Grey,
    White,
}

/// Where the grey marker sits: the input that becomes 0.5 through `((v-b)/(w-b))^(1/gamma)`.
fn grey_at(black: f32, white: f32, gamma: f32) -> f32 {
    black + (white - black) * 0.5f32.powf(gamma)
}

/// The midtones (gamma) that puts the grey marker at `x`.
fn gamma_for(black: f32, white: f32, x: f32) -> f32 {
    let f = ((x - black) / (white - black).max(1e-3)).clamp(0.01, 0.99);
    (f.ln() / 0.5f32.ln()).clamp(GAMMA.0, GAMMA.1)
}

/// Moves marker `m` to input level `x` (0..1), keeping black below white.
fn put(s: &mut State, m: Marker, x: f32) {
    let t = &mut s.tone;
    match m {
        Marker::Black => t.black = x.clamp(BLACK.0, BLACK.1.min(t.white - GAP)),
        Marker::White => t.white = x.clamp(WHITE.0.max(t.black + GAP), WHITE.1),
        Marker::Grey => t.gamma = gamma_for(t.black, t.white, x),
    }
}

fn positions(s: &State) -> [(Marker, f32); 3] {
    let t = &s.tone;
    [(Marker::Black, t.black), (Marker::Grey, grey_at(t.black, t.white, t.gamma)), (Marker::White, t.white)]
}

fn drag(s: &mut State, d: &Drag) {
    let w = d.w.max(1.0);
    let x = (d.x / w).clamp(0.0, 1.0);
    if d.phase == Phase::Down {
        // The nearest marker; on a tie (black on grey) the one the pointer is past.
        let m = positions(s).into_iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(Marker::Black, |p| p.0);
        s.levels_marker = m;
        if d.clicks == 2 {
            match m {
                Marker::Black => s.tone.black = 0.0,
                Marker::White => s.tone.white = 1.0,
                Marker::Grey => s.tone.gamma = 1.0,
            }
            return;
        }
    }
    if d.cancelled() {
        return;
    }
    put(s, s.levels_marker, x);
}

fn key(s: &mut State, ev: &rune::KeyEvent) -> bool {
    let step = if ev.mods.shift { 10.0 / 255.0 } else { 1.0 / 255.0 };
    let m = s.levels_marker;
    let at = positions(s).into_iter().find(|p| p.0 == m).map_or(0.0, |p| p.1);
    match ev.key {
        Key::Left => put(s, m, at - step),
        Key::Right => put(s, m, at + step),
        Key::Tab if !ev.mods.shift && m != Marker::White => s.levels_marker = if m == Marker::Black { Marker::Grey } else { Marker::White },
        _ => return false,
    }
    true
}

fn triangle(x: f32, h: f32) -> rune::Path {
    let half = h * 0.62;
    rune::Path::new().move_to([x, 1.0]).line_to([x + half, h - 1.0]).line_to([x - half, h - 1.0]).close()
}

/// The marker strip, `h` points tall, the histogram's width.
pub fn strip(s: &State, k: &Kit, h: f32) -> El {
    let marks = positions(s);
    let chosen = s.levels_marker;
    let (edge, ring) = (k.c.text_muted, k.c.text_strong);
    let fills = [rune::Color::BLACK, rune::color::hex("#808080").unwrap_or(rune::Color::BLACK), rune::Color::WHITE];
    let paint = canvas_with(move |[w, hh], _| {
        let mut sh = Shape::new();
        for (i, (m, x)) in marks.iter().enumerate() {
            let at = x * w;
            let p = triangle(at.clamp(hh * 0.62, w - hh * 0.62), hh);
            sh = sh.fill_path(&p, fills[i]);
            sh = sh.stroke_path(&p, if *m == chosen { 1.5 } else { 1.0 }, LineCap::Round, if *m == chosen { ring } else { edge });
        }
        sh
    })
    .absolute(0.0, 0.0)
    .w_full()
    .h_full()
    .a11y_hidden();
    let t = &s.tone;
    let value = format!("Black {:.0}, midtones {:.2}, white {:.0}", t.black * 255.0, t.gamma, t.white * 255.0);
    el()
        .key("levels-strip")
        .w_full()
        .h(h)
        .role("slider")
        .label("Levels markers")
        .a11y_value(value)
        .help("Drag the black, grey and white markers: what lies left of black becomes black, right of white becomes white (shown in amber on the histogram); grey sets the midtones. Double-click a marker to reset it")
        .focusable(true)
        .cursor(rune::Cursor::ResizeEw)
        .child(paint)
        .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| drag(s, d))
        .on_key(|s: &mut State, ev: &rune::KeyEvent, _: &mut Tx| key(s, ev))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grey_marker_and_midtones_agree() {
        for g in [0.5, 1.0, 2.0] {
            let x = grey_at(0.1, 0.9, g);
            assert!((gamma_for(0.1, 0.9, x) - g).abs() < 1e-4, "{g}");
        }
        // Midtones 1: halfway between black and white.
        assert!((grey_at(0.2, 0.8, 1.0) - 0.5).abs() < 1e-6);
    }
}
