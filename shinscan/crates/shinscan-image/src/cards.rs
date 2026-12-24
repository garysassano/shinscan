//! Bank cards, ID cards, driving licences and health cards on the glass.
//!
//! They all have one size, ID-1 of ISO/IEC 7810: 85.60 × 53.98 mm with corners of 3.18 mm radius.
//! A card is hard to outline: a white one on the white lid shows only its shadow, dark and sharp
//! along one side, wide and faint along the others, and the outline of card and shadow is up to
//! 2 mm too large. Knowing the size settles it. Every side is searched for sharp steps, and the
//! position and tilt are taken where all four sides have one *at the right distance*. The steps
//! are then measured to a fraction of a pixel.

use rayon::prelude::*;

use crate::items::Glass;
use crate::{Pixels, Image16, Item};

/// ID-1 card size, long side first (mm).
pub const CARD_MM: [f32; 2] = [85.60, 53.98];
/// ID-1 corner radius (mm); the standard allows ±0.30.
pub const CARD_RADIUS_MM: f32 = 3.18;

/// A card found on the scan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    /// The measured outline. The angle is within ±45°, so a card lying on its short side is
    /// taller than wide.
    pub item: Item,
    /// Corner radius (mm), 0 for square corners.
    pub radius_mm: f32,
}

/// How far a rough outline may be from the card's real edges (mm).
const REACH: f32 = 5.0;
/// Straight part of a side starts this far from its corners (mm).
const CORNER: f32 = 6.0;
/// Places measured along each side.
const PLACES: usize = 96;
/// Largest difference between the measured and the standard size (mm): scanners are up to about
/// half a percent off.
const SIZE_SLACK: f32 = 0.8;

/// Every card on the glass, in reading order.
pub fn find_cards<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Vec<Card> {
    let img = img.into();
    if !(75.0..=4800.0).contains(&dpi) {
        return Vec::new();
    }
    let Some(glass) = Glass::new(img, dpi) else { return Vec::new() };
    let mut cards: Vec<Card> = Vec::new();
    // Colored cards show at the first limit, white ones on a white lid only by faint shadows.
    for (light, color) in [(0.06, 0.08), (0.02, 0.03), (0.008, 0.015)] {
        for it in glass.items(light, color).iter().flat_map(|it| within(it, dpi / 25.4)) {
            let known = |cards: &[Card], at: [f32; 2]| {
                cards.iter().any(|c| (c.item.center[0] - at[0]).hypot(c.item.center[1] - at[1]) < 20.0 * dpi / 25.4)
            };
            if !known(&cards, it.center)
                && let Some(card) = card_at(img, dpi, &it)
                && !known(&cards, card.item.center)
            {
                cards.push(card);
            }
        }
    }
    cards.sort_by(|a, b| {
        let row = |c: &Card| (c.item.center[1] / (40.0 * dpi / 25.4)) as i32;
        row(a).cmp(&row(b)).then(a.item.center[0].total_cmp(&b.item.center[0]))
    });
    cards
}

/// The card when it is the only thing on the glass, not a printed box of that size on a page.
pub fn lone_card<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Option<Card> {
    match only_cards(img, dpi)[..] {
        [card] => Some(card),
        _ => None,
    }
}

/// The cards on the glass when nothing else lies there; none when they are part of a page.
pub fn only_cards<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Vec<Card> {
    let img = img.into();
    let cards = find_cards(img, dpi);
    if nothing_else(img, dpi, &cards) { cards } else { Vec::new() }
}

/// Whether these cards are all that lies on the glass.
pub fn nothing_else<'a>(img: impl Into<Pixels<'a>>, dpi: f32, cards: &[Card]) -> bool {
    let img = img.into();
    if cards.is_empty() {
        return false;
    }
    let mm = dpi / 25.4;
    let cell = (mm.round() as usize).max(1);
    let (w, h) = (img.width as usize, img.height as usize);
    let on_card = |x: f32, y: f32| {
        cards.iter().any(|card| {
            let (s, c) = card.item.angle_deg.to_radians().sin_cos();
            let (dx, dy) = (x - card.item.center[0], y - card.item.center[1]);
            let (u, v) = (dx * c + dy * s, -dx * s + dy * c);
            u.abs() < card.item.size[0] / 2.0 + 5.0 * mm && v.abs() < card.item.size[1] / 2.0 + 5.0 * mm
        })
    };
    // Print shows as strong contrast within a millimetre; the soft shade of an open lid doesn't.
    // The lid's own edge can show up to 15 mm in, and nothing but margin is lost there.
    let (cw, ch) = (w / cell, h / cell);
    let edge = 18.min(cw / 8).min(ch / 8);
    let marked: Vec<bool> = (0..cw * ch)
        .into_par_iter()
        .map(|i| {
            let (cx, cy) = (i % cw, i / cw);
            if cx < edge || cy < edge || cx + edge >= cw || cy + edge >= ch {
                return false;
            }
            if on_card((cx * cell) as f32, (cy * cell) as f32) {
                return false;
            }
            let (mut lo, mut hi) = (u16::MAX, 0);
            for y in (cy * cell..(cy + 1) * cell).step_by(2) {
                for x in (cx * cell..(cx + 1) * cell).step_by(2) {
                    let g = img.at(x, y)[1];
                    (lo, hi) = (lo.min(g), hi.max(g));
                }
            }
            hi - lo > 10_000
        })
        .collect();
    // Print stands together, dust lies apart.
    let print = |marked: &[bool]| {
        (0..cw * ch)
            .filter(|&i| marked[i] && [1, cw - 1, cw, cw + 1].iter().filter(|&&d| marked[i - d] || marked[i + d]).count() >= 2)
            .count()
            < 12
    };
    if print(&marked) {
        return true;
    }
    // A few hairs hold together too.
    let parts = crate::apart::groups(&marked, cw, ch, 1);
    let large: Vec<_> = parts.iter().filter(|p| p.2 >= 4).collect();
    if large.len() > 12 {
        return false;
    }
    let paper = crate::document::paper_level(img);
    let mut marked = marked;
    for ([x0, y0, x1, y1], ..) in large {
        if crate::dust::only_hair(img, dpi, [x0 * cell, y0 * cell, x1 * cell, y1 * cell], paper) {
            (*y0..*y1).for_each(|y| marked[y * cw + x0..y * cw + x1].fill(false));
        }
    }
    print(&marked)
}

