//! Open book spread detection, left/right splitting, spine-shadow leveling, and gentle curve dewarp.
//!
//! Designed strictly for two-page open book spreads laid face-down on a flatbed glass:
//! - Detects a continuous dark vertical gutter trough near the horizontal center (`0.40..0.60`)
//!   flanked by real ink content on both halves.
//! - Rejects regular landscape charts, tables, and single-page documents that lack a continuous
//!   vertical spine shadow (do-no-harm guarantee).
//! - Splits into independent left and right pages, smoothly lifts spine shadow near the binding
//!   edge without blowing out ink contrast, and gently flattens vertical baseline curl near the spine.

use rayon::prelude::*;

use crate::wide::to_u16;
use crate::{Image16, Pixels};

/// Detected open two-page book spread geometry in full-resolution pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BookSpread {
    /// X coordinate (in full-resolution pixels) of the center binding gutter.
    pub gutter_x: u32,
    /// Approximate half-width (in pixels) of the dark spine shadow band on each side of `gutter_x`.
    pub shadow_half_width: u32,
    /// Measured shadow depth (`paper_lum - gutter_lum`, in `0.0..=1.0`).
    pub shadow_depth: f32,
    /// Estimated paper luminance (`0.0..=1.0`) outside the gutter.
    pub paper_lum: f32,
}

/// Detects whether `img` is a two-page open book spread with a dark vertical center gutter.
/// Returns `None` on portrait pages, small scans, blank pages, or flat landscape pages without a
/// continuous spine shadow.
pub fn detect_book_spread<'a>(img: impl Into<Pixels<'a>>, dpi: f32) -> Option<BookSpread> {
    let img = img.into();
    let (w, h) = (img.width as usize, img.height as usize);
    if w < 160 || h < 100 {
        return None;
    }
    // Open book spreads are distinctly landscape (two pages side-by-side).
    let aspect = w as f32 / h as f32;
    if aspect < 1.22 {
        return None;
    }

    // Downsample horizontally/vertically for fast, noise-resistant profile estimation.
    let sx = (w / 400).max(1);
    let sy = (h / 300).max(1);
    let rw = w / sx;
    let rh = h / sy;
    if rw < 64 || rh < 40 {
        return None;
    }

    let y_lo = rh / 10;
    let y_hi = rh - rh / 10;
    let band_h = (y_hi - y_lo).max(1);

    // Build reduced luminance grid.
    let mut lum = vec![0.0f32; rw * rh];
    let mut row_buf = Vec::new();
    for ry in 0..rh {
        let row = img.row(ry * sy, 0, w, &mut row_buf);
        let dst = &mut lum[ry * rw..(ry + 1) * rw];
        for rx in 0..rw {
            let px = &row[rx * sx * 4..][..3];
            dst[rx] = (0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32) / 65535.0;
        }
    }

    // For each column in the interior band (ignoring top/bottom 10% margins), compute:
    // - 75th-percentile luminance (tracks paper illumination while ignoring thin dark text lines!)
    // - ink fraction (pixels distinctly darker than local paper).
    let mut col_paper = vec![0.0f32; rw];
    let mut scratch = Vec::with_capacity(band_h);
    for rx in 0..rw {
        scratch.clear();
        for ry in y_lo..y_hi {
            scratch.push(lum[ry * rw + rx]);
        }
        scratch.sort_by(f32::total_cmp);
        col_paper[rx] = scratch[(scratch.len() * 3) / 4];
    }

    // Estimate overall page paper luminance from the left and right outer page interiors.
    let side_paper = |x0: usize, x1: usize| -> f32 {
        let mut s: Vec<f32> = col_paper[x0..x1].to_vec();
        s.sort_by(f32::total_cmp);
        s[s.len() / 2]
    };
    let left_paper = side_paper(rw / 8, (rw * 38) / 100);
    let right_paper = side_paper((rw * 62) / 100, (rw * 7) / 8);
    let paper_lum = 0.5 * (left_paper + right_paper);
    if paper_lum < 0.45 || (left_paper - right_paper).abs() > 0.25 {
        return None;
    }

    // Verify both left and right halves carry real ink/content (so a blank half or single page shifted
    // on a dark lid is not mistaken for a book spread).
    let ink_thresh = paper_lum - 0.14;
    let has_ink = |x0: usize, x1: usize| -> bool {
        let mut dark = 0usize;
        let mut total = 0usize;
        for ry in y_lo..y_hi {
            for rx in x0..x1 {
                total += 1;
                if lum[ry * rw + rx] < ink_thresh {
                    dark += 1;
                }
            }
        }
        dark * 1000 >= total * 4 // at least 0.4% ink pixels on each page half
    };
    if !has_ink(rw / 12, (rw * 42) / 100) || !has_ink((rw * 58) / 100, (rw * 11) / 12) {
        return None;
    }

    // Search center region [0.40..0.60] for the deepest paper-luminance trough.
    let c_lo = (rw * 40) / 100;
    let c_hi = (rw * 60) / 100;
    let (best_rx, min_lum) = (c_lo..c_hi)
        .map(|rx| (rx, col_paper[rx]))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;

    let shadow_depth = paper_lum - min_lum;
    // Must be a clear spine shadow drop (at least 0.10 below paper luminance).
    if shadow_depth < 0.10 {
        return None;
    }

    // Consistency along height: at least 65% of vertical rows at `best_rx` must be significantly
    // darker than `paper_lum - shadow_depth * 0.45` (rejects discontinuous table borders or text columns!).
    let row_dark_thresh = paper_lum - shadow_depth * 0.45;
    let consistent_rows = (y_lo..y_hi)
        .filter(|&ry| {
            let x0 = best_rx.saturating_sub(1);
            let x1 = (best_rx + 1).min(rw - 1);
            let m = (x0..=x1).map(|x| lum[ry * rw + x]).fold(1.0f32, f32::min);
            m < row_dark_thresh
        })
        .count();
    if consistent_rows * 100 < band_h * 65 {
        return None;
    }

    // Measure half-width of the shadow valley until paper luminance recovers within 3% of `paper_lum`.
    let recover = paper_lum - (shadow_depth * 0.18).max(0.025);
    let max_half = (rw * 14) / 100;
    let mut left_span = 1usize;
    while left_span < max_half && best_rx >= left_span && col_paper[best_rx - left_span] < recover {
        left_span += 1;
    }
    let mut right_span = 1usize;
    while right_span < max_half && best_rx + right_span < rw && col_paper[best_rx + right_span] < recover {
        right_span += 1;
    }
    // Reject overly broad dark bands (e.g. a dark photo occupying the whole middle of the page)
    // and ultra-thin 1-pixel rules (like a drawn vertical line in a landscape table!).
    let half_px = ((left_span.max(right_span) * sx) as u32).max(2);
    let min_spine_px = (dpi * 0.04).round().max(3.0) as u32; // >= ~1 mm wide shadow gradient
    if half_px < min_spine_px || (left_span + right_span) > (rw * 26) / 100 {
        return None;
    }

    // Also verify the valley has gradual shoulder darkening (not a razor-sharp 1-2 px black line).
    let shoulder_ok = {
        let off = (left_span.min(right_span) / 2).max(1);
        let l_sh = col_paper[best_rx.saturating_sub(off)];
        let r_sh = col_paper[(best_rx + off).min(rw - 1)];
        (paper_lum - l_sh) > 0.03 || (paper_lum - r_sh) > 0.03
    };
    if !shoulder_ok {
        return None;
    }

    Some(BookSpread {
        gutter_x: (best_rx * sx + sx / 2).clamp(1, w - 1) as u32,
        shadow_half_width: half_px,
        shadow_depth,
        paper_lum,
    })
}

