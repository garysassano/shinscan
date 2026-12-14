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

/// Directional ascender-vs-descender evidence accumulated over qualifying text lines.
#[derive(Clone, Copy, Debug, Default)]
struct Vote {
    above: f64,
    below: f64,
    lines_up: usize,
    lines_down: usize,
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
    fn vote(&self) -> Vote {
        // Keep strips at least ~220 px (~37 mm at 150 dpi) wide so narrow receipts aren't
        // sliced into 4-character fragments dominated by single glyphs like `777` or `***`.
        let strips = (self.w / 220).clamp(1, 4);
        let sw = self.w / strips;
        let mut out = Vote::default();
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
                let lh = bottom - top;
                // 5 pt to 30 pt lines at 150 dpi: 6 to 60 rows (shorter bands cannot separate
                // x-height from ascenders/descenders).
                if !(6..=60).contains(&lh) {
                    continue;
                }
                let line = &p[top..bottom];
                let peak = *line.iter().max().unwrap() as f64;
                let core: Vec<usize> = (0..lh).filter(|&i| line[i] as f64 >= 0.45 * peak).collect();
                let (c0, c1) = (core[0], *core.last().unwrap());
                let ch = c1 - c0 + 1;
                let (top_h, bot_h) = (c0, lh - 1 - c1);
                // Reject degenerate bands:
                // - thin horizontal bars / top-heavy glyphs like `777`, `TTT`, rules (`ch < 3` or `ch < lh/3`);
                // - all-caps / digit / logo bands with only a 1-row anti-alias or punctuation fringe
                //   (`ch > 0.8*lh` or `max(top_h, bot_h) < 2`).
                if ch < 3 || ch * 3 < lh || ch * 5 > lh * 4 || top_h.max(bot_h) < 2 {
                    continue;
                }
                let ab = line[..c0].iter().sum::<usize>() as f64;
                let be = line[c1 + 1..].iter().sum::<usize>() as f64;
                let sum = ab + be;
                if sum > 0.0 {
                    // Cap each band's pixel mass so a single logo or masked-PAN line (`****7714`)
                    // cannot outweigh several ordinary text lines.
                    let scale = (80.0 / sum).min(1.0);
                    out.above += ab * scale;
                    out.below += be * scale;
                }
                if ab > be * 1.25 {
                    out.lines_up += 1;
                } else if be > ab * 1.25 {
                    out.lines_down += 1;
                }
            }
        }
        out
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
    let v0 = g.vote();
    let v1 = g90.vote();
    let (m0, m1) = ((v0.above - v0.below).abs(), (v1.above - v1.below).abs());
    let (ls0, ls1) = (g.line_structure(), g90.line_structure());
    // When one axis has clearly stronger horizontal text-line structure (rows separated by
    // white gaps), lock to that axis so all-caps/digit receipts are never rotated sideways.
    let (base, v, other) = if ls0 > ls1 * 1.25 {
        (0u8, v0, 0.0)
    } else if ls1 > ls0 * 1.25 {
        (1u8, v1, 0.0)
    } else if m0 >= m1 {
        (0u8, v0, m1)
    } else {
        (1u8, v1, m0)
    };
    let total = v.above + v.below;
    let margin = (v.above - v.below).abs();
    let voted = v.lines_up + v.lines_down;
    let (lwin, llose) = (v.lines_up.max(v.lines_down), v.lines_up.min(v.lines_down));
    // Require clear pixel-level margin AND multi-line directional consensus so sparse all-caps
    // payment slips (with masked-PAN asterisks `****` or top-heavy digits `777`) are never
    // flipped upside down on weak or conflicting evidence.
    if total < 150.0
        || margin < 0.25 * total
        || margin < 2.0 * other
        || voted < 4
        || lwin - llose < 3
        || lwin < 3 * llose
        || (v.above > v.below) != (v.lines_up > v.lines_down)
    {
        return None;
    }
    let turns = if v.above > v.below { base } else { base + 2 };
    Some(Upright { turns, confidence: (margin / total) as f32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw_rect(img: &mut Image16, x0: usize, y0: usize, w: usize, h: usize) {
        let iw = img.width as usize;
        let ih = img.height as usize;
        for y in y0..y0.saturating_add(h).min(ih) {
            for x in x0..x0.saturating_add(w).min(iw) {
                img.data[(y * iw + x) * 4..][..3].fill(0);
            }
        }
    }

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
                draw_rect(&mut img, x0, y0, 3, 18);
                draw_rect(&mut img, x0, y0 + 15, 11, 3);
            }
        }
        let res = upright(&img, 150.0);
        if let Some(u) = res {
            assert_eq!(u.turns, 0, "upright all-caps receipt must never be rotated sideways or upside down (got turns={})", u.turns);
        }
    }

    #[test]
    fn payment_slip_with_masked_pan_and_top_heavy_digits_stays_upright() {
        // Do-no-harm regression: 57 × 115 mm POS payment slip at 150 dpi (336 × 680 px)
        // combining all-caps lines, top-heavy `777` digits, a masked card PAN line
        // (`PAN ***********7714` whose asterisks sit in the upper half of the line and mimic
        // an upside-down x-height band), and only two mixed-case lines.
        // Previously, the masked PAN + `777` + 1-row fringes outweighed the sparse mixed-case
        // lines and flipped the upright receipt 180° upside down.
        let (w, h) = (336usize, 680usize);
        let mut img = Image16 { width: w as u32, height: h as u32, data: vec![65535; w * h * 4], srgb: true };

        // 12 all-caps lines with occasional top-heavy `7`-like glyphs and baseline dots.
        for row_idx in 0..12 {
            let y0 = 70 + row_idx * 30;
            for col_idx in 0..18 {
                let x0 = 28 + col_idx * 15;
                if row_idx % 3 == 0 && col_idx >= 12 {
                    // Top-heavy `7`: thick top bar + thin stem.
                    draw_rect(&mut img, x0, y0, 10, 3);
                    draw_rect(&mut img, x0 + 6, y0 + 3, 2, 11);
                } else {
                    // Uniform-height uppercase block with slight bottom baseline dot.
                    draw_rect(&mut img, x0, y0, 2, 14);
                    draw_rect(&mut img, x0 + 7, y0, 2, 14);
                    draw_rect(&mut img, x0, y0, 9, 2);
                    draw_rect(&mut img, x0, y0 + 12, 9, 2);
                    if col_idx % 5 == 0 {
                        draw_rect(&mut img, x0 + 11, y0 + 13, 2, 2); // period at baseline
                    }
                }
            }
        }
        // Masked PAN line (`PAN ***********7714`): heavy asterisks in upper half of line!
        let pan_y = 450;
        for col_idx in 0..3 {
            let x0 = 28 + col_idx * 15;
            draw_rect(&mut img, x0, pan_y, 9, 14);
        }
        for col_idx in 5..16 {
            let x0 = 28 + col_idx * 15;
            draw_rect(&mut img, x0, pan_y, 10, 6); // upper-half asterisk block
        }
        for col_idx in 16..19 {
            let x0 = 28 + col_idx * 15;
            draw_rect(&mut img, x0, pan_y, 10, 3); // `7` top bar
            draw_rect(&mut img, x0 + 5, pan_y + 3, 2, 11);
        }
        // Only two mixed-case lines (as on a typical Italian/EU POS payment slip).
        for &y0 in &[500usize, 540usize] {
            for col_idx in 0..18 {
                let x0 = 28 + col_idx * 15;
                draw_rect(&mut img, x0, y0 + 5, 8, 8); // x-height body
                if col_idx % 4 == 0 {
                    draw_rect(&mut img, x0, y0, 2, 5); // ascender
                }
            }
        }

        let res = upright(&img, 150.0);
        if let Some(u) = res {
            assert_eq!(u.turns, 0, "upright POS payment slip must never be flipped upside down or sideways (got {u:?})");
        }
    }

    #[test]
    fn upside_down_mixed_case_receipt_is_still_rotated_upright() {
        // Positive counterpart: a 57 × 115 mm receipt with real mixed-case Latin lines
        // (12 lines of x-height body + ascenders > descenders) PLUS a masked PAN line must
        // still be detected accurately in all 4 orientations (0°, 90°, 180°, 270°).
        let (w, h) = (336usize, 680usize);
        let mut img = Image16 { width: w as u32, height: h as u32, data: vec![65535; w * h * 4], srgb: true };
        for row_idx in 0..12 {
            let base = 90 + row_idx * 38;
            for col_idx in 0..22 {
                let x0 = 24 + col_idx * 13;
                draw_rect(&mut img, x0, base - 9, 8, 9); // x-height body
                if col_idx % 3 == 0 {
                    draw_rect(&mut img, x0, base - 15, 2, 6); // ascender
                }
                if col_idx % 9 == 4 {
                    draw_rect(&mut img, x0 + 6, base, 2, 5); // descender
                }
            }
        }
        // Include a masked PAN line (`***********7714`) to verify it cannot overturn real text.
        let pan_y = 560;
        for col_idx in 4..16 {
            draw_rect(&mut img, 24 + col_idx * 13, pan_y, 9, 6);
        }
        for col_idx in 16..20 {
            draw_rect(&mut img, 24 + col_idx * 13, pan_y, 9, 3);
            draw_rect(&mut img, 24 + col_idx * 13 + 5, pan_y + 3, 2, 11);
        }

        for q in 0..4u8 {
            let turned = crate::rotate_quarters(&img, q);
            let u = upright(&turned, 150.0).unwrap_or_else(|| panic!("expected orientation for mixed-case receipt at q={q}"));
            assert_eq!(u.turns, (4 - q) % 4, "mixed-case receipt at q={q}: got {u:?}");
        }
    }
}
