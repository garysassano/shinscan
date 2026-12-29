//! Infrared Dust & Scratch Removal (iSRD) for film scans carrying a 4th infrared channel.
//!
//! Film scanners with an infrared light pass deliver raw IR transmittance in [`Image16`]'s 4th
//! channel (`alpha`, reserved specifically for IR). Photographic dye clouds in C-41 and E-6 film
//! are transparent to infrared light, while physical dust specks and scratches block IR sharply.
//!
//! This module detects localized dark dips in the IR channel against a smooth local IR background,
//! builds a strictly localized defect mask, and heals RGB pixels ONLY inside the mask from nearby
//! clean neighbors — leaving authentic film grain outside defects 100% bit-for-bit untouched.

use rayon::prelude::*;

use crate::Image16;

/// Summary returned by [`heal_ir_dust`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IsrdReport {
    /// Raw IR defect pixels detected before dilation.
    pub defect_pixels: usize,
    /// Total pixels healed after optical-halo dilation.
    pub healed_pixels: usize,
}

/// Returns `true` when `img`'s 4th channel carries genuine infrared transmittance data rather
/// than opaque constant alpha (`65535`) or a binary transparency mask (`0` / `65535`).
pub fn has_ir_channel(img: &Image16) -> bool {
    let n = (img.width as usize).saturating_mul(img.height as usize);
    if n < 64 || img.data.len() < n * 4 {
        return false;
    }
    let step = (n / 4096).max(1);
    let mut mid_samples = 0usize;
    let mut i = 0usize;
    while i < n {
        let a = img.data[i * 4 + 3];
        if a > 1024 && a < 64_511 {
            mid_samples += 1;
        }
        i += step;
    }
    // Constant opaque alpha (all 65535) or binary alpha (only 0 and 65535) is NOT an IR channel.
    mid_samples >= 4
}

/// Heals physical dust specks and scratches in `img` using its 4th-channel infrared pass.
///
/// - `strength`: `0` = off (no-op), `1` = Gentle, `2` = Normal, `3` = Strong.
/// - Safe no-op when [`has_ir_channel`] is `false` or no localized IR dips exist.
/// - Pixels outside the IR defect mask are guaranteed bit-for-bit unchanged.
pub fn heal_ir_dust(img: &mut Image16, strength: u8) -> IsrdReport {
    if strength == 0 || !has_ir_channel(img) {
        return IsrdReport::default();
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let n = w * h;
    let ir: Vec<u16> = (0..n).map(|i| img.data[i * 4 + 3]).collect();

    // Smooth local IR background via separable 1D box filter (radius 10 px => 21×21 window).
    // Uses 2 passes to approximate a smooth Gaussian without full-image floating intermediates.
    let radius = 10usize;
    let bg = separable_box_u16(&ir, w, h, radius);

    // Threshold: dust/scratches cause a sharp drop below the smooth local IR transmittance.
    let (rel_drop, abs_drop, dilate_r) = match strength {
        1 => (0.14f32, 3500i32, 1usize),
        2 => (0.10f32, 2400i32, 1usize),
        _ => (0.07f32, 1600i32, 2usize),
    };

    let mut raw_mask = vec![0u8; n];
    raw_mask
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, mrow)| {
            let off = y * w;
            for x in 0..w {
                let i = off + x;
                let local = bg[i] as i32;
                let diff = local - ir[i] as i32;
                let thresh = ((local as f32 * rel_drop) as i32).max(abs_drop);
                if diff > thresh {
                    mrow[x] = 1;
                }
            }
        });

    let defect_pixels: usize = raw_mask.iter().map(|&m| m as usize).sum();
    if defect_pixels == 0 {
        return IsrdReport::default();
    }
    // Sanity guard: if >25% of the frame triggers, the 4th channel is likely not dust/scratches
    // (e.g. a soft alpha mask or silver B&W emulsion which blocks IR everywhere). Do no harm!
    if defect_pixels * 4 > n {
        return IsrdReport::default();
    }

    // Dilate defect mask slightly to capture soft optical diffraction halos around dust edges.
    let mask = dilate_mask(&raw_mask, w, h, dilate_r);
    let healed_pixels: usize = mask.iter().map(|&m| m as usize).sum();

    // Heal strictly masked pixels from nearest clean (unmasked) ring neighbors via inverse-distance
    // weighting; pixels with `mask[i] == 0` are untouched.
    let src = img.data.clone();
    let max_ring = (dilate_r + 6).min(12) as isize;
    img.data.par_chunks_mut(w * 4).enumerate().for_each(|(y, out_row)| {
        let off = y * w;
        for x in 0..w {
            if mask[off + x] == 0 {
                continue;
            }
            let (mut sr, mut sg, mut sb, mut sw) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
            for r in 1..=max_ring {
                let y0 = (y as isize - r).max(0) as usize;
                let y1 = (y as isize + r).min(h as isize - 1) as usize;
                let x0 = (x as isize - r).max(0) as usize;
                let x1 = (x as isize + r).min(w as isize - 1) as usize;
                let mut add_clean = |nx: usize, ny: usize| {
                    let ni = ny * w + nx;
                    if mask[ni] == 0 {
                        let d2 = ((nx as isize - x as isize).pow(2) + (ny as isize - y as isize).pow(2)) as f64;
                        let wt = 1.0 / d2.max(1.0);
                        let p = &src[ni * 4..ni * 4 + 3];
                        sr += p[0] as f64 * wt;
                        sg += p[1] as f64 * wt;
                        sb += p[2] as f64 * wt;
                        sw += wt;
                    }
                };
                for nx in x0..=x1 {
                    add_clean(nx, y0);
                    if y1 != y0 {
                        add_clean(nx, y1);
                    }
                }
                for ny in (y0 + 1)..y1 {
                    add_clean(x0, ny);
                    if x1 != x0 {
                        add_clean(x1, ny);
                    }
                }
                if sw > 0.0 && r >= 2 {
                    break;
                }
            }
            if sw > 0.0 {
                let dst = &mut out_row[x * 4..x * 4 + 4];
                dst[0] = (sr / sw).round().clamp(0.0, 65535.0) as u16;
                dst[1] = (sg / sw).round().clamp(0.0, 65535.0) as u16;
                dst[2] = (sb / sw).round().clamp(0.0, 65535.0) as u16;
            }
        }
    });

    IsrdReport { defect_pixels, healed_pixels }
}

