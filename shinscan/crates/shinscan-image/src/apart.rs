//! Tells different things on the glass apart, however unlike each other they are: a passport, a
//! receipt and two cards in one scan. What lies there has print, tint or grain, which vary in
//! both directions; the shadows between things vary in one only, so they don't join them. Plain
//! things are dark or colored over more than a shadow's width.
use crate::Pixels;
use crate::items::{Item, hull, min_rect};
use rayon::prelude::*;

/// One thing on the glass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thing {
    /// Its own edges when `sure`, otherwise about where it lies.
    pub item: Item,
    pub look: Look,
    pub sure: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// A bank card's size and round corners.
    Card,
    /// Print or tint all over: a passport, a photo.
    Solid,
    /// Print on white paper.
    Paper,
}

/// The one thing on the glass, cut at its own edges, when it is printed or tinted all over.
pub(crate) fn lone_solid(img: Pixels, dpi: f32) -> Option<Item> {
    let parts = parts(img, dpi, Cells::new(img, dpi).as_ref(), &[], false);
    matches!(parts[..], [Part { solid: true, .. }]).then(|| trim(img, dpi, &parts, 0)).flatten()
}

/// Everything on the glass, in reading order. `cards`: what [`crate::find_cards`] finds there.
pub fn things<'a>(img: impl Into<Pixels<'a>>, dpi: f32, cards: &[crate::Card]) -> Vec<Thing> {
    let img = img.into();
    let cells = Cells::new(img, dpi);
    let cells = cells.as_ref();
    let found = apart(img, dpi, cells, cards, false);
    if found.iter().all(|t| t.sure) || parts(img, dpi, cells, &[], false) == parts(img, dpi, cells, &[], true) {
        return found;
    }
    // Dust can join what lies apart, or move an edge. Sparse print looks the same, so it is only
    // left out when that settles everything.
    let clean = apart(img, dpi, cells, cards, true);
    if !clean.is_empty() && clean.iter().all(|t| t.sure) { clean } else { found }
}

/// [`things`], with or without what may be dust.
fn apart(img: Pixels, dpi: f32, cells: Option<&Cells>, cards: &[crate::Card], no_dust: bool) -> Vec<Thing> {
    let mm = dpi / 25.4;
    let first = parts(img, dpi, cells, &[], no_dust);
    // A pattern on something larger can look like a card, corners and all.
    let on_larger = |c: [f32; 2]| first.iter().any(|p| {
        p.solid && p.item.size[0].min(p.item.size[1]) > 60.0 * mm && (0..2).all(|k| c[k] > p.rect[k] && c[k] < p.rect[k + 2])
    });
    let cards: Vec<Item> = cards.iter().filter(|c| c.radius_mm > 0.0 && !on_larger(c.item.center) && !on_squares(img, mm, &c.item)).map(|c| c.item).collect();
    let parts = if cards.is_empty() { first } else { parts(img, dpi, cells, &cards, no_dust) };
    let mut things: Vec<Thing> = cards.iter().map(|&item| Thing { item, look: Look::Card, sure: true }).collect();
    let taken: Vec<Part> = parts.iter().copied().chain(cards.iter().map(|&item| Part { rect: bounds(&item), item, solid: true })).collect();
    things.extend(parts.iter().enumerate().map(|(i, p)| {
        let own = trim(img, dpi, &taken, i);
        Thing { item: own.unwrap_or(p.item), look: if p.solid { Look::Solid } else { Look::Paper }, sure: own.is_some() }
    }));
    // Rows of about 4 cm, then left to right.
    let row = |t: &Thing| ((t.item.center[1] - t.item.size[1] / 2.0) / (40.0 * mm)) as i32;
    things.sort_by(|a, b| row(a).cmp(&row(b)).then(a.item.center[0].total_cmp(&b.item.center[0])));
    things
}

