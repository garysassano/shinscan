//! Remove marks by hand: brush strokes over hole punches, pen marks, specks or stamps are filled
//! from what surrounds them. A stroke is part of the page's recipe (page fractions), healed onto
//! a copy of the rendered page, never onto the scan.
//!
//! The fill is a pull-push (a masked image pyramid): the hole is averaged down until every level
//! is known, then filled back up with smooth interpolation. It is one pass over the stroke's box,
//! so painting stays immediate, and it continues gradients (shadows, yellowed paper) instead of
//! copying a patch from elsewhere, which suits paper. The edge is feathered over 1.5 pixels.

use crate::Image16;

/// Manual edits stay in page fractions. A stroke radius uses the shorter side.
#[derive(Clone, Debug, PartialEq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Mark {
    Stroke { points: Vec<[f32; 2]>, radius: f32, erase: bool },
    WhiteArea([[f32; 2]; 4]),
}

impl Mark {
    /// The same stroke after the page turns `quarters` × 90° clockwise.
    pub fn turned(&self, quarters: i32) -> Mark {
        let f = |[x, y]: [f32; 2]| match quarters.rem_euclid(4) {
            1 => [1.0 - y, x],
            2 => [1.0 - x, 1.0 - y],
            3 => [y, 1.0 - x],
            _ => [x, y],
        };
        match self {
            Mark::Stroke { points, radius, erase } => Mark::Stroke {
                points: points.iter().copied().map(f).collect(), radius: *radius, erase: *erase,
            },
            Mark::WhiteArea(q) => Mark::WhiteArea(q.map(f)),
        }
    }
}

/// Blacks out each box (page fractions, as a crop) in the pixels themselves: nothing of what was
/// under it is left in `img`, so nothing can be recovered from an export. `value` is the sample
/// that develops to black (0, or full scale for a film negative, which is inverted).
pub fn burn_boxes(img: &mut impl Canvas, boxes: &[crate::CropRect], value: u16) {
    let (w, h) = img.size();
    for &b in boxes {
        let [x0, y0, x1, y1] = crate::crop_pixels(b, w, h);
        for y in y0 as usize..y1 as usize {
            img.fill(y, x0 as usize, x1 as usize, value);
        }
    }
}

/// A page that marks are drawn on, however its pixels are stored.
pub trait Canvas {
    fn size(&self) -> (u32, u32);
    /// A copy of the pixels `[x0, y0, x1, y1)`.
    fn part(&self, at: [usize; 4]) -> Image16;
    /// Puts such a copy back.
    fn put(&mut self, x0: usize, y0: usize, part: &Image16);
    /// Gives columns `x0..x1` of a row one value in all three colors.
    fn fill(&mut self, y: usize, x0: usize, x1: usize, value: u16);
}

impl Canvas for Image16 {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn part(&self, [x0, y0, x1, y1]: [usize; 4]) -> Image16 {
        let w = self.width as usize;
        let data = (y0..y1).flat_map(|y| &self.data[(y * w + x0) * 4..(y * w + x1) * 4]).copied().collect();
        Image16 { width: (x1 - x0) as u32, height: (y1 - y0) as u32, data, srgb: self.srgb }
    }

    fn put(&mut self, x0: usize, y0: usize, part: &Image16) {
        let (w, pw) = (self.width as usize, part.width as usize);
        for (y, row) in part.data.chunks_exact(pw * 4).enumerate() {
            self.data[((y0 + y) * w + x0) * 4..][..pw * 4].copy_from_slice(row);
        }
    }

    fn fill(&mut self, y: usize, x0: usize, x1: usize, value: u16) {
        let w = self.width as usize;
        self.data[(y * w + x0) * 4..(y * w + x1) * 4].as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].fill(value));
    }
}

/// Feathered edge, in pixels.
const FEATHER: f32 = 1.5;

/// Apply in drawing order so all tools share one undo history.
pub fn apply_marks(img: &mut impl Canvas, marks: &[Mark]) {
    for mark in marks {
        match mark {
            Mark::Stroke { points, radius, erase } => stroke(img, points, *radius, *erase),
            Mark::WhiteArea(q) => white_area(img, *q),
        }
    }
}

/// Even-odd scanline fill at pixel centers. A box can extend beyond the page edges.
fn white_area(img: &mut impl Canvas, corners: [[f32; 2]; 4]) {
    let (w, h) = (img.size().0 as usize, img.size().1 as usize);
    let q = corners.map(|[x, y]| [x * w as f32, y * h as f32]);
    for y in 0..h {
        let cy = y as f32 + 0.5;
        let mut cuts = [0usize; 4];
        let mut n = 0;
        for i in 0..4 {
            let [ax, ay] = q[i];
            let [bx, by] = q[(i + 1) % 4];
            if (ay > cy) != (by > cy) {
                let x = ax + (cy - ay) * (bx - ax) / (by - ay);
                cuts[n] = ((x - 0.5).ceil() as usize).min(w);
                n += 1;
            }
        }
        cuts[..n].sort_unstable();
        for pair in cuts[..n].chunks_exact(2) {
            img.fill(y, pair[0], pair[1], u16::MAX);
        }
    }
}