/// Splits an open book spread at `spread.gutter_x` into `(left_page, right_page)`, smoothly
/// leveling the binding spine shadow and gently dewarping measurable baseline curl near the spine.
pub fn split_book_spread(img: &Image16, spread: &BookSpread, dpi: f32) -> (Image16, Image16) {
    let gx = spread.gutter_x.clamp(1, img.width.saturating_sub(1));
    let mut left = crop_x_range(img, 0, gx);
    let mut right = crop_x_range(img, gx, img.width);

    // Binding edge is on the RIGHT of `left`, and on the LEFT of `right`.
    level_spine_shadow(&mut left, true, spread.shadow_half_width, spread.paper_lum);
    level_spine_shadow(&mut right, false, spread.shadow_half_width, spread.paper_lum);

    dewarp_spine_curve(&mut left, true, spread.shadow_half_width, dpi);
    dewarp_spine_curve(&mut right, false, spread.shadow_half_width, dpi);

    (left, right)
}

fn crop_x_range(img: &Image16, x0: u32, x1: u32) -> Image16 {
    let (sw, nw, h) = (img.width as usize, (x1 - x0) as usize, img.height as usize);
    let mut data = vec![0u16; nw * h * 4];
    data.par_chunks_mut(nw * 4).enumerate().for_each(|(y, out)| {
        let src = &img.data[(y * sw + x0 as usize) * 4..(y * sw + x1 as usize) * 4];
        out.copy_from_slice(src);
    });
    Image16 { width: nw as u32, height: img.height, data, srgb: img.srgb }
}