impl Card {
    /// The cut as a turn about the scan's center and a crop, as pages are described.
    pub fn fit(&self, size: (u32, u32)) -> crate::PageFit {
        self.item.fit(size)
    }
}

/// Where cards may lie within an outline: the outline itself, or for cards so close that they
/// look like one thing, card-sized places at its corners, sides and middle.
fn within(it: &Item, mm: f32) -> Vec<Item> {
    let area = it.size[0] * it.size[1] / (CARD_MM[0] * CARD_MM[1] * mm * mm);
    let fits = |size: [f32; 2]| (0..2).all(|k| it.size[k] > size[k] - REACH * mm);
    let ways = [[CARD_MM[0] * mm, CARD_MM[1] * mm], [CARD_MM[1] * mm, CARD_MM[0] * mm]];
    if !(1.6..=7.0).contains(&area) {
        return vec![*it];
    }
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let mut out = Vec::new();
    for size in ways.into_iter().filter(|&w| fits(w)) {
        for i in 0..9 {
            let u = (it.size[0] - size[0]) / 2.0 * (i % 3 - 1) as f32;
            let v = (it.size[1] - size[1]) / 2.0 * (i / 3 - 1) as f32;
            out.push(Item { center: [it.center[0] + u * c - v * s, it.center[1] + u * s + v * c], size, angle_deg: it.angle_deg });
        }
    }
    out
}

/// Colors as 0–1, between pixels. Outside the scan the edge pixels repeat.
fn smooth(img: Pixels, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (img.width as usize, img.height as usize);
    let (x, y) = ((x - 0.5).clamp(0.0, (w - 1) as f32), (y - 0.5).clamp(0.0, (h - 1) as f32));
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let [a, b, c, d] = [img.at(x0, y0), img.at(x1, y0), img.at(x0, y1), img.at(x1, y1)];
    std::array::from_fn(|i| {
        let top = a[i] as f32 * (1.0 - fx) + b[i] as f32 * fx;
        let low = c[i] as f32 * (1.0 - fx) + d[i] as f32 * fx;
        (top * (1.0 - fy) + low * fy) / 65535.0
    })
}

/// How sharp a step is at a point, across a direction. Strong print must not outweigh a faint
/// edge, so it levels off towards 1.
fn step(img: Pixels, at: [f32; 2], dir: [f32; 2], d: f32) -> f32 {
    let a = smooth(img, at[0] - dir[0] * d, at[1] - dir[1] * d);
    let b = smooth(img, at[0] + dir[0] * d, at[1] + dir[1] * d);
    let g = (0..3).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max);
    let g = (g - 0.006).max(0.0);
    g / (g + 0.03)
}

/// One side of a rough outline: the steps found across it.
struct Side {
    /// Distance from the outline's center to the rough side (px).
    dist: f32,
    /// Places along the side, from its middle (px).
    along: Vec<f32>,
    /// `steps[place][i]`, across from `-REACH` to `REACH` in [`Side::res`] px.
    steps: Vec<Vec<f32>>,
    res: f32,
}

impl Side {
    /// How much of the side has a step `off` px outside the rough outline once turned by `turn`.
    fn support(&self, off: f32, turn: f32) -> f32 {
        let (s, c) = turn.sin_cos();
        let n = self.steps[0].len();
        let mid = (n / 2) as f32;
        let mut sum = 0.0;
        for (u, row) in self.along.iter().zip(&self.steps) {
            let t = (self.dist + off + u * s) / c - self.dist;
            let i = (t / self.res + mid).round();
            if i >= 0.0 && (i as usize) < n {
                sum += row[i as usize];
            }
        }
        sum / self.along.len() as f32
    }

    /// Where the steps really are near a line: (place, distance from the rough side), to a
    /// fraction of a pixel.
    fn points(&self, off: f32, turn: f32, near: f32) -> Vec<(f32, f32)> {
        let (s, c) = turn.sin_cos();
        let n = self.steps[0].len() as isize;
        let mid = (n / 2) as f32;
        let r = (near / self.res).ceil() as isize;
        self.along
            .iter()
            .zip(&self.steps)
            .filter_map(|(&u, row)| {
                let t = (self.dist + off + u * s) / c - self.dist;
                let i = (t / self.res + mid).round() as isize;
                let best = (i - r..=i + r).filter(|&j| j > 0 && j < n - 1).max_by(|&a, &b| row[a as usize].total_cmp(&row[b as usize]))? as usize;
                let (a, b, d) = (row[best - 1], row[best], row[best + 1]);
                if b < 0.12 || b < a || b < d {
                    return None;
                }
                let bend = a - 2.0 * b + d;
                let frac = if bend < 0.0 { (0.5 * (a - d) / bend).clamp(-0.5, 0.5) } else { 0.0 };
                Some((u, (best as f32 + frac - mid) * self.res))
            })
            .collect()
    }
}

