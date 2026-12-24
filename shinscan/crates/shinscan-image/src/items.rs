//! Several items on the glass in one scan (DESIGN §3 "multi-crop"): photos, cards or receipts
//! laid side by side are found, each as a rotated rectangle, and cut out upright.
//!
//! Works on a copy reduced to about 75 dpi: what differs from the lid (brightness or colour,
//! against the scan's border) is marked, small gaps are closed and holes filled, and every large
//! enough connected part gets its minimum-area rectangle (rotating calipers over its hull).
//! A white-bordered photo on a white lid shows only by its picture; its border is lost, as in
//! every scanner app that crops by content.

use rayon::prelude::*;

use crate::{Image16, Pixels};
use crate::document::nth;
use crate::planes::brightness;
use crate::runs::Runs;
use crate::wide::wide;

/// One item: a rectangle in the scan's pixels, turned `angle_deg` clockwise.
#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Item {
    pub center: [f32; 2],
    /// Width along the item's own x axis, height along its y axis.
    pub size: [f32; 2],
    pub angle_deg: f32,
}

/// Smallest item kept, each side (mm), and its least area (mm²).
const MIN_SIDE_MM: f32 = 12.0;
const MIN_AREA_MM2: f32 = 400.0;

pub fn find_items<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Vec<Item> {
    Glass::new(img.into(), dpi).map_or(Vec::new(), |g| g.items(0.06, 0.08))
}

/// A scan reduced to about 75 dpi, and what its lid looks like.
pub(crate) struct Glass {
    w: usize,
    h: usize,
    /// Pixels of the scan along each side of one of these.
    k: usize,
    dpi: f32,
    /// Luminance and chroma (0–1).
    light: Vec<f32>,
    color: Vec<f32>,
    pub(crate) lid: [f32; 2],
    /// Median distance of the frame's luminance from the lid's.
    noise: f32,
}

impl Glass {
    pub(crate) fn new(img: Pixels, dpi: f32) -> Option<Glass> {
        let k = (dpi / 75.0).round().max(1.0) as usize;
        let fw = img.width as usize;
        let (w, h) = (fw / k, img.height as usize / k);
        if w < 8 || h < 8 {
            return None;
        }
        let (mut light, mut color) = (vec![0f32; w * h], vec![0f32; w * h]);
        light.par_chunks_mut(w).zip(color.par_chunks_mut(w)).enumerate().for_each_init(
            || (vec![[0f32; 4]; w], Vec::new()),
            |(sums, room), (y, (light, color))| {
                sums.fill([0.0; 4]);
                for y in y * k..(y + 1) * k {
                    add_cells(img.row(y, 0, w * k, room), k, sums);
                }
                shades(sums, (k * k) as f32 * 65535.0, light, color);
            },
        );
        // The lid: the median of a thin frame round the scan (items rarely touch every edge).
        let m = (w.min(h) / 50).max(1);
        let frame = |of: &[f32]| -> Vec<f32> {
            let row = |y: usize| &of[y * w..][..w];
            (0..h)
                .flat_map(|y| if y < m || y >= h - m { [row(y), &[]] } else { [&row(y)[..m], &row(y)[w - m..]] })
                .flatten()
                .copied()
                .collect()
        };
        let median = |v: &mut Vec<f32>| {
            let mid = v.len() / 2;
            *v.select_nth_unstable_by(mid, f32::total_cmp).1
        };
        let mut around = frame(&light);
        let lid = [median(&mut around), median(&mut frame(&color))];
        around.iter_mut().for_each(|v| *v = (*v - lid[0]).abs());
        let noise = median(&mut around);
        Some(Glass { w, h, k, dpi, light, color, lid, noise })
    }

    /// [`find_items`] with its own limits for how far from the lid an item must be, in brightness
    /// and in color (0–1). Low limits also find a white card by its faint shadows.
    pub(crate) fn items(&self, min_l: f32, min_c: f32) -> Vec<Item> {
        let mm = 25.4 / self.dpi;
        let large = |it: &Item| (it.size[0].min(it.size[1]) + 0.5 * self.k as f32) * mm >= MIN_SIDE_MM;
        in_reading_order(self.outlines(min_l, min_c, MIN_AREA_MM2).into_iter().map(|(it, ..)| it).filter(large).collect())
    }

