//! Filters (DESIGN §3 filters): descreen, grain reduction and sharpening, in that order, on the
//! rendered page (after page fixes, before tone). Each is a recipe option, so it can be changed
//! or turned off later; the original is never filtered.
//!
//! * **Descreen** removes the dot pattern of printed pictures (magazines, newspapers, books):
//!   a Gaussian blur about half a screen period wide, for screens up to ~133 lines per inch, so
//!   the dots merge into tone before moiré can form.
//! * **Grain reduction**: an edge-preserving smoothing (a self-guided filter, He et al. 2010):
//!   flat areas average out, while edges, where the local variance is high, are kept. The
//!   radius follows the resolution, since film grain is a fixed size on the film.
//! * **Sharpen**: an unsharp mask on luminance (no colour fringes), with a small threshold so
//!   paper and film noise aren't sharpened.
//!
//! Filters work on values as they are seen, not as light: an sRGB-encoded scan as it is, a
//! linear positive in display gamma (1/2.2), and a linear negative in density (log2, as
//! `develop` inverts it). Sharpening a negative in linear light makes small overshoots in its
//! dense parts into large ones once inverted: bright halos.
//!
//! All blurs are three box passes (a close Gaussian) with running sums: time doesn't grow with
//! the radius.

use rayon::prelude::*;

use crate::Image16;
use crate::planes::{box_blur, brightness, channel, dilate, extremes_along, higher, lower};
use crate::wide::{to_u16, wide};

/// The filters a page asks for. `sharpen` and `grain`: 0 off, 1 light, 2 medium, 3 strong.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Filters {
    pub descreen: bool,
    pub grain: u8,
    pub sharpen: u8,
    /// The page is a film negative: filter in density (log) terms, as it will be shown.
    pub negative: bool,
}

impl Filters {
    pub fn any(&self) -> bool {
        self.descreen || self.grain > 0 || self.sharpen > 0
    }
}

/// Applies `f` to `img` (scanned at `dpi`) in place: descreen, then grain, then sharpen.
pub fn apply_filters(img: &mut Image16, f: Filters, dpi: f32) {
    let (w, h) = (img.width as usize, img.height as usize);
    if w < 8 || h < 8 || !f.any() {
        return;
    }
    let domain = if img.srgb { Domain::Encoded } else if f.negative { Domain::Density } else { Domain::Gamma };
    to_domain(img, domain, true);
    filter(img, f, dpi);
    to_domain(img, domain, false);
}

#[derive(Clone, Copy, PartialEq)]
enum Domain {
    Encoded,
    Gamma,
    Density,
}

/// Re-encodes the colour channels into (`into`) or out of the domain filters work in.
fn to_domain(img: &mut Image16, d: Domain, into: bool) {
    // Density: 16 stops below full scale map to 0..1.
    let f: fn(f32) -> f32 = match (d, into) {
        (Domain::Encoded, _) => return,
        (Domain::Gamma, true) => |v| v.powf(1.0 / 2.2),
        (Domain::Gamma, false) => |v| v.powf(2.2),
        (Domain::Density, true) => |v| 1.0 + v.max(1.0 / 65536.0).log2() / 16.0,
        (Domain::Density, false) => |v| ((v - 1.0) * 16.0).exp2(),
    };
    // A sample has only so many values: work each out once.
    let table: Vec<u16> = (0..=65535u16)
        .into_par_iter()
        .with_min_len(4096)
        .map(|v| (f(v as f32 / 65535.0).clamp(0.0, 1.0) * 65535.0).round() as u16)
        .collect();
    let table: &[u16; 65536] = table.as_slice().try_into().unwrap();
    img.data.par_chunks_mut(4 * 8192).for_each(|part| {
        for p in part.as_chunks_mut::<4>().0 {
            *p = [table[p[0] as usize], table[p[1] as usize], table[p[2] as usize], p[3]];
        }
    });
}

