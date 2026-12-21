//! Several items on the glass in one scan (DESIGN §3 "multi-crop"): photos, cards or receipts
//! laid side by side are found, each as a rotated rectangle, and cut out upright.
//!
//! Works on a copy reduced to about 75 dpi: what differs from the lid (brightness or colour,
//! against the scan's border) is marked, small gaps are closed and holes filled, and every large
//! enough connected part gets its minimum-area rectangle (rotating calipers over its hull).
//! A white-bordered photo on a white lid shows only by its picture; its border is lost, as in
//! every scanner app that crops by content.

use rayon::prelude::*;

use crate::Image16;

/// One item: a rectangle in the scan's pixels, turned `angle_deg` clockwise.
#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize)]
pub struct Item {
    pub center: [f32; 2],
    /// Width along the item's own x axis, height along its y axis.
    pub size: [f32; 2],
    pub angle_deg: f32,
}

/// Smallest item kept, each side (mm), and its least area (mm²).
const MIN_SIDE_MM: f32 = 12.0;
const MIN_AREA_MM2: f32 = 400.0;

pub fn find_items(img: &Image16, dpi: f32) -> Vec<Item> {
    find_items_above(img, dpi, 0.06, 0.08)
}

/// [`find_items`] with its own limits for how far from the lid an item must be, in brightness and
/// in color (0–1). Low limits also find a white card by its faint shadows.
pub(crate) fn find_items_above(img: &Image16, dpi: f32, min_l: f32, min_c: f32) -> Vec<Item> {
    let k = (dpi / 75.0).round().max(1.0) as usize;
    let (fw, fh) = (img.width as usize, img.height as usize);
    let (w, h) = (fw / k, fh / k);
    if w < 8 || h < 8 {
        return Vec::new();
    }
    // Reduced luminance and chroma (0–1).
    let px: Vec<[f32; 2]> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % w * k, i / w * k);
            let mut s = [0.0f32; 3];
            for yy in y..y + k {
                for xx in x..x + k {
                    let p = &img.data[(yy * fw + xx) * 4..];
                    for c in 0..3 {
                        s[c] += p[c] as f32;
                    }
                }
            }
            let n = (k * k) as f32 * 65535.0;
            let [r, g, b] = [s[0] / n, s[1] / n, s[2] / n];
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            [lum, r.max(g).max(b) - r.min(g).min(b)]
        })
        .collect();
    // The lid: the median of a thin frame round the scan (items rarely touch every edge).
    let mut frame: Vec<[f32; 2]> = Vec::new();
    let m = (w.min(h) / 50).max(1);
    for y in 0..h {
        for x in 0..w {
            if x < m || y < m || x >= w - m || y >= h - m {
                frame.push(px[y * w + x]);
            }
        }
    }
    let median = |c: usize, v: &mut Vec<[f32; 2]>| {
        let mid = v.len() / 2;
        v.select_nth_unstable_by(mid, |a, b| a[c].total_cmp(&b[c]));
        v[mid][c]
    };
    let (bg_l, bg_c) = (median(0, &mut frame), median(1, &mut frame));
    // Noise in the frame sets how far from the lid counts as an item.
    let mut dev: Vec<f32> = frame.iter().map(|p| (p[0] - bg_l).abs()).collect();
    let mid = dev.len() / 2;
    let noise = *dev.select_nth_unstable_by(mid, f32::total_cmp).1;
    let t_l = (noise * 6.0).max(min_l);
    let mut fg: Vec<bool> = px.iter().map(|p| (p[0] - bg_l).abs() > t_l || p[1] - bg_c > min_c).collect();
    // Close gaps (pale areas inside a photo) by 1.5 mm, then fill holes.
    let r = ((1.5 * dpi / 25.4) / k as f32).round().max(1.0) as usize;
    fg = erode(&dilate(&fg, w, h, r), w, h, r);
    fill_holes(&mut fg, w, h);
    // Connected parts.
    let mm = 25.4 / dpi * k as f32; // mm per reduced pixel
    let mut seen = vec![false; w * h];
    let mut items = Vec::new();
    for start in 0..w * h {
        if !fg[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let mut edge: Vec<[f32; 2]> = Vec::new();
        let mut count = 0usize;
        while let Some(i) = stack.pop() {
            count += 1;
            let (x, y) = (i % w, i / w);
            let mut boundary = false;
            for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    boundary = true;
                    continue;
                }
                let j = ny as usize * w + nx as usize;
                if !fg[j] {
                    boundary = true;
                } else if !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
            if boundary {
                // Pixel corners, so the rectangle covers whole pixels.
                for (cx, cy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    edge.push([x as f32 + cx, y as f32 + cy]);
                }
            }
        }
        if (count as f32) * mm * mm < MIN_AREA_MM2 {
            continue;
        }
        let Some((c, s, a)) = min_rect(&hull(edge)) else { continue };
        if s[0].min(s[1]) * mm < MIN_SIDE_MM {
            continue;
        }
        // Back to full resolution, a quarter pixel in from each side (the reduced edge is soft).
        let kf = k as f32;
        let inset = 0.5 * kf;
        let angle_deg = if a.to_degrees().abs() < 0.3 { 0.0 } else { a.to_degrees() };
        items.push(Item { center: [c[0] * kf, c[1] * kf], size: [(s[0] * kf - inset).max(1.0), (s[1] * kf - inset).max(1.0)], angle_deg });
    }
    // Reading order: rows top to bottom (items whose centres are within half a height), then left to right.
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