    /// Everything of at least `min_area` mm² that differs from the lid: the rectangle around it,
    /// the share of the rectangle it covers, and whether it is a line along the edge of the glass:
    /// the scanner's frame, or the dark strip where something thick lifts the lid.
    fn outlines(&self, min_l: f32, min_c: f32, min_area: f32) -> Vec<(Item, f32, bool)> {
        let &Glass { w, h, k, dpi, .. } = self;
        // Noise in the frame sets how far from the lid counts as an item.
        let t_l = (self.noise * 6.0).max(min_l);
        let mut fg = vec![0u8; w * h];
        for ((out, light), color) in fg.chunks_exact_mut(w).zip(self.light.chunks_exact(w)).zip(self.color.chunks_exact(w)) {
            unlike_lid(light, color, self.lid, [t_l, min_c], out);
        }
        // Close gaps (pale areas inside a photo) by 1.5 mm, then fill holes: what is left out is
        // what the background reaches from the border.
        let r = ((1.5 * dpi / 25.4) / k as f32).round().max(1.0) as usize;
        fg = dilate(&fg, w, r);
        fg.iter_mut().for_each(|v| *v ^= 1);
        fg = dilate(&fg, w, r);
        let off = Runs::new(w, h, |y, out| out.copy_from_slice(&fg[y * w..][..w]), |_| ());
        let part = off.parts();
        let mut outside = vec![false; off.runs.len()];
        for y in 0..h {
            for i in off.row(y) {
                if y == 0 || y == h - 1 || off.runs[i].from == 0 || off.runs[i].to as usize == w {
                    outside[part[i] as usize] = true;
                }
            }
        }
        fg.fill(1);
        for y in 0..h {
            for i in off.row(y).filter(|&i| outside[part[i] as usize]) {
                fg[y * w..][off.runs[i].from as usize..off.runs[i].to as usize].fill(0);
            }
        }
        // Connected parts, in the order of their first pixels.
        let mm = 25.4 / dpi * k as f32; // mm per reduced pixel
        let on = Runs::new(w, h, |y, out| out.copy_from_slice(&fg[y * w..][..w]), |_| ());
        let part = on.parts();
        let mut count = vec![0usize; on.runs.len()];
        for (run, &p) in on.runs.iter().zip(&part) {
            count[p as usize] += (run.to - run.from) as usize;
        }
        let large = |p: usize| (count[p] as f32) * mm * mm >= min_area;
        let mut edges: std::collections::BTreeMap<u32, Vec<[f32; 2]>> = Default::default();
        // Of each part, how much lies in the outermost 3 mm and 8 mm, and whether it touches the edge.
        let rims = [3.0, 8.0].map(|r| (r / mm).round() as usize);
        let mut at_rim = vec![([0usize; 2], false); on.runs.len()];
        for y in 0..h {
            for i in on.row(y).filter(|&i| large(part[i] as usize)) {
                let (from, to) = (on.runs[i].from as usize, on.runs[i].to as usize);
                let at = &mut at_rim[part[i] as usize];
                for (sum, rim) in at.0.iter_mut().zip(rims) {
                    *sum += if y < rim || y + rim >= h {
                        to - from
                    } else {
                        rim.min(to).saturating_sub(from) + to.saturating_sub(from.max(w.saturating_sub(rim)))
                    };
                }
                at.1 |= y == 0 || y == h - 1 || from == 0 || to == w;
                // Pixel corners, so the rectangle covers whole pixels.
                let (x0, x1, y) = (on.runs[i].from as f32, on.runs[i].to as f32, y as f32);
                edges.entry(part[i]).or_default().extend([[x0, y], [x1, y], [x0, y + 1.0], [x1, y + 1.0]]);
            }
        }
        let mut items = Vec::new();
        for (p, edge) in edges {
            let Some((c, s, a)) = min_rect(&hull(edge)) else { continue };
            // Back to full resolution, a quarter pixel in from each side (the reduced edge is soft).
            let kf = k as f32;
            let inset = 0.5 * kf;
            let angle_deg = if a.to_degrees().abs() < 0.3 { 0.0 } else { a.to_degrees() };
            let item = Item { center: [c[0] * kf, c[1] * kf], size: [(s[0] * kf - inset).max(1.0), (s[1] * kf - inset).max(1.0)], angle_deg };
            let (all, ([rim, wide], touches)) = (count[p as usize], at_rim[p as usize]);
            let covered = all as f32 / (s[0] * s[1]).max(1.0);
            // The shadow is wider where the lid stands higher: 7 mm were measured beside a passport.
            items.push((item, covered, rim == all || (touches && covered < 0.1 && wide * 20 >= all * 19)));
        }
        items
    }
}

impl Item {
    /// The cut as a turn about the scan's center and a crop, as pages are described.
    pub fn fit(&self, size: (u32, u32)) -> crate::PageFit {
        let (cx, cy) = (size.0 as f32 / 2.0, size.1 as f32 / 2.0);
        let (s, c) = self.angle_deg.to_radians().sin_cos();
        let (dx, dy) = (self.center[0] - cx, self.center[1] - cy);
        let (u, v) = (cx + dx * c + dy * s, cy - dx * s + dy * c);
        let (hw, hh) = (self.size[0] / 2.0, self.size[1] / 2.0);
        crate::PageFit { measured_deg: self.angle_deg, angle_deg: self.angle_deg, crop: [u - hw, v - hh, u + hw, v + hh], edges: [true; 4] }
    }
}

/// A photo that lies alone on the glass. `None` when anything else lies there too, such as a
/// caption or a second photo, when it is no full rectangle, or when it fills the glass: then
/// cutting could lose something, or there is nothing to cut.
pub fn lone_photo<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Option<Item> {
    let img = img.into();
    /// Dust is smaller; a word is larger.
    const SPECK_MM2: f32 = 8.0;
    let glass = Glass::new(img, dpi)?;
    let mm = dpi / 25.4;
    let (w, h) = (img.width as f32, img.height as f32);
    let mut lone = None;
    for (it, covered, rim) in glass.outlines(0.06, 0.08, SPECK_MM2) {
        let (short, area) = (it.size[0].min(it.size[1]) / mm, it.size[0] * it.size[1] / (mm * mm));
        if rim {
            continue;
        }
        let c = crate::item_corners(&it);
        let bound = |k: usize| c.iter().fold([f32::MAX, 0.0f32], |b, p| [b[0].min(p[k]), b[1].max(p[k])]);
        let ([x0, x1], [y0, y1]) = (bound(0), bound(1));
        // What it covers is what a hair can: a thin line, wherever its box lies.
        if it.size[0] * it.size[1] * covered < 60.0 * mm * mm && crate::dust::only_hair(img, dpi, [x0, y0, x1, y1].map(|v| v.max(0.0) as usize), glass.lid[0]) {
            continue;
        }
        if lone.is_some() || short < MIN_SIDE_MM || area < MIN_AREA_MM2 || covered < 0.93 || it.size[0] * it.size[1] > 0.85 * w * h {
            return None;
        }
        lone = Some(it);
    }
    lone.map(|it| {
        let it = sharpen_edges(img, mm, glass.lid, without_specks(img, mm, glass.lid, it));
        // A speck can also turn the rectangle a little, and only shows once that is put right.
        let again = without_specks(img, mm, glass.lid, it);
        if again == it { it } else { sharpen_edges(img, mm, glass.lid, again) }
    })
}

