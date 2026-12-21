//! CPU development: the same maths as `shaders/common.wgsl`, for full-resolution output and
//! tests. Keep the two in step.

use rayon::prelude::*;

use crate::{HIST_BINS, HIST_STRIDE, Image16, Tone};

/// Raw linear RGB (0..1) to display-encoded RGB (0..1).
pub fn develop_px(raw: [f32; 3], t: &Tone) -> [f32; 3] {
    let pre = develop_pre_levels(raw, t);
    let mut out = [0.0; 3];
    for c in 0..3 {
        let l = &t.levels;
        let v = ((pre[c] - l.black[c]) / (l.white[c] - l.black[c]).max(1e-4)).clamp(0.0, 1.0).powf(1.0 / l.gamma[c].max(1e-3));
        let v = ((v - t.black) / (t.white - t.black).max(1e-4)).clamp(0.0, 1.0);
        let v = t.channel_curves[c].eval(v.powf(1.0 / t.gamma.max(1e-3))).clamp(0.0, 1.0);
        out[c] = t.curve.eval(v).clamp(0.0, 1.0);
    }
    out
}

/// Display-encoded value after inversion/encoding and exposure, before any levels: what
/// the samplers measure.
pub fn develop_pre_levels(raw: [f32; 3], t: &Tone) -> [f32; 3] {
    let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    let mut out = [0.0; 3];
    for c in 0..3 {
        let mut v = if t.invert {
            let (base, raw) = if t.srgb_input { (lin(t.base[c]), lin(raw[c])) } else { (t.base[c], raw[c]) };
            let d = (base.max(1e-6) / raw.max(1e-6)).log2();
            d.max(0.0) / t.dmax.max(1e-3)
        } else if t.srgb_input {
            raw[c]
        } else {
            raw[c].max(0.0).powf(1.0 / 2.2)
        };
        v *= t.exposure.exp2();
        out[c] = v;
    }
    out
}

/// Develops the whole image to display-encoded 16-bit RGB (3 samples per pixel).
pub fn develop_rgb16(img: &Image16, t: &Tone) -> Vec<u16> {
    let mut out = Vec::new();
    develop_crop_rows_rgb16(img, [0, 0, img.width, img.height], 0, img.height as usize, t, &mut out);
    out
}

/// Develops rows `row_start..row_end` inside `crop_px = [x0, y0, x1, y1]` directly into `out`
/// (`3 * crop_w * (row_end - row_start)` samples), avoiding any full-page crop or develop copy.
pub fn develop_crop_rows_rgb16(
    img: &Image16,
    crop_px: [u32; 4],
    row_start: usize,
    row_end: usize,
    t: &Tone,
    out: &mut Vec<u16>,
) {
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    let r0 = row_start.min(ch);
    let r1 = row_end.min(ch);
    let rows = r1.saturating_sub(r0);
    out.resize(rows * cw * 3, 0);
    if rows == 0 || cw == 0 {
        return;
    }
    let t = Tone { srgb_input: img.srgb, ..*t };
    let stride = img.width as usize * 4;
    let x_off = cx0 as usize * 4;
    let y_base = cy0 as usize + r0;
    out.par_chunks_mut(cw * 3).enumerate().for_each(|(dy, dst_row)| {
        let src_row = &img.data[(y_base + dy) * stride + x_off..][..cw * 4];
        for (o, px) in dst_row.chunks_exact_mut(3).zip(src_row.chunks_exact(4)) {
            let raw = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
            let d = develop_px(raw, &t);
            o[0] = (d[0] * 65535.0 + 0.5) as u16;
            o[1] = (d[1] * 65535.0 + 0.5) as u16;
            o[2] = (d[2] * 65535.0 + 0.5) as u16;
        }
    });
}