fn dilate(m: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    // Separable square: rows, then columns.
    let rows: Vec<bool> = (0..w * h).into_par_iter().map(|i| {
        let (x, y) = (i % w, i / w);
        (x.saturating_sub(r)..=(x + r).min(w - 1)).any(|xx| m[y * w + xx])
    }).collect();
    (0..w * h).into_par_iter().map(|i| {
        let (x, y) = (i % w, i / w);
        (y.saturating_sub(r)..=(y + r).min(h - 1)).any(|yy| rows[yy * w + x])
    }).collect()
}

fn erode(m: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    let inv: Vec<bool> = m.iter().map(|v| !v).collect();
    dilate(&inv, w, h, r).into_iter().map(|v| !v).collect()
}

/// Marks as foreground everything the background can't reach from the border.
fn fill_holes(m: &mut [bool], w: usize, h: usize) {
    let mut outside = vec![false; w * h];
    let mut stack: Vec<usize> = (0..w * h).filter(|&i| {
        let (x, y) = (i % w, i / w);
        (x == 0 || y == 0 || x == w - 1 || y == h - 1) && !m[i]
    }).collect();
    for &i in &stack {
        outside[i] = true;
    }
    while let Some(i) = stack.pop() {
        let (x, y) = (i % w, i / w);
        let mut go = |j: usize| {
            if !m[j] && !outside[j] {
                outside[j] = true;
                stack.push(j);
            }
        };
        if x > 0 { go(i - 1) }
        if x + 1 < w { go(i + 1) }
        if y > 0 { go(i - w) }
        if y + 1 < h { go(i + w) }
    }
    for (v, o) in m.iter_mut().zip(outside) {
        *v = !o;
    }
}

/// Convex hull (Andrew's monotone chain), counter-clockwise in y-down coordinates' mirror.
fn hull(mut p: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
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
fn min_rect(hull: &[[f32; 2]]) -> Option<([f32; 2], [f32; 2], f32)> {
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

/// A scan area to suggest after a preview, as fractions of the scan `[x0, y0, x1, y1]`: what
/// lies on the glass (the items [`find_items`] finds, or a sheet found by its edge shadows,
/// [`crate::find_item`]) with a 3 mm margin, grown to hold every mark of ink on the glass so
/// nothing is ever cut. `None` when nothing is found or it is nearly the whole glass (over 85%
/// of it): then there is nothing to save by scanning less.
pub fn suggest_area(img: &Image16, dpi: f32) -> Option<[f32; 4]> {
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
fn ink_box(img: &Image16, dpi: f32) -> Option<[f32; 4]> {
    let (w, h) = (img.width as usize, img.height as usize);
    let cell = ((dpi / 25.4).round() as usize).max(1);
    let edge = 2 * cell;
    let lum = |x: usize, y: usize| {
        let p = &img.data[(y * w + x) * 4..][..3];
        (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0
    };
    // Paper: the 95th percentile of a sparse sample.
    let mut sample: Vec<f32> = (0..h).step_by(cell).flat_map(|y| (0..w).step_by(cell).map(move |x| (x, y))).map(|(x, y)| lum(x, y)).collect();
    if sample.is_empty() {
        return None;
    }
    sample.sort_by(f32::total_cmp);
    let paper = sample[(sample.len() * 95 / 100).min(sample.len() - 1)];
    let (cw, ch) = (w.div_ceil(cell), h.div_ceil(cell));
    let marked: Vec<(usize, usize)> = (0..ch)
        .into_par_iter()
        .flat_map_iter(|cy| {
            (0..cw).filter_map(move |cx| {
                let (x0, y0) = (cx * cell, cy * cell);
                let (x1, y1) = ((x0 + cell).min(w), (y0 + cell).min(h));
                if x0 < edge || y0 < edge || x1 + edge > w || y1 + edge > h {
                    return None;
                }
                let dark = (y0..y1).any(|y| (x0..x1).any(|x| lum(x, y) < paper - 0.3));
                dark.then_some((cx, cy))
            })
        })
        .collect();
    let first = marked.first()?;
    let b = marked.iter().fold([first.0, first.1, first.0, first.1], |b, &(x, y)| [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]);
    Some([(b[0] * cell) as f32, (b[1] * cell) as f32, (((b[2] + 1) * cell).min(w)) as f32, (((b[3] + 1) * cell).min(h)) as f32])
}

/// The item cut out upright: an exact copy when it isn't turned, otherwise resampled
/// (bilinear). Parts of the rectangle off the scan come out white.
pub fn cut_item(img: &Image16, it: &Item) -> Image16 {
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
                    o.copy_from_slice(&img.data[(sy as usize * fw + sx as usize) * 4..][..4]);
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
                for ch in 0..4 {
                    let at = |xx: usize, yy: usize| img.data[(yy * fw + xx) * 4 + ch] as f32;
                    let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
                    let bot = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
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