/// Takes back what a speck close to a side added to the rectangle: up to 4.5 mm in which all that
/// is unlike the lid lies in one small spot.
fn without_specks(img: Pixels, mm: f32, lid: [f32; 2], it: Item) -> Item {
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let q = mm / 6.0;
    let shrink: [f32; 4] = std::array::from_fn(|side| {
        let (k, sign) = (side % 2, if side < 2 { -1.0 } else { 1.0 });
        let half = it.size[1 - k] / 2.0;
        let mut spot = [f32::MAX, f32::MIN];
        let steps = (4.5 * mm / q) as usize;
        for d in 0..steps {
            let far = sign * (it.size[k] / 2.0 - (d as f32 + 0.5) * q);
            for i in 0..(2.0 * half / q) as usize {
                let t = (i as f32 + 0.5) * q - half;
                let (u, v) = if k == 0 { (far, t) } else { (t, far) };
                let (x, y) = (it.center[0] + u * c - v * s, it.center[1] + u * s + v * c);
                if x < 0.0 || y < 0.0 || x >= img.width as f32 || y >= img.height as f32 {
                    continue;
                }
                let [r, g, b] = [0, 1, 2].map(|n| img.at(x as usize, y as usize)[n] as f32 / 65535.0);
                if (0.2126 * r + 0.7152 * g + 0.0722 * b - lid[0]).abs() > 0.06 || r.max(g).max(b) - r.min(g).min(b) - lid[1] > 0.08 {
                    spot = [spot[0].min(t), spot[1].max(t)];
                }
            }
            if spot[1] - spot[0] > 1.5 * mm {
                // Only a side's own roughness, or something to keep.
                return if d as f32 * q > mm { d as f32 * q } else { 0.0 };
            }
        }
        0.0
    });
    let (dx, dy) = ((shrink[0] - shrink[2]) / 2.0, (shrink[1] - shrink[3]) / 2.0);
    Item {
        center: [it.center[0] + dx * c - dy * s, it.center[1] + dx * s + dy * c],
        size: [it.size[0] - shrink[0] - shrink[2], it.size[1] - shrink[1] - shrink[3]],
        ..it
    }
}

/// Moves a roughly known rectangle onto the edges of what lies there, to a fraction of a
/// millimetre. A side that can't be read stays where it is.
fn sharpen_edges(img: Pixels, mm: f32, lid: [f32; 2], it: Item) -> Item {
    const SAMPLES: usize = 64;
    let (fw, fh) = (img.width as isize, img.height as isize);
    let (s, c) = it.angle_deg.to_radians().sin_cos();
    let (u, v) = ([c, s], [-s, c]);
    let (hw, hh) = (it.size[0] / 2.0, it.size[1] / 2.0);
    // How unlike the lid the scan is at a point; nothing lies beyond the scan.
    let unlike = |x: f32, y: f32| -> f32 {
        let (x, y) = (x.floor() as isize, y.floor() as isize);
        if x < 0 || y < 0 || x >= fw || y >= fh {
            return 0.0;
        }
        let p = img.at(x as usize, y as usize);
        let [r, g, b] = [p[0], p[1], p[2]].map(|n| n as f32 / 65535.0);
        (0.2126 * r + 0.7152 * g + 0.0722 * b - lid[0]).abs() + (r.max(g).max(b) - r.min(g).min(b) - lid[1]).max(0.0)
    };
    let median = |v: &mut Vec<f32>, share: f32| {
        let at = ((v.len() - 1) as f32 * share) as usize;
        *v.select_nth_unstable_by(at, f32::total_cmp).1
    };
    // Along, outward, half length, distance from the middle, and how a turn moves the side.
    let neg = |a: [f32; 2]| [-a[0], -a[1]];
    let sides = [(v, neg(u), hh, hw, 1.0f32), (u, neg(v), hw, hh, -1.0), (v, u, hh, hw, -1.0), (u, v, hw, hh, 1.0)];
    let reach = (2.5 * mm).ceil() as isize;
    let found: Vec<Vec<[f32; 2]>> = sides.iter().map(|&(along, out, half, far, _)| {
        (0..SAMPLES).filter_map(|i| {
            let t = half * 0.92 * (2.0 * (i as f32 + 0.5) / SAMPLES as f32 - 1.0);
            // Five pixels side by side, against noise.
            let at = |d: isize| -> f32 {
                let d = far + d as f32;
                (-2..=2).map(|j| {
                    let t = t + j as f32;
                    unlike(it.center[0] + along[0] * t + out[0] * d, it.center[1] + along[1] * t + out[1] * d)
                }).sum::<f32>() / 5.0
            };
            let inside = (-reach..-reach / 3).map(at).sum::<f32>() / (reach - reach / 3) as f32;
            let limit = (inside / 2.0).max(0.03);
            // From the inside out, to where the lid begins.
            let mut d = -reach / 3;
            if at(d) < limit {
                return None;
            }
            while d < reach && (at(d) >= limit || at(d + 1) >= limit) {
                d += 1;
            }
            // Between the last pixel of the photo and the first of the lid.
            let (last, first) = (at(d - 1), at(d));
            (d < reach).then(|| [t, (d - 1) as f32 + ((last - limit) / (last - first).max(1e-6)).clamp(0.0, 1.0)])
        }).collect()
    }).collect();
    // Each side's slope is the median of those between points half a side apart.
    let slopes: Vec<(f32, f32)> = found.iter().zip(&sides).filter(|(p, _)| p.len() * 5 >= SAMPLES * 3).map(|(p, side)| {
        let half = p.len() / 2;
        let mut all: Vec<f32> = (0..p.len() - half).map(|i| (p[i + half][1] - p[i][1]) / (p[i + half][0] - p[i][0])).collect();
        (median(&mut all, 0.5) * side.4, side.2)
    }).collect();
    let weight: f32 = slopes.iter().map(|s| s.1 * s.1).sum();
    if weight == 0.0 {
        return it;
    }
    let turn = slopes.iter().map(|s| s.0 * s.1 * s.1).sum::<f32>() / weight;
    // Sides that turn different ways are no rectangle's.
    if turn.abs() > 0.05 || slopes.iter().any(|s| (s.0 - turn).abs() > 0.03) {
        return it;
    }
    // A little inside most of the points, so no lid stays along the cut.
    let moved: Vec<f32> = found.iter().zip(&sides).map(|(p, side)| {
        if p.len() * 5 < SAMPLES * 3 {
            return 0.0;
        }
        let mut all: Vec<f32> = p.iter().map(|[t, d]| d - t * turn * side.4).collect();
        median(&mut all, 0.2) - 0.1 * mm
    }).collect();
    let angle = it.angle_deg.to_radians() + turn;
    let (s, c) = angle.sin_cos();
    let (dx, dy) = ((moved[2] - moved[0]) / 2.0, (moved[3] - moved[1]) / 2.0);
    let angle_deg = if angle.to_degrees().abs() < 0.05 { 0.0 } else { angle.to_degrees() };
    Item {
        center: [it.center[0] + dx * c - dy * s, it.center[1] + dx * s + dy * c],
        size: [it.size[0] + moved[0] + moved[2], it.size[1] + moved[1] + moved[3]],
        angle_deg,
    }
}