/// Whether a rectangle is one of the squares of a pattern: at one of its corners, both sides run on
/// as thin lines with the same paper on either side. A thing's own sides end at its corners.
fn on_squares(img: Pixels, mm: f32, it: &Item) -> bool {
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let light = |u: f32, v: f32| -> Option<f32> {
        let (x, y) = (it.center[0] + u * c - v * s, it.center[1] + u * s + v * c);
        let inside = x >= 0.0 && y >= 0.0 && x < img.width as f32 && y < img.height as f32;
        inside.then(|| img.at(x as usize, y as usize)[1] as f32 / 257.0)
    };
    // The side at right angles to axis `k`, from 2.5 to 8.5 mm past a corner.
    let runs_on = |k: usize, corner: [f32; 2]| {
        let across = |off: f32| {
            let seen: Vec<f32> = (0..60).filter_map(|t| {
                let mut at = [0, 1].map(|a| corner[a] * it.size[a] / 2.0);
                at[k] += off * mm;
                at[1 - k] += corner[1 - k] * (2.5 + t as f32 * 0.1) * mm;
                light(at[0], at[1])
            }).collect();
            (seen.len() == 60).then(|| seen.iter().sum::<f32>() / 60.0)
        };
        let (Some(a), Some(b)) = (across(-0.9), across(0.9)) else { return false };
        let line = (-10..=10).filter_map(|o| across(o as f32 * 0.05)).fold(f32::MAX, f32::min);
        (a - b).abs() < 6.0 && a.min(b) - line > 4.0
    };
    [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]].into_iter().any(|corner| runs_on(0, corner) && runs_on(1, corner))
}

/// The thing inside a box drawn around it (pixels), cut at its own edges when they can be seen,
/// otherwise the box itself.
pub fn thing_in<'a>(img: impl Into<Pixels<'a>>, dpi: f32, [x0, y0, x1, y1]: [f32; 4]) -> Thing {
    let img = img.into();
    let boxed = Item { center: [(x0 + x1) / 2.0, (y0 + y1) / 2.0], size: [x1 - x0, y1 - y0], angle_deg: 0.0 };
    // What is drawn around something lies close to it on every side; an edge far inside is a line
    // printed across it.
    let fits = |it: &Item| {
        let [l, t, r, b] = bounds(it);
        [l - x0, t - y0, r - x1, b - y1].iter().all(|d| d.abs() <= 10.0 * dpi / 25.4)
    };
    let own = |img: Pixels, at: [f32; 2]| {
        things(img, dpi, &crate::find_cards(img, dpi))
            .into_iter()
            .map(|it| Thing { item: Item { center: [it.item.center[0] + at[0], it.item.center[1] + at[1]], ..it.item }, ..it })
            .filter(|it| it.sure && fits(&it.item))
            .max_by(|a, b| (a.item.size[0] * a.item.size[1]).total_cmp(&(b.item.size[0] * b.item.size[1])))
    };
    // On the whole glass, then with only some of the lid around it.
    own(img, [0.0; 2])
        .or_else(|| {
            let m = 5.0 * dpi / 25.4;
            let (l, t) = ((x0 - m).max(0.0).floor(), (y0 - m).max(0.0).floor());
            let (r, b) = ((x1 + m).min(img.width as f32).floor(), (y1 + m).min(img.height as f32).floor());
            own((&crate::cut_item(img, &Item { center: [(l + r) / 2.0, (t + b) / 2.0], size: [r - l, b - t], angle_deg: 0.0 })).into(), [l, t])
        })
        .unwrap_or(Thing { item: boxed, look: Look::Paper, sure: false })
}

/// Left, top, right, bottom.
fn bounds(it: &Item) -> [f32; 4] {
    crate::item_corners(it).iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])])
}

