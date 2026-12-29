//! CPU development: the same maths as `shaders/common.wgsl`, for full-resolution output and
//! tests. Keep the two in step.

use std::sync::{Arc, Mutex};

use rayon::prelude::*;

use crate::{HIST_BINS, HIST_STRIDE, Pixels, SYNTH_BASE, SYNTH_DMAX, Tone};

/// Built-in film inversion and color-base starting profiles for flatbed & film scanners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilmProfile {
    /// C-41 color negative film (calibrated orange mask removal + 5.0-stop density span).
    ColorNegativeC41,
    /// E-6 positive color slide / transparency film (non-inverted positive).
    SlideE6,
    /// Silver-halide black-and-white negative film (neutral base, no orange mask).
    BwNegative,
}

impl FilmProfile {
    pub const ALL: [Self; 3] = [Self::ColorNegativeC41, Self::SlideE6, Self::BwNegative];

    pub fn label(self) -> &'static str {
        match self {
            Self::ColorNegativeC41 => "C-41 Negative",
            Self::SlideE6 => "E-6 Slide",
            Self::BwNegative => "B&W Negative",
        }
    }

    pub fn apply(self, tone: &mut Tone) {
        match self {
            Self::ColorNegativeC41 => {
                tone.invert = true;
                tone.base = SYNTH_BASE;
                tone.dmax = SYNTH_DMAX;
            }
            Self::SlideE6 => {
                tone.invert = false;
                tone.base = [1.0, 1.0, 1.0];
                tone.dmax = 3.6;
            }
            Self::BwNegative => {
                tone.invert = true;
                tone.base = [0.88, 0.88, 0.88];
                tone.dmax = 4.2;
            }
        }
    }

    /// Returns the matching preset when `tone` matches one of the built-in film profiles.
    pub fn match_tone(tone: &Tone) -> Option<Self> {
        let close = |a: [f32; 3], b: [f32; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 0.02);
        if !tone.invert {
            Some(Self::SlideE6)
        } else if close(tone.base, [0.88, 0.88, 0.88]) && (tone.dmax - 4.2).abs() < 0.15 {
            Some(Self::BwNegative)
        } else if close(tone.base, SYNTH_BASE) && (tone.dmax - SYNTH_DMAX).abs() < 0.15 {
            Some(Self::ColorNegativeC41)
        } else {
            None
        }
    }
}

/// What [`develop_px`] makes of every possible sample. It treats each channel by itself, so
/// looking a sample up gives exactly the same value as working it out, only much sooner.
struct Developed {
    /// Red, green and blue, as 16-bit samples.
    wide: [Vec<u16>; 3],
    /// The same as histogram bins.
    bins: [Vec<u8>; 3],
    /// Every sample stays as it is.
    unchanged: bool,
}

impl Developed {
    /// The table for an image. The last few are kept, since a page is developed in many bands.
    fn of(img: Pixels, t: &Tone) -> Arc<Self> {
        static KEPT: Mutex<Vec<(Tone, Arc<Developed>)>> = Mutex::new(Vec::new());
        const KEEP: usize = 4;
        let t = Tone { srgb_input: img.srgb, ..*t };
        let kept = || KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, table)) = kept().iter().find(|(tone, _)| *tone == t) {
            return table.clone();
        }
        let table = Arc::new(Self::new(&t));
        let mut kept = kept();
        kept.insert(0, (t, table.clone()));
        kept.truncate(KEEP);
        table
    }

    fn new(t: &Tone) -> Self {
        let mut all = vec![[0.0f32; 3]; 1 << 16];
        all.par_iter_mut().with_min_len(1 << 11).enumerate().for_each(|(v, out)| *out = develop_px([v as f32 / 65535.0; 3], t));
        let wide = [0, 1, 2].map(|c| all.iter().map(|d| (d[c] * 65535.0 + 0.5) as u16).collect::<Vec<_>>());
        let bins = [0, 1, 2].map(|c| all.iter().map(|d| ((d[c] * 255.0 + 0.5) as usize).min(255) as u8).collect());
        let unchanged = wide.iter().all(|w| w.iter().enumerate().all(|(v, &out)| v == out as usize));
        Self { wide, bins, unchanged }
    }

    #[inline(always)]
    fn px(&self, px: &[u16]) -> [u16; 3] {
        [self.wide[0][px[0] as usize], self.wide[1][px[1] as usize], self.wide[2][px[2] as usize]]
    }

    /// [`Self::px`] rounded to 8 bits.
    #[inline(always)]
    fn px8(&self, px: &[u16]) -> [u32; 3] {
        self.px(px).map(|v| (v as u32 + 128) / 257)
    }
}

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
pub fn develop_rgb16<'a>(img: impl Into<Pixels<'a>>, t: &Tone) -> Vec<u16> {
    let img = img.into();
    let mut out = Vec::new();
    develop_crop_rows_rgb16(img, [0, 0, img.width, img.height], 0, img.height as usize, t, &mut out);
    out
}

/// Develops rows `row_start..row_end` inside `crop_px = [x0, y0, x1, y1]` directly into `out`
/// (`3 * crop_w * (row_end - row_start)` samples), avoiding any full-page crop or develop copy.
pub fn develop_crop_rows_rgb16<'a>(
    img: impl Into<Pixels<'a>>,
    crop_px: [u32; 4],
    row_start: usize,
    row_end: usize,
    t: &Tone,
    out: &mut Vec<u16>,
) {
    let img = img.into();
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
    let table = Developed::of(img, t);
    let y_base = cy0 as usize + r0;
    out.par_chunks_mut(cw * 3).with_min_len(4).enumerate().for_each_init(Vec::new, |room, (dy, dst_row)| {
        let src_row = img.row(y_base + dy, cx0 as usize, cx1 as usize, room);
        let pixels = dst_row.as_chunks_mut::<3>().0.iter_mut().zip(src_row.as_chunks::<4>().0);
        if table.unchanged {
            pixels.for_each(|(o, px)| *o = [px[0], px[1], px[2]]);
        } else {
            pixels.for_each(|(o, px)| *o = table.px(px));
        }
    });
}

