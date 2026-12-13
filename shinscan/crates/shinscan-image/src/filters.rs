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

/// The filters a page asks for. `sharpen` and `grain`: 0 off, 1 light, 2 medium, 3 strong.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[derive(serde::Serialize)]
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
    img.data.par_chunks_mut(4).for_each(|p| {
        for c in 0..3 {
            p[c] = (f(p[c] as f32 / 65535.0).clamp(0.0, 1.0) * 65535.0).round() as u16;
        }
    });
}

fn filter(img: &mut Image16, f: Filters, dpi: f32) {
    let (w, h) = (img.width as usize, img.height as usize);
    if f.descreen {
        // Selective halftone descreening (85–133 lpi): merges periodic printing dots into smooth
        // tone while protecting crisp text strokes and sharp macro-edges from blurring.
        let period = dpi / 133.0;
        if period >= 1.5 {
            let sigma = 0.5 * period;
            let lum: Vec<f32> = img
                .data
                .par_chunks(4)
                .map(|p| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0)
                .collect();
            let mut lum_blur = lum.clone();
            gauss(&mut lum_blur, w, h, sigma);

            // Halftone dots oscillate symmetrically above and below the local mean; isolated
            // text strokes create strong directional gradients in the smoothed luminance.
            let mut pos = vec![0.0f32; w * h];
            let mut neg = vec![0.0f32; w * h];
            for i in 0..w * h {
                let d = lum[i] - lum_blur[i];
                if d > 0.0 {
                    pos[i] = d;
                } else {
                    neg[i] = -d;
                }
            }
            let r_osc = (period * 1.5).round().clamp(2.0, 12.0) as usize;
            box_blur(&mut pos, w, h, r_osc);
            box_blur(&mut neg, w, h, r_osc);

            let step = (period * 0.5).round().max(1.0) as usize;
            let mut grad = vec![0.0f32; w * h];
            for y in 0..h {
                let ym = y.saturating_sub(step);
                let yp = (y + step).min(h - 1);
                for x in 0..w {
                    let xm = x.saturating_sub(step);
                    let xp = (x + step).min(w - 1);
                    let gx = lum_blur[y * w + xp] - lum_blur[y * w + xm];
                    let gy = lum_blur[yp * w + x] - lum_blur[ym * w + x];
                    grad[y * w + x] = gx.hypot(gy);
                }
            }
            // Dilate macro-gradient by `step` so the exact centerline of a thin text stroke
            // (where centered differences pass through zero) stays 100% protected from blurring.
            let grad_max = dilate_box(&grad, w, h, step);
            let mut mask = vec![0.0f32; w * h];
            for i in 0..w * h {
                let osc = pos[i].min(neg[i]);
                let is_halftone = ((osc - 0.025) / 0.055).clamp(0.0, 1.0);
                let edge_protect = ((grad_max[i] - 0.08) / (osc * 2.2 + 0.08)).clamp(0.0, 1.0);
                mask[i] = is_halftone * (1.0 - edge_protect);
            }
            box_blur(&mut mask, w, h, step);

            for c in 0..3 {
                let orig = plane(img, c);
                let mut blurred = orig.clone();
                gauss(&mut blurred, w, h, sigma);
                let blended: Vec<f32> = (0..w * h)
                    .into_par_iter()
                    .map(|i| orig[i] * (1.0 - mask[i]) + blurred[i] * mask[i])
                    .collect();
                put(img, c, &blended);
            }
        }
    }
    if f.grain > 0 {
        let level = f.grain.min(3) as f32;
        // Grain is about 10–25 µm on film: a radius of 1–3 px at 1200 dpi, scaled with dpi.
        let r = ((dpi / 1200.0) * level).round().clamp(1.0, 12.0) as usize;
        let eps = [0.02f32, 0.035, 0.05][f.grain.min(3) as usize - 1].powi(2);
        for c in 0..3 {
            let mut p = plane(img, c);
            guided(&mut p, w, h, r, eps);
            put(img, c, &p);
        }
    }
    if f.sharpen > 0 {
        let amount = [0.4f32, 0.75, 1.2][f.sharpen.min(3) as usize - 1];
        // About 0.1 mm: text strokes and photo detail, not paper texture.
        let sigma = (0.1 * dpi / 25.4).clamp(0.7, 3.0);
        sharpen(img, amount, sigma, 0.01);
    }
}