/// The outline of what lies around `at`, now that its kind is known: a kind of a fixed size tells
/// which edges are its own, and where one is that can't be seen. None when nothing fits better.
pub fn thing_like<'a>(img: impl Into<Pixels<'a>>, dpi: f32, at: &Item, kind: crate::ItemProfile) -> Option<Item> {
    let img = img.into();
    let mm = dpi / 25.4;
    // Either way round, in pixels.
    let sizes: Vec<[f32; 2]> = kind.sizes().iter().flat_map(|&(a, b)| [[a * mm, b * mm], [b * mm, a * mm]]).collect();
    let near = |a: f32, b: f32| (a - b).abs() <= 1.5 * mm;
    let is = |it: &Item, s: &[f32; 2]| near(it.size[0], s[0]) && near(it.size[1], s[1]);
    if sizes.iter().any(|s| is(at, s)) {
        return None;
    }
    let own = thing_in(img, dpi, bounds(at));
    if own.sure && (sizes.is_empty() || sizes.iter().any(|s| is(&own.item, s))) {
        return Some(own.item);
    }
    // Three edges, two of them as far apart as the kind is long or wide, place the fourth.
    let mut best: Option<(f32, Item)> = None;
    for turn in [0.0, 1.0, -1.0, 2.0, -2.0] {
        let start = Item { angle_deg: at.angle_deg + turn, ..*at };
        let sides: [Option<[f32; 2]>; 4] = std::array::from_fn(|side| edge(img, mm, &start, side, 15.0 * mm, 10.0 * mm, false));
        for size in &sizes {
            let mut seen = 0;
            let mut both = false;
            // Where both ends are seen, they count, and not the size by the book.
            let mut real = *size;
            // The middle's way from the start's along each side.
            let middle: [Option<f32>; 2] = std::array::from_fn(|k| match (sides[k], sides[k + 2]) {
                (Some(a), Some(b)) if near(start.size[k] + a[0] + b[0], size[k]) => {
                    (seen, both) = (seen + 2, true);
                    real[k] = start.size[k] + a[0] + b[0] - 0.3 * mm;
                    Some((b[0] - a[0]) / 2.0)
                }
                (Some(a), None) => {
                    seen += 1;
                    Some((size[k] - start.size[k]) / 2.0 - a[0])
                }
                (None, Some(b)) => {
                    seen += 1;
                    Some(b[0] - (size[k] - start.size[k]) / 2.0)
                }
                _ => None,
            });
            let [Some(dx), Some(dy)] = middle else { continue };
            // Edges that turn different ways are no rectangle's.
            let turns: Vec<f32> = sides.iter().flatten().map(|s| s[1]).collect();
            let mean = turns.iter().sum::<f32>() / turns.len() as f32;
            if !both || seen < 3 || turns.iter().any(|t| (t - mean).abs() > 0.03) {
                continue;
            }
            let (s, c) = start.angle_deg.to_radians().sin_cos();
            let it = Item {
                center: [start.center[0] + dx * c - dy * s, start.center[1] + dx * s + dy * c],
                size: real,
                angle_deg: start.angle_deg + mean.to_degrees(),
            };
            let off = (size[0] - at.size[0]).abs() + (size[1] - at.size[1]).abs() + mean.abs() * size[0].max(size[1]);
            if best.is_none_or(|b| off < b.0) {
                best = Some((off, it));
            }
        }
    }
    best.map(|b| b.1)
}

/// How clearly a fold crosses the middle of the longer side, as an open booklet has: how
/// much the line there stands out at half of the places along it (0–255).
pub fn fold<'a>(img: impl Into<Pixels<'a>>, dpi: f32, it: &Item) -> f32 {
    let img = img.into();
    let mm = dpi / 25.4;
    let tall = it.size[1] >= it.size[0];
    // A half of the item, whose lower or right edge is the fold.
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let q = if tall { it.size[1] / 4.0 } else { it.size[0] / 4.0 };
    let (dx, dy) = if tall { (q * s, -q * c) } else { (-q * c, -q * s) };
    let half = Item { center: [it.center[0] + dx, it.center[1] + dy], size: if tall { [it.size[0], it.size[1] / 2.0] } else { [it.size[0] / 2.0, it.size[1]] }, ..*it };
    strongest_edge(img, mm, &half, if tall { 3 } else { 2 }, 4.0 * mm, 4.0 * mm, false).map_or(0.0, |e| e.clear)
}

/// Where one thing lies, in pixels `[x0, y0, x1, y1]`: exact to about a millimetre for a card or
/// a passport, and only around the print for white paper.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Part {
    rect: [f32; 4],
    /// The same, as it lies.
    item: Item,
    /// Printed or tinted all over, not print on white paper.
    solid: bool,
}

/// Steps in both directions within a millimetre that a lid never shows (0–255).
const GRAIN: f32 = 3.0;

/// One millimetre of the scan.
#[derive(Clone, Copy, Default)]
struct Cell {
    /// How much it varies along x and along y, whichever is less (0–255).
    grain: f32,
    light: f32,
    color: f32,
}