/// A line `t = a + b·u` through most of the points, and the share of places on it.
fn line(mut pts: Vec<(f32, f32)>, places: usize, tolerance: f32) -> Option<(f32, f32, f32)> {
    let mut fit = (0.0, 0.0);
    for round in 0..5 {
        if pts.len() < 8 {
            return None;
        }
        let n = pts.len() as f32;
        let (mu, mt) = (pts.iter().map(|p| p.0).sum::<f32>() / n, pts.iter().map(|p| p.1).sum::<f32>() / n);
        let suu: f32 = pts.iter().map(|p| (p.0 - mu).powi(2)).sum();
        let sut: f32 = pts.iter().map(|p| (p.0 - mu) * (p.1 - mt)).sum();
        let b = if suu > 0.0 { sut / suu } else { 0.0 };
        // The median resists the steps of print near the edge.
        let mut rest: Vec<f32> = pts.iter().map(|p| p.1 - b * p.0).collect();
        rest.sort_by(f32::total_cmp);
        fit = (rest[rest.len() / 2], b);
        let keep = tolerance * [4.0, 2.5, 1.5, 1.0, 1.0][round];
        pts.retain(|p| (p.1 - fit.0 - fit.1 * p.0).abs() <= keep);
    }
    (pts.len() >= 8).then(|| {
        let a = pts.iter().map(|p| p.1 - fit.1 * p.0).sum::<f32>() / pts.len() as f32;
        (a, fit.1, pts.len() as f32 / places as f32)
    })
}

/// The card whose rough outline is `rough` (within a few mm and 3°), or `None` if it isn't one.
pub fn card_at<'a>(img: impl Into<Pixels<'a>>, dpi: f32, rough: &Item) -> Option<Card> {
    let img = img.into();
    let mm = dpi / 25.4;
    let tall = rough.size[0] < rough.size[1];
    let want = if tall { [CARD_MM[1] * mm, CARD_MM[0] * mm] } else { CARD_MM.map(|v| v * mm) };
    if (0..2).any(|k| (rough.size[k] - want[k]).abs() > REACH * mm) {
        return None;
    }
    let base = rough.angle_deg.to_radians();
    let (s0, c0) = base.sin_cos();
    // Sides in the rough outline's own frame: outward direction and the axis it lies across.
    let out = [[-1.0f32, 0.0f32], [1.0, 0.0], [0.0, -1.0], [0.0, 1.0]];
    let turn_dir = |[x, y]: [f32; 2]| [x * c0 - y * s0, x * s0 + y * c0];
    let res = (0.04 * mm).max(0.25);
    let d = (0.045 * mm).max(0.5);
    let half = (REACH * mm / res) as isize;
    let sides: Vec<Side> = out
        .into_par_iter()
        .enumerate()
        .map(|(i, o)| {
            let axis = i / 2;
            let dist = want[axis] / 2.0;
            let length = want[1 - axis] / 2.0 - CORNER * mm;
            // Along a side in the direction that makes a positive slope a clockwise turn.
            let n = turn_dir(o);
            let a = [n[1], -n[0]];
            let along: Vec<f32> = (0..PLACES).map(|k| (k as f32 / (PLACES - 1) as f32 * 2.0 - 1.0) * length).collect();
            let steps = along
                .iter()
                .map(|u| {
                    let row: Vec<f32> = (-half..=half)
                        .map(|j| {
                            let t = dist + j as f32 * res;
                            step(img, [rough.center[0] + n[0] * t + a[0] * u, rough.center[1] + n[1] * t + a[1] * u], n, d)
                        })
                        .collect();
                    // Only the sharpest spot of each step counts in full: a soft shadow is one
                    // long slope with no such spot.
                    (0..row.len())
                        .map(|j| {
                            let peak = (j.saturating_sub(2)..=(j + 2).min(row.len() - 1)).all(|q| row[q] <= row[j]);
                            if peak { row[j] } else { row[j] * 0.6 }
                        })
                        .collect()
                })
                .collect();
            Side { dist, along, steps, res }
        })
        .collect();

    // The turn and the two pairs of sides that agree best, at the right distance from each other.
    let slack = SIZE_SLACK * mm;
    let pair = |axis: usize, turn: f32| {
        let list = |s: &Side| -> Vec<f32> { (-half..=half).map(|j| s.support(j as f32 * res, turn)).collect() };
        let (lo, hi) = (list(&sides[axis * 2]), list(&sides[axis * 2 + 1]));
        let w = (slack / res) as isize;
        let mut best = (f32::MIN, 0.0, 0.0);
        for i in -half..=half {
            // Both sides lie the same way: what one moves out, the other moves in.
            for e in -w..=w {
                let j = e - i;
                if j.abs() > half {
                    continue;
                }
                let off = e as f32 * res / (0.35 * mm);
                let v = lo[(i + half) as usize] + hi[(j + half) as usize] - 0.12 * off * off;
                if v > best.0 {
                    best = (v, i as f32 * res, j as f32 * res);
                }
            }
        }
        best
    };
    let search = |mid: f32, reach: f32, n: i32| {
        (-n..=n)
            .into_par_iter()
            .map(|i| {
                let turn = mid + reach * i as f32 / n as f32;
                let (x, y) = (pair(0, turn), pair(1, turn));
                (x.0 + y.0, turn, x, y)
            })
            .reduce(|| (f32::MIN, 0.0, (0.0, 0.0, 0.0), (0.0, 0.0, 0.0)), |a, b| if b.0 > a.0 { b } else { a })
    };
    let wide = search(0.0, 3f32.to_radians(), 40);
    let (_, turn, x, y) = search(wide.1, 0.1f32.to_radians(), 10);

    // Measure each side by itself, then settle on one turn: long sides tell it best.
    let offs = [x.1, x.2, y.1, y.2];
    let lines: Vec<Option<(f32, f32, f32)>> =
        sides.iter().zip(offs).map(|(s, off)| line(s.points(off, turn, 0.2 * mm), PLACES, 0.08 * mm)).collect();
    let share: Vec<f32> = lines.iter().map(|l| l.map_or(0.0, |l| l.2)).collect();
    // One side may be nearly invisible, never two.
    let mut ranked = share.clone();
    ranked.sort_by(f32::total_cmp);
    if ranked[0] < 0.15 || ranked[1] < 0.4 || ranked[2] < 0.5 {
        return None;
    }
    let (mut sum, mut weight) = (0.0, 0.0);
    for (i, l) in lines.iter().enumerate() {
        let (_, slope, n) = l.as_ref()?;
        let k = n * sides[i].along[PLACES - 1].powi(2);
        sum += slope.atan() * k;
        weight += k;
    }
    let turn = sum / weight;
    // Distance of each side from the rough center, seen straight on.
    let far: Vec<f32> = lines.iter().zip(&sides).map(|(l, s)| (s.dist + l.unwrap().0) * turn.cos()).collect();
    let size = [far[0] + far[1], far[2] + far[3]];
    if (0..2).any(|k| (size[k] - want[k]).abs() > slack) {
        return None;
    }
    let angle = base + turn;
    let (s, c) = angle.sin_cos();
    let (mx, my) = ((far[1] - far[0]) / 2.0, (far[3] - far[2]) / 2.0);
    let center = [rough.center[0] + mx * c - my * s, rough.center[1] + mx * s + my * c];
    let angle_deg = angle.to_degrees();
    let item = Item { center, size, angle_deg };
    Some(Card { item, radius_mm: radius(img, mm, &item) })
}