fn filter(img: &mut Image16, f: Filters, dpi: f32) {
    let (w, h) = (img.width as usize, img.height as usize);
    if f.descreen {
        // Selective halftone descreening (85–133 lpi): merges periodic printing dots into smooth
        // tone while protecting crisp text strokes and sharp macro-edges from blurring.
        // Runs in overlapping horizontal bands (including full combined support radius of all
        // consecutive passes, clamping ONLY at true image edges 0 and h-1) so peak scratch is
        // O(band_height * w) instead of multiple full-page float planes.
        let period = dpi / 133.0;
        if period >= 1.5 {
            descreen_banded(img, w, h, period, 192);
        }
    }
    if f.grain > 0 {
        let level = f.grain.min(3) as f32;
        // Grain is about 10–25 µm on film: a radius of 1–3 px at 1200 dpi, scaled with dpi.
        let r = ((dpi / 1200.0) * level).round().clamp(1.0, 12.0) as usize;
        let eps = [0.02f32, 0.035, 0.05][f.grain.min(3) as usize - 1].powi(2);
        guided_banded(img, w, h, r, eps, 192);
    }
    if f.sharpen > 0 {
        let amount = [0.4f32, 0.75, 1.2][f.sharpen.min(3) as usize - 1];
        // About 0.1 mm: text strokes and photo detail, not paper texture.
        let sigma = (0.1 * dpi / 25.4).clamp(0.7, 3.0);
        sharpen_banded(img, amount, sigma, 0.01, 192);
    }
}