/// Allocation-free prepass checking whether every developed pixel in `crop_px` rounds to an
/// exact 8-bit grayscale value (`R8 == G8 == B8`).
pub fn is_developed_crop_gray8(img: &Image16, crop_px: [u32; 4], t: &Tone) -> bool {
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return true;
    }
    let t = Tone { srgb_input: img.srgb, ..*t };
    let stride = img.width as usize * 4;
    let x_off = cx0 as usize * 4;
    (0..ch).into_par_iter().all(|dy| {
        let src_row = &img.data[(cy0 as usize + dy) * stride + x_off..][..cw * 4];
        src_row.chunks_exact(4).all(|px| {
            let raw = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
            let d = develop_px(raw, &t);
            let r = ((d[0] * 65535.0 + 0.5) as u32 + 128) / 257;
            let g = ((d[1] * 65535.0 + 0.5) as u32 + 128) / 257;
            let b = ((d[2] * 65535.0 + 0.5) as u32 + 128) / 257;
            r == g && g == b
        })
    })
}

/// Result of a single bounded prepass over a developed crop region at 8-bit precision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevelopedCropAnalysis {
    /// True if every developed pixel (and redaction) rounds to `R == G == B` in 8-bit.
    pub is_gray8: bool,
    /// Tightest `[x0, y0, x1, y1]` pixel bounding box (in crop-local coordinates) containing all
    /// non-white (`!(r == 255 && g == 255 && b == 255)`) pixels and redaction rectangles, or
    /// `None` if every pixel in the crop is exact white (`255`).
    pub non_white_bounds: Option<[u32; 4]>,
}

/// Allocation-free bounded prepass analyzing 8-bit gray exactness and exact-white outer margins
/// across `crop_px` (honoring `redactions` which are guaranteed non-white black boxes).
pub fn analyze_developed_crop_8bit(
    img: &Image16,
    crop_px: [u32; 4],
    t: &Tone,
    redactions: &[[f32; 4]],
    force_gray: bool,
) -> DevelopedCropAnalysis {
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return DevelopedCropAnalysis { is_gray8: true, non_white_bounds: None };
    }
    let t = Tone { srgb_input: img.srgb, ..*t };
    let stride = img.width as usize * 4;
    let x_off = cx0 as usize * 4;
    let (mut is_gray8, mut x0, mut y0, mut x1, mut y1) = (0..ch)
        .into_par_iter()
        .map(|dy| {
            let src_row = &img.data[(cy0 as usize + dy) * stride + x_off..][..cw * 4];
            let mut row_gray = true;
            let mut rx0 = usize::MAX;
            let mut rx1 = 0usize;
            for (dx, px) in src_row.chunks_exact(4).enumerate() {
                let raw = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
                let d = develop_px(raw, &t);
                let r = ((d[0] * 65535.0 + 0.5) as u32 + 128) / 257;
                let g = ((d[1] * 65535.0 + 0.5) as u32 + 128) / 257;
                let b = ((d[2] * 65535.0 + 0.5) as u32 + 128) / 257;
                if !force_gray && (r != g || g != b) {
                    row_gray = false;
                }
                if r != 255 || g != 255 || b != 255 {
                    if rx0 == usize::MAX {
                        rx0 = dx;
                    }
                    rx1 = dx + 1;
                }
            }
            if rx0 < rx1 {
                (row_gray, rx0, dy, rx1, dy + 1)
            } else {
                (row_gray, usize::MAX, usize::MAX, 0usize, 0usize)
            }
        })
        .reduce(
            || (true, usize::MAX, usize::MAX, 0usize, 0usize),
            |a, b| (a.0 && b.0, a.1.min(b.1), a.2.min(b.2), a.3.max(b.3), a.4.max(b.4)),
        );
    if force_gray {
        is_gray8 = true;
    }
    // Redaction boxes are burned as black (non-white) after development; ensure bounds include them.
    let (fw, fh) = (img.width as f32, img.height as f32);
    for &[rl, rt, rr, rb] in redactions {
        let bx0 = (rl * fw).floor().max(cx0 as f32) as usize;
        let by0 = (rt * fh).floor().max(cy0 as f32) as usize;
        let bx1 = (rr * fw).ceil().min(cx1 as f32) as usize;
        let by1 = (rb * fh).ceil().min(cy1 as f32) as usize;
        if bx1 > bx0 && by1 > by0 {
            x0 = x0.min(bx0 - cx0 as usize);
            y0 = y0.min(by0 - cy0 as usize);
            x1 = x1.max(bx1 - cx0 as usize);
            y1 = y1.max(by1 - cy0 as usize);
        }
    }
    let non_white_bounds = (x0 < x1 && y0 < y1).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32]);
    DevelopedCropAnalysis { is_gray8, non_white_bounds }
}