/// Corner radius (mm), read from the four corners.
fn radius(img: Pixels, mm: f32, it: &Item) -> f32 {
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let d = (0.045 * mm).max(0.5);
    let score = |r: f32| {
        let mut sum = 0.0;
        for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            for k in 0..24 {
                let a = (15.0 + 60.0 * k as f32 / 23.0).to_radians();
                let (nx, ny) = (a.cos() * sx, a.sin() * sy);
                let (u, v) = (sx * (it.size[0] / 2.0 - r) + nx * r, sy * (it.size[1] / 2.0 - r) + ny * r);
                let at = [it.center[0] + u * c - v * s, it.center[1] + u * s + v * c];
                sum += step(img, at, [nx * c - ny * s, nx * s + ny * c], d);
            }
        }
        sum / 96.0
    };
    let (best, at) = (0..=100).map(|i| i as f32 * 0.05).map(|r| (score(r * mm), r)).fold((0.0, 0.0), |a, b| if b.0 > a.0 { b } else { a });
    if at < 1.5 && best > 0.4 && best > 1.5 * score(CARD_RADIUS_MM * mm) {
        0.0
    } else if best > 0.25 {
        at.clamp(CARD_RADIUS_MM - 0.3, CARD_RADIUS_MM + 0.3)
    } else {
        CARD_RADIUS_MM
    }
}

/// The card cut out straight, in a frame of the standard size, with white outside its round
/// corners. What is on the card keeps the size it was scanned at: nothing is stretched to fit.
/// The outermost 0.3 mm, and what a card measured a little small lacks, mirrors the strip just
/// inside it, so neither shadow nor the scanner's own sharpening leaves a line along the edge,
/// and the grain of the card goes on to its rim (one repeated color would turn each speck into a
/// dash).
pub fn cut_card<'a>(img: impl Into<Pixels<'a>>, dpi: f32, card: &Card) -> Image16 {
    let img = img.into();
    let mm = dpi / 25.4;
    let it = &card.item;
    let std = if it.size[0] < it.size[1] { [CARD_MM[1], CARD_MM[0]] } else { CARD_MM };
    let (w, h) = ((std[0] * mm).round() as usize, (std[1] * mm).round() as usize);
    let (hw, hh) = (w as f32 / 2.0, h as f32 / 2.0);
    let r = card.radius_mm * mm;
    let short = (hw - it.size[0] / 2.0).max(hh - it.size[1] / 2.0).max(0.0);
    let inset = (0.3 * mm).max(1.0) + short;
    let mirror = |out: f32, edge: f32| out.min(2.0 * (edge - inset) - out);
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let mut data = vec![u16::MAX; w * h * 4];
    data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for (x, o) in row.chunks_exact_mut(4).enumerate() {
            let (u, v) = (x as f32 + 0.5 - hw, y as f32 + 0.5 - hh);
            // Distance outside the arc's center, in a corner; elsewhere the edges just clamp.
            let (cx, cy) = (u.abs() - (hw - r), v.abs() - (hh - r));
            let (mut pu, mut pv) = (mirror(u.abs(), hw), mirror(v.abs(), hh));
            let mut cover = 1.0;
            if cx > 0.0 && cy > 0.0 {
                let far = cx.hypot(cy);
                cover = (r - far + 0.5).clamp(0.0, 1.0);
                if cover == 0.0 {
                    continue;
                }
                let k = mirror(far, r) / far;
                (pu, pv) = (hw - r + cx * k, hh - r + cy * k);
            }
            let (pu, pv) = (pu.copysign(u), pv.copysign(v));
            let p = sharp(img, it.center[0] + pu * c - pv * s, it.center[1] + pu * s + pv * c);
            for ch in 0..3 {
                o[ch] = (65535.0 + (p[ch] - 65535.0) * cover).round() as u16;
            }
        }
    });
    Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb }
}