wide! {
    /// Adds every `k` pixels of a row to one sum each, one after the other.
    fn add_cells(rgba: &[u16], k: usize, sums: &mut [[f32; 4]]) {
        for (px, sum) in rgba.as_chunks::<4>().0.chunks(k).zip(sums) {
            for p in px {
                for c in 0..4 {
                    sum[c] += p[c] as f32;
                }
            }
        }
    }
}

wide! {
    fn shades(sums: &[[f32; 4]], n: f32, light: &mut [f32], color: &mut [f32]) {
        for ((s, light), color) in sums.iter().zip(light).zip(color) {
            let [r, g, b] = [s[0] / n, s[1] / n, s[2] / n];
            *light = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            *color = r.max(g).max(b) - r.min(g).min(b);
        }
    }
}

wide! {
    fn unlike_lid(light: &[f32], color: &[f32], lid: [f32; 2], limits: [f32; 2], out: &mut [u8]) {
        for ((o, l), c) in out.iter_mut().zip(light).zip(color) {
            *o = ((l - lid[0]).abs() > limits[0]) as u8 | (c - lid[1] > limits[1]) as u8;
        }
    }
}

/// Rows top to bottom (items whose centres are within half a height), then left to right.
fn in_reading_order(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by(|a, b| a.center[1].total_cmp(&b.center[1]));
    let mut rows: Vec<Vec<Item>> = Vec::new();
    for it in items {
        match rows.last_mut() {
            Some(row) if (it.center[1] - row[0].center[1]).abs() < row[0].size[1].min(it.size[1]) / 2.0 => row.push(it),
            _ => rows.push(vec![it]),
        }
    }
    rows.into_iter()
        .flat_map(|mut r| {
            r.sort_by(|a, b| a.center[0].total_cmp(&b.center[0]));
            r
        })
        .collect()
}

wide! {
    fn or(into: &mut [u8], other: &[u8]) {
        into.iter_mut().zip(other).for_each(|(a, b)| *a |= b);
    }
}

/// Sets everything within a (2r+1)² square of what is set.
fn dilate(m: &[u8], w: usize, r: usize) -> Vec<u8> {
    let mut along = m.to_vec();
    along.par_chunks_mut(w).zip(m.par_chunks(w)).with_min_len(16).for_each(|(out, row)| {
        for d in 1..=r.min(w - 1) {
            or(out, &row[d..]);
            or(&mut out[d..], row);
        }
    });
    let (h, mut out) = (m.len() / w, along.clone());
    out.par_chunks_mut(w).with_min_len(16).enumerate().for_each(|(y, out)| {
        for yy in (y.saturating_sub(r)..=(y + r).min(h - 1)).filter(|&yy| yy != y) {
            or(out, &along[yy * w..][..w]);
        }
    });
    out
}