/// Estimates per-column paper illumination near the binding edge and divides out the spine shadow
/// smoothly (clamped to `[1.0, 2.2]`) so binding paper matches the page's outer paper luminance.
fn level_spine_shadow(page: &mut Image16, spine_on_right: bool, shadow_half_w: u32, target_paper: f32) {
    let (w, h) = (page.width as usize, page.height as usize);
    if w < 16 || h < 16 {
        return;
    }
    let band = ((shadow_half_w as usize) * 2).clamp(4, w / 3);
    let y0 = h / 10;
    let y1 = h - h / 10;
    let step_y = ((y1 - y0) / 160).max(1);

    // Measure 80th-percentile luminance for each column in the binding band.
    let mut col_gain = vec![1.0f32; band];
    let mut scratch = Vec::with_capacity(180);
    for d in 0..band {
        let x = if spine_on_right { w - 1 - d } else { d };
        scratch.clear();
        let mut y = y0;
        while y < y1 {
            let i = (y * w + x) * 4;
            let lum = (0.2126 * page.data[i] as f32
                + 0.7152 * page.data[i + 1] as f32
                + 0.0722 * page.data[i + 2] as f32)
                / 65535.0;
            scratch.push(lum);
            y += step_y;
        }
        scratch.sort_by(f32::total_cmp);
        let p80 = scratch[(scratch.len() * 4) / 5].max(0.08);
        let fade = 1.0 - (d as f32 / band as f32).powi(2);
        let raw_gain = (target_paper / p80).clamp(1.0, 2.2);
        col_gain[d] = 1.0 + (raw_gain - 1.0) * fade;
    }

    // Light 5-tap box smooth on gain curve so no vertical banding appears.
    let mut smooth = col_gain.clone();
    for d in 0..band {
        let lo = d.saturating_sub(2);
        let hi = (d + 2).min(band - 1);
        let sum: f32 = col_gain[lo..=hi].iter().sum();
        smooth[d] = sum / (hi - lo + 1) as f32;
    }

    page.data.par_chunks_mut(w * 4).for_each(|row| {
        for (d, &g) in smooth.iter().enumerate() {
            if (g - 1.0).abs() < 1e-3 {
                continue;
            }
            let x = if spine_on_right { w - 1 - d } else { d };
            let px = &mut row[x * 4..x * 4 + 4];
            for ch in 0..3 {
                let v = px[ch] as f32 * g;
                px[ch] = to_u16(v);
            }
        }
    });
}

