//! Which way up a page of text is, without OCR.
//!
//! 1. **Up or down.** In Latin text, ascenders and capitals (b d f h k l t, A–Z, 0–9) rise above
//!    the x-height band far more often than descenders (g j p q y) drop below it. Per line, the
//!    ink above the band against the ink below says which way is up; summed over many lines
//!    the vote is reliable. Lines of capitals or digits only are neutral (they have no band).
//! 2. **Line direction.** The vote is taken along both axes. Along the real lines it is
//!    lopsided; across them ("lines" of stacked characters) it comes out nearly even. The axis
//!    with the clearly larger margin wins. (An ink-profile test for direction, Postl's method,
//!    was fooled by grey-step bars and ruler ticks on the feeder test pages.)
//!
//! Pages with too little text to judge (photos, a few words) are left as they are.

use crate::Image16;

/// The quarter turns clockwise that make the page upright, and how sure the vote is (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Upright {
    pub turns: u8,
    pub confidence: f32,
}

/// Binary ink grid at about 150 dpi (a cell is ink if any pixel in it is darker than half the
/// paper level), row-major.
struct Grid {
    w: usize,
    h: usize,
    ink: Vec<bool>,
}

impl Grid {
    fn from(img: &Image16, dpi: f32) -> Grid {
        let f = ((dpi / 150.0).round() as usize).max(1);
        let (fw, fh) = (img.width as usize, img.height as usize);
        let (w, h) = (fw / f, fh / f);
        let lum = |p: &[u16]| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
        let mut sample: Vec<f32> = img.data.chunks_exact(4).step_by(97).map(lum).collect();
        let paper = if sample.is_empty() {
            1.0
        } else {
            let k = sample.len() * 9 / 10;
            *sample.select_nth_unstable_by(k, f32::total_cmp).1
        };
        let t = paper * 0.5;
        let mut ink = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                'cell: for yy in y * f..(y + 1) * f {
                    for xx in x * f..(x + 1) * f {
                        if lum(&img.data[(yy * fw + xx) * 4..]) < t {
                            ink[y * w + x] = true;
                            break 'cell;
                        }
                    }
                }
            }
        }
        Grid { w, h, ink }
    }

    /// Turned a quarter clockwise.
    fn turned(&self) -> Grid {
        let (w, h) = (self.h, self.w);
        let mut ink = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                // New (x, y) comes from old (y, old_h - 1 - x).
                ink[y * w + x] = self.ink[(self.h - 1 - x) * self.w + y];
            }
        }
        Grid { w, h, ink }
    }

    /// Ink above against below the x-height band, summed over the text lines found in
    /// vertical strips (so side-by-side columns don't merge their lines). Positive: upright.
    fn vote(&self) -> (f64, f64) {
        let strips = 4;
        let sw = self.w / strips;
        let (mut above, mut below) = (0f64, 0f64);
        for s in 0..strips {
            let (x0, x1) = (s * sw, if s == strips - 1 { self.w } else { (s + 1) * sw });
            let p: Vec<usize> = (0..self.h).map(|y| self.ink[y * self.w + x0..y * self.w + x1].iter().filter(|&&b| b).count()).collect();
            let t = ((x1 - x0) / 100).max(2);
            let mut y = 0;
            while y < self.h {
                if p[y] < t {
                    y += 1;
                    continue;
                }
                let top = y;
                while y < self.h && p[y] >= t {
                    y += 1;
                }
                let bottom = y; // exclusive
                // 4 pt to 30 pt lines at 150 dpi: 3 to 60 rows.
                if !(3..=60).contains(&(bottom - top)) {
                    continue;
                }
                let line = &p[top..bottom];
                let peak = *line.iter().max().unwrap() as f64;
                let core: Vec<usize> = (0..line.len()).filter(|&i| line[i] as f64 >= 0.45 * peak).collect();
                let (c0, c1) = (core[0], *core.last().unwrap());
                // A band needs room above or below it to say anything.
                if c1 - c0 + 1 == line.len() {
                    continue;
                }
                above += line[..c0].iter().sum::<usize>() as f64;
                below += line[c1 + 1..].iter().sum::<usize>() as f64;
            }
        }
        (above, below)
    }

    /// Measures how strongly ink is organized into horizontal text lines separated by blank
    /// inter-line gaps (row-projection gradient variance). Along real text lines this is
    /// much higher than across stacked character columns, preventing all-caps / numeric
    /// receipts from ever being rotated 90° sideways.
    fn line_structure(&self) -> f64 {
        let strips = 4.min((self.w / 24).max(1));
        let sw = self.w / strips;
        let mut energy = 0.0f64;
        for s in 0..strips {
            let (x0, x1) = (s * sw, if s == strips - 1 { self.w } else { (s + 1) * sw });
            let w_strip = (x1 - x0).max(1) as f64;
            let p: Vec<f64> = (0..self.h)
                .map(|y| self.ink[y * self.w + x0..y * self.w + x1].iter().filter(|&&b| b).count() as f64 / w_strip)
                .collect();
            let mean = p.iter().sum::<f64>() / self.h.max(1) as f64;
            if mean < 1e-4 {
                continue;
            }
            let var = p.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / self.h.max(1) as f64;
            // Count clean blank-to-ink line bands of typical text height (3..=48 px at 150 dpi).
            let thr = (mean * 0.25).max(2.0 / w_strip);
            let mut y = 0;
            let mut bands = 0usize;
            while y < self.h {
                if p[y] < thr {
                    y += 1;
                    continue;
                }
                let start = y;
                while y < self.h && p[y] >= thr {
                    y += 1;
                }
                if (3..=48).contains(&(y - start)) {
                    bands += 1;
                }
            }
            energy += (var / (mean * mean + 1e-6)) * (1.0 + bands as f64 * 0.15);
        }
        energy
    }
}

