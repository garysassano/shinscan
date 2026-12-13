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
    let t = &Tone { srgb_input: img.srgb, ..*t };
    let mut out = vec![0u16; img.width as usize * img.height as usize * 3];
    out.par_chunks_mut(3).zip(img.data.par_chunks(4)).for_each(|(o, px)| {
        let raw = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
        let d = develop_px(raw, t);
        for c in 0..3 {
            o[c] = (d[c] * 65535.0 + 0.5) as u16;
        }
    });
    out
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