fn stroke(page: &mut impl Canvas, points: &[[f32; 2]], radius: f32, erase: bool) {
    let (w, h) = (page.size().0 as usize, page.size().1 as usize);
    if w == 0 || h == 0 || points.is_empty() {
        return;
    }
    let r = (radius * w.min(h) as f32).max(1.0);
    let pts: Vec<[f32; 2]> = points.iter().map(|p| [p[0] * w as f32, p[1] * h as f32]).collect();
    // The stroke's box, with a border of known pixels to fill from.
    let pad = r + FEATHER + r.max(8.0);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &pts {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let bx0 = (x0 - pad).floor().max(0.0) as usize;
    let by0 = (y0 - pad).floor().max(0.0) as usize;
    let bx1 = ((x1 + pad).ceil() as usize).min(w);
    let by1 = ((y1 + pad).ceil() as usize).min(h);
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }
    let (rw, rh) = (bx1 - bx0, by1 - by0);
    let mut img = page.part([bx0, by0, bx1, by1]);
    // Coverage: 1 inside the brush, falling to 0 over the feather.
    let mut cover = vec![0f32; rw * rh];
    let segs: Vec<([f32; 2], [f32; 2])> = if pts.len() == 1 { vec![(pts[0], pts[0])] } else { pts.windows(2).map(|s| (s[0], s[1])).collect() };
    let reach = r + FEATHER;
    for (a, b) in segs {
        let sx0 = ((a[0].min(b[0]) - reach).floor().max(bx0 as f32) as usize).max(bx0);
        let sy0 = ((a[1].min(b[1]) - reach).floor().max(by0 as f32) as usize).max(by0);
        let sx1 = ((a[0].max(b[0]) + reach).ceil() as usize).min(bx1);
        let sy1 = ((a[1].max(b[1]) + reach).ceil() as usize).min(by1);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len2 = dx * dx + dy * dy;
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = if len2 > 0.0 { (((px - a[0]) * dx + (py - a[1]) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (qx, qy) = (a[0] + t * dx - px, a[1] + t * dy - py);
                let d = (qx * qx + qy * qy).sqrt();
                let c = ((reach - d) / FEATHER).clamp(0.0, 1.0);
                let i = (y - by0) * rw + (x - bx0);
                if c > cover[i] {
                    cover[i] = c;
                }
            }
        }
    }
    if erase {
        for (i, &coverage) in cover.iter().enumerate() {
            if coverage == 0.0 { continue; }
            for ch in &mut img.data[i * 4..i * 4 + 3] {
                *ch = (*ch as f32 * (1.0 - coverage) + 65535.0 * coverage).round() as u16;
            }
        }
        page.put(bx0, by0, &img);
        return;
    }
    // Level 0: known pixels (weight 1) and the hole (weight 0).
    let mut levels: Vec<(usize, usize, Vec<[f32; 4]>)> = Vec::new();
    let mut base = vec![[0f32; 4]; rw * rh];
    for y in 0..rh {
        for x in 0..rw {
            let i = y * rw + x;
            if cover[i] > 0.0 {
                continue;
            }
            let s = i * 4;
            base[i] = [img.data[s] as f32, img.data[s + 1] as f32, img.data[s + 2] as f32, 1.0];
        }
    }
    levels.push((rw, rh, base));
    // Pull: average known pixels down until every pixel of a level is known.
    loop {
        let (lw, lh, cur) = levels.last().unwrap();
        if (*lw <= 1 && *lh <= 1) || cur.iter().all(|p| p[3] >= 1.0) {
            break;
        }
        let (nw, nh) = (lw.div_ceil(2), lh.div_ceil(2));
        let mut next = vec![[0f32; 4]; nw * nh];
        for y in 0..nh {
            for x in 0..nw {
                let mut acc = [0f32; 4];
                for (ox, oy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (sx, sy) = (2 * x + ox, 2 * y + oy);
                    if sx < *lw && sy < *lh {
                        let p = cur[sy * lw + sx];
                        for c in 0..3 {
                            acc[c] += p[c] * p[3];
                        }
                        acc[3] += p[3];
                    }
                }
                if acc[3] > 0.0 {
                    next[y * nw + x] = [acc[0] / acc[3], acc[1] / acc[3], acc[2] / acc[3], acc[3].min(1.0)];
                }
            }
        }
        levels.push((nw, nh, next));
    }
    // Push: fill each level's unknown part from the coarser level, bilinearly.
    for k in (0..levels.len() - 1).rev() {
        let (upper, lower) = levels.split_at_mut(k + 1);
        let (cw, ch, coarse) = (&lower[0].0, &lower[0].1, &lower[0].2);
        let (fw, fh, fine) = (&upper[k].0, &upper[k].1, &mut upper[k].2);
        for y in 0..*fh {
            for x in 0..*fw {
                let p = &mut fine[y * fw + x];
                if p[3] >= 1.0 {
                    continue;
                }
                let u = ((x as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (*cw - 1) as f32);
                let v = ((y as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (*ch - 1) as f32);
                let (ux, vy) = (u.floor() as usize, v.floor() as usize);
                let (ux1, vy1) = ((ux + 1).min(cw - 1), (vy + 1).min(ch - 1));
                let (fu, fv) = (u - ux as f32, v - vy as f32);
                let at = |xx: usize, yy: usize| coarse[yy * cw + xx];
                let wgt = p[3];
                for c in 0..3 {
                    let top = at(ux, vy)[c] * (1.0 - fu) + at(ux1, vy)[c] * fu;
                    let bot = at(ux, vy1)[c] * (1.0 - fu) + at(ux1, vy1)[c] * fu;
                    p[c] = p[c] * wgt + (top * (1.0 - fv) + bot * fv) * (1.0 - wgt);
                }
                p[3] = 1.0;
            }
        }
    }
    let filled = &levels[0].2;
    for y in 0..rh {
        for x in 0..rw {
            let i = y * rw + x;
            let c = cover[i];
            if c <= 0.0 {
                continue;
            }
            let s = i * 4;
            for ch in 0..3 {
                let v = img.data[s + ch] as f32 * (1.0 - c) + filled[i][ch] * c;
                img.data[s + ch] = v.round().clamp(0.0, 65535.0) as u16;
            }
        }
    }
    page.put(bx0, by0, &img);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paper(w: u32, h: u32) -> Image16 {
        // Paper with a gentle gradient (as a shadow would give), to check it is continued.
        let data = (0..w * h).flat_map(|i| { let x = (i % w) as u16; [50_000 + x * 20, 50_000, 48_000, 65_535] }).collect();
        Image16 { width: w, height: h, data, srgb: false }
    }

    #[test]
    fn a_punch_hole_is_filled_from_the_paper_around_it() {
        let (w, h) = (300u32, 200u32);
        let mut img = paper(w, h);
        let clean = img.clone();
        // A dark round hole, 12 px across, at (150, 100).
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f32 - 150.0, y as f32 - 100.0);
                if dx * dx + dy * dy < 36.0 {
                    let i = ((y * w + x) * 4) as usize;
                    img.data[i..i + 3].copy_from_slice(&[3_000, 3_000, 3_000]);
                }
            }
        }
        let mark = Mark::Stroke { erase: false, points: vec![[150.0 / w as f32, 100.0 / h as f32]], radius: 9.0 / h as f32 };
        apply_marks(&mut img, &[mark]);
        let worst = img.data.chunks_exact(4).zip(clean.data.chunks_exact(4)).map(|(a, b)| (0..3).map(|c| (a[c] as i32 - b[c] as i32).abs()).max().unwrap()).max().unwrap();
        assert!(worst < 600, "worst difference from clean paper {worst}");
        // Far from the stroke nothing changes, to the bit.
        let i = ((10 * w + 10) * 4) as usize;
        assert_eq!(&img.data[i..i + 4], &clean.data[i..i + 4]);
    }

    #[test]
    fn a_burned_box_leaves_nothing_of_what_was_under_it() {
        let mut img = paper(100, 50);
        burn_boxes(&mut img, &[[0.1, 0.2, 0.5, 0.6]], 0);
        for (i, px) in img.data.chunks_exact(4).enumerate() {
            let (x, y) = (i % 100, i / 100);
            let inside = (10..50).contains(&x) && (10..30).contains(&y);
            assert_eq!(px[..3] == [0, 0, 0], inside, "({x}, {y})");
        }
    }

    #[test]
    fn a_stroke_turns_with_its_page() {
        let m = Mark::Stroke { erase: false, points: vec![[0.1, 0.2], [0.3, 0.25]], radius: 0.02 };
        for q in 1..4 {
            let back = m.turned(q).turned(-q);
            let (Mark::Stroke { points: a, .. }, Mark::Stroke { points: b, .. }) = (&back, &m) else { panic!() };
            assert!(a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-6));
        }
        let Mark::Stroke { points, .. } = m.turned(1) else { panic!() };
        assert_eq!(points[0], [0.8, 0.1]);
    }

    #[test]
    fn eraser_and_slanted_margin_only_whiten_the_selection() {
        let mut img = paper(100, 100);
        let before = img.data.clone();
        let q = Mark::WhiteArea([[-0.2, 0.8], [1.0, 0.9], [1.0, 1.0], [-0.2, 1.0]]);
        let stroke = Mark::Stroke { points: vec![[0.1, 0.3], [0.6, 0.3]], radius: 0.03, erase: true };
        apply_marks(&mut img, &[q.clone(), stroke]);
        let white = |x: usize, y: usize| img.data[4 * (y * 100 + x)..][..3] == [65535; 3];
        assert!(white(5, 85) && !white(95, 85) && white(99, 99));
        assert!(white(30, 30) && !white(30, 35));
        assert_eq!(&img.data[..400], &before[..400]);
        let mut turned = paper(100, 100);
        apply_marks(&mut turned, &[q.turned(1)]);
        assert_eq!(&turned.data[0..3], &[65535; 3]);
        assert_ne!(&turned.data[396..399], &[65535; 3]);
    }
}