/// Convex hull (Andrew's monotone chain), counter-clockwise in y-down coordinates' mirror.
pub(crate) fn hull(mut p: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    p.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let cross = |o: [f32; 2], a: [f32; 2], b: [f32; 2]| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    let mut lower: Vec<[f32; 2]> = Vec::new();
    for &q in &p {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], q) <= 0.0 {
            lower.pop();
        }
        lower.push(q);
    }
    let mut upper: Vec<[f32; 2]> = Vec::new();
    for &q in p.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], q) <= 0.0 {
            upper.pop();
        }
        upper.push(q);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Minimum-area rectangle around a hull: (centre, [w, h], angle in radians within ±45°).
pub(crate) fn min_rect(hull: &[[f32; 2]]) -> Option<([f32; 2], [f32; 2], f32)> {
    if hull.len() < 3 {
        return None;
    }
    let mut best: Option<(f32, [f32; 2], [f32; 2], f32)> = None;
    for i in 0..hull.len() {
        let (a, b) = (hull[i], hull[(i + 1) % hull.len()]);
        let mut t = (b[1] - a[1]).atan2(b[0] - a[0]);
        // The same rectangle seen from its nearest axis: angle within ±45°.
        let q = std::f32::consts::FRAC_PI_2;
        t = t - (t / q).round() * q;
        let (c, s) = (t.cos(), t.sin());
        let (mut u0, mut u1, mut v0, mut v1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for p in hull {
            let u = p[0] * c + p[1] * s;
            let v = -p[0] * s + p[1] * c;
            u0 = u0.min(u);
            u1 = u1.max(u);
            v0 = v0.min(v);
            v1 = v1.max(v);
        }
        let area = (u1 - u0) * (v1 - v0);
        if best.is_none_or(|b| area < b.0) {
            let (um, vm) = ((u0 + u1) / 2.0, (v0 + v1) / 2.0);
            best = Some((area, [um * c - vm * s, um * s + vm * c], [u1 - u0, v1 - v0], t));
        }
    }
    best.map(|(_, c, s, t)| (c, s, t))
}

/// Corners of an item's rectangle, in scan pixels.
pub fn item_corners(it: &Item) -> [[f32; 2]; 4] {
    let a = it.angle_deg.to_radians();
    let (c, sn) = (a.cos(), a.sin());
    let (hw, hh) = (it.size[0] / 2.0, it.size[1] / 2.0);
    [[-hw, -hh], [hw, -hh], [hw, hh], [-hw, hh]].map(|[u, v]| [it.center[0] + u * c - v * sn, it.center[1] + u * sn + v * c])
}

/// The part of a scan worth keeping, as fractions of it `[x0, y0, x1, y1]`: what
/// lies on the glass (the items [`find_items`] finds, or a sheet found by its edge shadows,
/// [`crate::find_item`]) with a 3 mm margin, grown to hold every mark of ink on the glass so
/// nothing is ever cut. `None` when nothing is found or it is nearly the whole glass (over 85%
/// of it): then there is nothing to cut.
pub fn suggest_area<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Option<[f32; 4]> {
    let img = img.into();
    let (w, h) = (img.width as f32, img.height as f32);
    let items = find_items(img, dpi);
    let [x0, y0, x1, y1] = if !items.is_empty() {
        items.iter().flat_map(item_corners).fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])])
    } else {
        let e = crate::find_item(img, dpi).filter(|e| e.found.iter().filter(|&&f| f).count() >= 3)?;
        e.rect.map(|v| v as f32)
    };
    let [x0, y0, x1, y1] = match ink_box(img, dpi) {
        Some(i) => [x0.min(i[0]), y0.min(i[1]), x1.max(i[2]), y1.max(i[3])],
        None => [x0, y0, x1, y1],
    };
    let m = 3.0 * dpi / 25.4;
    let r = [((x0 - m) / w).max(0.0), ((y0 - m) / h).max(0.0), ((x1 + m) / w).min(1.0), ((y1 + m) / h).min(1.0)];
    let share = (r[2] - r[0]) * (r[3] - r[1]);
    (r[2] > r[0] && r[3] > r[1] && share <= 0.85).then_some(r)
}

/// The bounding box (pixels) of everything clearly darker than the paper or lid: text, lines,
/// dots, pictures. Read on 1 mm cells (a cell counts when its darkest pixel is 0.3 below the
/// paper); a 2 mm band at the glass's edges is skipped (the scanner's frame).
fn ink_box(img: Pixels, dpi: f32) -> Option<[f32; 4]> {
    let (w, h) = (img.width as usize, img.height as usize);
    let cell = ((dpi / 25.4).round() as usize).max(1);
    let edge = 2 * cell;
    // Paper: the 95th percentile of a sparse sample.
    let sample: Vec<f32> = (0..h.div_ceil(cell))
        .into_par_iter()
        .flat_map_iter(|y| {
            (0..w).step_by(cell).map(move |x| {
                let mut v = [0.0];
                brightness(&img.at(x, y * cell), &mut v);
                v[0]
            })
        })
        .collect();
    if sample.is_empty() {
        return None;
    }
    let paper = nth(&sample, (sample.len() * 95 / 100).min(sample.len() - 1));
    let (cw, ch) = (w.div_ceil(cell), h.div_ceil(cell));
    let marked: Vec<(usize, usize)> = (0..ch)
        .into_par_iter()
        .map_init(
            || (vec![0f32; w], vec![0u8; cw], Vec::new()),
            |(light, dark, room), cy| {
                let (y0, y1) = (cy * cell, ((cy + 1) * cell).min(h));
                if y0 < edge || y1 + edge > h {
                    return Vec::new();
                }
                dark.fill(0);
                for y in y0..y1 {
                    brightness(img.row(y, 0, w, room), light);
                    for (dark, light) in dark.iter_mut().zip(light.chunks(cell)) {
                        *dark |= light.iter().fold(0, |d, &l| d | (l < paper - 0.3) as u8);
                    }
                }
                (0..cw).filter(|&cx| dark[cx] != 0 && cx * cell >= edge && ((cx + 1) * cell).min(w) + edge <= w).map(|cx| (cx, cy)).collect()
            },
        )
        .flatten_iter()
        .collect();
    let first = marked.first()?;
    let b = marked.iter().fold([first.0, first.1, first.0, first.1], |b, &(x, y)| [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]);
    Some([(b[0] * cell) as f32, (b[1] * cell) as f32, (((b[2] + 1) * cell).min(w)) as f32, (((b[3] + 1) * cell).min(h)) as f32])
}