/// Catmull-Rom between pixels, as [`crate::straighten`] does it: keeps small print crisp.
fn sharp(img: Pixels, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (img.width as isize, img.height as isize);
    let (x, y) = (x - 0.5, y - 0.5);
    let (xi, yi) = (x.floor(), y.floor());
    let taps = |t: f32| {
        let (t2, t3) = (t * t, t * t * t);
        [(-t3 + 2.0 * t2 - t) / 2.0, (3.0 * t3 - 5.0 * t2 + 2.0) / 2.0, (-3.0 * t3 + 4.0 * t2 + t) / 2.0, (t3 - t2) / 2.0]
    };
    let (wx, wy) = (taps(x - xi), taps(y - yi));
    let mut acc = [0f32; 3];
    for (j, ky) in wy.iter().enumerate() {
        let sy = (yi as isize - 1 + j as isize).clamp(0, h - 1);
        for (i, kx) in wx.iter().enumerate() {
            let sx = (xi as isize - 1 + i as isize).clamp(0, w - 1);
            let p = img.at(sx as usize, sy as usize);
            for ch in 0..3 {
                acc[ch] += p[ch] as f32 * kx * ky;
            }
        }
    }
    acc.map(|v| v.clamp(0.0, 65535.0))
}

/// How strongly a cut card shows, for each quarter turn clockwise, a mark whose place is fixed by
/// a standard (0 to 1): the chip's contacts at the left, a little above the middle (ISO/IEC
/// 7816-2), or on the back the magnetic stripe along the top (ISO/IEC 7811). Cards printed
/// upright have the same places when laid on their long side, so this alone can't tell those.
pub fn card_marks<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> [f32; 4] {
    let img = img.into();
    let mut out = [0.0; 4];
    let mm = dpi / 25.4;
    let tall = img.height > img.width;
    for back in [false, true] {
        // Millimetres on the card seen this way, as a scan position and direction.
        let (w, h) = (img.width as f32, img.height as f32);
        let place = |x: f32, y: f32| -> [f32; 2] {
            let (x, y) = if back { (CARD_MM[0] - x, CARD_MM[1] - y) } else { (x, y) };
            // A tall picture turned clockwise lies as the card should: undo that turn.
            if tall { [y * mm, h - x * mm] } else { [x * mm, y * mm] }
        };
        let turns = usize::from(tall) + 2 * usize::from(back);
        out[turns] = chip(img, mm, &place).max(stripe(img, &place));
        debug_assert!(w > 0.0);
    }
    out
}

/// The contact plate: a rectangle with all four sides visible around the standard contacts.
fn chip(img: Pixels, mm: f32, place: &(dyn Fn(f32, f32) -> [f32; 2] + Sync)) -> f32 {
    let d = 0.1 * mm;
    let origin = place(0.0, 0.0);
    let axis = |x: f32, y: f32| {
        let p = place(x, y);
        [(p[0] - origin[0]) / mm, (p[1] - origin[1]) / mm]
    };
    let (ax, ay) = (axis(1.0, 0.0), axis(0.0, 1.0));
    // Mean step along a straight piece at `at`, from `from` to `to`.
    let side = |upright: bool, at: f32, from: f32, to: f32| {
        (0..20)
            .map(|k| {
                let q = from + (to - from) * (k as f32 + 0.5) / 20.0;
                if upright { step(img, place(at, q), ax, d) } else { step(img, place(q, at), ay, d) }
            })
            .sum::<f32>()
            / 20.0
    };
    let best = |upright: bool, lo: f32, hi: f32, from: f32, to: f32| {
        let n = ((hi - lo) / 0.1).round() as i32;
        (0..=n).into_par_iter().map(|i| side(upright, lo + i as f32 * 0.1, from, to)).reduce(|| 0.0, f32::max)
    };
    // The contacts lie within x 10.25–19.87 and y 19.23–28.55; the plate is at most 2 mm larger.
    let ends = [best(true, 7.8, 10.6, 21.0, 27.0), best(true, 19.4, 22.4, 21.0, 27.0), best(false, 16.9, 19.6, 12.0, 18.0), best(false, 28.1, 31.0, 12.0, 18.0)];
    ends.into_iter().fold(1.0, f32::min)
}

/// A dark, even band across the whole card where the stripe's tracks are.
fn stripe(img: Pixels, place: &(dyn Fn(f32, f32) -> [f32; 2] + Sync)) -> f32 {
    let mut dark = 0;
    let (mut n, mut sum, mut sq) = (0, 0.0f32, 0.0f32);
    for i in 0..60 {
        for j in 0..8 {
            let p = place(3.0 + i as f32 * 79.6 / 59.0, 7.0 + j as f32 * 4.0 / 7.0);
            let [r, g, b] = smooth(img, p[0], p[1]);
            let v = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            dark += usize::from(v < 0.42);
            sum += v;
            sq += v * v;
            n += 1;
        }
    }
    let spread = (sq / n as f32 - (sum / n as f32).powi(2)).max(0.0).sqrt();
    if dark * 100 >= n * 95 && spread < 0.06 { 1.0 } else { 0.0 }
}