/// The whole scan in cells.
struct Cells {
    w: usize,
    h: usize,
    /// Pixels along each side of a cell.
    cell: f32,
    cells: Vec<Cell>,
    /// Luminance and chroma of the lid (0–1).
    lid: [f32; 2],
}

impl Cells {
    fn new(img: Pixels, dpi: f32) -> Option<Self> {
        if !(75.0..=4800.0).contains(&dpi) {
            return None;
        }
        let lid = crate::items::Glass::new(img, dpi)?.lid;
        let (w, h, cell, cells) = cells(img, dpi);
        Some(Self { w, h, cell, cells, lid })
    }
}

fn cells(img: Pixels, dpi: f32) -> (usize, usize, f32, Vec<Cell>) {
    // Four small squares to a millimetre each way, against noise.
    let k = ((dpi / 25.4 / 4.0).round() as usize).max(1);
    let cell = 4 * k;
    let fw = img.width as usize;
    let (w, h) = (fw / cell, img.height as usize / cell);
    let mut out = vec![Cell::default(); w * h];
    out.par_chunks_mut(w.max(1)).enumerate().for_each_init(Vec::new, |room, (y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut v = [[0f32; 4]; 4];
            let mut rgb = [0f32; 3];
            for (j, line) in v.iter_mut().enumerate() {
                for yy in 0..k {
                    let px = img.row(y * cell + j * k + yy, x * cell, (x + 1) * cell, room);
                    for (i, p) in px.chunks_exact(4).enumerate() {
                        (0..3).for_each(|c| rgb[c] += p[c] as f32);
                        line[i / k] += 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32;
                    }
                }
            }
            let span = |get: &dyn Fn(usize, usize) -> f32| -> f32 {
                (0..4).map(|a| {
                    let (lo, hi) = (0..4).map(|b| get(a, b)).fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)));
                    hi - lo
                }).sum::<f32>() / (4.0 * 257.0 * (k * k) as f32)
            };
            let [r, g, b] = rgb.map(|v| v / (257.0 * (cell * cell) as f32));
            *o = Cell {
                grain: span(&|a, b| v[a][b]).min(span(&|a, b| v[b][a])),
                light: 0.2126 * r + 0.7152 * g + 0.0722 * b,
                color: r.max(g).max(b) - r.min(g).min(b),
            };
        }
    });
    (w, h, cell as f32, out)
}