/// Channel `c` as 0..1 floats.
fn plane(img: &Image16, c: usize) -> Vec<f32> {
    img.data.par_chunks(4).map(|p| p[c] as f32 / 65535.0).collect()
}

fn put(img: &mut Image16, c: usize, p: &[f32]) {
    img.data.par_chunks_mut(4).zip(p.par_iter()).for_each(|(px, v)| px[c] = (v.clamp(0.0, 1.0) * 65535.0).round() as u16);
}

/// Mean over a (2r+1)² box, clamped at the edges, in place.
fn box_blur(p: &mut [f32], w: usize, h: usize, r: usize) {
    if r == 0 {
        return;
    }
    // Rows.
    p.par_chunks_mut(w).for_each(|row| {
        let src = row.to_vec();
        let at = |i: isize| src[i.clamp(0, w as isize - 1) as usize];
        let n = (2 * r + 1) as f32;
        let mut sum: f32 = (-(r as isize)..=r as isize).map(at).sum();
        for x in 0..w {
            row[x] = sum / n;
            sum += at(x as isize + r as isize + 1) - at(x as isize - r as isize);
        }
    });
    // Columns, a band of columns per task, one running sum per column.
    let band = 64usize;
    let cols: Vec<(usize, Vec<f32>)> = (0..w.div_ceil(band))
        .into_par_iter()
        .map(|b| {
            let (x0, x1) = (b * band, ((b + 1) * band).min(w));
            let bw = x1 - x0;
            let at = |y: isize, x: usize| p[y.clamp(0, h as isize - 1) as usize * w + x];
            let n = (2 * r + 1) as f32;
            let mut sum: Vec<f32> = (x0..x1).map(|x| (-(r as isize)..=r as isize).map(|y| at(y, x)).sum()).collect();
            let mut out = vec![0f32; bw * h];
            for y in 0..h {
                for (i, x) in (x0..x1).enumerate() {
                    out[y * bw + i] = sum[i] / n;
                    sum[i] += at(y as isize + r as isize + 1, x) - at(y as isize - r as isize, x);
                }
            }
            (x0, out)
        })
        .collect();
    for (x0, out) in cols {
        let bw = out.len() / h;
        for y in 0..h {
            p[y * w + x0..y * w + x0 + bw].copy_from_slice(&out[y * bw..(y + 1) * bw]);
        }
    }
}

/// Separable max-dilation over a (2r+1)² box, clamped at image edges.
fn dilate_box(p: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 || w == 0 || h == 0 {
        return p.to_vec();
    }
    let mut horiz = vec![0.0f32; w * h];
    horiz.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let row = &p[y * w..(y + 1) * w];
        for x in 0..w {
            let x0 = x.saturating_sub(r);
            let x1 = (x + r).min(w - 1);
            let mut m = row[x0];
            for &v in &row[x0 + 1..=x1] {
                if v > m {
                    m = v;
                }
            }
            out[x] = m;
        }
    });
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row_out)| {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r).min(h - 1);
        for x in 0..w {
            let mut m = horiz[y0 * w + x];
            for yy in y0 + 1..=y1 {
                let v = horiz[yy * w + x];
                if v > m {
                    m = v;
                }
            }
            row_out[x] = m;
        }
    });
    out
}

