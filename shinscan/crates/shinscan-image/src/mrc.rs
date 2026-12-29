//! Mixed Raster Content (MRC) 3-layer decomposition for compact, razor-sharp color PDFs.
//!
//! Strictly operates on the **final developed, resampled, post-redacted** RGB16 image:
//! - **Mask layer** (full resolution, 1-bit): crisp high-contrast text & line-art foreground mask
//!   (`1` = foreground ink, `0` = background paper/shading), compressed losslessly via JBIG2/CCITT/Flate.
//! - **Foreground color layer** (downsampled 3×, RGB8): ink colors dilated across masked strokes so
//!   colored headings, stamps, and ink keep their true color while compressing tiny with JPEG.
//! - **Background layer** (downsampled 3×, RGB8): paper, shading, and photos with foreground strokes
//!   smoothly inpainted from neighboring background pixels so JPEG never suffers ringing halos around text.

use rayon::prelude::*;

use crate::resample::threshold_to_bw1_sauvola;

/// Post-redacted 3-layer MRC page ready for PDF XObject embedding.
pub struct MrcLayers {
    pub width: u32,
    pub height: u32,
    /// Full-resolution 1-bit foreground mask (`width × height`, MSB-first, `0` = paint foreground
    /// / `1` = show background in PDF `/ImageMask` polarity when `/Decode [1 0]` or inverted cleanly).
    /// Stored in ShinScan's standard `bw1` convention (`0 = black/foreground ink, 1 = white/background`).
    pub mask_bw1: Vec<u8>,
    pub layer_w: u32,
    pub layer_h: u32,
    /// Downsampled foreground color layer (`layer_w × layer_h`, 16-bit RGB for direct `Jpeg` streaming).
    pub fg_rgb16: Vec<u16>,
    /// Downsampled hole-inpainted background layer (`layer_w × layer_h`, 16-bit RGB).
    pub bg_rgb16: Vec<u16>,
    /// True if every foreground pixel is neutral grayscale (enables single-channel Gray foreground).
    pub fg_gray: bool,
    /// True if every background pixel is neutral grayscale.
    pub bg_gray: bool,
}

/// Decomposes a final post-redacted developed RGB16 raster into 3 MRC layers.
/// Returns `None` if the page is too small (`< 32 px` on a side) or has no meaningful separation
/// (all background or almost entirely foreground), in which case standard single-layer PDF wins.
pub fn decompose_mrc(rgb16: &[u16], width: u32, height: u32, dpi: f32, threshold: f32) -> Option<MrcLayers> {
    let (w, h) = (width as usize, height as usize);
    if w < 32 || h < 32 || rgb16.len() < w * h * 3 {
        return None;
    }

    // 1. Build crisp full-res 1-bit foreground ink mask via Sauvola adaptive thresholding.
    //    `0` = foreground ink, `1` = background.
    let mask_bw1 = threshold_to_bw1_sauvola(rgb16, width, height, dpi, threshold);
    let stride = w.div_ceil(8);

    // Quick coverage check: if <0.05% or >60% foreground, single-layer PDF is better/smaller.
    let fg_count: usize = (0..h)
        .into_par_iter()
        .map(|y| {
            let row = &mask_bw1[y * stride..(y + 1) * stride];
            let mut cnt = 0usize;
            for x in 0..w {
                if ((row[x >> 3] >> (7 - (x & 7))) & 1) == 0 {
                    cnt += 1;
                }
            }
            cnt
        })
        .sum();
    let total = w * h;
    if fg_count * 2000 < total || fg_count * 10 > total * 6 {
        return None;
    }

    // 2. Downsample factor (3× for >= 180 dpi, 2× for lower dpi) for smooth FG & BG layers.
    let scale = if dpi >= 180.0 { 3usize } else { 2usize };
    let lw = w.div_ceil(scale).max(1);
    let lh = h.div_ceil(scale).max(1);

    let mut fg_sum = vec![[0u64; 4]; lw * lh]; // [r, g, b, count]
    let mut bg_sum = vec![[0u64; 4]; lw * lh];

    fg_sum
        .par_chunks_mut(lw)
        .zip(bg_sum.par_chunks_mut(lw))
        .enumerate()
        .for_each(|(ly, (fg_row, bg_row))| {
            let y0 = ly * scale;
            let y1 = (y0 + scale).min(h);
            for y in y0..y1 {
                let mrow = &mask_bw1[y * stride..(y + 1) * stride];
                let prow = &rgb16[y * w * 3..(y + 1) * w * 3];
                for lx in 0..lw {
                    let x0 = lx * scale;
                    let x1 = (x0 + scale).min(w);
                    for x in x0..x1 {
                        let is_bg = ((mrow[x >> 3] >> (7 - (x & 7))) & 1) == 1;
                        let px = &prow[x * 3..x * 3 + 3];
                        let acc = if is_bg { &mut bg_row[lx] } else { &mut fg_row[lx] };
                        acc[0] += px[0] as u64;
                        acc[1] += px[1] as u64;
                        acc[2] += px[2] as u64;
                        acc[3] += 1;
                    }
                }
            }
        });

    let fg_rgb16 = fill_holes(lw, lh, &fg_sum, [0, 0, 0]);
    let bg_rgb16 = fill_holes(lw, lh, &bg_sum, [65_535, 65_535, 65_535]);

    let is_gray = |buf: &[u16]| {
        buf.chunks_exact(3).all(|p| {
            let r = (p[0] as u32 + 128) / 257;
            let g = (p[1] as u32 + 128) / 257;
            let b = (p[2] as u32 + 128) / 257;
            r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2
        })
    };
    let fg_gray = is_gray(&fg_rgb16);
    let bg_gray = is_gray(&bg_rgb16);

    Some(MrcLayers {
        width,
        height,
        mask_bw1,
        layer_w: lw as u32,
        layer_h: lh as u32,
        fg_rgb16,
        bg_rgb16,
        fg_gray,
        bg_gray,
    })
}