fn gauss_radius(sigma: f32) -> usize {
    (((12.0 * sigma * sigma / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize
}

/// Rows of the page around the band being filtered, as they were before filtering: bands are
/// written in place, so the rows above that the next band still needs are set aside.
struct Around {
    /// The rows just above the band, `halo` of them, once there is a band above.
    above: Vec<u16>,
    halo: usize,
    row: usize,
    h: usize,
}

impl Around {
    fn new(img: &Image16, halo: usize) -> Self {
        Self { above: Vec::new(), halo, row: img.width as usize * 4, h: img.height as usize }
    }

    /// Row `y`, repeating the first and last, for the band that starts at `y0`.
    fn row<'a>(&'a self, data: &'a [u16], y0: usize, y: isize) -> &'a [u16] {
        let y = y.clamp(0, self.h as isize - 1) as usize;
        if y < y0 {
            &self.above[(y + self.halo - y0) * self.row..][..self.row]
        } else {
            &data[y * self.row..][..self.row]
        }
    }

    /// What the band after `y1` will need, taken before the band `y0..y1` is written.
    fn next(&self, data: &[u16], y0: usize, y1: usize, out: &mut Vec<u16>) {
        out.clear();
        if y1 < self.h {
            (0..self.halo).for_each(|k| out.extend_from_slice(self.row(data, y0, (y1 + k) as isize - self.halo as isize)));
        }
    }
}

wide! {
    /// Splits what differs from the blurred page into brighter and darker.
    fn swings(lum: &[f32], blur: &[f32], pos: &mut [f32], neg: &mut [f32]) {
        for (((l, b), p), n) in lum.iter().zip(blur).zip(pos).zip(neg) {
            let d = l - b;
            *p = if d > 0.0 { d } else { 0.0 };
            *n = if d > 0.0 { 0.0 } else { -d };
        }
    }
}

wide! {
    /// How steep the blurred page is, over `step` pixels to all sides.
    fn steepness(row: &[f32], above: &[f32], below: &[f32], step: usize, out: &mut [f32]) {
        let w = row.len();
        let length = |gx: f32, gy: f32| ((gx as f64 * gx as f64 + gy as f64 * gy as f64).sqrt()) as f32;
        let mut middle = 0..0;
        if w > 2 * step {
            middle = step..w - step;
            let (left, right) = (&row[..w - 2 * step], &row[2 * step..]);
            for ((((out, l), r), a), b) in out[middle.clone()].iter_mut().zip(left).zip(right).zip(&above[middle.clone()]).zip(&below[middle.clone()]) {
                *out = length(r - l, b - a);
            }
        }
        for x in (0..middle.start).chain(middle.end..w) {
            let gx = row[(x + step).min(w - 1)] - row[x.saturating_sub(step)];
            out[x] = length(gx, below[x] - above[x]);
        }
    }
}

wide! {
    /// Where printing dots are: `pos` swings both ways, and no steep edge is near.
    fn dots(pos: &mut [f32], neg: &[f32], steep: &[f32]) {
        for ((m, n), g) in pos.iter_mut().zip(neg).zip(steep) {
            let osc = m.min(*n);
            let is_halftone = ((osc - 0.025) / 0.055).clamp(0.0, 1.0);
            let edge_protect = ((g - 0.08) / (osc * 2.2 + 0.08)).clamp(0.0, 1.0);
            *m = is_halftone * (1.0 - edge_protect);
        }
    }
}

wide! {
    /// Channel `c` towards its blurred self where the mask says so.
    fn blend(px: &mut [u16], c: usize, mask: &[f32], blur: &[f32]) {
        let c = c & 3;
        for ((p, m), b) in px.as_chunks_mut::<4>().0.iter_mut().zip(mask).zip(blur) {
            if *m > 0.0 {
                let orig = p[c] as f32 / 65535.0;
                let v = orig * (1.0 - m) + b * m;
                p[c] = to_u16(v.clamp(0.0, 1.0) * 65535.0);
            }
        }
    }
}

/// Banded selective halftone descreening matching the full-image algorithm across all band heights.
fn descreen_banded(img: &mut Image16, w: usize, h: usize, period: f32, band_h: usize) {
    let sigma = 0.5 * period;
    let r_gauss = gauss_radius(sigma);
    let r_osc = (period * 1.5).round().clamp(2.0, 12.0) as usize;
    let step = (period * 0.5).round().max(1.0) as usize;
    // Combined support radius of all consecutive passes:
    // lum_blur (3*r_gauss) -> pos/neg (r_osc) & grad (step) -> dilate (step) -> mask blur (step)
    let halo = 3 * r_gauss + r_osc.max(2 * step) + step;

    // The working planes are kept from band to band.
    let mut around = Around::new(img, halo);
    let mut next = Vec::new();
    let [mut lum, mut blur, mut pos, mut neg, mut grad, mut steep, mut spare]: [Vec<f32>; 7] = Default::default();
    for y0 in (0..h).step_by(band_h) {
        let y1 = (y0 + band_h).min(h);
        let bh = y1 - y0 + 2 * halo;
        let top = y0 as isize - halo as isize;
        around.next(&img.data, y0, y1, &mut next);

        let n = bh * w;
        [&mut lum, &mut blur, &mut pos, &mut neg, &mut grad].into_iter().for_each(|p| p.resize(n, 0.0));
        lum.par_chunks_mut(w).zip(blur.par_chunks_mut(w)).enumerate().for_each(|(ry, (lum, blur))| {
            brightness(around.row(&img.data, y0, top + ry as isize), lum);
            blur.copy_from_slice(lum);
        });
        gauss(&mut blur[..n], &mut spare, w, sigma);
        let lum_blur = &blur[..n];
        pos[..n].par_chunks_mut(w).zip(neg[..n].par_chunks_mut(w)).zip(grad[..n].par_chunks_mut(w)).enumerate().for_each(|(y, ((pos, neg), grad))| {
            let row = |y: usize| &lum_blur[y * w..][..w];
            swings(&lum[y * w..][..w], row(y), pos, neg);
            steepness(row(y), row(y.saturating_sub(step)), row((y + step).min(bh - 1)), step, grad);
        });
        box_blur(&mut pos[..n], &mut spare, w, r_osc);
        box_blur(&mut neg[..n], &mut spare, w, r_osc);
        dilate(&grad[..n], &mut spare, &mut steep, w, step);
        let mask = &mut pos[..n];
        mask.par_chunks_mut(w).zip(neg.par_chunks(w)).zip(steep.par_chunks(w)).for_each(|((m, n), g)| dots(m, n, g));
        box_blur(mask, &mut spare, w, step);
        let mask = &mask[halo * w..][..(y1 - y0) * w];

        // Blur each RGB channel across the band's Gaussian footprint (3*r_gauss) and blend. Most
        // bands of most pages have no dots.
        if mask.par_chunks(w).any(|row| row.iter().any(|&m| m > 0.0)) {
            let reach = 3 * r_gauss;
            let n = (y1 - y0 + 2 * reach) * w;
            for c in 0..3 {
                blur[..n].par_chunks_mut(w).enumerate().for_each(|(ry, dst)| {
                    channel(around.row(&img.data, y0, y0 as isize - reach as isize + ry as isize), c, dst);
                });
                gauss(&mut blur[..n], &mut spare, w, sigma);
                let rows = mask.par_chunks(w).zip(blur[reach * w..].par_chunks(w));
                img.data[y0 * w * 4..y1 * w * 4].par_chunks_mut(w * 4).zip(rows).for_each(|(px, (m, b))| blend(px, c, m, b));
            }
        }
        std::mem::swap(&mut around.above, &mut next);
    }
}

wide! {
    fn squares(p: &[f32], out: &mut [f32]) {
        out.iter_mut().zip(p).for_each(|(o, v)| *o = v * v);
    }
}

wide! {
    /// `a = var / (var + eps)` into `sq` and `b = (1 − a)·mean` into `mean`.
    fn weights(sq: &mut [f32], mean: &mut [f32], eps: f32) {
        for (s, m) in sq.iter_mut().zip(mean) {
            let mean_v = *m;
            let var = (*s - mean_v * mean_v).max(0.0);
            let a = var / (var + eps);
            *s = a;
            *m = (1.0 - a) * mean_v;
        }
    }
}

wide! {
    fn guide(px: &mut [u16], c: usize, p: &[f32], a: &[f32], b: &[f32]) {
        let c = c & 3;
        for (((px, v), a), b) in px.as_chunks_mut::<4>().0.iter_mut().zip(p).zip(a).zip(b) {
            px[c] = to_u16((a * v + b).clamp(0.0, 1.0) * 65535.0);
        }
    }
}

/// Banded self-guided filter: `q = mean(a)·I + mean(b)`, `a = var / (var + eps)`,
/// `b = (1 − a)·mean`. The halo of `2 * r` is the exact support of two consecutive radius-`r`
/// box passes, with edge clamping only at true image edges.
fn guided_banded(img: &mut Image16, w: usize, h: usize, r: usize, eps: f32, band_h: usize) {
    let halo = 2 * r;
    let mut around = Around::new(img, halo);
    let mut next = Vec::new();
    let [mut p, mut mean, mut sq, mut spare]: [Vec<f32>; 4] = Default::default();
    for y0 in (0..h).step_by(band_h) {
        let y1 = (y0 + band_h).min(h);
        let n = (y1 - y0 + 2 * halo) * w;
        around.next(&img.data, y0, y1, &mut next);
        [&mut p, &mut mean, &mut sq].into_iter().for_each(|v| v.resize(n, 0.0));
        for c in 0..3 {
            p.par_chunks_mut(w).zip(mean.par_chunks_mut(w)).zip(sq.par_chunks_mut(w)).enumerate().for_each(|(ry, ((p, mean), sq))| {
                channel(around.row(&img.data, y0, (y0 + ry) as isize - halo as isize), c, p);
                mean.copy_from_slice(p);
                squares(p, sq);
            });
            box_blur(&mut mean, &mut spare, w, r);
            box_blur(&mut sq, &mut spare, w, r);
            sq.par_chunks_mut(w).zip(mean.par_chunks_mut(w)).for_each(|(s, m)| weights(s, m, eps));
            box_blur(&mut sq, &mut spare, w, r);
            box_blur(&mut mean, &mut spare, w, r);
            let rows = p[halo * w..].par_chunks(w).zip(sq[halo * w..].par_chunks(w).zip(mean[halo * w..].par_chunks(w)));
            img.data[y0 * w * 4..y1 * w * 4].par_chunks_mut(w * 4).zip(rows).for_each(|(px, (p, (a, b)))| guide(px, c, p, a, b));
        }
        std::mem::swap(&mut around.above, &mut next);
    }
}

wide! {
    fn unsharp(px: &mut [u16], lum: &[f32], blur: &[f32], lo: &[f32], hi: &[f32], amount: f32, threshold: f32) {
        const MARGIN: f32 = 0.03;
        for ((((p, l), b), lo), hi) in px.as_chunks_mut::<4>().0.iter_mut().zip(lum).zip(blur).zip(lo).zip(hi) {
            let d = l - b;
            let d = d * (d.abs() / threshold).min(1.0);
            let delta = (l + amount * d).clamp(lo - MARGIN, hi + MARGIN) - l;
            let alpha = p[3];
            *p = p.map(|v| to_u16((v as f32 / 65535.0 + delta).clamp(0.0, 1.0) * 65535.0));
            p[3] = alpha;
        }
    }
}

/// Banded unsharp mask on luminance: computes luminance, Gaussian blur, and local min/max clamp
/// in overlapping horizontal bands (`halo = 3 * r_gauss` for blur, `r` for extrema), so
/// sharpening never allocates full-page float planes!
fn sharpen_banded(img: &mut Image16, amount: f32, sigma: f32, threshold: f32, band_h: usize) {
    let (w, h) = (img.width as usize, img.height as usize);
    let r = sigma.round().max(1.0) as usize;
    let halo = (3 * gauss_radius(sigma)).max(r);

    let mut around = Around::new(img, halo);
    let mut next = Vec::new();
    let [mut lum, mut blur, mut lo, mut hi, mut spare]: [Vec<f32>; 5] = Default::default();
    for y0 in (0..h).step_by(band_h) {
        let y1 = (y0 + band_h).min(h);
        let n = (y1 - y0 + 2 * halo) * w;
        around.next(&img.data, y0, y1, &mut next);
        [&mut lum, &mut blur, &mut lo, &mut hi].into_iter().for_each(|p| p.resize(n, 0.0));
        let planes = lum.par_chunks_mut(w).zip(blur.par_chunks_mut(w)).zip(lo.par_chunks_mut(w).zip(hi.par_chunks_mut(w)));
        planes.enumerate().for_each(|(ry, ((lum, blur), (lo, hi)))| {
            brightness(around.row(&img.data, y0, (y0 + ry) as isize - halo as isize), lum);
            blur.copy_from_slice(lum);
            extremes_along(lum, r, lo, hi);
        });
        gauss(&mut blur, &mut spare, w, sigma);
        img.data[y0 * w * 4..y1 * w * 4].par_chunks_mut(w * 4).enumerate().for_each_init(
            || (vec![0f32; w], vec![0f32; w]),
            |(least, most), (dy, px)| {
                let row = |y: usize| y * w..(y + 1) * w;
                let y = halo + dy;
                least.copy_from_slice(&lo[row(y)]);
                most.copy_from_slice(&hi[row(y)]);
                for yy in (y - r..y).chain(y + 1..=y + r) {
                    lower(least, &lo[row(yy)]);
                    higher(most, &hi[row(yy)]);
                }
                unsharp(px, &lum[row(y)], &blur[row(y)], least, most, amount, threshold);
            },
        );
        std::mem::swap(&mut around.above, &mut next);
    }
}

/// Close to a Gaussian of `sigma` px: three box passes of the matching width.
fn gauss(p: &mut [f32], spare: &mut Vec<f32>, w: usize, sigma: f32) {
    let r = gauss_radius(sigma);
    for _ in 0..3 {
        box_blur(p, spare, w, r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: usize, h: usize, f: impl Fn(usize, usize) -> f32) -> Image16 {
        let data = (0..w * h).flat_map(|i| {
            let v = (f(i % w, i / w).clamp(0.0, 1.0) * 65535.0) as u16;
            [v, v, v, 65535]
        });
        Image16 { width: w as u32, height: h as u32, data: data.collect(), srgb: true }
    }

    fn at(i: &Image16, x: usize, y: usize) -> f32 {
        i.data[(y * i.width as usize + x) * 4] as f32 / 65535.0
    }

    fn spread(i: &Image16, x0: usize, x1: usize, y0: usize, y1: usize) -> f32 {
        let v: Vec<f32> = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| at(i, x, y)).collect();
        let m = v.iter().sum::<f32>() / v.len() as f32;
        (v.iter().map(|a| (a - m) * (a - m)).sum::<f32>() / v.len() as f32).sqrt()
    }

    #[test]
    fn box_blur_keeps_flat_areas_and_averages() {
        let mut p = vec![0.5f32; 40 * 30];
        box_blur(&mut p, &mut Vec::new(), 40, 3);
        assert!(p.iter().all(|v| (v - 0.5).abs() < 1e-5));
        let mut q: Vec<f32> = (0..40 * 30).map(|i| if i % 40 < 20 { 0.0 } else { 1.0 }).collect();
        box_blur(&mut q, &mut Vec::new(), 40, 2);
        assert!((q[15 * 40 + 19] - 0.4).abs() < 1e-5 && (q[15 * 40 + 20] - 0.6).abs() < 1e-5, "{} {}", q[15 * 40 + 19], q[15 * 40 + 20]);
    }

    #[test]
    fn steepness_is_the_length_of_the_slope() {
        // Worked out in double precision, to the bit what `hypot` gives.
        let v: Vec<f32> = (0..200_001u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 8) as f32 / (1 << 24) as f32 - 0.3).collect();
        let (above, below) = (vec![0.1; v.len()], v.iter().rev().copied().collect::<Vec<_>>());
        let mut out = vec![0.0; v.len()];
        for step in [1, 4] {
            steepness(&v, &above, &below, step, &mut out);
            for x in 0..v.len() {
                let gx = v[(x + step).min(v.len() - 1)] - v[x.saturating_sub(step)];
                assert_eq!(out[x], gx.hypot(below[x] - above[x]), "at {x}");
            }
        }
    }

    #[test]
    fn sharpening_steepens_an_edge() {
        let edge = img(80, 40, |x, _| if x < 40 { 0.3 } else { 0.7 });
        let mut s = edge.clone();
        apply_filters(&mut s, Filters { sharpen: 2, ..Default::default() }, 300.0);
        assert!(at(&s, 39, 20) < 0.29 && at(&s, 40, 20) > 0.71, "{} {}", at(&s, 39, 20), at(&s, 40, 20));
        // No halo beyond the margin.
        assert!((0..80).all(|x| (0.269..=0.731).contains(&at(&s, x, 20))));
        // Far from the edge nothing changes.
        assert!((at(&s, 5, 20) - 0.3).abs() < 0.002 && (at(&s, 75, 20) - 0.7).abs() < 0.002);
    }

    #[test]
    fn a_negative_is_sharpened_in_density_without_bright_halos() {
        // Linear negative: a dense part (0.01, a highlight once inverted) beside a thin one (0.4).
        let mut neg = img(80, 40, |x, _| if x < 40 { 0.01 } else { 0.4 });
        neg.srgb = false;
        let before = neg.clone();
        apply_filters(&mut neg, Filters { sharpen: 3, negative: true, ..Default::default() }, 1200.0);
        // In stops, the dense side's overshoot stays under half a stop (in linear light the
        // same mask would push it to 0: infinite density, a white halo).
        let stops = |i: &Image16, x: usize| (at(i, x, 20).max(1e-6) / at(&before, x, 20)).log2().abs();
        assert!((35..40).all(|x| stops(&neg, x) < 0.5), "{:?}", (35..40).map(|x| stops(&neg, x)).collect::<Vec<_>>());
        assert!(at(&neg, 39, 20) < 0.0099 && at(&neg, 40, 20) > 0.401, "but it is sharpened: {} {}", at(&neg, 39, 20), at(&neg, 40, 20));
    }

    #[test]
    fn grain_reduction_smooths_noise_and_keeps_edges() {
        // Hash noise of ±0.03 on two flat halves.
        let noise = |x: usize, y: usize| (((x * 7919 + y * 104729) % 1000) as f32 / 1000.0 - 0.5) * 0.06;
        let grainy = img(120, 60, |x, y| if x < 60 { 0.3 } else { 0.7 } + noise(x, y));
        let mut g = grainy.clone();
        apply_filters(&mut g, Filters { grain: 2, ..Default::default() }, 1200.0);
        let (before, after) = (spread(&grainy, 10, 50, 10, 50), spread(&g, 10, 50, 10, 50));
        assert!(after < before * 0.5, "noise {before} → {after}");
        // The edge stays sharp: two pixels either side keep their sides.
        assert!(at(&g, 57, 30) < 0.4 && at(&g, 62, 30) > 0.6, "{} {}", at(&g, 57, 30), at(&g, 62, 30));
    }

    #[test]
    fn descreen_merges_printing_dots_into_tone() {
        // 50% dots on a 133 lpi screen scanned at 600 dpi: a period of 4.5 px.
        let dots = img(180, 90, |x, y| if ((x as f32 / 4.5).fract() < 0.5) ^ ((y as f32 / 4.5).fract() < 0.5) { 0.1 } else { 0.9 });
        let mut d = dots.clone();
        apply_filters(&mut d, Filters { descreen: true, ..Default::default() }, 600.0);
        let (before, after) = (spread(&dots, 20, 160, 20, 70), spread(&d, 20, 160, 20, 70));
        assert!(after < before * 0.15, "dots {before} → {after}");
        let mean = (20..70).flat_map(|y| (20..160).map(move |x| (x, y))).map(|(x, y)| at(&d, x, y)).sum::<f32>() / (50.0 * 140.0);
        assert!((mean - 0.5).abs() < 0.03, "tone kept: {mean}");
    }

    #[test]
    fn descreen_keeps_sharp_text_crisp() {
        // Crisp black text stroke (3 px wide at 300 dpi) on white paper: selective descreen
        // must leave sharp text strokes crisp rather than blurring them into grey mush.
        let text_img = img(120, 80, |x, y| if (40..=42).contains(&x) && (20..60).contains(&y) { 0.05 } else { 0.98 });
        let mut out = text_img.clone();
        apply_filters(&mut out, Filters { descreen: true, ..Default::default() }, 300.0);
        assert!(at(&out, 41, 40) < 0.15, "text stroke center must stay dark/sharp, got {}", at(&out, 41, 40));
        assert!(at(&out, 36, 40) > 0.95 && at(&out, 46, 40) > 0.95, "paper beside text must stay clean white");
    }

    #[test]
    fn descreen_halftone_beside_text_smooths_dots_and_preserves_text() {
        // Mixed magazine page at 600 dpi: left half is a 133 lpi halftone photo patch,
        // right half is white paper with a sharp 4 px black vertical text stem.
        let mixed = img(220, 90, |x, y| {
            if x < 110 {
                if ((x as f32 / 4.5).fract() < 0.5) ^ ((y as f32 / 4.5).fract() < 0.5) { 0.1 } else { 0.9 }
            } else if (160..=163).contains(&x) && (18..72).contains(&y) {
                0.04
            } else {
                0.98
            }
        });
        let mut out = mixed.clone();
        apply_filters(&mut out, Filters { descreen: true, ..Default::default() }, 600.0);
        let dots_before = spread(&mixed, 15, 95, 15, 75);
        let dots_after = spread(&out, 15, 95, 15, 75);
        assert!(dots_after < dots_before * 0.2, "halftone patch must smooth: {dots_before} -> {dots_after}");
        assert!(at(&out, 161, 45) < 0.14 && at(&out, 162, 45) < 0.14, "text stem beside halftone must stay crisp black");
    }

    #[test]
    fn grain_reduction_keeps_sharp_text_crisp() {
        // 300 dpi document scan with subtle paper noise + 3 px black stroke: Mid grain reduction
        // must smooth paper noise without washing out text strokes.
        let noise = |x: usize, y: usize| (((x * 7919 + y * 104729) % 1000) as f32 / 1000.0 - 0.5) * 0.05;
        let doc = img(120, 80, |x, y| {
            if (60..=62).contains(&x) && (18..62).contains(&y) { 0.05 } else { 0.95 + noise(x, y) }
        });
        let mut out = doc.clone();
        apply_filters(&mut out, Filters { grain: 2, ..Default::default() }, 300.0);
        assert!(spread(&out, 10, 45, 15, 65) < spread(&doc, 10, 45, 15, 65) * 0.75, "paper noise must drop");
        assert!(at(&out, 61, 40) < 0.18, "text stroke must stay dark/sharp under grain reduction, got {}", at(&out, 61, 40));
    }

    #[test]
    fn banded_filters_match_full_frame_without_seams_across_band_heights() {
        // Non-trivial texture + sharp edges + gradient; verify band_h = 17, 43 match full-frame (band_h = h).
        let (w, h) = (96usize, 130usize);
        let base = img(w, h, |x, y| {
            let grad = (x as f32 / w as f32) * 0.4 + (y as f32 / h as f32) * 0.3;
            let dot = if ((x as f32 / 4.5).fract() < 0.5) ^ ((y as f32 / 4.5).fract() < 0.5) { 0.15 } else { -0.15 };
            let stem = if (68..=71).contains(&x) && (10..120).contains(&y) { 0.05 } else { grad + dot + 0.25 };
            stem.clamp(0.0, 1.0)
        });

        let mut d_full = base.clone();
        descreen_banded(&mut d_full, w, h, 600.0 / 133.0, h);
        for bh in [17usize, 43] {
            let mut d_band = base.clone();
            descreen_banded(&mut d_band, w, h, 600.0 / 133.0, bh);
            let max_diff = d_full.data.iter().zip(&d_band.data).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            assert!(max_diff <= 1, "descreen seam/drift at band_h={bh}: max_diff={max_diff}");
        }

        let mut g_full = base.clone();
        guided_banded(&mut g_full, w, h, 3, 0.035_f32.powi(2), h);
        for bh in [17usize, 43] {
            let mut g_band = base.clone();
            guided_banded(&mut g_band, w, h, 3, 0.035_f32.powi(2), bh);
            let max_diff = g_full.data.iter().zip(&g_band.data).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            assert!(max_diff <= 1, "guided seam/drift at band_h={bh}: max_diff={max_diff}");
        }

        let mut s_full = base.clone();
        sharpen_banded(&mut s_full, 0.75, 1.5, 0.01, h);
        for bh in [17usize, 43] {
            let mut s_band = base.clone();
            sharpen_banded(&mut s_band, 0.75, 1.5, 0.01, bh);
            let max_diff = s_full.data.iter().zip(&s_band.data).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            assert!(max_diff <= 1, "sharpen seam/drift at band_h={bh}: max_diff={max_diff}");
        }
    }
}