/// Close to a Gaussian of `sigma` px: three box passes of the matching width.
fn gauss(p: &mut [f32], w: usize, h: usize, sigma: f32) {
    let r = (((12.0 * sigma * sigma / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    for _ in 0..3 {
        box_blur(p, w, h, r);
    }
}

/// Self-guided filter: `q = mean(a)·I + mean(b)`, `a = var / (var + eps)`, `b = (1 − a)·mean`.
fn guided(p: &mut [f32], w: usize, h: usize, r: usize, eps: f32) {
    let mut mean = p.to_vec();
    box_blur(&mut mean, w, h, r);
    let mut sq: Vec<f32> = p.par_iter().map(|v| v * v).collect();
    box_blur(&mut sq, w, h, r);
    let mut a: Vec<f32> = mean.par_iter().zip(sq.par_iter()).map(|(m, s)| {
        let var = (s - m * m).max(0.0);
        var / (var + eps)
    }).collect();
    let mut b: Vec<f32> = a.par_iter().zip(mean.par_iter()).map(|(a, m)| (1.0 - a) * m).collect();
    drop((mean, sq));
    box_blur(&mut a, w, h, r);
    box_blur(&mut b, w, h, r);
    p.par_iter_mut().zip(a.par_iter().zip(b.par_iter())).for_each(|(v, (a, b))| *v = a * *v + b);
}

/// Unsharp mask on luminance: each channel gains `amount × (L − blur(L))` where that detail is
/// above `threshold`, limited to the local range of luminance (the darkest and lightest within
/// about `sigma`) plus a small margin: edges get steeper without halos beside them.
fn sharpen(img: &mut Image16, amount: f32, sigma: f32, threshold: f32) {
    const MARGIN: f32 = 0.03;
    let (w, h) = (img.width as usize, img.height as usize);
    let lum: Vec<f32> = img.data.par_chunks(4).map(|p| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0).collect();
    let mut blur = lum.clone();
    gauss(&mut blur, w, h, sigma);
    let r = sigma.round().max(1.0) as usize;
    let (lo, hi) = (extreme(&lum, w, h, r, f32::min), extreme(&lum, w, h, r, f32::max));
    img.data.par_chunks_mut(4).enumerate().for_each(|(i, px)| {
        let (l, b) = (lum[i], blur[i]);
        let d = l - b;
        // Soft threshold: small differences (noise) fade out instead of switching off.
        let d = d * (d.abs() / threshold).min(1.0);
        let to = (l + amount * d).clamp(lo[i] - MARGIN, hi[i] + MARGIN);
        let add = to - l;
        for c in 0..3 {
            let v = px[c] as f32 / 65535.0 + add;
            px[c] = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        }
    });
}

/// Minimum or maximum (`pick`) over a (2r+1)² square, clamped at the edges.
fn extreme(p: &[f32], w: usize, h: usize, r: usize, pick: fn(f32, f32) -> f32) -> Vec<f32> {
    let rows: Vec<f32> = p
        .par_chunks(w)
        .flat_map_iter(|row| (0..w).map(move |x| row[x.saturating_sub(r)..(x + r + 1).min(w)].iter().copied().reduce(pick).unwrap_or(0.0)))
        .collect();
    (0..h)
        .into_par_iter()
        .flat_map_iter(|y| {
            let rows = &rows;
            (0..w).map(move |x| (y.saturating_sub(r)..(y + r + 1).min(h)).map(|yy| rows[yy * w + x]).reduce(pick).unwrap_or(0.0))
        })
        .collect()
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
        box_blur(&mut p, 40, 30, 3);
        assert!(p.iter().all(|v| (v - 0.5).abs() < 1e-5));
        let mut q: Vec<f32> = (0..40 * 30).map(|i| if i % 40 < 20 { 0.0 } else { 1.0 }).collect();
        box_blur(&mut q, 40, 30, 2);
        assert!((q[15 * 40 + 19] - 0.4).abs() < 1e-5 && (q[15 * 40 + 20] - 0.6).abs() < 1e-5, "{} {}", q[15 * 40 + 19], q[15 * 40 + 20]);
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
}