/// Samples up to 3 representative 8-row strips (24 rows total) from a developed crop region
/// for fast, bounded PNG filter and PDF predictor selection (never encodes a full page twice).
pub fn sample_developed_crop_u8_rows(
    img: &Image16,
    crop_px: [u32; 4],
    t: &Tone,
    gray: bool,
) -> (Vec<u8>, u32) {
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return (Vec::new(), 0);
    }
    let t = Tone { srgb_input: img.srgb, ..*t };
    let stride = img.width as usize * 4;
    let x_off = cx0 as usize * 4;
    let strip_h = 8usize.min(ch);
    let starts: Vec<usize> = if ch <= strip_h * 3 {
        vec![0]
    } else {
        vec![
            (ch * 20 / 100).min(ch - strip_h),
            (ch * 50 / 100).min(ch - strip_h),
            (ch * 80 / 100).min(ch - strip_h),
        ]
    };
    let rows_total = if ch <= strip_h * 3 { ch } else { strip_h * starts.len() };
    let bpp = if gray { 1 } else { 3 };
    let mut out = Vec::with_capacity(rows_total * cw * bpp);
    let mut push_row = |dy: usize| {
        let src_row = &img.data[(cy0 as usize + dy) * stride + x_off..][..cw * 4];
        for px in src_row.chunks_exact(4) {
            let raw = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
            let d = develop_px(raw, &t);
            let r = (((d[0] * 65535.0 + 0.5) as u32 + 128) / 257) as u8;
            if gray {
                out.push(r);
            } else {
                let g = (((d[1] * 65535.0 + 0.5) as u32 + 128) / 257) as u8;
                let b = (((d[2] * 65535.0 + 0.5) as u32 + 128) / 257) as u8;
                out.push(r);
                out.push(g);
                out.push(b);
            }
        }
    };
    if ch <= strip_h * 3 {
        for dy in 0..ch {
            push_row(dy);
        }
    } else {
        for s in starts {
            for dy in s..s + strip_h {
                push_row(dy);
            }
        }
    }
    (out, rows_total as u32)
}

/// Allocation-free prepass checking whether every developed pixel in `crop_px` is exact 16-bit gray.
pub fn is_developed_crop_gray16(img: &Image16, crop_px: [u32; 4], t: &Tone) -> bool {
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return true;
    }
    let t = Tone { srgb_input: img.srgb, ..*t };
    let stride = img.width as usize * 4;
    let x_off = cx0 as usize * 4;
    (0..ch).into_par_iter().all(|dy| {
        let src_row = &img.data[(cy0 as usize + dy) * stride + x_off..][..cw * 4];
        src_row.chunks_exact(4).all(|px| {
            let raw = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
            let d = develop_px(raw, &t);
            let r = (d[0] * 65535.0 + 0.5) as u16;
            let g = (d[1] * 65535.0 + 0.5) as u16;
            let b = (d[2] * 65535.0 + 0.5) as u16;
            r == g && g == b
        })
    })
}

/// Developed histogram, 3 × 256 bins (R, G, B), sampling every `HIST_STRIDE`th pixel in x and y
/// like the GPU pass.
pub fn histogram(img: &Image16, t: &Tone) -> Vec<u32> {
    let t = &Tone { srgb_input: img.srgb, ..*t };
    let s = HIST_STRIDE as usize;
    let w = img.width as usize;
    (0..img.height as usize)
        .into_par_iter()
        .step_by(s)
        .fold(
            || vec![0u32; HIST_BINS * 3],
            |mut bins, y| {
                for x in (0..w).step_by(s) {
                    let i = (y * w + x) * 4;
                    let raw = [img.data[i] as f32 / 65535.0, img.data[i + 1] as f32 / 65535.0, img.data[i + 2] as f32 / 65535.0];
                    let d = develop_px(raw, t);
                    for c in 0..3 {
                        bins[c * HIST_BINS + ((d[c] * 255.0 + 0.5) as usize).min(255)] += 1;
                    }
                }
                bins
            },
        )
        .reduce(|| vec![0u32; HIST_BINS * 3], |mut a, b| {
            a.iter_mut().zip(b).for_each(|(x, y)| *x += y);
            a
        })
}