/// The test scanner's glass with one card, its back up and lying on its side, or with two.
pub fn synthetic_cards(width: u32, height: u32, dpi: f32, two: bool) -> Image16 {
    let back = Laid { at: [80.0, 90.0], turn: 93.0, stripe: true, ..PLAIN };
    let front = Laid { at: [110.0, 200.0], turn: -4.0, ..PLAIN };
    draw(width, height, dpi, &[back, front][..if two { 2 } else { 1 }])
}

/// Something laid on a white lid: millimetres, turned clockwise about its center.
struct Laid {
    at: [f32; 2],
    size: [f32; 2],
    turn: f32,
    radius: f32,
    paper: f32,
    /// The back of a card, with its magnetic stripe.
    stripe: bool,
}

const PLAIN: Laid = Laid { at: [0.0; 2], size: CARD_MM, turn: 0.0, radius: CARD_RADIUS_MM, paper: 0.89, stripe: false };

/// Distance outside a rounded rectangle around the origin.
fn outside(u: f32, v: f32, [w, h]: [f32; 2], r: f32) -> f32 {
    let (x, y) = (u.abs() - w / 2.0 + r, v.abs() - h / 2.0 + r);
    x.max(0.0).hypot(y.max(0.0)) + x.max(y).min(0.0) - r
}