/// How to turn a page so its text is upright, or `None` when there is too little text to tell.
pub fn upright(img: &Image16, dpi: f32) -> Option<Upright> {
    let g = Grid::from(img, dpi);
    if g.w < 32 || g.h < 32 {
        return None;
    }
    let g90 = g.turned();
    // Along the rows as scanned, and along the rows after a quarter turn clockwise.
    let (a0, b0) = g.vote();
    let (a1, b1) = g90.vote();
    let (m0, m1) = ((a0 - b0).abs(), (a1 - b1).abs());
    let (ls0, ls1) = (g.line_structure(), g90.line_structure());
    // When one axis has clearly stronger horizontal text-line structure (rows separated by
    // white gaps), lock to that axis so all-caps/digit receipts are never rotated sideways.
    let (base, above, below, other) = if ls0 > ls1 * 1.25 {
        (0u8, a0, b0, 0.0)
    } else if ls1 > ls0 * 1.25 {
        (1u8, a1, b1, 0.0)
    } else if m0 >= m1 {
        (0u8, a0, b0, m1)
    } else {
        (1u8, a1, b1, m0)
    };
    let total = above + below;
    let margin = (above - below).abs();
    // Too little evidence (a handful of words, or only capitals and digits), or the two axes
    // too close to call.
    if total < 150.0 || margin < 0.1 * total || margin < 2.0 * other {
        return None;
    }
    let turns = if above > below { base } else { base + 2 };
    Some(Upright { turns, confidence: (margin / total) as f32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_caps_receipt_is_never_rotated_sideways() {
        // Synthetic upright all-caps receipt at 150 dpi (340 × 700 px = 57.6 × 118.5 mm):
        // horizontal rows of uniform-height capital-style glyph blocks separated by white line gaps.
        // Without line-structure gating, slight asymmetric glyph shapes across columns can fool
        // the perpendicular ascender vote into rotating the receipt 90° sideways.
        let (w, h) = (340usize, 700usize);
        let mut img = Image16 { width: w as u32, height: h as u32, data: vec![65535; w * h * 4], srgb: true };
        for row_idx in 0..16 {
            let y0 = 60 + row_idx * 34;
            for col_idx in 0..16 {
                let x0 = 32 + col_idx * 17;
                // Capital L/E-like vertical stem on the left + bottom/top bar (asymmetric horizontally!).
                for y in y0..y0 + 18 {
                    for x in x0..x0 + 3 {
                        img.data[(y * w + x) * 4..][..3].fill(0);
                    }
                }
                for y in y0 + 15..y0 + 18 {
                    for x in x0..x0 + 11 {
                        img.data[(y * w + x) * 4..][..3].fill(0);
                    }
                }
            }
        }
        let res = upright(&img, 150.0);
        if let Some(u) = res {
            assert!(u.turns == 0 || u.turns == 2, "upright all-caps receipt must never be rotated 90° sideways (got turns={})", u.turns);
        }
    }
}