/// Groups of cells no more than `gap` cells apart: the bounds `[x0, y0, x1, y1)`, the rectangle as
/// it lies (in cells), and how many cells.
pub(crate) fn groups(on: &[bool], w: usize, h: usize, gap: usize) -> Vec<([usize; 4], Item, usize)> {
    let mut seen = vec![false; on.len()];
    let mut out = Vec::new();
    for start in 0..on.len() {
        if !on[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let (mut stack, mut b, mut n) = (vec![start], [usize::MAX, usize::MAX, 0, 0], 0);
        let mut corners = Vec::new();
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
            n += 1;
            let (l, t) = (x as f32, y as f32);
            corners.extend([[l, t], [l + 1.0, t], [l, t + 1.0], [l + 1.0, t + 1.0]]);
            for yy in y.saturating_sub(gap)..(y + gap + 1).min(h) {
                for xx in x.saturating_sub(gap)..(x + gap + 1).min(w) {
                    let j = yy * w + xx;
                    if on[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        corners.sort_by(|a, b| a[1].total_cmp(&b[1]).then(a[0].total_cmp(&b[0])));
        if let Some((center, size, a)) = min_rect(&hull(corners)) {
            out.push((b, Item { center, size, angle_deg: a.to_degrees() }, n));
        }
    }
    out
}

/// Where print, tint or grain lies outside the `known` items. Specks and what the scanner's own
/// frame shows are left out.
fn parts(img: Pixels, dpi: f32, cells: Option<&Cells>, known: &[Item], no_dust: bool) -> Vec<Part> {
    let Some(&Cells { w, h, cell, ref cells, lid: glass }) = cells else { return Vec::new() };
    let rim = 2;
    if w <= 4 * rim + 5 || h <= 4 * rim + 5 {
        return Vec::new();
    }
    let mut on: Vec<bool> = cells.iter().map(|v| v.grain > GRAIN).collect();
    // Plain and unlike the lid across 5 mm; the darkest shadows beside things are 3 mm wide.
    let lid = glass.map(|v| v * 255.0);
    let plain: Vec<bool> = cells.iter().zip(&on).map(|(v, &on)| on || v.light < lid[0] - 60.0 || v.color > lid[1] + 30.0).collect();
    for y in rim..h - rim - 4 {
        for x in rim..w - rim - 4 {
            if (y..y + 5).all(|yy| plain[yy * w + x..][..5].iter().all(|&p| p)) {
                (y..y + 5).for_each(|yy| on[yy * w + x..][..5].fill(true));
            }
        }
    }
    for (i, v) in on.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        *v &= x >= rim && y >= rim && x + rim < w && y + rim < h;
        *v = *v && !known.iter().any(|it| {
            let (s, c) = it.angle_deg.to_radians().sin_cos();
            let (dx, dy) = ((x as f32 + 0.5) * cell - it.center[0], (y as f32 + 0.5) * cell - it.center[1]);
            (dx * c + dy * s).abs() < it.size[0] / 2.0 + 3.0 * cell && (dy * c - dx * s).abs() < it.size[1] / 2.0 + 3.0 * cell
        });
    }
    let mut parts = Vec::new();
    let whole = |it: Item| Item { center: it.center.map(|v| v * cell), size: it.size.map(|v| v * cell), ..it };
    let full = |[x0, y0, x1, y1]: [usize; 4]| [x0 as f32 * cell, y0 as f32 * cell, x1 as f32 * cell, y1 as f32 * cell];
    // Grain without a gap first: thin bridges between two things are cut by asking for company.
    let dense: Vec<bool> = (0..w * h).map(|i| {
        let (x, y) = (i % w, i / w);
        on[i] && (y.saturating_sub(1)..(y + 2).min(h)).flat_map(|yy| (x.saturating_sub(1)..(x + 2).min(w)).map(move |xx| yy * w + xx)).filter(|&j| on[j]).count() >= 6
    }).collect();
    for (b, it, n) in groups(&dense, w, h, 1) {
        if it.size[0].min(it.size[1]) >= 30.0 && n as f32 >= 0.85 * it.size[0] * it.size[1] {
            parts.push(Part { rect: full(b), item: whole(it), solid: true });
            // Nothing of it, or of its own edge, counts again.
            for y in b[1].saturating_sub(3)..(b[3] + 3).min(h) {
                on[y * w..][b[0].saturating_sub(3)..(b[2] + 3).min(w)].fill(false);
            }
        }
    }
    // Dust: up to four cells with hardly another one within 4 mm. Print, however sparse, has more.
    let set = if no_dust { on.clone() } else { vec![false; w * h] };
    for ([x0, y0, x1, y1], ..) in groups(&set, w, h, 1).into_iter().filter(|g| g.2 <= 4) {
        let r = (4.0 * dpi / 25.4 / cell).round() as usize;
        let around: usize = (y0.saturating_sub(r)..(y1 + r).min(h)).map(|y| set[y * w..][x0.saturating_sub(r)..(x1 + r).min(w)].iter().filter(|&&v| v).count()).sum();
        if around <= 6 {
            (y0..y1).for_each(|y| on[y * w..][x0..x1].fill(false));
        }
    }
    // Then print, whose lines stand up to a centimetre apart.
    for (b, it, n) in groups(&on, w, h, 10) {
        let px = b.map(|v| (v as f32 * cell) as usize);
        if n >= 12 && (b[2] - b[0]).max(b[3] - b[1]) >= 8 && !(n <= 75 && crate::dust::only_hair(img, dpi, px, glass[0])) {
            parts.push(Part { rect: full(b), item: whole(it), solid: false });
        }
    }
    parts
}

/// The largest piece of the scan around one part that holds none of the others, up to 60 mm out.
fn room(size: (u32, u32), dpi: f32, parts: &[Part], i: usize) -> [f32; 4] {
    let mm = dpi / 25.4;
    let mut r = parts[i].rect;
    for side in 0..4 {
        let (axis, up) = (side % 2, side >= 2);
        let end = if axis == 0 { size.0 } else { size.1 } as f32;
        let far = if up { (r[side] + 60.0 * mm).min(end) } else { (r[side] - 60.0 * mm).max(0.0) };
        let other = 1 - axis;
        r[side] = parts.iter().enumerate()
            .filter(|&(j, p)| j != i && p.rect[other] < r[other + 2] && p.rect[other + 2] > r[other])
            .fold(far, |far, (_, p)| {
                if up && p.rect[axis] >= parts[i].rect[side] - mm {
                    far.min(p.rect[axis] - 1.5 * mm).max(parts[i].rect[side])
                } else if !up && p.rect[axis + 2] <= parts[i].rect[side] + mm {
                    far.max(p.rect[axis + 2] + 1.5 * mm).min(parts[i].rect[side])
                } else {
                    far
                }
            });
    }
    r
}

/// The part cut at its own edges, to a fraction of a millimetre, or `None` unless all four can be
/// seen. An edge is a step in brightness that holds along the whole side: print and pictures
/// change along it, and a shadow has no step, however dark.
fn trim(img: Pixels, dpi: f32, parts: &[Part], i: usize) -> Option<Item> {
    let mm = dpi / 25.4;
    let part = parts[i];
    let mut it = part.item;
    if !part.solid {
        let clamp = |v: f32, end: u32| v.clamp(0.0, end as f32) as usize;
        let [l, t, r, b] = part.rect;
        it = Item { angle_deg: crate::page::item_skew(img, [clamp(l, img.width), clamp(t, img.height), clamp(r, img.width), clamp(b, img.height)]), center: [(l + r) / 2.0, (t + b) / 2.0], size: [r - l, b - t] };
    }
    let room = room(img.size(), dpi, parts, i);
    // Left, top, right, bottom: how far out an edge can lie. White paper can end far from its print.
    let out: [f32; 4] = std::array::from_fn(|side| {
        let free = (room[side] - part.rect[side]).abs();
        if part.solid { free.min(3.0 * mm) } else { free }
    });
    for round in 0..3 {
        // The shade at the end of a curled slip counts as print.
        let (reach_in, reach_out) = if round == 0 { (if part.solid { 3.0 } else { 6.0 } * mm, out) } else { (1.0 * mm, [1.0 * mm; 4]) };
        let sides: [Option<[f32; 2]>; 4] = std::array::from_fn(|side| edge(img, mm, &it, side, reach_in, reach_out[side], !part.solid && round == 0));
        let [Some(l), Some(t), Some(r), Some(b)] = sides else { return None };
        // The longer sides tell the angle best. Sides that turn different ways are no rectangle's.
        let turns = [(l[1], it.size[1]), (t[1], it.size[0]), (r[1], it.size[1]), (b[1], it.size[0])];
        let sum: f32 = turns.iter().map(|t| t.1 * t.1).sum();
        let turn = turns.iter().map(|t| t.0 * t.1 * t.1).sum::<f32>() / sum;
        if round == 2 && turns.iter().any(|t| (t.0 - turn).abs() > 0.03) {
            return None;
        }
        let (s, c) = it.angle_deg.to_radians().sin_cos();
        let (dx, dy) = ((r[0] - l[0]) / 2.0, (b[0] - t[0]) / 2.0);
        it = Item {
            center: [it.center[0] + dx * c - dy * s, it.center[1] + dx * s + dy * c],
            size: [it.size[0] + l[0] + r[0], it.size[1] + t[0] + b[0]],
            angle_deg: it.angle_deg + turn.to_degrees(),
        };
    }
    if it.angle_deg.abs() < 0.05 {
        it.angle_deg = 0.0;
    }
    // A hair inside, so nothing of the lid stays along the cut.
    it.size = it.size.map(|v| v - 0.3 * mm);
    (it.size[0].min(it.size[1]) >= 20.0 * mm).then_some(it)
}

/// How far outside `it` its edge on one side (left, top, right, bottom) lies, in pixels, and the
/// angle between the two (clockwise, radians).
fn edge(img: Pixels, mm: f32, it: &Item, side: usize, reach_in: f32, reach_out: f32, outermost: bool) -> Option<[f32; 2]> {
    strongest_edge(img, mm, it, side, reach_in, reach_out, outermost).filter(|e| e.clear >= FAINTEST)?.line
}

/// The least step that is an edge (0–255): more than one level of an 8-bit scan, which even
/// shading has. White paper on a white lid was measured at 1.4, the lid's own noise at 0.3.
const FAINTEST: f32 = 1.2;

struct Edge {
    /// The step in brightness, beyond what is usual around it (0–255).
    clear: f32,
    line: Option<[f32; 2]>,
}

fn strongest_edge(img: Pixels, mm: f32, it: &Item, side: usize, reach_in: f32, reach_out: f32, outermost: bool) -> Option<Edge> {
    /// Places along the side, each looked at on its own.
    const PLACES: usize = 24;
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let (u, v) = ([c, s], [-s, c]);
    let neg = |a: [f32; 2]| [-a[0], -a[1]];
    let (out, along) = [(neg(u), neg(v)), (neg(v), u), (u, v), (v, neg(u))][side];
    let (half, far) = if side % 2 == 0 { (it.size[1] / 2.0, it.size[0] / 2.0) } else { (it.size[0] / 2.0, it.size[1] / 2.0) };
    // A quarter of a millimetre at a time.
    let q = mm / 4.0;
    let n = ((reach_in + reach_out) / q) as usize;
    let place = 2.0 * 0.92 * half / PLACES as f32;
    let (fw, fh) = (img.width as f32, img.height as f32);
    let light = |p: usize, d: usize| -> Option<f32> {
        let mut sum = 0.0;
        for i in 0..12 {
            for j in 0..2 {
                let t = -0.92 * half + place * (p as f32 + (i as f32 + 0.5) / 12.0);
                let r = far - reach_in + q * (d as f32 + j as f32 / 2.0 + 0.25);
                let (x, y) = (it.center[0] + along[0] * t + out[0] * r, it.center[1] + along[1] * t + out[1] * r);
                // The glass itself ends in a steep shade.
                if x < 2.5 * mm || y < 2.5 * mm || x >= fw - 2.5 * mm || y >= fh - 2.5 * mm {
                    return None;
                }
                let px = img.at(x as usize, y as usize);
                sum += 0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32;
            }
        }
        Some(sum / (24.0 * 257.0))
    };
    let mut rows: Vec<Vec<f32>> = Vec::new();
    for d in 0..n {
        let row: Option<Vec<f32>> = (0..PLACES).map(|p| light(p, d)).collect();
        // The end of the scan.
        let Some(row) = row else { break };
        rows.push(row);
    }
    if rows.len() < 8 {
        return None;
    }
    // The step across half a millimetre, at each place.
    let step = |d: usize, p: usize| (rows[d][p] + rows[d + 1][p] - rows[d - 1][p] - rows[d - 2][p]) / 2.0;
    let median = |mut v: Vec<f32>| {
        let mid = v.len() / 2;
        *v.select_nth_unstable_by(mid, f32::total_cmp).1
    };
    let steps: Vec<f32> = (0..rows.len()).map(|d| if d < 2 || d + 1 >= rows.len() { 0.0 } else { median((0..PLACES).map(|p| step(d, p)).collect()) }).collect();
    // Shading rises evenly for millimetres; an edge stands out from what is around it.
    let clear = |d: usize| {
        let near: Vec<f32> = (d.saturating_sub(12)..(d + 13).min(steps.len())).filter(|&e| e.abs_diff(d) > 3).map(|e| steps[e].abs()).collect();
        steps[d].abs() - if near.is_empty() { 0.0 } else { median(near) }
    };
    let strongest = |of: std::ops::Range<usize>| of.max_by(|&a, &b| clear(a).total_cmp(&clear(b)));
    // A ruled line across a slip is stronger than the end of white paper on a white lid, so there
    // the outermost edge counts, and not the strongest. It is a peak within 1.5 mm; the shadow of
    // something else only grows towards it.
    let peak = |d: usize| {
        clear(d) >= FAINTEST && [d - 6, d - 5, d - 4, d + 4, d + 5, d + 6].iter().all(|&e| clear(e) < 0.6 * clear(d)) && (d - 3..d + 4).all(|e| clear(e) <= clear(d))
    };
    let last = if outermost { (8..rows.len().saturating_sub(7)).rev().find(|&d| peak(d)) } else { None };
    let best = match last {
        Some(d) => d,
        None => strongest(2..rows.len() - 1)?,
    };
    let clear = clear(best);
    // Where each place has the same step, and the line through them.
    let sign = steps[best].signum();
    let found: Vec<[f32; 2]> = (0..PLACES).filter_map(|p| {
        let near = best.saturating_sub(8).max(2)..(best + 9).min(rows.len() - 1);
        let d = near.max_by(|&a, &b| (sign * step(a, p)).total_cmp(&(sign * step(b, p))))?;
        (sign * step(d, p) >= 0.4 * steps[best].abs()).then_some([-0.92 * half + place * (p as f32 + 0.5), d as f32])
    }).collect();
    if found.len() * 3 < PLACES * 2 {
        return Some(Edge { clear, line: None });
    }
    let mut slopes = Vec::new();
    for (i, a) in found.iter().enumerate() {
        slopes.extend(found[i + 1..].iter().filter(|b| b[0] - a[0] > half / 2.0).map(|b| (b[1] - a[1]) * q / (b[0] - a[0])));
    }
    if slopes.is_empty() {
        return Some(Edge { clear, line: None });
    }
    let slope = median(slopes);
    let at = median(found.iter().map(|[t, d]| d * q - t * slope).collect());
    // Along each side runs clockwise, so a side that comes nearer going along turns clockwise.
    Some(Edge { clear, line: Some([at - reach_in, -slope]) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Image16;
    use crate::ItemProfile;

    #[test]
    fn a_known_kind_finds_its_edges_and_nothing_else_is_forced_into_it() {
        const DPI: f32 = 150.0;
        let mm = DPI / 25.4;
        // On a white lid; `fade`: the right end is as white as the lid.
        let glass = |size: [f32; 2], tilt: f32, fade: bool| {
            let (w, h) = (1200, 1000);
            let mut img = Image16 { width: w, height: h, data: vec![65535; (w * h * 4) as usize], srgb: true };
            let (s, c) = tilt.to_radians().sin_cos();
            for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
                let (x, y) = ((i as u32 % w) as f32 / mm - 100.0, (i as u32 / w) as f32 / mm - 85.0);
                let (u, v) = (x * c + y * s, y * c - x * s);
                let on = u.abs() < size[0] / 2.0 && v.abs() < size[1] / 2.0;
                let light = if !on { 249.0 } else if fade { 215.0 + 34.0 * ((u - 30.0) / 25.0).clamp(0.0, 1.0) } else { 215.0 };
                p[..3].fill((light * 257.0) as u16);
            }
            img
        };
        // A loose box around it, 6 mm off on one side.
        let drawn = |size: [f32; 2]| Item { center: [(100.0 + 1.0) * mm, 85.0 * mm], size: [(size[0] + 10.0) * mm, (size[1] + 6.0) * mm], angle_deg: 0.0 };
        let passport = [125.0, 88.0];
        for (tilt, fade) in [(0.0, false), (1.2, false), (0.0, true), (0.8, true)] {
            let it = thing_like(&glass(passport, tilt, fade), DPI, &drawn(passport), ItemProfile::Passport).unwrap_or_else(|| panic!("tilt {tilt}, fade {fade}: nothing"));
            let off = (0..2).map(|k| (it.size[k] / mm - passport[k]).abs().max((it.center[k] / mm - [100.0, 85.0][k]).abs())).fold(0.0, f32::max);
            assert!(off < 1.0 && (it.angle_deg - tilt).abs() < 0.4, "tilt {tilt}, fade {fade}: {off} {it:?}");
        }
        // Something of another size keeps the outline it has, and so does a good one.
        let other = [100.0, 100.0];
        assert!(thing_like(&glass(other, 0.0, false), DPI, &drawn(other), ItemProfile::Passport).is_none());
        let good = Item { center: [100.0 * mm, 85.0 * mm], size: passport.map(|v| v * mm), angle_deg: 0.0 };
        assert!(thing_like(&glass(passport, 0.0, false), DPI, &good, ItemProfile::Passport).is_none());
    }
}