/// Things on the lid as a scanner sees them: a dark, sharp shadow below, soft and faint ones around.
fn draw(width: u32, height: u32, dpi: f32, laid: &[Laid]) -> Image16 {
    let mm = dpi / 25.4;
    let (w, h) = (width as usize, height as usize);
    let mut data = vec![u16::MAX; w * h * 4];
    data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut sum = 0.0;
            // Nine points a pixel, as light falls on a sensor cell.
            for k in 0..9 {
                let (px, py) = ((x as f32 + (k % 3) as f32 / 3.0 + 1.0 / 6.0) / mm, (y as f32 + (k / 3) as f32 / 3.0 + 1.0 / 6.0) / mm);
                let mut v = 0.99f32;
                for l in laid {
                    let (s, c) = l.turn.to_radians().sin_cos();
                    let (dx, dy) = (px - l.at[0], py - l.at[1]);
                    let (a, b) = (dx * c + dy * s, -dx * s + dy * c);
                    let far = outside(a, b, l.size, l.radius);
                    if far <= 0.0 {
                        v = l.paper;
                        // A colored top, lines of print and a photo.
                        let top = b + l.size[1] / 2.0;
                        if l.stripe && (5.0..15.8).contains(&top) {
                            v = 0.12;
                        } else if !l.stripe && top < 9.0 {
                            v *= 0.6;
                        } else if (-l.size[0] / 2.0 + 6.0..-6.0).contains(&a) && b.abs() < 14.0 && (b * 0.8f32).rem_euclid(3.0) < 1.0 && (a * 1.7).rem_euclid(1.6) < 0.9 {
                            v = 0.15;
                        }
                    } else {
                        let lit = outside(a, b - 0.25, l.size, l.radius);
                        v *= (0.25 + far * 0.75).min(1.0).max(if lit <= 0.0 { 0.0 } else { 0.84 + 0.16 * (far / 1.2).min(1.0) });
                    }
                }
                sum += v;
            }
            let noise = ((x * 7919 + y * 104_729) % 5) as f32 / 5.0 - 0.4;
            let level = ((sum / 9.0 * 255.0 + noise).round() as u16).min(255) * 257;
            row[x * 4..x * 4 + 3].fill(level);
        }
    });
    Image16 { width, height, data, srgb: true }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: Laid = Laid { at: [75.0, 60.0], turn: 0.0, ..PLAIN };

    fn glass(dpi: f32, laid: &[Laid]) -> Image16 {
        let mm = dpi / 25.4;
        draw((150.0 * mm) as u32, (120.0 * mm) as u32, dpi, laid)
    }

    #[test]
    fn a_card_is_found_exactly_at_any_turn_and_resolution() {
        for (dpi, tilts) in [(150.0, &[3.0f32][..]), (300.0, &[0.0, 0.2, -7.3, 31.0, 44.0, 90.4, -58.0]), (600.0, &[-1.7])] {
            for &turn in tilts {
                let mm = dpi / 25.4;
                let cards = find_cards(&glass(dpi, &[Laid { turn, ..CARD }]), dpi);
                assert_eq!(cards.len(), 1, "{dpi} dpi, {turn}°");
                let it = cards[0].item;
                assert!((it.center[0] / mm - 75.0).abs() < 0.1 && (it.center[1] / mm - 60.0).abs() < 0.1, "{dpi} dpi, {turn}°: {it:?}");
                let off = (it.angle_deg - turn).rem_euclid(90.0);
                assert!(off.min(90.0 - off) < 0.06, "{dpi} dpi, {turn}°: {}", it.angle_deg);
                let long = it.size[0].max(it.size[1]) / mm;
                assert!((long - CARD_MM[0]).abs() < 0.2, "{dpi} dpi, {turn}°: {long} mm");
                assert!((cards[0].radius_mm - CARD_RADIUS_MM).abs() <= 0.3);
            }
        }
    }

    #[test]
    fn a_white_card_is_found_by_its_shadow() {
        let cards = find_cards(&glass(300.0, &[Laid { paper: 0.97, turn: 4.0, ..CARD }]), 300.0);
        assert_eq!(cards.len(), 1);
        assert!((cards[0].item.angle_deg - 4.0).abs() < 0.06, "{:?}", cards[0]);
    }

    #[test]
    fn the_cut_has_the_standard_size_round_corners_and_no_shadow() {
        let img = glass(300.0, &[Laid { turn: -5.0, ..CARD }]);
        let card = lone_card(&img, 300.0).unwrap();
        let cut = cut_card(&img, 300.0, &card);
        assert_eq!(cut.size(), (1011, 638));
        let at = |x: u32, y: u32| cut.data[((y * cut.width + x) * 4) as usize] / 257;
        // White outside the arc: the corner itself and 0.8 mm in along the diagonal.
        for (x, y) in [(0, 0), (1010, 0), (0, 637), (1010, 637), (8, 8), (1002, 8), (8, 629), (1002, 629)] {
            assert_eq!(at(x, y), 255, "{x},{y}");
        }
        // The card's own color right up to every edge: below the colored top nothing is darker
        // than the paper (0.89) or as light as the lid.
        for x in (60..950).step_by(10) {
            assert!((215..=240).contains(&at(x, 637)), "bottom {x}: {}", at(x, 637));
        }
        for y in (150..570).step_by(10) {
            assert!((215..=240).contains(&at(0, y)) && (215..=240).contains(&at(1010, y)), "side {y}: {} {}", at(0, y), at(1010, y));
        }
    }

    /// A white card with grain and a fine dark line `line` millimetres inside its bottom edge.
    fn grainy(turn: f32, line: f32) -> Image16 {
        let mut img = glass(300.0, &[Laid { paper: 0.95, turn, ..CARD }]);
        let (mm, w) = (300.0 / 25.4, img.width as usize);
        let (s, c) = turn.to_radians().sin_cos();
        let mut seed = 7u32;
        for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (dx, dy) = (((i % w) as f32 + 0.5) / mm - 75.0, ((i / w) as f32 + 0.5) / mm - 60.0);
            let (a, b) = (dx * c + dy * s, -dx * s + dy * c);
            if outside(a, b, CARD_MM, CARD_RADIUS_MM) > -0.1 {
                continue;
            }
            let v = if (CARD_MM[1] / 2.0 - b - line).abs() < 0.12 && a.abs() < 30.0 { 60 } else { p[0] / 257 - 6 + (seed >> 16) as u16 % 13 };
            p[..3].fill(v * 257);
        }
        img
    }

    #[test]
    fn grain_goes_on_to_the_rim_instead_of_turning_into_dashes() {
        for turn in [0.0, -4.0, 93.0] {
            let img = grainy(turn, 5.0);
            let cut = cut_card(&img, 300.0, &lone_card(&img, 300.0).unwrap());
            let (w, h) = (cut.width as usize, cut.height as usize);
            let at = |x: usize, y: usize| cut.data[(y * w + x) * 4] as f32 / 257.0;
            // How much one row differs from the next: as much at the rim as further in.
            let change = |y: usize| (60..w - 60).map(|x| (at(x, y) - at(x, y - 1)).abs()).sum::<f32>() / (w - 120) as f32;
            let inside = (10..20).map(|k| change(h - k)).sum::<f32>() / 10.0;
            for k in [1, 2] {
                assert!(change(h - k) > inside * 0.5, "{turn}°, {k} from the edge: {} against {inside}", change(h - k));
            }
        }
    }

    /// Whatever size a card measures, by its own tolerance or the scanner's, its print stays as
    /// large as it was scanned.
    #[test]
    fn a_card_is_never_stretched() {
        for size in [[85.2, 53.6], CARD_MM, [85.9, 54.3]] {
            let mut img = glass(300.0, &[Laid { size, ..CARD }]);
            let (mm, w) = (300.0 / 25.4, img.width as usize);
            // Two upright and two level lines, 70 and 40 mm apart.
            for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
                let (a, b) = (((i % w) as f32 + 0.5) / mm - 75.0, ((i / w) as f32 + 0.5) / mm - 60.0);
                let on = |v: f32, half: f32| (v.abs() - half).abs() < 0.15;
                if on(a, 35.0) && b.abs() < 24.0 || on(b, 20.0) && a.abs() < 39.0 {
                    p[..3].fill(1000);
                } else if a.abs() < 39.0 && b.abs() < 24.0 {
                    p[..3].fill(228 * 257);
                }
            }
            let cut = cut_card(&img, 300.0, &lone_card(&img, 300.0).unwrap());
            assert_eq!(cut.size(), (1011, 638));
            let dark = |x: usize, y: usize| 1.0 - cut.data[(y * cut.width as usize + x) * 4] as f32 / (228.0 * 257.0);
            let apart = |n: usize, at: &dyn Fn(usize) -> f32| {
                let middle = |r: std::ops::Range<usize>| {
                    let (s, m) = r.fold((0.0, 0.0), |(s, m), i| { let d = at(i).max(0.0); (s + d, m + d * i as f32) });
                    m / s
                };
                (middle(n * 3 / 5..n - 40) - middle(40..n * 2 / 5)) / mm
            };
            let wide = apart(1011, &|x| dark(x, 319));
            let high = apart(638, &|y| dark(505, y));
            assert!((wide - 70.0).abs() < 0.05 && (high - 40.0).abs() < 0.05, "{size:?}: {wide} × {high} mm");
        }
    }

    #[test]
    fn only_the_rim_of_a_card_is_made_up() {
        for turn in [0.0, -4.0] {
            let img = grainy(turn, 0.8);
            let card = lone_card(&img, 300.0).unwrap();
            let cut = cut_card(&img, 300.0, &card);
            let (mm, it) = (300.0 / 25.4, card.item);
            let (w, h) = (cut.width as f32, cut.height as f32);
            let (s, c) = it.angle_deg.to_radians().sin_cos();
            let mut same = 0;
            // The rim, and what the card measures short of the standard.
            let rim = 0.31 * mm + ((w - it.size[0]) / 2.0).max((h - it.size[1]) / 2.0).max(0.0);
            assert!(rim < 0.45 * mm, "{rim} pixels");
            for (i, p) in cut.data.chunks_exact(4).enumerate() {
                let (u, v) = ((i % cut.width as usize) as f32 + 0.5 - w / 2.0, (i / cut.width as usize) as f32 + 0.5 - h / 2.0);
                if outside(u, v, [w, h], card.radius_mm * mm) > -rim {
                    continue;
                }
                let scan = sharp((&img).into(), it.center[0] + u * c - v * s, it.center[1] + u * s + v * c);
                assert!((0..3).all(|ch| (p[ch] as f32 - scan[ch]).abs() < 26.0), "{turn}°, {u},{v}: {p:?} {scan:?}");
                same += 1;
            }
            assert!(same as f32 > w * h * 0.97);
            // Print 0.8 mm from the edge stays, and once only.
            let x = cut.width as usize / 2;
            let dark: Vec<usize> = (0..cut.height as usize).rev().take(20).filter(|y| cut.data[(y * cut.width as usize + x) * 4] < 40_000).collect();
            assert!((1..=4).contains(&dark.len()) && dark[0] - dark[dark.len() - 1] == dark.len() - 1, "{turn}°: {dark:?}");
        }
    }

    #[test]
    fn other_things_are_not_cards() {
        let one = |l: Laid| find_cards(&glass(300.0, &[l]), 300.0);
        // A photo, a business card and an A7 slip.
        for size in [[100.0, 70.0], [90.0, 50.0], [105.0, 74.0]] {
            assert!(one(Laid { size, radius: 0.0, ..CARD }).is_empty(), "{size:?}");
        }
        assert!(find_cards(&glass(300.0, &[]), 300.0).is_empty(), "an empty glass");
        // Half off the glass: cutting would lose nothing less than half a card.
        assert!(one(Laid { at: [20.0, 60.0], ..CARD }).is_empty());
        // Square corners are seen as such, so a slip of card size keeps its corners.
        assert!(one(Laid { radius: 0.0, ..CARD }).iter().all(|c| c.radius_mm == 0.0));
    }

    #[test]
    fn several_cards_count_only_without_print_around_them() {
        let mut img = glass(200.0, &[Laid { at: [60.0, 30.0], turn: 2.0, ..CARD }, Laid { at: [60.0, 90.0], turn: -1.0, stripe: true, ..CARD }]);
        assert_eq!(only_cards(&img, 200.0).len(), 2);
        assert!(lone_card(&img, 200.0).is_none());
        let w = img.width as usize;
        for y in 300..340 {
            for x in 870..1030 {
                if x % 22 < 9 {
                    img.data[(y * w + x) * 4..][..3].fill(8000);
                }
            }
        }
        assert!(only_cards(&img, 200.0).is_empty());
        assert!(only_cards(&glass(200.0, &[]), 200.0).is_empty());
    }

    #[test]
    fn a_card_sized_box_on_a_page_of_print_is_not_a_lone_card() {
        let mut img = glass(300.0, &[Laid { at: [75.0, 45.0], ..CARD }]);
        let w = img.width as usize;
        // Dust and the lid's edge don't count.
        for k in 0..60 {
            let (x, y) = (250 + k * 397 % 1250, 930 + k * 211 % 260);
            img.data[(y * w + x) * 4..][..3].fill(20_000);
        }
        for x in 0..w {
            img.data[(30 * w + x) * 4..][..3].fill(9000);
        }
        assert!(lone_card(&img, 300.0).is_some());
        // One heading does.
        for y in 1000..1040 {
            for x in 300..900 {
                if x % 22 < 9 {
                    img.data[(y * w + x) * 4..][..3].fill(8000);
                }
            }
        }
        assert!(lone_card(&img, 300.0).is_none());
    }

    #[test]
    fn two_cards_are_found_in_reading_order() {
        let cards = find_cards(&glass(300.0, &[Laid { at: [75.0, 88.0], turn: 2.0, ..CARD }, Laid { at: [74.0, 29.0], turn: -1.0, ..CARD }]), 300.0);
        assert_eq!(cards.len(), 2);
        assert!(cards[0].item.center[1] < cards[1].item.center[1]);
        // Touching ones too.
        let cards = find_cards(&glass(300.0, &[Laid { at: [75.0, 88.0], ..CARD }, Laid { at: [75.0, 33.9], ..CARD }]), 300.0);
        assert_eq!(cards.len(), 2, "{cards:?}");
    }

    #[test]
    fn the_stripe_tells_which_way_up_the_back_is() {
        let mut img = Image16 { width: 1011, height: 638, data: vec![58_000; 1011 * 638 * 4], srgb: true };
        for y in 55..200 {
            img.data[y * 1011 * 4..(y + 1) * 1011 * 4].fill(6000);
        }
        for q in 0..4u8 {
            let marks = card_marks(&crate::rotate_quarters(&img, q), 300.0);
            let want = (4 - q as usize) % 4;
            assert!(marks[want] == 1.0 && (0..4).all(|k| k == want || marks[k] < 0.3), "turned {q}: {marks:?}");
        }
        let plain = Image16 { width: 1011, height: 638, data: vec![58_000; 1011 * 638 * 4], srgb: true };
        assert_eq!(card_marks(&plain, 300.0), [0.0; 4], "nothing to see, nothing claimed");
    }
}