/// The item cut out upright: an exact copy when it isn't turned, otherwise resampled
/// (bilinear). Parts of the rectangle off the scan come out white.
pub fn cut_item<'a>(img: impl Into<Pixels<'a>>, it: &Item) -> Image16 {
    let img = img.into();
    let (w, h) = (it.size[0].round().max(1.0) as usize, it.size[1].round().max(1.0) as usize);
    let (fw, fh) = (img.width as usize, img.height as usize);
    let mut data = vec![0u16; w * h * 4];
    if it.angle_deg == 0.0 {
        let x0 = (it.center[0] - w as f32 / 2.0).round() as i64;
        let y0 = (it.center[1] - h as f32 / 2.0).round() as i64;
        data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let (sx, sy) = (x0 + x as i64, y0 + y as i64);
                let o = &mut row[x * 4..x * 4 + 4];
                if sx >= 0 && sy >= 0 && (sx as usize) < fw && (sy as usize) < fh {
                    o.copy_from_slice(&img.at(sx as usize, sy as usize));
                } else {
                    o.copy_from_slice(&[65535; 4]);
                }
            }
        });
    } else {
        let a = it.angle_deg.to_radians();
        let (c, s) = (a.cos(), a.sin());
        data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let (u, v) = (x as f32 + 0.5 - w as f32 / 2.0, y as f32 + 0.5 - h as f32 / 2.0);
                let sx = it.center[0] + u * c - v * s - 0.5;
                let sy = it.center[1] + u * s + v * c - 0.5;
                let o = &mut row[x * 4..x * 4 + 4];
                if sx < 0.0 || sy < 0.0 || sx > (fw - 1) as f32 || sy > (fh - 1) as f32 {
                    o.copy_from_slice(&[65535; 4]);
                    continue;
                }
                let (x0, y0) = (sx as usize, sy as usize);
                let (x1, y1) = ((x0 + 1).min(fw - 1), (y0 + 1).min(fh - 1));
                let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
                let [a, b, c, d] = [img.at(x0, y0), img.at(x1, y0), img.at(x0, y1), img.at(x1, y1)];
                for ch in 0..4 {
                    let top = a[ch] as f32 * (1.0 - fx) + b[ch] as f32 * fx;
                    let bot = c[ch] as f32 * (1.0 - fx) + d[ch] as f32 * fx;
                    o[ch] = (top * (1.0 - fy) + bot * fy).round() as u16;
                }
            }
        });
    }
    Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A white lid at 100 dpi with photos (textured rectangles) at the given places.
    fn glass(items: &[Item]) -> Image16 {
        let (w, h) = (787usize, 591usize); // 200 × 150 mm
        let mut data = vec![0u16; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let mut v = [0.94f32, 0.94, 0.93];
                for (n, it) in items.iter().enumerate() {
                    let a = it.angle_deg.to_radians();
                    let (dx, dy) = (x as f32 + 0.5 - it.center[0], y as f32 + 0.5 - it.center[1]);
                    let (u, vv) = (dx * a.cos() + dy * a.sin(), -dx * a.sin() + dy * a.cos());
                    if u.abs() <= it.size[0] / 2.0 && vv.abs() <= it.size[1] / 2.0 {
                        // A picture: a gradient with some sky-like pale parts.
                        let t = (u / it.size[0] + 0.5).clamp(0.0, 1.0);
                        v = [0.2 + 0.6 * t, 0.3 + 0.1 * n as f32, 0.8 - 0.5 * t];
                    }
                }
                for c in 0..3 {
                    data[(y * w + x) * 4 + c] = (v[c] * 65535.0) as u16;
                }
                data[(y * w + x) * 4 + 3] = 65535;
            }
        }
        Image16 { width: w as u32, height: h as u32, data, srgb: true }
    }

    #[test]
    fn photos_on_the_glass_are_found_turned_and_cut() {
        let mm = 100.0 / 25.4;
        let placed = [
            Item { center: [50.0 * mm, 40.0 * mm], size: [60.0 * mm, 40.0 * mm], angle_deg: 0.0 },
            Item { center: [140.0 * mm, 50.0 * mm], size: [50.0 * mm, 70.0 * mm], angle_deg: 10.0 },
            Item { center: [60.0 * mm, 110.0 * mm], size: [40.0 * mm, 30.0 * mm], angle_deg: -25.0 },
        ];
        let img = glass(&placed);
        let found = find_items(&img, 100.0);
        assert_eq!(found.len(), 3, "{found:?}");
        // Reading order: the top row left to right, then the bottom row.
        for (f, p) in found.iter().zip(placed) {
            assert!((f.center[0] - p.center[0]).abs() < 2.0 * mm && (f.center[1] - p.center[1]).abs() < 2.0 * mm, "{f:?} vs {p:?}");
            assert!((f.size[0] - p.size[0]).abs() < 1.5 * mm && (f.size[1] - p.size[1]).abs() < 1.5 * mm, "{f:?} vs {p:?}");
            assert!((f.angle_deg - p.angle_deg).abs() < 1.0, "{f:?} vs {p:?}");
        }
        // Cut upright, the turned photo has no lid left along its sides.
        let cut = cut_item(&img, &found[1]);
        let lid = |x: usize, y: usize| {
            let p = &cut.data[(y * cut.width as usize + x) * 4..];
            p[1] > 60000 && p[2] > 60000
        };
        let (w, h) = (cut.width as usize, cut.height as usize);
        let edge_lid = (0..w).filter(|&x| lid(x, 1) || lid(x, h - 2)).count() + (0..h).filter(|&y| lid(1, y) || lid(w - 2, y)).count();
        assert!(edge_lid * 50 < 2 * (w + h), "{edge_lid} lid pixels along the edges");
    }

    #[test]
    fn the_suggested_area_holds_every_item_with_a_margin() {
        let a = Item { center: [200.0, 180.0], size: [200.0, 120.0], angle_deg: 0.0 };
        let b = Item { center: [480.0, 230.0], size: [150.0, 100.0], angle_deg: 0.0 };
        let img = glass(&[a, b]);
        let r = suggest_area(&img, 100.0).expect("an area");
        let (w, h) = (img.width as f32, img.height as f32);
        let m = 3.0 * 100.0 / 25.4;
        // Left of a, top of a, right of b, bottom of b, each 3 mm out (± 2 px).
        let want = [(100.0 - m) / w, (120.0 - m) / h, (555.0 + m) / w, (280.0 + m) / h];
        for k in 0..4 {
            assert!((r[k] - want[k]).abs() * if k % 2 == 0 { w } else { h } < 3.0, "{r:?} vs {want:?}");
        }
        // Nothing on the glass: nothing to suggest.
        assert_eq!(suggest_area(&glass(&[]), 100.0), None);
    }

    /// Ink outside what was found is never cut off (the test chart: a framed block found inside
    /// a sheet whose title and corner dots lie outside it).
    #[test]
    fn the_suggested_area_never_cuts_ink() {
        let a = Item { center: [300.0, 250.0], size: [200.0, 120.0], angle_deg: 0.0 };
        let mut img = glass(&[a]);
        let w = img.width as usize;
        let mut dot = |cx: usize, cy: usize| {
            for y in cy - 4..cy + 4 {
                for x in cx - 4..cx + 4 {
                    img.data[(y * w + x) * 4..][..3].copy_from_slice(&[3000; 3]);
                }
            }
        };
        // A line of text above and a dot to the right, still well inside the glass.
        dot(300, 120);
        dot(600, 300);
        let r = suggest_area(&img, 100.0).expect("an area");
        let (fw, fh) = (img.width as f32, img.height as f32);
        assert!(r[1] * fh < 116.0 && r[2] * fw > 604.0, "the text and the dot are inside: {r:?}");
        // Marks near all four corners: the whole glass, so nothing to suggest.
        let h = img.height as usize;
        let mut img2 = glass(&[a]);
        for (cx, cy) in [(30, 30), (w - 30, 30), (30, h - 30), (w - 30, h - 30)] {
            for y in cy - 4..cy + 4 {
                for x in cx - 4..cx + 4 {
                    img2.data[(y * w + x) * 4..][..3].copy_from_slice(&[3000; 3]);
                }
            }
        }
        assert_eq!(suggest_area(&img2, 100.0), None);
    }

    /// A 216 × 297 mm glass at 200 dpi with a grainy lid. `at` paints what lies there, in mm.
    fn scan(at: impl Fn(f32, f32) -> Option<[f32; 3]> + Sync) -> Image16 {
        let mm = 200.0 / 25.4;
        let (w, h) = ((216.0 * mm) as usize, (297.0 * mm) as usize);
        let mut data = vec![65535u16; w * h * 4];
        data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            let mut seed = y as u32 * 7919 + 1;
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((seed >> 16) as f32 / 65535.0 - 0.5) * 0.03;
                let v = at((x as f32 + 0.5) / mm, (y as f32 + 0.5) / mm).unwrap_or([0.925, 0.925, 0.914]);
                for c in 0..3 {
                    row[x * 4 + c] = ((v[c] + grain).clamp(0.0, 1.0) * 65535.0) as u16;
                }
            }
        });
        Image16 { width: w as u32, height: h as u32, data, srgb: true }
    }

    /// A photo print `size` mm large around `center`, turned, with a white border and a shadow.
    #[derive(Clone, Copy)]
    struct Print {
        center: [f32; 2],
        size: [f32; 2],
        turn: f32,
        border: f32,
        shadow: f32,
    }

    const PRINT: Print = Print { center: [100.0, 90.0], size: [150.0, 100.0], turn: 2.1, border: 0.0, shadow: 0.0 };

    impl Print {
        fn color(self, x: f32, y: f32) -> Option<[f32; 3]> {
            let (s, c) = self.turn.to_radians().sin_cos();
            let (dx, dy) = (x - self.center[0], y - self.center[1]);
            let (u, v) = (dx * c + dy * s, dy * c - dx * s);
            let (a, b) = (self.size[0] / 2.0 - u.abs(), self.size[1] / 2.0 - v.abs());
            if a < 0.0 || b < 0.0 {
                // Under the lower edge, fading out.
                let d = v - self.size[1] / 2.0;
                return (a >= 0.0 && d >= 0.0 && d < self.shadow).then(|| [0.925 - 0.1 * (1.0 - d / self.shadow); 3]);
            }
            if a.min(b) < self.border {
                return Some([0.995; 3]);
            }
            let t = v / self.size[1] + 0.5;
            Some([0.95 - 0.8 * t, 0.65 - 0.5 * t, 0.45 - 0.2 * t + 0.05 * (u / 9.0).sin()])
        }
    }

    #[test]
    fn a_photo_alone_on_the_glass_is_cut_at_its_edges() {
        let mm = 200.0 / 25.4;
        for p in [
            PRINT,
            Print { border: 4.0, ..PRINT },
            Print { shadow: 1.0, turn: -3.4, ..PRINT },
            Print { size: [89.0, 127.0], center: [75.0, 90.0], turn: 14.0, ..PRINT },
            Print { turn: 0.0, ..PRINT },
        ] {
            let it = lone_photo(&scan(|x, y| p.color(x, y)), 200.0).expect("a photo");
            let what = format!("{it:?} at {}°, border {}", p.turn, p.border);
            assert!((it.angle_deg - p.turn).abs() < 0.1, "{what}");
            for k in 0..2 {
                assert!((it.center[k] / mm - p.center[k]).abs() < 0.5, "{what}");
                let lost = p.size[k] - it.size[k] / mm;
                assert!((-0.1..0.8).contains(&lost), "{lost} mm: {what}");
            }
        }
        // Dust and the scanner's frame are not something else on the glass.
        let img = scan(|x, y| if x < 0.8 || (x - 180.0).hypot(y - 250.0) < 0.6 { Some([0.2; 3]) } else { PRINT.color(x, y) });
        assert!((lone_photo(&img, 200.0).expect("a photo").size[0] / mm - 150.0).abs() < 1.0);
    }

    #[test]
    fn dirt_beside_a_photo_is_not_part_of_it_and_a_tab_is() {
        let p = Print { turn: 0.0, ..PRINT };
        let right = p.center[0] + p.size[0] / 2.0;
        let size = |extra: &(dyn Fn(f32, f32) -> bool + Sync)| {
            let img = scan(|x, y| p.color(x, y).or(extra(x, y).then_some([0.3; 3])));
            lone_photo(&img, 200.0).map(|it| it.size[0] * 25.4 / 200.0)
        };
        let alone = size(&|_, _| false).unwrap();
        let speck = size(&|x, y| (x - right - 2.0).hypot(y - p.center[1]) < 0.35).unwrap();
        assert!((speck - alone).abs() < 0.5, "{alone} mm, {speck} mm with a speck");
        let hair = size(&|x, y| (230.0..250.0).contains(&y) && (x - 100.0 - 4.0 * (y / 5.0).sin()).abs() < 0.07).unwrap();
        assert!((hair - alone).abs() < 0.5, "{alone} mm, {hair} mm with a hair");
        let tab = size(&|x, y| x >= right && x < right + 4.0 && (y - p.center[1]).abs() < 10.0);
        assert!(tab.is_none_or(|tab| tab > alone + 3.0), "{alone} mm, {tab:?} with a tab");
    }

    #[test]
    fn a_page_is_never_cut_down_to_a_photo_when_more_lies_there() {
        let word = |x: f32, y: f32, at: [f32; 2]| (0.0..22.0).contains(&(x - at[0])) && (0.0..3.0).contains(&(y - at[1])) && (x * 1.3).fract() < 0.6;
        let ink = Some([0.1; 3]);
        let none = |name: &str, img: Image16| assert_eq!(lone_photo(&img, 200.0), None, "{name}");
        none("an empty glass", scan(|_, _| None));
        none("a caption", scan(|x, y| if word(x, y, [60.0, 170.0]) { ink } else { PRINT.color(x, y) }));
        none("a printed page", scan(|x, y| (20..28).any(|n| word(x, y, [30.0, n as f32 * 8.0]) || word(x, y, [70.0, n as f32 * 8.0])).then_some([0.1; 3])));
        let second = Print { center: [100.0, 220.0], ..PRINT };
        none("two photos", scan(|x, y| PRINT.color(x, y).or(second.color(x, y))));
        none("a photo as large as the glass", scan(|x, y| Print { center: [108.0, 148.5], size: [214.0, 295.0], turn: 0.0, ..PRINT }.color(x, y)));
        none("a round thing", scan(|x, y| ((x - 100.0).hypot(y - 120.0) < 50.0).then_some([0.7, 0.2, 0.2])));
    }

    #[test]
    fn an_empty_lid_has_no_items() {
        assert!(find_items(&glass(&[]), 100.0).is_empty());
    }

    #[test]
    fn an_upright_item_is_copied_exactly() {
        let img = glass(&[Item { center: [200.0, 200.0], size: [200.0, 120.0], angle_deg: 0.0 }]);
        let it = Item { center: [200.0, 200.0], size: [200.0, 120.0], angle_deg: 0.0 };
        let cut = cut_item(&img, &it);
        assert_eq!((cut.width, cut.height), (200, 120));
        assert_eq!(&cut.data[..4], &img.data[(140 * 787 + 100) * 4..][..4]);
    }
}