/// Measures gentle vertical curve (y-shift of ink rows near the spine relative to the flat outer
/// body of the page) and smoothly straightens it with bilinear vertical resampling when the measured
/// curl exceeds 1.5 px. Flat pages are left untouched.
fn dewarp_spine_curve(page: &mut Image16, spine_on_right: bool, shadow_half_w: u32, dpi: f32) {
    let (w, h) = (page.width as usize, page.height as usize);
    let band = ((shadow_half_w as usize) * 3).clamp(16, w / 3);
    if w < band * 2 + 16 || h < 40 {
        return;
    }

    // Estimate vertical ink centroid in the flat interior vs near the spine edge.
    let ink_y_centroid = |x0: usize, x1: usize| -> Option<f32> {
        let (mut sum_y, mut sum_w) = (0.0f64, 0.0f64);
        let y_lo = h / 12;
        let y_hi = h - h / 12;
        for y in y_lo..y_hi {
            let row = &page.data[y * w * 4..(y + 1) * w * 4];
            for x in x0..x1 {
                let p = &row[x * 4..x * 4 + 3];
                let lum = (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
                if lum < 0.65 {
                    let wt = (0.65 - lum) as f64;
                    sum_y += y as f64 * wt;
                    sum_w += wt;
                }
            }
        }
        (sum_w > 20.0).then_some((sum_y / sum_w) as f32)
    };

    let (flat_c, spine_c) = if spine_on_right {
        (ink_y_centroid(w / 4, w - band), ink_y_centroid(w - band / 2, w - 2))
    } else {
        (ink_y_centroid(band, (w * 3) / 4), ink_y_centroid(2, band / 2))
    };
    let (Some(flat_y), Some(spine_y)) = (flat_c, spine_c) else {
        return;
    };

    let max_shift = (dpi * 0.25).clamp(4.0, (h as f32) * 0.06);
    let delta = (spine_y - flat_y).clamp(-max_shift, max_shift);
    if delta.abs() < 1.5 {
        return; // Flat page: do no harm.
    }

    // Apply smooth squared falloff shift strictly within `band` pixels of the binding edge.
    let src = page.data.clone();
    page.data.par_chunks_mut(w * 4).enumerate().for_each(|(y, dst_row)| {
        for d in 0..band {
            let t = 1.0 - (d as f32 / band as f32);
            let dy = delta * t * t;
            let sy = (y as f32 + dy).clamp(0.0, (h - 1) as f32);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(h - 1);
            let frac = sy - y0 as f32;
            let x = if spine_on_right { w - 1 - d } else { d };
            let p0 = &src[(y0 * w + x) * 4..][..4];
            let p1 = &src[(y1 * w + x) * 4..][..4];
            let dst = &mut dst_row[x * 4..x * 4 + 4];
            for ch in 0..4 {
                dst[ch] = to_u16(p0[ch] as f32 * (1.0 - frac) + p1[ch] as f32 * frac);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_open_book(w: u32, h: u32, gutter_x: u32, curl_px: f32) -> Image16 {
        let mut data = vec![60_000u16; (w * h * 4) as usize];
        let paper = 60_000.0f32;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let dx = (x as f32 - gutter_x as f32).abs();
                // Realistic cosine gutter shadow across ~36 px around spine
                let shadow = if dx < 36.0 {
                    let t = 1.0 - dx / 36.0;
                    1.0 - 0.50 * t * t
                } else {
                    1.0
                };
                // Text lines on left and right halves, curving down near the spine by `curl_px`
                let curve = if dx < 60.0 {
                    let t = 1.0 - dx / 60.0;
                    curl_px * t * t
                } else {
                    0.0
                };
                let on_page_x = (x > 30 && x < gutter_x as usize - 10) || (x > gutter_x as usize + 10 && x < w as usize - 30);
                let shifted_y = y as f32 - curve;
                let on_line = on_page_x && shifted_y > 40.0 && shifted_y < (h as f32 - 40.0) && ((shifted_y as i32).rem_euclid(24) < 5);
                let lum = if on_line { 6_000.0 } else { paper * shadow };
                let u = to_u16(lum);
                let i = (y * w as usize + x) * 4;
                data[i..i + 4].copy_from_slice(&[u, u, u, u16::MAX]);
            }
        }
        Image16 { width: w, height: h, data, srgb: true }
    }

    #[test]
    fn detects_splits_levels_shadow_and_dewarps_open_book_spread() {
        let spread_img = synthetic_open_book(640, 420, 322, 10.0);
        let spread = detect_book_spread(&spread_img, 150.0).expect("open book spread must be detected");
        assert!(spread.gutter_x.abs_diff(322) <= 4, "gutter_x={} expected ~322", spread.gutter_x);
        assert!(spread.shadow_depth > 0.25);

        let (left, right) = split_book_spread(&spread_img, &spread, 150.0);
        assert_eq!(left.width + right.width, spread_img.width);
        assert_eq!(left.height, spread_img.height);
        assert_eq!(right.height, spread_img.height);

        // Verify spine shadow near the binding edge of `right` (x=3) was lifted toward outer paper (~60,000).
        let before_gutter = spread_img.data[(15 * 640 + 325) * 4];
        let after_gutter = right.data[(15 * right.width as usize + 3) * 4];
        assert!(
            after_gutter > before_gutter + 10_000 && after_gutter > 48_000,
            "spine shadow should be lifted: before={before_gutter}, after={after_gutter}"
        );
    }

    #[test]
    fn do_no_harm_rejects_flat_landscape_table_and_portrait_page() {
        // Flat landscape document with a crisp 2-px vertical table divider at center (no shadow valley).
        let (w, h) = (640u32, 420u32);
        let mut data = vec![60_000u16; (w * h * 4) as usize];
        for y in 40..380 {
            for x in 319..=320 {
                let i = (y * w as usize + x) * 4;
                data[i..i + 3].fill(5_000);
            }
            if y % 28 < 4 {
                for x in 40..600 {
                    let i = (y * w as usize + x) * 4;
                    data[i..i + 3].fill(8_000);
                }
            }
        }
        let flat_table = Image16 { width: w, height: h, data, srgb: true };
        assert!(
            detect_book_spread(&flat_table, 150.0).is_none(),
            "flat landscape table with thin vertical rule must not trigger book spread split"
        );

        // Portrait single page must also return None.
        let portrait = Image16 { width: 400, height: 600, data: vec![60_000; 400 * 600 * 4], srgb: true };
        assert!(detect_book_spread(&portrait, 150.0).is_none());
    }
}