/// Allocation-free prepass checking whether every developed pixel in `crop_px` rounds to an
/// exact 8-bit grayscale value (`R8 == G8 == B8`).
pub fn is_developed_crop_gray8<'a>(img: impl Into<Pixels<'a>>, crop_px: [u32; 4], t: &Tone) -> bool {
    let img = img.into();
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return true;
    }
    let table = Developed::of(img, t);
    (0..ch).into_par_iter().map_init(Vec::new, |room, dy| {
        let src_row = img.row(cy0 as usize + dy, cx0 as usize, cx1 as usize, room);
        src_row.chunks_exact(4).all(|px| {
            let [r, g, b] = table.px8(px);
            r == g && g == b
        })
    }).all(|gray| gray)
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
pub fn analyze_developed_crop_8bit<'a>(
    img: impl Into<Pixels<'a>>,
    crop_px: [u32; 4],
    t: &Tone,
    redactions: &[[f32; 4]],
    force_gray: bool,
) -> DevelopedCropAnalysis {
    let img = img.into();
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return DevelopedCropAnalysis { is_gray8: true, non_white_bounds: None };
    }
    let table = Developed::of(img, t);
    let (mut is_gray8, mut x0, mut y0, mut x1, mut y1) = (0..ch)
        .into_par_iter()
        .map_init(Vec::new, |room, dy| {
            let src_row = img.row(cy0 as usize + dy, cx0 as usize, cx1 as usize, room);
            let mut row_gray = true;
            let mut rx0 = usize::MAX;
            let mut rx1 = 0usize;
            for (dx, px) in src_row.chunks_exact(4).enumerate() {
                let [r, g, b] = table.px8(px);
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

/// Allocation-free prepass checking whether every developed pixel in `crop_px` is exact 16-bit gray.
pub fn is_developed_crop_gray16<'a>(img: impl Into<Pixels<'a>>, crop_px: [u32; 4], t: &Tone) -> bool {
    let img = img.into();
    let [cx0, cy0, cx1, cy1] = crop_px;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    if cw == 0 || ch == 0 {
        return true;
    }
    let table = Developed::of(img, t);
    (0..ch).into_par_iter().map_init(Vec::new, |room, dy| {
        let src_row = img.row(cy0 as usize + dy, cx0 as usize, cx1 as usize, room);
        src_row.chunks_exact(4).all(|px| {
            let [r, g, b] = table.px(px);
            r == g && g == b
        })
    }).all(|gray| gray)
}

/// Developed histogram, 3 × 256 bins (R, G, B), sampling every `HIST_STRIDE`th pixel in x and y
/// like the GPU pass.
pub fn histogram<'a>(img: impl Into<Pixels<'a>>, t: &Tone) -> Vec<u32> {
    let img = img.into();
    let table = Developed::of(img, t);
    let s = HIST_STRIDE as usize;
    let w = img.width as usize;
    (0..img.height as usize)
        .into_par_iter()
        .step_by(s)
        .fold(
            || vec![0u32; HIST_BINS * 3],
            |mut bins, y| {
                for x in (0..w).step_by(s) {
                    let p = img.at(x, y);
                    for c in 0..3 {
                        bins[c * HIST_BINS + table.bins[c][p[c] as usize] as usize] += 1;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Image16;
    use crate::{Curve, Levels};

    /// Every possible sample, under tones that use every setting, comes out of the tables as
    /// it does when worked out.
    #[test]
    fn looking_up_equals_working_out() {
        let plain = Tone { invert: false, ..Tone::default() };
        let bent = Curve::new(&[[0.0, 0.05], [0.3, 0.2], [0.8, 0.9], [1.0, 0.97]]);
        let tones = [
            plain,
            Tone::default(),
            Tone { exposure: 0.3, gamma: 1.3, black: 0.04, white: 0.93, curve: bent, ..plain },
            Tone { levels: Levels { black: [0.1, 0.0, 0.02], white: [0.8, 1.0, 0.9], gamma: [1.2, 0.7, 1.0] }, ..plain },
            Tone { channel_curves: [bent, Curve::default(), bent], exposure: -0.7, ..Tone::default() },
        ];
        for srgb in [true, false] {
            let data: Vec<u16> = (0..=u16::MAX).flat_map(|v| [v, v.wrapping_mul(31), v ^ 0x5A5A, u16::MAX]).collect();
            let img = Image16 { width: 256, height: 256, data, srgb };
            for tone in &tones {
                let t = Tone { srgb_input: srgb, ..*tone };
                let direct: Vec<[f32; 3]> = img.data.chunks_exact(4).map(|p| develop_px([0, 1, 2].map(|c| p[c] as f32 / 65535.0), &t)).collect();
                let wide: Vec<u16> = direct.iter().flat_map(|d| d.map(|v| (v * 65535.0 + 0.5) as u16)).collect();
                assert!(develop_rgb16(&img, tone) == wide);
                let mut bins = vec![0u32; HIST_BINS * 3];
                let s = HIST_STRIDE as usize;
                for y in (0..256).step_by(s) {
                    for x in (0..256).step_by(s) {
                        for c in 0..3 {
                            bins[c * HIST_BINS + ((direct[y * 256 + x][c] * 255.0 + 0.5) as usize).min(255)] += 1;
                        }
                    }
                }
                assert!(histogram(&img, tone) == bins);
            }
        }
    }
}
