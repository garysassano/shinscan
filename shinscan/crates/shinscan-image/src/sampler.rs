//! Photoshop-style eyedroppers. Each one changes only [`Levels`] (part of the recipe), never
//! the image: the white sampler maps the picked colour to white (neutralising a paper tint),
//! the black sampler maps it to black, and the grey sampler makes it neutral without changing
//! its brightness. [`auto`] does what a user does with the white sampler on paper and the
//! black sampler on text.

use rayon::prelude::*;

use crate::{Levels, Pixels, Tone, develop_pre_levels};

/// The average pre-levels colour of a `(2r+1)²` area around image pixel (x, y) (Photoshop's
/// "5 by 5 average" for r = 2), so dust and grain don't decide the result.
pub fn pick<'a>(img: impl Into<Pixels<'a>>, tone: &Tone, x: u32, y: u32, r: u32) -> [f32; 3] {
    let img = img.into();
    let t = Tone { srgb_input: img.srgb, ..*tone };
    let (x0, x1) = (x.saturating_sub(r), (x + r).min(img.width - 1));
    let (y0, y1) = (y.saturating_sub(r), (y + r).min(img.height - 1));
    let mut sum = [0.0f32; 3];
    let mut n = 0.0;
    for yy in y0..=y1 {
        for xx in x0..=x1 {
            let [r, g, b, _] = img.at(xx as usize, yy as usize);
            let p = develop_pre_levels([r, g, b].map(|v| v as f32 / 65535.0), &t);
            (0..3).for_each(|c| sum[c] += p[c]);
            n += 1.0;
        }
    }
    sum.map(|v| v / n)
}

/// The picked colour becomes white; a too-dark pick (below the black point) is ignored.
pub fn set_white(l: &mut Levels, c: [f32; 3]) {
    for i in 0..3 {
        l.white[i] = c[i].max(l.black[i] + 0.02).min(1.0);
    }
    l.gamma = [1.0; 3];
}

/// The picked colour becomes black.
pub fn set_black(l: &mut Levels, c: [f32; 3]) {
    for i in 0..3 {
        l.black[i] = c[i].min(l.white[i] - 0.02).max(0.0);
    }
    l.gamma = [1.0; 3];
}

/// The picked colour becomes neutral grey at its own brightness: each channel gets the gamma
/// that brings it to the channels' luminance.
pub fn set_grey(l: &mut Levels, c: [f32; 3]) {
    let u: [f32; 3] = std::array::from_fn(|i| ((c[i] - l.black[i]) / (l.white[i] - l.black[i]).max(1e-4)).clamp(0.02, 0.98));
    let target = (0.2126 * u[0] + 0.7152 * u[1] + 0.0722 * u[2]).clamp(0.02, 0.98);
    // u^(1/g) = target  →  g = ln u / ln target
    l.gamma = u.map(|v| (v.ln() / target.ln()).clamp(0.2, 5.0));
}

/// Automatic white and black points: white = the paper colour (a high percentile per channel,
/// so its tint goes), black = the darkest ink's colour per channel (so it becomes neutral
/// black). `None` when the image has no clear paper and ink.
pub fn auto<'a>(img: impl Into<Pixels<'a>>, tone: &Tone) -> Option<Levels> {
    let img = img.into();
    let t = Tone { srgb_input: img.srgb, levels: Levels::default(), ..*tone };
    let s = 3;
    let w = img.width as usize;
    let px: Vec<[f32; 3]> = (0..img.height as usize)
        .into_par_iter()
        .step_by(s)
        .flat_map_iter(|y| {
            (0..w).step_by(s).map(move |x| {
                let [r, g, b, _] = img.at(x, y);
                develop_pre_levels([r, g, b].map(|v| v as f32 / 65535.0), &t)
            })
        })
        .collect();
    if px.len() < 100 {
        return None;
    }
    let pct = |mut v: Vec<f32>, p: f32| {
        let k = ((v.len() - 1) as f32 * p) as usize;
        *v.select_nth_unstable_by(k, |a, b| a.total_cmp(b)).1
    };
    // Paper: the 90th percentile per channel (documents are mostly paper).
    let white: [f32; 3] = std::array::from_fn(|c| pct(px.iter().map(|p| p[c]).collect(), 0.9));
    // Ink: the mean colour of the darkest 0.5% by luminance, per channel, so brownish or
    // bluish ink becomes neutral black, as with the black sampler on text.
    let lum = |p: &[f32; 3]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    let mut by_lum: Vec<&[f32; 3]> = px.iter().collect();
    let k = (px.len() / 200).max(1);
    by_lum.select_nth_unstable_by(k, |a, b| lum(a).total_cmp(&lum(b)));
    let dark = &by_lum[..k];
    let black: [f32; 3] = std::array::from_fn(|c| dark.iter().map(|p| p[c]).sum::<f32>() / k as f32);
    if lum(&white) - lum(&black) < 0.25 {
        return None;
    }
    // Paper texture just below the paper level clips to white too.
    Some(Levels { black, white: std::array::from_fn(|c| (white[c] * 0.98).max(black[c] + 0.05)), gamma: [1.0; 3] })
}