fn separable_box_u16(src: &[u16], w: usize, h: usize, radius: usize) -> Vec<u16> {
    let mut tmp = vec![0u16; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let row = &src[y * w..(y + 1) * w];
        let mut sum = 0u64;
        let mut cnt = 0u64;
        for x in 0..=radius.min(w - 1) {
            sum += row[x] as u64;
            cnt += 1;
        }
        for x in 0..w {
            out[x] = (sum / cnt.max(1)) as u16;
            if x + radius + 1 < w {
                sum += row[x + radius + 1] as u64;
                cnt += 1;
            }
            if x >= radius {
                sum -= row[x - radius] as u64;
                cnt -= 1;
            }
        }
    });

    let mut dst = vec![0u16; w * h];
    let r = radius as isize;
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let y0 = (y as isize - r).max(0) as usize;
        let y1 = (y as isize + r).min(h as isize - 1) as usize;
        let cnt = (y1 - y0 + 1) as u64;
        for x in 0..w {
            let mut sum = 0u64;
            for yy in y0..=y1 {
                sum += tmp[yy * w + x] as u64;
            }
            out[x] = (sum / cnt) as u16;
        }
    });
    dst
}

fn dilate_mask(src: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    if radius == 0 {
        return src.to_vec();
    }
    let mut out = vec![0u8; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius).min(h - 1);
        for x in 0..w {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius).min(w - 1);
            'search: for ny in y0..=y1 {
                for nx in x0..=x1 {
                    if src[ny * w + nx] != 0 {
                        row[x] = 1;
                        break 'search;
                    }
                }
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heals_ir_dust_and_scratch_without_touching_clean_grain() {
        let (w, h) = (128u32, 128u32);
        let mut clean = Image16 { width: w, height: h, data: vec![0u16; (w * h * 4) as usize], srgb: false };
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                // Smooth warm film scene + fine film grain; uniform high IR transmittance (~54,000).
                let grain = ((x * 37 + y * 91) % 700) as u16;
                clean.data[i] = 30_000 + grain;
                clean.data[i + 1] = 22_000 + grain;
                clean.data[i + 2] = 16_000 + grain;
                clean.data[i + 3] = 54_000 + ((x + y) % 120) as u16;
            }
        }
        assert!(has_ir_channel(&clean));

        // Do-no-harm on clean film with IR channel and grain: 0 defects, bit-for-bit identical!
        let mut clean_copy = clean.clone();
        let report_clean = heal_ir_dust(&mut clean_copy, 2);
        assert_eq!(report_clean.defect_pixels, 0);
        assert_eq!(clean_copy.data, clean.data, "clean film grain must remain bit-for-bit untouched");

        // Positive test: inject a dark dust blotch + thin diagonal scratch visible in both RGB and IR.
        let mut dusty = clean.clone();
        for d in 0..24usize {
            let (x, y) = (40 + d, 50 + d);
            for dy in 0..2 {
                let i = ((y + dy) * w as usize + x) * 4;
                dusty.data[i] = 2_000;
                dusty.data[i + 1] = 1_500;
                dusty.data[i + 2] = 1_000;
                dusty.data[i + 3] = 8_000; // blocked IR!
            }
        }
        let before_err: u64 = dusty.data.chunks_exact(4).zip(clean.data.chunks_exact(4))
            .map(|(a, b)| a[0].abs_diff(b[0]) as u64).sum();

        let report = heal_ir_dust(&mut dusty, 2);
        assert!(report.defect_pixels >= 40 && report.healed_pixels >= report.defect_pixels);
        let after_err: u64 = dusty.data.chunks_exact(4).zip(clean.data.chunks_exact(4))
            .map(|(a, b)| a[0].abs_diff(b[0]) as u64).sum();
        assert!(after_err * 8 < before_err, "iSRD should reduce defect error >85%: {before_err} -> {after_err}");

        // Far-away clean grain pixel (10, 10) must be bit-for-bit identical!
        assert_eq!(&dusty.data[(10 * w as usize + 10) * 4..][..3], &clean.data[(10 * w as usize + 10) * 4..][..3]);
    }

    #[test]
    fn standard_opaque_rgba16_is_never_treated_as_ir_channel() {
        let mut img = crate::synthetic_negative(64, 64);
        assert!(!has_ir_channel(&img));
        let before = img.data.clone();
        let rep = heal_ir_dust(&mut img, 3);
        assert_eq!(rep.defect_pixels, 0);
        assert_eq!(img.data, before);
    }
}