/// Fills missing (count == 0) cells in a downsampled MRC layer smoothly from valid neighbors
/// using multi-pass separable push-pull / neighbor dilation so JPEG sees smooth flat blocks.
fn fill_holes(w: usize, h: usize, sums: &[[u64; 4]], fallback: [u16; 3]) -> Vec<u16> {
    let n = w * h;
    let mut vals = vec![fallback; n];
    let mut valid = vec![false; n];
    for i in 0..n {
        let c = sums[i][3];
        if c > 0 {
            vals[i] = [
                (sums[i][0] / c) as u16,
                (sums[i][1] / c) as u16,
                (sums[i][2] / c) as u16,
            ];
            valid[i] = true;
        }
    }

    // Up to 8 dilation passes fill text strokes and dark redaction interiors cleanly from surround.
    let mut next_vals = vals.clone();
    let mut next_valid = valid.clone();
    for _ in 0..8 {
        let mut remaining = false;
        for y in 0..h {
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            for x in 0..w {
                let idx = y * w + x;
                if valid[idx] {
                    continue;
                }
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                let (mut sr, mut sg, mut sb, mut cnt) = (0u64, 0u64, 0u64, 0u64);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let ni = ny * w + nx;
                        if valid[ni] {
                            sr += vals[ni][0] as u64;
                            sg += vals[ni][1] as u64;
                            sb += vals[ni][2] as u64;
                            cnt += 1;
                        }
                    }
                }
                if cnt > 0 {
                    next_vals[idx] = [(sr / cnt) as u16, (sg / cnt) as u16, (sb / cnt) as u16];
                    next_valid[idx] = true;
                } else {
                    remaining = true;
                }
            }
        }
        vals.copy_from_slice(&next_vals);
        valid.copy_from_slice(&next_valid);
        if !remaining {
            break;
        }
    }

    // Fill any remaining isolated voids (e.g. far inside large empty areas) with nearest scanline valid cell.
    for y in 0..h {
        let mut last = None;
        for x in 0..w {
            let i = y * w + x;
            if valid[i] {
                last = Some(vals[i]);
            } else if let Some(v) = last {
                vals[i] = v;
                valid[i] = true;
            }
        }
        let mut last = None;
        for x in (0..w).rev() {
            let i = y * w + x;
            if valid[i] {
                last = Some(vals[i]);
            } else if let Some(v) = last {
                vals[i] = v;
                valid[i] = true;
            }
        }
    }

    let mut out = Vec::with_capacity(n * 3);
    for v in vals {
        out.extend_from_slice(&v);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resample::reapply_redactions_rgb16;

    #[test]
    fn mrc_redaction_leak_proof_produces_bit_identical_layers_under_redaction() {
        let (w, h) = (180u32, 120u32);
        let make_page = |secret_rgb: [u16; 3]| {
            let mut rgb = vec![62_000u16; (w * h * 3) as usize];
            // Normal visible colored text strokes outside redaction
            for y in 12..30 {
                for x in 15..160 {
                    if x % 6 < 2 {
                        rgb[(y * w as usize + x) * 3..][..3].copy_from_slice(&[8_000, 12_000, 48_000]);
                    }
                }
            }
            // Completely different secret content inside [0.25..0.75, 0.50..0.90]
            for y in 60..108 {
                for x in 45..135 {
                    rgb[(y * w as usize + x) * 3..][..3].copy_from_slice(&secret_rgb);
                }
            }
            reapply_redactions_rgb16(&mut rgb, w, h, None, &[[0.25, 0.50, 0.75, 0.90]]);
            rgb
        };

        let a = make_page([65_000, 0, 0]);
        let b = make_page([0, 65_000, 65_000]);
        let ma = decompose_mrc(&a, w, h, 300.0, 0.64).expect("MRC should decompose page A");
        let mb = decompose_mrc(&b, w, h, 300.0, 0.64).expect("MRC should decompose page B");
        assert_eq!(ma.mask_bw1, mb.mask_bw1, "MRC mask must not leak redacted content");
        assert_eq!(ma.fg_rgb16, mb.fg_rgb16, "MRC foreground must not leak redacted content");
        assert_eq!(ma.bg_rgb16, mb.bg_rgb16, "MRC background must not leak redacted content");
    }
}
