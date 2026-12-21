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

/// Banded selective halftone descreening matching the full-image algorithm across all band heights.
fn descreen_banded(img: &mut Image16, w: usize, h: usize, period: f32, band_h: usize) {
    let sigma = 0.5 * period;
    let r_gauss = gauss_radius(sigma);
    let r_osc = (period * 1.5).round().clamp(2.0, 12.0) as usize;
    let step = (period * 0.5).round().max(1.0) as usize;
    // Combined support radius of all consecutive passes:
    // lum_blur (3*r_gauss) -> pos/neg (r_osc) & grad (step) -> dilate (step) -> mask blur (step)
    let halo = 3 * r_gauss + r_osc.max(2 * step) + step;

    // Preserve a rolling `halo`-row tail of unmodified pre-descreen RGBA16 rows so band `k+1`
    // reads the true original pixels in its top overlap rather than band `k`'s modified output.
    let mut prev_tail: Vec<u16> = Vec::new();
    let row_u16 = w * 4;
    fn row_slice<'a>(img_data: &'a [u16], prev_tail: &'a [u16], halo: usize, row_u16: usize, y_out: usize, sy: usize) -> &'a [u16] {
        if sy < y_out && !prev_tail.is_empty() {
            let tail_start = y_out - halo;
            let idx = sy - tail_start;
            &prev_tail[idx * row_u16..(idx + 1) * row_u16]
        } else {
            &img_data[sy * row_u16..(sy + 1) * row_u16]
        }
    }

    let mut y_out = 0usize;
    while y_out < h {
        let y_end = (y_out + band_h).min(h);
        let in0 = y_out as isize - halo as isize;
        let in1 = y_end as isize + halo as isize;
        let bh = (in1 - in0) as usize;
        let out_off = (y_out as isize - in0) as usize;
        let out_rows = y_end - y_out;

        // Snapshot the next band's top `halo` rows BEFORE writing into `img.data[y_out..y_end]`.
        let next_tail: Vec<u16> = if y_end < h && halo > 0 {
            let mut nt = vec![0u16; halo * row_u16];
            for k in 0..halo {
                let sy = (y_end as isize - halo as isize + k as isize).clamp(0, h as isize - 1) as usize;
                nt[k * row_u16..(k + 1) * row_u16].copy_from_slice(row_slice(&img.data, &prev_tail, halo, row_u16, y_out, sy));
            }
            nt
        } else {
            Vec::new()
        };

        let mut lum = vec![0.0f32; bh * w];
        lum.par_chunks_mut(w).enumerate().for_each(|(ry, dst)| {
            let sy = (in0 + ry as isize).clamp(0, h as isize - 1) as usize;
            let src = row_slice(&img.data, &prev_tail, halo, row_u16, y_out, sy);
            for (x, p) in src.chunks_exact(4).enumerate() {
                dst[x] = (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
            }
        });
        let mut lum_blur = lum.clone();
        gauss(&mut lum_blur, w, bh, sigma);

        let mut pos = vec![0.0f32; w * bh];
        let mut neg = vec![0.0f32; w * bh];
        for i in 0..w * bh {
            let d = lum[i] - lum_blur[i];
            if d > 0.0 {
                pos[i] = d;
            } else {
                neg[i] = -d;
            }
        }
        drop(lum);
        box_blur(&mut pos, w, bh, r_osc);
        box_blur(&mut neg, w, bh, r_osc);

        let mut grad = vec![0.0f32; w * bh];
        for y in 0..bh {
            let ym = y.saturating_sub(step);
            let yp = (y + step).min(bh - 1);
            for x in 0..w {
                let xm = x.saturating_sub(step);
                let xp = (x + step).min(w - 1);
                let gx = lum_blur[y * w + xp] - lum_blur[y * w + xm];
                let gy = lum_blur[yp * w + x] - lum_blur[ym * w + x];
                grad[y * w + x] = gx.hypot(gy);
            }
        }
        drop(lum_blur);
        let grad_max = dilate_box(&grad, w, bh, step);
        drop(grad);

        let mut mask = pos;
        for i in 0..w * bh {
            let osc = mask[i].min(neg[i]);
            let is_halftone = ((osc - 0.025) / 0.055).clamp(0.0, 1.0);
            let edge_protect = ((grad_max[i] - 0.08) / (osc * 2.2 + 0.08)).clamp(0.0, 1.0);
            mask[i] = is_halftone * (1.0 - edge_protect);
        }
        drop((neg, grad_max));
        box_blur(&mut mask, w, bh, step);

        // Blur each RGB channel across the band's Gaussian footprint (3*r_gauss) and blend.
        let ch_halo = 3 * r_gauss;
        let cin0 = y_out as isize - ch_halo as isize;
        let cin1 = y_end as isize + ch_halo as isize;
        let cbh = (cin1 - cin0) as usize;
        let cout_off = (y_out as isize - cin0) as usize;

        for c in 0..3 {
            let mut blurred = vec![0.0f32; cbh * w];
            blurred.par_chunks_mut(w).enumerate().for_each(|(ry, dst)| {
                let sy = (cin0 + ry as isize).clamp(0, h as isize - 1) as usize;
                let src = row_slice(&img.data, &prev_tail, halo, row_u16, y_out, sy);
                for (x, p) in src.chunks_exact(4).enumerate() {
                    dst[x] = p[c] as f32 / 65535.0;
                }
            });
            gauss(&mut blurred, w, cbh, sigma);
            let mask_slice = &mask[out_off * w..(out_off + out_rows) * w];
            let blur_slice = &blurred[cout_off * w..(cout_off + out_rows) * w];
            img.data[y_out * row_u16..y_end * row_u16]
                .par_chunks_mut(4)
                .enumerate()
                .for_each(|(i, px)| {
                    let m = mask_slice[i];
                    if m > 0.0 {
                        let orig = px[c] as f32 / 65535.0;
                        let v = orig * (1.0 - m) + blur_slice[i] * m;
                        px[c] = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
                    }
                });
        }
        prev_tail = next_tail;
        y_out = y_end;
    }
}

/// Banded self-guided filter (`q = mean(a)*I + mean(b)`), using halo = `2 * r` (exact support of
/// two consecutive radius-`r` box passes) with edge clamping only at true image edges.
fn guided_banded(img: &mut Image16, w: usize, h: usize, r: usize, eps: f32, band_h: usize) {
    let halo = 2 * r;
    for c in 0..3 {
        // Because guided_banded writes channel `c` back into `img` as each band completes,
        // keep a rolling `halo`-row tail of the original pre-filtered rows for the next band's
        // top overlap! That uses only `halo * w` floats instead of a full-page copy.
        let mut prev_tail: Vec<f32> = Vec::new();
        let mut y_out = 0usize;
        while y_out < h {
            let y_end = (y_out + band_h).min(h);
            let in0 = y_out as isize - halo as isize;
            let in1 = y_end as isize + halo as isize;
            let bh = (in1 - in0) as usize;
            let out_off = (y_out as isize - in0) as usize;
            let out_rows = y_end - y_out;

            let mut p = vec![0.0f32; bh * w];
            for ry in 0..bh {
                let sy = (in0 + ry as isize).clamp(0, h as isize - 1) as usize;
                let dst = &mut p[ry * w..(ry + 1) * w];
                if sy < y_out && !prev_tail.is_empty() {
                    let tail_start = y_out - halo;
                    let idx = sy - tail_start;
                    dst.copy_from_slice(&prev_tail[idx * w..(idx + 1) * w]);
                } else {
                    let src = &img.data[sy * w * 4..(sy + 1) * w * 4];
                    for (x, px) in src.chunks_exact(4).enumerate() {
                        dst[x] = px[c] as f32 / 65535.0;
                    }
                }
            }
            // Save the bottom `halo` un-overwritten rows of this output band for the next band.
            if y_end < h && halo > 0 {
                let save_start = y_end.saturating_sub(halo);
                let save_rows = y_end - save_start;
                prev_tail.resize(halo * w, 0.0);
                // If output band was shorter than halo, shift existing tail? Normally band_h >= halo,
                // and for any small band_h we read from `p` (which holds exact pre-filter values!).
                for k in 0..halo {
                    let target_y = y_end as isize - halo as isize + k as isize;
                    let py = (target_y - in0).clamp(0, bh as isize - 1) as usize;
                    prev_tail[k * w..(k + 1) * w].copy_from_slice(&p[py * w..(py + 1) * w]);
                }
                let _ = save_rows;
            }

            guided(&mut p, w, bh, r, eps);
            let out_slice = &p[out_off * w..(out_off + out_rows) * w];
            img.data[y_out * w * 4..y_end * w * 4]
                .par_chunks_mut(4)
                .zip(out_slice.par_iter())
                .for_each(|(px, &v)| {
                    px[c] = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
                });
            y_out = y_end;
        }
    }
}

/// Banded unsharp mask on luminance: computes luminance, Gaussian blur, and local min/max clamp
/// in overlapping horizontal bands (`halo = 3 * r_gauss` for blur, `r_ext` for extrema), so
/// sharpening never allocates full-page float planes!
fn sharpen_banded(img: &mut Image16, amount: f32, sigma: f32, threshold: f32, band_h: usize) {
    const MARGIN: f32 = 0.03;
    let (w, h) = (img.width as usize, img.height as usize);
    let r_gauss = gauss_radius(sigma);
    let r = sigma.round().max(1.0) as usize;
    let halo = (3 * r_gauss).max(r);

    // Keep rolling pre-sharpen luminance tail for top overlap of the next band.
    let mut prev_lum_tail: Vec<f32> = Vec::new();
    let mut y0 = 0usize;
    while y0 < h {
        let y1 = (y0 + band_h).min(h);
        let in0 = y0 as isize - halo as isize;
        let in1 = y1 as isize + halo as isize;
        let bh = (in1 - in0) as usize;
        let out_off = (y0 as isize - in0) as usize;

        let mut lum = vec![0.0f32; bh * w];
        for ry in 0..bh {
            let sy = (in0 + ry as isize).clamp(0, h as isize - 1) as usize;
            let dst = &mut lum[ry * w..(ry + 1) * w];
            if sy < y0 && !prev_lum_tail.is_empty() {
                let tail_start = y0 - halo;
                let idx = sy - tail_start;
                dst.copy_from_slice(&prev_lum_tail[idx * w..(idx + 1) * w]);
            } else {
                let src = &img.data[sy * w * 4..(sy + 1) * w * 4];
                for (x, p) in src.chunks_exact(4).enumerate() {
                    dst[x] = (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
                }
            }
        }
        if y1 < h && halo > 0 {
            prev_lum_tail.resize(halo * w, 0.0);
            for k in 0..halo {
                let target_y = y1 as isize - halo as isize + k as isize;
                let py = (target_y - in0).clamp(0, bh as isize - 1) as usize;
                prev_lum_tail[k * w..(k + 1) * w].copy_from_slice(&lum[py * w..(py + 1) * w]);
            }
        }

        let mut blur = lum.clone();
        gauss(&mut blur, w, bh, sigma);

        let ext_start = out_off - r;
        let ext_end = out_off + (y1 - y0) + r;
        let ext_rows = ext_end - ext_start;
        let mut hmin = vec![0.0f32; ext_rows * w];
        let mut hmax = vec![0.0f32; ext_rows * w];
        hmin.par_chunks_mut(w).zip(hmax.par_chunks_mut(w)).enumerate().for_each(|(ry, (rmin, rmax))| {
            let row = &lum[(ext_start + ry) * w..(ext_start + ry + 1) * w];
            for x in 0..w {
                let x0 = x.saturating_sub(r);
                let x1 = (x + r + 1).min(w);
                let mut mn = row[x0];
                let mut mx = row[x0];
                for &v in &row[x0 + 1..x1] {
                    if v < mn { mn = v; }
                    if v > mx { mx = v; }
                }
                rmin[x] = mn;
                rmax[x] = mx;
            }
        });

        img.data[y0 * w * 4..y1 * w * 4]
            .par_chunks_mut(w * 4)
            .enumerate()
            .for_each(|(dy, row_px)| {
                let by = out_off + dy;
                let ey_lo = dy;
                let ey_hi = dy + 2 * r;
                for x in 0..w {
                    let i = by * w + x;
                    let l = lum[i];
                    let b = blur[i];
                    let d = l - b;
                    let d = d * (d.abs() / threshold).min(1.0);
                    let mut lo = f32::MAX;
                    let mut hi = f32::MIN;
                    for ey in ey_lo..=ey_hi {
                        let mn = hmin[ey * w + x];
                        let mx = hmax[ey * w + x];
                        if mn < lo { lo = mn; }
                        if mx > hi { hi = mx; }
                    }
                    let target = (l + amount * d).clamp(lo - MARGIN, hi + MARGIN);
                    let delta = target - l;
                    let p = &mut row_px[x * 4..x * 4 + 4];
                    for c in 0..3 {
                        let v = (p[c] as f32 / 65535.0 + delta).clamp(0.0, 1.0);
                        p[c] = (v * 65535.0).round() as u16;
                    }
                }
            });
        y0 = y1;
    }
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
    // Columns: sliding row window with per-column running sums so vertical blur never
    // allocates a second full-page plane.
    if h == 0 || w == 0 {
        return;
    }
    let n = (2 * r + 1) as f32;
    let ring_len = r + 1;
    // Keep the `r + 1` rows we are about to overwrite so trailing subtraction reads pre-blur values.
    let mut ring = vec![0.0f32; ring_len * w];
    let mut sum = vec![0.0f32; w];
    // Initial window for y = 0: rows -r..=r (clamped to 0..h-1).
    for dy in -(r as isize)..=(r as isize) {
        let sy = dy.clamp(0, h as isize - 1) as usize;
        let row = &p[sy * w..(sy + 1) * w];
        for x in 0..w {
            sum[x] += row[x];
        }
    }
    // Preload top row into ring slots representing rows <= 0.
    let top_row = p[..w].to_vec();
    for slot in 0..ring_len {
        ring[slot * w..(slot + 1) * w].copy_from_slice(&top_row);
    }
    for y in 0..h {
        let slot = y % ring_len;
        // Save original row `y` before overwriting it.
        ring[slot * w..(slot + 1) * w].copy_from_slice(&p[y * w..(y + 1) * w]);
        let dst = &mut p[y * w..(y + 1) * w];
        for x in 0..w {
            dst[x] = sum[x] / n;
        }
        if y + 1 < h {
            let add_y = (y + r + 1).min(h - 1);
            let sub_is_clamped_zero = y < r;
            let sub_slot = if sub_is_clamped_zero { 0 } else { (y - r) % ring_len };
            let sub_row = if sub_is_clamped_zero { &top_row[..] } else { &ring[sub_slot * w..(sub_slot + 1) * w] };
            let add_row = &p[add_y * w..(add_y + 1) * w];
            for x in 0..w {
                sum[x] += add_row[x] - sub_row[x];
            }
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
/// Reuses `sq` for `a` and `mean` for `b` in place to halve peak memory.
fn guided(p: &mut [f32], w: usize, h: usize, r: usize, eps: f32) {
    let mut mean = p.to_vec();
    box_blur(&mut mean, w, h, r);
    let mut sq: Vec<f32> = p.par_iter().map(|v| v * v).collect();
    box_blur(&mut sq, w, h, r);
    // Compute `a` in place in `sq` and `b` in place in `mean`.
    sq.par_iter_mut().zip(mean.par_iter_mut()).for_each(|(s, m)| {
        let mean_v = *m;
        let var = (*s - mean_v * mean_v).max(0.0);
        let a = var / (var + eps);
        *s = a;
        *m = (1.0 - a) * mean_v;
    });
    let mut a = sq;
    let mut b = mean;
    box_blur(&mut a, w, h, r);
    box_blur(&mut b, w, h, r);
    p.par_iter_mut().zip(a.par_iter().zip(b.par_iter())).for_each(|(v, (a, b))| *v = a * *v + b);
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
