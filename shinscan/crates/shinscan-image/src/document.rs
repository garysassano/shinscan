//! Document clean-up: what a careful person does in a photo editor with the white and black
//! samplers, done automatically and area by area.
//!
//! * **Paper to white.** The paper's brightness is estimated everywhere on the page (a local
//!   maximum over a window larger than text strokes, smoothed), so grey patches, shading and
//!   uneven paper are corrected where they are, and paper tint is neutralised per channel.
//!   Areas covered by large dark content (photos, filled boxes) fall back to the page's overall
//!   paper level instead of being "corrected" to white.
//! * **Ink to black.** The darkest ink (the darkest half percent, usually text) becomes black;
//!   one grey level for all channels, so coloured ink keeps its hue.
//! * **Centre content.** The bounding box of everything printed (dust specks and the scan's
//!   border ignored) is moved to the middle of the page.

use rayon::prelude::*;

use crate::Image16;
use crate::planes::{brightness, higher};
use crate::runs::Runs;
use crate::wide::{to_u16, wide};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cleanup {
    /// The page's overall paper colour before clean-up (0..1, as scanned).
    pub paper: [f32; 3],
    /// The ink level that became black (0..1 of the paper level).
    pub black: f32,
}

/// How hard clean-up works: how far paper is pushed to white and ink to black, and how large a
/// mark counts as dust.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[derive(serde::Serialize)]
pub enum Strength {
    /// Keeps paper texture, pencil and light greys: only near-white paper becomes white, ink is
    /// darkened halfway, and only tiny specks (0.2 mm²) are removed.
    Gentle,
    /// Paper white, the darkest ink black, specks up to 0.5 mm² removed.
    #[default]
    Normal,
    /// For poor copies and faxes: light greys become white, ink a little lighter than the darkest
    /// becomes black too (bolder text), marks up to 1.2 mm² removed.
    Strong,
}

impl Strength {
    /// Paper brightness (of the local paper level) from which everything is white.
    fn white(self) -> f32 {
        match self {
            Strength::Gentle => 0.985,
            Strength::Normal => 0.94,
            Strength::Strong => 0.86,
        }
    }

    /// The level that becomes black, from the darkest ink found.
    fn black(self, darkest: f32) -> f32 {
        match self {
            Strength::Gentle => darkest * 0.5,
            Strength::Normal => darkest.max((darkest + 0.055).min(self.white() - 0.35)),
            Strength::Strong => darkest.max((darkest + 0.12).min(self.white() - 0.3)),
        }
    }

    /// Largest mark removed as dust, in mm², and how near (mm) larger ink keeps a mark.
    fn speck(self) -> (f32, f32) {
        match self {
            Strength::Gentle => (0.2, 1.5),
            Strength::Normal => (0.5, 1.2),
            Strength::Strong => (1.2, 0.8),
        }
    }
}

/// What a page holds, judged against its own paper.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Ink {
    /// Print: real ink (darker than half the paper's brightness) in more than a speck's worth.
    #[default]
    Printed,
    /// Only faint marks: the back of a printed sheet seen through the paper, or very faded print.
    FaintOnly,
    /// Nothing at all.
    Blank,
}

/// Classifies a page as printed, faint-only or blank. Print, even one line of 6 pt text, has
/// thousands of pixels below half the paper level (black ink scans near 20%); the back of a
/// printed sheet on the HP feeder had 4 in 10.7 million, with 0.4% faint marks (show-through).
pub fn ink(img: &Image16) -> Ink {
    let n = img.data.len() / 4;
    if n == 0 {
        return Ink::Blank;
    }
    let lum = |p: &[u16]| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
    // Paper: the 90th percentile of a sample.
    let step = (n / 200_000).max(1);
    let sample: Vec<f32> = (0..n.div_ceil(step)).into_par_iter().with_min_len(4096).map(|i| lum(&img.data[i * step * 4..])).collect();
    let paper = nth(&sample, sample.len() * 9 / 10).max(0.05);
    let (dark, faint) = img
        .data
        .par_chunks(4 * 4096)
        .map(|c| {
            c.chunks_exact(4).fold((0usize, 0usize), |(d, f), p| {
                let l = lum(p) / paper;
                (d + (l < 0.5) as usize, f + (l < 0.94) as usize)
            })
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    if dark as f64 > n as f64 * 2e-5 {
        Ink::Printed
    } else if faint as f64 > n as f64 * 1e-3 {
        Ink::FaintOnly
    } else {
        Ink::Blank
    }
}

/// Paper brightness map at a coarse grid, per channel, then the full-resolution correction.
pub fn clean_document(img: &mut Image16) -> Option<Cleanup> {
    clean_document_with(img, false)
}

/// [`clean_document`]; `faded` restores faded print (thermal receipts, old photocopies): the
/// faintest ink still found becomes black, instead of only ink darker than 60% of the paper.
/// Only for pages known to hold faint print, not show-through (see [`ink`]).
pub fn clean_document_with(img: &mut Image16, faded: bool) -> Option<Cleanup> {
    clean_document_at(img, faded, Strength::Normal)
}

/// [`clean_document_with`] at a chosen [`Strength`].
pub fn clean_document_at(img: &mut Image16, faded: bool, strength: Strength) -> Option<Cleanup> {
    let (fw, fh) = (img.width as usize, img.height as usize);
    if fw < 64 || fh < 64 {
        return None;
    }
    // Grid of ~0.3 mm cells on an A4 page (long side ≈ 1000 cells), each the cell's mean.
    let f = fw.max(fh).div_ceil(1000).max(1);
    let (w, h) = (fw.div_ceil(f), fh.div_ceil(f));
    let mut grid = vec![[0f32; 3]; w * h];
    grid.par_chunks_mut(w).enumerate().for_each(|(gy, row)| {
        let ys = gy * f..((gy + 1) * f).min(fh);
        // Up to 16² samples of 16 bits add up exactly in single precision too.
        let mut sums = vec![[0u32; 3]; w];
        let mut inexact = vec![[0f32; 3]; if f > 16 { w } else { 0 }];
        for y in ys.clone() {
            let px = &img.data[y * fw * 4..][..fw * 4];
            if f <= 16 {
                add_cells(px, f, &mut sums);
            } else {
                for (px, sum) in px.as_chunks::<4>().0.chunks(f).zip(&mut inexact) {
                    px.iter().for_each(|p| (0..3).for_each(|c| sum[c] += p[c] as f32));
                }
            }
        }
        for (gx, cell) in row.iter_mut().enumerate() {
            let n = (ys.len() * f.min(fw - gx * f)) as f32;
            let sum = if f <= 16 { sums[gx].map(|v| v as f32) } else { inexact[gx] };
            *cell = sum.map(|v| v / n / 65535.0);
        }
    });
    let lum = |p: [f32; 3]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];

    // Local paper level: maximum over a window wider than text (≈ 7 mm), per channel.
    let r = (w.max(h) / 40).max(3);
    let mut bg = grid.clone();
    max_filter(&mut bg, w, h, r);
    // The page's paper level: the typical local maximum.
    let lums: Vec<f32> = bg.iter().map(|&p| lum(p)).collect();
    let paper_lum = nth(&lums, lums.len() * 3 / 4);
    if paper_lum < 0.2 {
        return None; // a dark page (or nothing on the glass): leave it alone
    }
    let mut sum = ([0f64; 3], 0f64);
    for &p in &bg {
        if (lum(p) - paper_lum).abs() < 0.03 {
            for c in 0..3 {
                sum.0[c] += p[c] as f64;
            }
            sum.1 += 1.0;
        }
    }
    let paper = sum.0.map(|v| (v / sum.1.max(1.0)) as f32);
    // Where content covers the whole window the "maximum" is content, not paper.
    for p in bg.iter_mut() {
        if lum(*p) < paper_lum * 0.85 {
            *p = paper;
        }
    }
    box_blur(&mut bg, w, h, r);
    box_blur(&mut bg, w, h, r);

    // Ink level: the darkest 0.5 % after flattening, as one grey level.
    let mut flat: Vec<f32> = grid.iter().zip(&bg).map(|(g, b)| lum([0, 1, 2].map(|c| g[c] / b[c].max(1e-3)))).collect();
    // Faded print covers little of the page (a receipt's text, show-through): its darkest
    // 0.05% rather than 0.5%.
    let k = flat.len() / if faded { 2000 } else { 200 };
    flat.select_nth_unstable_by(k, f32::total_cmp);
    let darkest = flat[..=k].iter().sum::<f32>() / (k + 1) as f32;
    // Only if there is real ink; a blank page keeps its (white) self.
    // Faded print: anything clearly darker than paper noise counts as ink.
    let black = if darkest < if faded { 0.92 } else { 0.6 } { strength.black(darkest.max(0.0)) } else { 0.0 };
    // Paper noise and faint marks above this become clean white.
    let white = strength.white();

    // Where each pixel lies between the grid's columns.
    let between = |i: usize, n: usize| {
        let g = ((i as f32 + 0.5) / f as f32 - 0.5).clamp(0.0, (n - 1) as f32);
        (g as usize, g.fract())
    };
    let columns: Vec<(u32, f32)> = (0..fw).map(|x| between(x, w)).map(|(x, t)| (x as u32, t)).collect();
    img.data.par_chunks_mut(fw * 4 * 16).enumerate().for_each(|(part, rows)| {
        // The grid row above and below, spread out over the page's columns.
        let mut near = [(usize::MAX, vec![[0f32; 4]; fw]), (usize::MAX, vec![[0f32; 4]; fw])];
        for (y, row) in rows.chunks_exact_mut(fw * 4).enumerate() {
            let (y0, ty) = between(part * 16 + y, h);
            let y1 = (y0 + 1).min(h - 1);
            if near[1].0 == y0 {
                near.swap(0, 1);
            }
            for ((has, line), want) in near.iter_mut().zip([y0, y1]) {
                if *has != want {
                    spread(&bg[want * w..][..w], &columns, line);
                    *has = want;
                }
            }
            flatten(row, &near[0].1, &near[1].1, ty, black, white);
        }
    });
    Some(Cleanup { paper, black })
}

wide! {
    /// Adds every `f` pixels of a row to one sum each.
    fn add_cells(rgba: &[u16], f: usize, sums: &mut [[u32; 3]]) {
        for (px, sum) in rgba.as_chunks::<4>().0.chunks(f).zip(sums) {
            for p in px {
                for c in 0..3 {
                    sum[c] += p[c] as u32;
                }
            }
        }
    }
}

wide! {
    fn spread(grid: &[[f32; 3]], columns: &[(u32, f32)], out: &mut [[f32; 4]]) {
        for (out, &(x0, tx)) in out.iter_mut().zip(columns) {
            let (a, b) = (grid[x0 as usize], grid[(x0 as usize + 1).min(grid.len() - 1)]);
            for c in 0..3 {
                out[c] = a[c] * (1.0 - tx) + b[c] * tx;
            }
        }
    }
}

wide! {
    /// Divides a row by the paper level between two lines, then puts `black` at 0 and `white` at 1.
    fn flatten(row: &mut [u16], above: &[[f32; 4]], below: &[[f32; 4]], ty: f32, black: f32, white: f32) {
        for ((p, a), b) in row.as_chunks_mut::<4>().0.iter_mut().zip(above).zip(below) {
            let alpha = p[3];
            for c in 0..4 {
                let level = a[c] * (1.0 - ty) + b[c] * ty;
                let v = p[c] as f32 / 65535.0 / level.max(1e-3);
                let out = ((v - black) / (white - black)).clamp(0.0, 1.0);
                p[c] = to_u16(out * 65535.0);
            }
            p[3] = alpha;
        }
    }
}

/// Separable sliding maximum with radius `r` (clamped at the borders), per channel.
fn max_filter(m: &mut [[f32; 3]], w: usize, h: usize, r: usize) {
    let mut along = vec![0f32; w * h * 3];
    along.par_chunks_mut(w * 3).zip(m.par_chunks(w)).for_each(|(out, row)| {
        let row = row.as_flattened();
        out.copy_from_slice(row);
        for d in (1..=r.min(w - 1)).map(|d| d * 3) {
            let n = row.len() - d;
            higher(&mut out[..n], &row[d..]);
            higher(&mut out[d..], &row[..n]);
        }
    });
    m.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let out = out.as_flattened_mut();
        out.fill(f32::MIN);
        for y in y.saturating_sub(r)..(y + r + 1).min(h) {
            higher(out, &along[y * w * 3..][..w * 3]);
        }
    });
}

wide! {
    fn running(above: &[f32], row: &[f32], out: &mut [f32]) {
        for ((o, a), v) in out.iter_mut().zip(above).zip(row) {
            *o = a + v;
        }
    }
}

wide! {
    fn mean_of(from: &[f32], to: &[f32], n: f32, out: &mut [f32]) {
        for ((o, a), b) in out.iter_mut().zip(from).zip(to) {
            *o = (b - a) / n;
        }
    }
}

/// Separable box blur with radius `r` (clamped at the borders), per channel.
fn box_blur(m: &mut [[f32; 3]], w: usize, h: usize, r: usize) {
    m.par_chunks_mut(w).for_each_init(
        || vec![[0f32; 3]; w + 1],
        |prefix, row| {
            for i in 0..w {
                for c in 0..3 {
                    prefix[i + 1][c] = prefix[i][c] + row[i][c];
                }
            }
            for (i, out) in row.iter_mut().enumerate() {
                let (a, b) = (i.saturating_sub(r), (i + r + 1).min(w));
                for c in 0..3 {
                    out[c] = (prefix[b][c] - prefix[a][c]) / (b - a) as f32;
                }
            }
        },
    );
    let line = w * 3;
    let mut prefix = vec![0f32; (h + 1) * line];
    for y in 0..h {
        let (above, out) = prefix[y * line..(y + 2) * line].split_at_mut(line);
        running(above, m[y * w..][..w].as_flattened(), out);
    }
    m.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let (a, b) = (y.saturating_sub(r), (y + r + 1).min(h));
        mean_of(&prefix[a * line..][..line], &prefix[b * line..][..line], (b - a) as f32, out.as_flattened_mut());
    });
}

/// Moves everything printed to the middle of the page. `dpi` sizes the dust filter and the
/// ignored border; returns the shift in pixels, or `None` when there is nothing to move.
pub fn center_content(img: &mut Image16, dpi: f32) -> Option<(i64, i64)> {
    let (fw, fh) = (img.width as usize, img.height as usize);
    let cell = ((dpi / 25.4).round() as usize).max(1);
    let [cx0, cy0, cx1, cy1] = content_bounds(img, dpi)?;
    let dx = (fw as i64 - (cx0 + cx1) as i64) / 2;
    let dy = (fh as i64 - (cy0 + cy1) as i64) / 2;
    if dx.unsigned_abs() < cell as u64 && dy.unsigned_abs() < cell as u64 {
        return None; // already centred to within a millimetre
    }
    // The new page is paper everywhere, with the content rectangle copied into place.
    let fill = paper_rgb(img);
    let to = ((cx0 as i64 + dx) as usize, (cy0 as i64 + dy) as usize);
    *img = laid_on(img, (fw, fh), fill, (cx0, cy0), to, (cx1 - cx0, cy1 - cy0));
    Some((dx, dy))
}

/// A sheet of `w` × `h` filled with one color, with the part of `img` that starts at `from` laid
/// on it at `to`.
fn laid_on(img: &Image16, (w, h): (usize, usize), fill: [u16; 3], from: (usize, usize), to: (usize, usize), size: (usize, usize)) -> Image16 {
    let fw = img.width as usize;
    let paper = [fill[0], fill[1], fill[2], 65535];
    let mut data = vec![0u16; w * h * 4];
    data.par_chunks_mut(w * 4).enumerate().for_each(|(y, out)| {
        let out = out.as_chunks_mut::<4>().0;
        if !(to.1..to.1 + size.1).contains(&y) {
            return out.fill(paper);
        }
        let (left, rest) = out.split_at_mut(to.0);
        let (item, right) = rest.split_at_mut(size.0);
        left.fill(paper);
        right.fill(paper);
        let at = ((from.1 + y - to.1) * fw + from.0) * 4;
        item.as_flattened_mut().copy_from_slice(&img.data[at..][..size.0 * 4]);
    });
    Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb }
}

/// The value that `k` others are not above, as sorting would give it, on all cores.
pub(crate) fn nth(values: &[f32], k: usize) -> f32 {
    const BINS: usize = 1024;
    // A bin never holds a value above one in a later bin, so only one has to be sorted.
    let bin = |v: f32| (v * BINS as f32) as usize & (BINS * 2 - 1);
    debug_assert!(values.iter().all(|v| (0.0..1.9).contains(v)));
    let counts = values
        .par_chunks(1 << 15)
        .map(|part| {
            let mut n = vec![0u32; BINS * 2];
            part.iter().for_each(|&v| n[bin(v)] += 1);
            n
        })
        .reduce(|| vec![0; BINS * 2], |mut a, b| {
            a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
            a
        });
    let (mut at, mut k) = (0, k);
    while k >= counts[at] as usize {
        k -= counts[at] as usize;
        at += 1;
    }
    let mut near: Vec<f32> = values.par_chunks(1 << 15).flat_map_iter(|part| part.iter().copied().filter(|&v| bin(v) == at)).collect();
    *near.select_nth_unstable_by(k, f32::total_cmp).1
}

/// Every 97th pixel, and its brightness.
fn sample(img: &Image16) -> (Vec<[u16; 4]>, Vec<f32>) {
    let px = img.data.as_chunks::<4>().0;
    let n = px.len().div_ceil(97);
    (0..n)
        .into_par_iter()
        .with_min_len(4096)
        .map(|i| {
            let p = px[i * 97];
            (p, (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0)
        })
        .unzip()
}

fn level_of(lum: &[f32]) -> f32 {
    if lum.is_empty() { 1.0 } else { nth(lum, lum.len() * 9 / 10) }
}

/// Typical paper brightness (luminance, 0..1): the 90th percentile of a sparse sample.
pub(crate) fn paper_level(img: &Image16) -> f32 {
    level_of(&sample(img).1)
}

/// [`paper_level`], and the mean colour of the samples about that bright.
pub(crate) fn paper(img: &Image16) -> (f32, [u16; 3]) {
    let (px, lum) = sample(img);
    let level = level_of(&lum);
    let (mut s, mut n) = ([0u64; 3], 0u64);
    for (p, l) in px.iter().zip(&lum) {
        if (l - level).abs() < 0.02 {
            for c in 0..3 {
                s[c] += p[c] as u64;
            }
            n += 1;
        }
    }
    (level, if n == 0 { [65535; 3] } else { s.map(|v| (v / n) as u16) })
}

pub(crate) fn paper_rgb(img: &Image16) -> [u16; 3] {
    paper(img).1
}

wide! {
    /// Sets where a row is darker than `t`.
    fn darker(rgba: &[u16], t: f32, out: &mut [u8]) {
        for (p, out) in rgba.as_chunks::<4>().0.iter().zip(out) {
            *out = ((0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0 < t) as u8;
        }
    }
}

/// Whitens dust and specks: small dark marks (under 0.5 mm²) with no larger ink within
/// 1.2 mm, so dots on letters and full stops next to words stay. Run after
/// [`clean_document`] (paper is then white). Returns how many marks were removed.
pub fn remove_specks(img: &mut Image16, dpi: f32) -> usize {
    remove_specks_at(img, dpi, Strength::Normal)
}

/// [`remove_specks`] at a chosen [`Strength`] (the largest mark and the distance to text).
pub fn remove_specks_at(img: &mut Image16, dpi: f32, strength: Strength) -> usize {
    let (w, h) = (img.width as usize, img.height as usize);
    let ppmm = dpi / 25.4;
    let (area_mm2, reach_mm) = strength.speck();
    let max_area = (area_mm2 * ppmm * ppmm).max(2.0) as usize;
    let reach = (reach_mm * ppmm).ceil().max(2.0) as usize;
    let (paper, fill) = paper(img);
    let lum = |p: &[u16]| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
    let ink_thresh = paper * 0.55;
    let runs = Runs::new(w, h, |y, out| darker(&img.data[y * w * 4..][..w * 4], ink_thresh, out), |_| ());
    let marks = runs.marks();

    // Marks in the order of their first pixel: how large, and where. Those too large for a speck
    // are text or pictures.
    let cell = reach.max(1);
    let (gw, gh) = (w.div_ceil(cell), h.div_ceil(cell));
    let mut area = vec![0u32; marks.len()];
    marks.iter().zip(&runs.runs).for_each(|(&m, r)| area[m as usize] += r.to - r.from);
    let mut big = vec![false; gw * gh];
    // For the first run of a small mark, its number.
    let mut number = vec![u32::MAX; marks.len()];
    let mut specks: Vec<(Vec<(usize, crate::runs::Run)>, [usize; 4])> = Vec::new();
    for y in 0..h {
        for i in runs.row(y) {
            let (run, m) = (runs.runs[i], marks[i] as usize);
            let (x0, x1) = (run.from as usize, run.to as usize - 1);
            if area[m] as usize > max_area {
                big[y / cell * gw + x0 / cell..=y / cell * gw + x1 / cell].fill(true);
                continue;
            }
            if m == i {
                number[m] = specks.len() as u32;
                specks.push((Vec::new(), [usize::MAX, usize::MAX, 0, 0]));
            }
            let (pixels, b) = &mut specks[number[m] as usize];
            pixels.push((y, run));
            *b = [b[0].min(x0), b[1].min(y), b[2].max(x1), b[3].max(y)];
        }
    }
    drop((runs, marks, area, number));
    // A speck sits on clean paper: nearly all of a margin around it is paper-bright. Halftone
    // dots in printed greys and colours, and texture in photos, have darker surroundings.
    let light_thresh = paper * 0.85;
    let margin = (0.4 * ppmm).ceil().max(2.0) as usize;
    let on_clean_paper = |data: &[u16], b: [usize; 4]| {
        let (x0, y0) = (b[0].saturating_sub(margin), b[1].saturating_sub(margin));
        let (x1, y1) = ((b[2] + margin).min(w - 1), (b[3] + margin).min(h - 1));
        let (mut n, mut bright) = (0usize, 0usize);
        for y in y0..=y1 {
            for x in x0..=x1 {
                if x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3] {
                    continue;
                }
                n += 1;
                let px = &data[(y * w + x) * 4..][..4];
                bright += (lum(px) >= light_thresh) as usize;
            }
        }
        n > 0 && bright * 100 >= n * 95
    };
    // Dust is scattered; dashes, dotted lines and dot leaders repeat at close spacing. A mark
    // with two or more other small marks within 2 mm is part of a pattern and stays.
    let near = 2.0 * ppmm;
    let centres: Vec<(f32, f32)> = specks.iter().map(|(_, b)| ((b[0] + b[2]) as f32 / 2.0, (b[1] + b[3]) as f32 / 2.0)).collect();
    let hcell = near.ceil().max(1.0) as usize;
    let mut grid: std::collections::HashMap<(usize, usize), Vec<usize>> = std::collections::HashMap::new();
    for (i, c) in centres.iter().enumerate() {
        grid.entry((c.0 as usize / hcell, c.1 as usize / hcell)).or_default().push(i);
    }
    let neighbours = |i: usize| -> Vec<usize> {
        let c = centres[i];
        let (gx, gy) = (c.0 as usize / hcell, c.1 as usize / hcell);
        let mut out = Vec::new();
        for yy in gy.saturating_sub(1)..=gy + 1 {
            for xx in gx.saturating_sub(1)..=gx + 1 {
                for &j in grid.get(&(xx, yy)).map(Vec::as_slice).unwrap_or(&[]) {
                    let d = centres[j];
                    if j != i && (d.0 - c.0).hypot(d.1 - c.1) <= near {
                        out.push(j);
                    }
                }
            }
        }
        out
    };
    let near_count: Vec<usize> = (0..centres.len()).into_par_iter().with_min_len(256).map(|i| neighbours(i).len()).collect();
    // In a pattern: two neighbours, or the end of a run (its neighbour has two). A lone pair of
    // dust specks is not a pattern.
    let in_pattern = |i: usize| near_count[i] >= 2 || neighbours(i).iter().any(|&j| near_count[j] >= 2);
    let pattern: Vec<bool> = (0..centres.len()).into_par_iter().with_min_len(256).map(in_pattern).collect();
    let mut removed = 0;
    for ((pixels, b), pattern) in specks.into_iter().zip(pattern) {
        if pattern {
            continue;
        }
        // Any big ink in the cells within `reach` of the speck keeps it.
        let (cx0, cy0) = (b[0].saturating_sub(reach) / cell, b[1].saturating_sub(reach) / cell);
        let (cx1, cy1) = (((b[2] + reach) / cell).min(gw - 1), ((b[3] + reach) / cell).min(gh - 1));
        let near_text = (cy0..=cy1).any(|cy| (cx0..=cx1).any(|cx| big[cy * gw + cx]));
        if near_text || !on_clean_paper(&img.data, b) {
            continue;
        }
        removed += 1;
        // The mark and its soft edge (one pixel around it).
        for (y, run) in pixels {
            for y in y.saturating_sub(1)..(y + 2).min(h) {
                let (x0, x1) = ((run.from as usize).saturating_sub(1), (run.to as usize + 1).min(w));
                img.data[(y * w + x0) * 4..(y * w + x1) * 4].as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(&fill));
            }
        }
    }
    // Also detect and remove pulled-staple pinhole pairs in empty page corners (Normal / Strong).
    if strength != Strength::Gentle {
        removed += remove_staple_marks(img, dpi);
    }
    removed
}

/// Removes pulled-staple pinhole pairs (unrusted grey/dark slits + tiny lifted-paper shadows)
/// sitting isolated in empty page corners.
///
/// Safety guarantees:
/// - Only inspects the 4 corner margins (45 × 45 mm) of sheets at least 80 mm per side.
/// - Requires a matched pair of small pinhole clusters (each ≤ 4.5 mm) separated by standard
///   staple crown spacing (6.5–15.5 mm), with zero other ink within 7 mm and ≥ 85% clean
///   white paper around both marks, so page numbers, headers, and logos are never touched.
pub fn remove_staple_marks(img: &mut Image16, dpi: f32) -> usize {
    if !(50.0..=4800.0).contains(&dpi) {
        return 0;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let ppmm = dpi / 25.4;
    if (w as f32 / ppmm) < 80.0 || (h as f32 / ppmm) < 80.0 {
        return 0;
    }
    let (paper, fill) = paper(img);
    if paper < 0.65 {
        return 0;
    }
    let lum = |p: &[u16]| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
    let mark_thr = paper * 0.90;
    let halo_thr = paper * 0.95;

    let corner_px = ((45.0 * ppmm).round() as usize).min(w / 2).min(h / 2);
    let scan_px = ((55.0 * ppmm).round() as usize).min(w).min(h);
    let merge_gap = 2.8 * ppmm;
    let max_side = 4.8 * ppmm;
    let min_area = (0.04 * ppmm * ppmm).max(2.0);
    let max_area = 7.0 * ppmm * ppmm;
    let min_dist = 6.5 * ppmm;
    let max_dist = 15.5 * ppmm;
    let clear_dist = 7.0 * ppmm;

    let corners = [
        (0usize, 0usize, scan_px, scan_px, 0usize, 0usize, corner_px, corner_px),
        (w - scan_px, 0, w, scan_px, w - corner_px, 0, w, corner_px),
        (0, h - scan_px, scan_px, h, 0, h - corner_px, corner_px, h),
        (w - scan_px, h - scan_px, w, h, w - corner_px, h - corner_px, w, h),
    ];

    let mut removed = 0usize;
    for (rx0, ry0, rx1, ry1, cx0, cy0, cx1, cy1) in corners {
        let (rw, rh) = (rx1 - rx0, ry1 - ry0);
        let mut light = vec![0f32; rw * rh];
        light.par_chunks_mut(rw).enumerate().for_each(|(y, out)| brightness(&img.data[((ry0 + y) * w + rx0) * 4..][..rw * 4], out));
        let mut seen = vec![false; rw * rh];
        let mut stack = Vec::new();
        // Raw connected components inside the 55×55 mm corner search zone.
        let mut comps: Vec<(Vec<usize>, [usize; 4])> = Vec::new();
        for ly in 0..rh {
            let y = ry0 + ly;
            for lx in 0..rw {
                let x = rx0 + lx;
                let li = ly * rw + lx;
                if light[li] >= mark_thr || seen[li] {
                    continue;
                }
                seen[li] = true;
                stack.clear();
                stack.push((lx, ly));
                let mut pixels = Vec::new();
                let mut b = [x, y, x, y];
                let mut huge = false;
                while let Some((px, py)) = stack.pop() {
                    let (gx, gy) = (rx0 + px, ry0 + py);
                    pixels.push(gy * w + gx);
                    b = [b[0].min(gx), b[1].min(gy), b[2].max(gx), b[3].max(gy)];
                    if pixels.len() > (max_area as usize) * 4 {
                        huge = true;
                    }
                    for dy in -1i64..=1 {
                        let ny = py as i64 + dy;
                        if ny < 0 || ny >= rh as i64 { continue; }
                        for dx in -1i64..=1 {
                            let nx = px as i64 + dx;
                            if nx < 0 || nx >= rw as i64 { continue; }
                            let (nx, ny) = (nx as usize, ny as usize);
                            let nli = ny * rw + nx;
                            if !seen[nli] && light[nli] < halo_thr {
                                seen[nli] = true;
                                stack.push((nx, ny));
                            }
                        }
                    }
                }
                if huge {
                    // Keep bounding box as an obstacle so nearby text/graphics block false matches.
                    comps.push((Vec::new(), b));
                } else {
                    comps.push((pixels, b));
                }
            }
        }
        if comps.len() < 2 {
            continue;
        }
        // Merge closely adjacent fragments (within 2.8 mm) into clusters (e.g. pinhole slit +
        // its immediate lifted-paper shadow flap).
        let n = comps.len();
        let mut parent: Vec<usize> = (0..n).collect();
        let find = |parent: &mut [usize], mut i: usize| {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        };
        let box_gap = |a: [usize; 4], b: [usize; 4]| -> f32 {
            let dx = if a[2] < b[0] { b[0] - a[2] } else if b[2] < a[0] { a[0] - b[2] } else { 0 };
            let dy = if a[3] < b[1] { b[1] - a[3] } else if b[3] < a[1] { a[1] - b[3] } else { 0 };
            (dx as f32).hypot(dy as f32)
        };
        for i in 0..n {
            for j in (i + 1)..n {
                if box_gap(comps[i].1, comps[j].1) <= merge_gap {
                    let ri = find(&mut parent, i);
                    let rj = find(&mut parent, j);
                    if ri != rj {
                        parent[rj] = ri;
                    }
                }
            }
        }
        struct Cluster {
            pixels: Vec<usize>,
            b: [usize; 4],
            obstacle: bool,
        }
        let mut map: std::collections::HashMap<usize, Cluster> = std::collections::HashMap::new();
        for (i, (px, b)) in comps.into_iter().enumerate() {
            let r = find(&mut parent, i);
            let is_obs = px.is_empty();
            map.entry(r)
                .and_modify(|c| {
                    c.obstacle |= is_obs;
                    if !c.obstacle {
                        c.pixels.extend_from_slice(&px);
                    }
                    c.b = [c.b[0].min(b[0]), c.b[1].min(b[1]), c.b[2].max(b[2]), c.b[3].max(b[3])];
                })
                .or_insert(Cluster { pixels: px, b, obstacle: is_obs });
        }
        let clusters: Vec<Cluster> = map.into_values().collect();
        let center = |b: [usize; 4]| ((b[0] + b[2]) as f32 * 0.5, (b[1] + b[3]) as f32 * 0.5);
        let in_corner = |b: [usize; 4]| b[0] >= cx0 && b[2] < cx1 && b[1] >= cy0 && b[3] < cy1;
        let is_pinhole = |c: &Cluster| -> bool {
            if c.obstacle || !in_corner(c.b) {
                return false;
            }
            let bw = (c.b[2] - c.b[0] + 1) as f32;
            let bh = (c.b[3] - c.b[1] + 1) as f32;
            let area = c.pixels.len() as f32;
            if bw > max_side || bh > max_side || area < min_area || area > max_area {
                return false;
            }
            // Verify clean white paper halo (3 mm ring around the cluster).
            let pad = (3.0 * ppmm).round() as usize;
            let (hx0, hy0) = (c.b[0].saturating_sub(pad), c.b[1].saturating_sub(pad));
            let (hx1, hy1) = ((c.b[2] + pad + 1).min(w), (c.b[3] + pad + 1).min(h));
            let (mut bright, mut total) = (0usize, 0usize);
            for y in hy0..hy1 {
                for x in hx0..hx1 {
                    if x >= c.b[0] && x <= c.b[2] && y >= c.b[1] && y <= c.b[3] {
                        continue;
                    }
                    total += 1;
                    if lum(&img.data[(y * w + x) * 4..]) >= paper * 0.90 {
                        bright += 1;
                    }
                }
            }
            total > 0 && bright * 100 >= total * 85
        };

        let mut erase_indices = Vec::new();
        for i in 0..clusters.len() {
            if !is_pinhole(&clusters[i]) {
                continue;
            }
            let ci = center(clusters[i].b);
            for j in (i + 1)..clusters.len() {
                if !is_pinhole(&clusters[j]) {
                    continue;
                }
                let cj = center(clusters[j].b);
                let dist = (ci.0 - cj.0).hypot(ci.1 - cj.1);
                if !(min_dist..=max_dist).contains(&dist) {
                    continue;
                }
                // Check total isolation: NO third cluster within `clear_dist` of either pinhole.
                let isolated = clusters.iter().enumerate().all(|(k, ck)| {
                    k == i
                        || k == j
                        || (box_gap(clusters[i].b, ck.b) > clear_dist
                            && box_gap(clusters[j].b, ck.b) > clear_dist)
                });
                if isolated {
                    erase_indices.push(i);
                    erase_indices.push(j);
                    break;
                }
            }
            if !erase_indices.is_empty() {
                break;
            }
        }
        let dilate = (0.35 * ppmm).ceil().max(1.0) as i64;
        for idx in erase_indices {
            removed += 1;
            for &pix in &clusters[idx].pixels {
                let (x, y) = ((pix % w) as i64, (pix / w) as i64);
                for dy in -dilate..=dilate {
                    for dx in -dilate..=dilate {
                        let (nx, ny) = (x + dx, y + dy);
                        if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                            let j = (ny as usize * w + nx as usize) * 4;
                            img.data[j..j + 3].copy_from_slice(&fill);
                        }
                    }
                }
            }
        }
    }
    removed
}

/// Removes brown stains (rust, foxing, coffee): marks whose pixels are mostly a muted warm
/// tint (orange-brown-yellow, low saturation), which neither black text nor paper have. Runs
/// on the scan as delivered, before [`clean_document`] (which would neutralise the tint).
/// Saturated colour (printed red/orange/yellow) and anything larger than 4 cm² (a photo, a
/// coloured box) are kept. Returns how many stains were removed.
pub fn remove_stains(img: &mut Image16, dpi: f32) -> usize {
    let (w, h) = (img.width as usize, img.height as usize);
    let ppmm = dpi / 25.4;
    let max_area = (400.0 * ppmm * ppmm) as usize;
    let (paper, fill) = paper(img);
    // Of each run: how many pixels are tinted, and how many are ink.
    let runs = Runs::new(w, h, |y, out| tints(&img.data[y * w * 4..][..w * 4], paper, out), |classes| {
        classes.iter().fold((0u32, 0u32), |(warm, ink), &c| (warm + (c == TINT) as u32, ink + (c == INK) as u32))
    });
    let marks = runs.marks();
    let mut sums = vec![(0u32, 0u32, 0u32); marks.len()];
    for ((&m, run), (warm, ink)) in marks.iter().zip(&runs.runs).zip(&runs.notes) {
        let s = &mut sums[m as usize];
        *s = (s.0 + run.to - run.from, s.1 + warm, s.2 + ink);
    }
    // Mostly tinted (text joined to a stain doesn't count against it); ink pixels stay.
    let stain: Vec<bool> = sums
        .iter()
        .map(|&(all, warm, ink)| {
            let light = (all - ink) as usize;
            light <= max_area && light > 0 && warm as usize * 10 >= light * 3
        })
        .collect();
    let removed = marks.iter().enumerate().filter(|&(i, &m)| m as usize == i && stain[i]).count();
    if removed > 0 {
        img.data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for i in runs.row(y).filter(|&i| stain[marks[i] as usize]) {
                let run = runs.runs[i];
                for p in row[run.from as usize * 4..run.to as usize * 4].as_chunks_mut::<4>().0 {
                    if tint(p, paper) != INK {
                        p[..3].copy_from_slice(&fill);
                    }
                }
            }
        });
    }
    removed
}

const SHADE: u8 = 1;
const TINT: u8 = 2;
const INK: u8 = 3;

/// 0 is paper, [`SHADE`] grey (stain shading or text), [`TINT`] a muted warm tint, and [`INK`]
/// dark and neutral: text strokes, never touched even inside a stain.
#[inline(always)]
fn tint(p: &[u16; 4], paper: f32) -> u8 {
    let [r, g, b] = [p[0] as f32 / 65535.0, p[1] as f32 / 65535.0, p[2] as f32 / 65535.0];
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let warm = (chroma >= 0.05) & (chroma < 0.4) & (r >= g) & (g >= b);
    let neutral = if lum < paper * 0.4 { INK } else if lum < paper * 0.92 { SHADE } else { 0 };
    if warm { TINT } else { neutral }
}

wide! {
    fn tints(rgba: &[u16], paper: f32, out: &mut [u8]) {
        for (p, out) in rgba.as_chunks::<4>().0.iter().zip(out) {
            *out = tint(p, paper);
        }
    }
}

/// Automatically cleans scan border defects (dark scanner rim lines, edge shadows,
/// binder strips, and narrow corner wedges) within ~4 mm of the outer perimeter of a
/// light-paper document.
///
/// Safety guarantees:
/// - Only runs on sides whose inner margin (4–10 mm) is predominantly paper-bright,
///   so full-bleed photos, dark covers, and edge-to-edge graphics are untouched.
/// - Only removes dark connected components anchored directly to the outer 2 px edge
///   that terminate strictly within 4 mm; any text, table rule, or graphic continuing
///   deeper than 4 mm into the page is left 100% untouched.
/// - Preserves exact physical page dimensions (fills to sampled paper color rather than
///   shrinking A4 below 210 × 297 mm).
pub fn clean_borders(img: &mut Image16, dpi: f32) -> usize {
    if !(50.0..=4800.0).contains(&dpi) || img.width < 64 || img.height < 64 {
        return 0;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let ppmm = dpi / 25.4;
    let max_depth = ((4.0 * ppmm).round() as usize).min(w.min(h) / 20);
    if max_depth < 2 {
        return 0;
    }
    let (paper, fill) = paper(img);
    if paper < 0.65 {
        return 0;
    }
    let lum_at = |data: &[u16], x: usize, y: usize| -> f32 {
        let p = &data[(y * w + x) * 4..];
        (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0
    };
    // Check each side's inner band [max_depth .. 2.5*max_depth] to confirm white paper interior.
    let inner_end = ((max_depth as f32 * 2.5).round() as usize).min(w.min(h) / 4);
    let band_is_paper = |x0: usize, x1: usize, y0: usize, y1: usize| -> bool {
        if x1 <= x0 || y1 <= y0 {
            return false;
        }
        let step = ((x1 - x0) * (y1 - y0) / 4000).max(1);
        let (mut ok, mut total) = (0usize, 0usize);
        for i in (step - 1..(x1 - x0) * (y1 - y0)).step_by(step) {
            total += 1;
            ok += (lum_at(&img.data, x0 + i % (x1 - x0), y0 + i / (x1 - x0)) >= paper * 0.85) as usize;
        }
        total > 0 && ok * 10 >= total * 7
    };
    let eligible = [
        band_is_paper(max_depth, inner_end, max_depth, h - max_depth),         // left
        band_is_paper(max_depth, w - max_depth, max_depth, inner_end),         // top
        band_is_paper(w - inner_end, w - max_depth, max_depth, h - max_depth), // right
        band_is_paper(max_depth, w - max_depth, h - inner_end, h - max_depth), // bottom
    ];
    if !eligible.iter().any(|&e| e) {
        return 0;
    }
    let in_ring = |x: usize, y: usize| -> bool {
        (eligible[0] && x < max_depth)
            || (eligible[1] && y < max_depth)
            || (eligible[2] && x + max_depth >= w)
            || (eligible[3] && y + max_depth >= h)
    };
    let on_outer_rim = |x: usize, y: usize| -> bool {
        (eligible[0] && x < 2)
            || (eligible[1] && y < 2)
            || (eligible[2] && x + 2 >= w)
            || (eligible[3] && y + 2 >= h)
    };
    let on_inner_wall = |x: usize, y: usize| -> bool {
        (eligible[0] && x == max_depth - 1 && y >= max_depth && y + max_depth < h)
            || (eligible[1] && y == max_depth - 1 && x >= max_depth && x + max_depth < w)
            || (eligible[2] && x == w - max_depth && y >= max_depth && y + max_depth < h)
            || (eligible[3] && y == h - max_depth && x >= max_depth && x + max_depth < w)
    };

    let seed_thr = paper * 0.92;
    let grow_thr = paper * 0.96;
    let mut visited = vec![false; w * h];
    let mut stack = Vec::new();
    let mut to_fill = Vec::new();
    let mut cleaned = 0usize;

    // Collect candidate rim seeds along the outer 2 px perimeter of eligible sides.
    let mut seeds = Vec::new();
    for y in 0..h {
        if eligible[1] && y < 2 || eligible[3] && y + 2 >= h {
            for x in 0..w {
                if on_outer_rim(x, y) && lum_at(&img.data, x, y) < seed_thr {
                    seeds.push(y * w + x);
                }
            }
        } else {
            if eligible[0] {
                for x in 0..2 {
                    if lum_at(&img.data, x, y) < seed_thr {
                        seeds.push(y * w + x);
                    }
                }
            }
            if eligible[2] {
                for x in (w - 2)..w {
                    if lum_at(&img.data, x, y) < seed_thr {
                        seeds.push(y * w + x);
                    }
                }
            }
        }
    }

    for start in seeds {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        stack.clear();
        to_fill.clear();
        stack.push(start);
        let mut touches_inner = false;
        while let Some(i) = stack.pop() {
            to_fill.push(i);
            let (x, y) = (i % w, i / w);
            if on_inner_wall(x, y) {
                touches_inner = true;
            }
            for dy in -1i64..=1 {
                let ny = y as i64 + dy;
                if ny < 0 || ny >= h as i64 {
                    continue;
                }
                let ny = ny as usize;
                for dx in -1i64..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i64 + dx;
                    if nx < 0 || nx >= w as i64 {
                        continue;
                    }
                    let nx = nx as usize;
                    if !in_ring(nx, ny) {
                        continue;
                    }
                    let j = ny * w + nx;
                    if !visited[j] && lum_at(&img.data, nx, ny) < grow_thr {
                        visited[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        if !touches_inner {
            cleaned += to_fill.len();
            for &i in &to_fill {
                img.data[i * 4..i * 4 + 3].copy_from_slice(&fill);
            }
            // 1 px soft feather on immediate neighbors inside the ring to remove anti-aliased fringes.
            for &i in &to_fill {
                let (x, y) = (i % w, i / w);
                for (dx, dy) in [(-1i64, 0), (1, 0), (0, -1), (0, 1)] {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                        let (nx, ny) = (nx as usize, ny as usize);
                        let j = ny * w + nx;
                        if in_ring(nx, ny) && !visited[j] {
                            let p = &mut img.data[j * 4..j * 4 + 3];
                            for c in 0..3 {
                                p[c] = ((p[c] as u32 + fill[c] as u32) / 2) as u16;
                            }
                        }
                    }
                }
            }
        }
    }
    cleaned
}

/// Undoes page-edge cuts that would lose printing. A ruler or border printed near the edge of
/// a sheet looks like a page edge when the sheet lies on a white background (a feeder, a white
/// lid): if printing lies beyond a cut and the ground there is paper-bright, it was not the
/// page's edge and that side is not cut. A dark lid or background beyond a real edge keeps it.
pub fn keep_printing(fit: &mut crate::PageFit, img: &Image16, dpi: f32) {
    if !fit.edges.iter().any(|&e| e) {
        return;
    }
    let Some(cb) = content_bounds(img, dpi) else { return };
    let (fw, fh) = (img.width as usize, img.height as usize);
    let paper = paper_level(img);
    let tol = dpi / 25.4; // 1 mm
    // Median brightness of a rectangle, sampled (printed ticks and numbers don't move it; a dark
    // lid or background does).
    let mean = |x0: usize, x1: usize, y0: usize, y1: usize| -> f32 {
        let step = ((x1 - x0) * (y1 - y0) / 20_000).max(1);
        let mut v: Vec<f32> = Vec::new();
        let mut i = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                i += 1;
                if i % step == 0 {
                    let p = &img.data[(y * fw + x) * 4..];
                    v.push((0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0);
                }
            }
        }
        if v.is_empty() {
            return 0.0;
        }
        let k = v.len() / 2;
        *v.select_nth_unstable_by(k, f32::total_cmp).1
    };
    let bright = |m: f32| m >= paper - 0.05;
    let c = fit.crop;
    let (ya, yb, xa, xb) = (fh / 10, fh * 9 / 10, fw / 10, fw * 9 / 10);
    let cut = |v: f32| (v.max(0.0) as usize).min(fw.max(fh));
    if fit.edges[0] && (cb[0] as f32) + tol < c[0] && bright(mean(0, cut(c[0]).min(fw).max(1), ya, yb)) {
        fit.crop[0] = 0.0;
        fit.edges[0] = false;
    }
    if fit.edges[2] && (cb[2] as f32) > c[2] + tol && bright(mean(cut(c[2]).min(fw - 1), fw, ya, yb)) {
        fit.crop[2] = fw as f32;
        fit.edges[2] = false;
    }
    if fit.edges[1] && (cb[1] as f32) + tol < c[1] && bright(mean(xa, xb, 0, cut(c[1]).min(fh).max(1))) {
        fit.crop[1] = 0.0;
        fit.edges[1] = false;
    }
    if fit.edges[3] && (cb[3] as f32) > c[3] + tol && bright(mean(xa, xb, cut(c[3]).min(fh - 1), fh)) {
        fit.crop[3] = fh as f32;
        fit.edges[3] = false;
    }
}

wide! {
    /// Sets where a row is clearly darker than paper, or a little darker and coloured.
    fn inked(rgba: &[u16], paper: f32, out: &mut [u8]) {
        for (p, out) in rgba.as_chunks::<4>().0.iter().zip(out) {
            let [r, g, b] = [p[0] as f32 / 65535.0, p[1] as f32 / 65535.0, p[2] as f32 / 65535.0];
            let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let chroma = r.max(g).max(b) - r.min(g).min(b);
            *out = ((l < paper * 0.83) | ((chroma >= 0.08) & (l < paper * 0.95))) as u8;
        }
    }
}

/// The rectangle holding everything visible on the page, in pixels `[x0, y0, x1, y1)`, found on a
/// 1 mm grid: marks smaller than 4 mm² and anything within 2 mm of the scan's edge are ignored.
pub fn content_bounds(img: &Image16, dpi: f32) -> Option<[usize; 4]> {
    let (fw, fh) = (img.width as usize, img.height as usize);
    // 1 mm cells; a cell is ink when enough of its pixels are clearly darker than paper.
    let cell = ((dpi / 25.4).round() as usize).max(1);
    let (w, h) = (fw.div_ceil(cell), fh.div_ceil(cell));
    let paper = paper_level(img);
    let mut ink = vec![false; w * h];
    ink.par_chunks_mut(w).enumerate().for_each(|(gy, row)| {
        let ys = gy * cell..((gy + 1) * cell).min(fh);
        let (mut dark, mut line) = (vec![0u32; w], vec![0u8; fw]);
        for y in ys.clone() {
            inked(&img.data[y * fw * 4..][..fw * 4], paper, &mut line);
            line.chunks(cell).zip(&mut dark).for_each(|(px, n)| *n += px.iter().map(|&v| v as u32).sum::<u32>());
        }
        for (gx, on) in row.iter_mut().enumerate() {
            let n = ys.len() * cell.min(fw - gx * cell);
            *on = dark[gx] as usize * 33 >= n; // ≥ 3 % of the cell (catches fine light-blue footers too)
        }
    });
    // Ignore the outer 2 mm (scanner edge, lid shadow) and specks smaller than 4 mm².
    let margin = 2;
    let mut seen = vec![false; w * h];
    let mut comps: Vec<(usize, [usize; 4])> = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !ink[start] || seen[start] {
            continue;
        }
        let (mut cells, mut b) = (0, [usize::MAX, usize::MAX, 0, 0]);
        seen[start] = true;
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            cells += 1;
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            for (dx, dy) in [(-1i64, -1i64), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                    let j = ny as usize * w + nx as usize;
                    if ink[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let inside = b[0] >= margin && b[1] >= margin && b[2] + margin < w && b[3] + margin < h;
        if cells >= 4 && inside {
            comps.push((cells, b));
        }
    }
    if comps.is_empty() {
        return None;
    }
    // Exclude tiny isolated dust/lint crumbs on the empty flatbed glass (<= 12 mm², <= 5×5 mm,
    // sitting >= 15 mm from any substantial content block) when substantial content (>= 80 mm²)
    // is present elsewhere on the scan. Real footers/words (> 5 mm wide or > 12 mm²) and marks
    // on sparse pages are always preserved.
    let substantial: Vec<[usize; 4]> = comps.iter().filter(|&&(c, _)| c >= 16).map(|&(_, b)| b).collect();
    let substantial_cells: usize = comps.iter().filter(|&&(c, _)| c >= 16).map(|&(c, _)| c).sum();
    let box_gap = |a: [usize; 4], b: [usize; 4]| -> usize {
        let gx = if a[2] < b[0] { b[0] - a[2] } else if b[2] < a[0] { a[0] - b[2] } else { 0 };
        let gy = if a[3] < b[1] { b[1] - a[3] } else if b[3] < a[1] { a[1] - b[3] } else { 0 };
        gx.max(gy)
    };
    let mut bbox: Option<[usize; 4]> = None;
    for (cells, b) in comps {
        let bw = b[2] - b[0] + 1;
        let bh = b[3] - b[1] + 1;
        let isolated_speck = substantial_cells >= 80
            && cells <= 12
            && bw <= 5
            && bh <= 5
            && substantial.iter().all(|&s| box_gap(b, s) >= 15);
        if isolated_speck {
            continue;
        }
        bbox = Some(match bbox {
            None => b,
            Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
        });
    }
    let [x0, y0, x1, y1] = bbox?;
    Some([x0 * cell, y0 * cell, ((x1 + 1) * cell).min(fw), ((y1 + 1) * cell).min(fh)])
}

/// What [`place_on_paper`] did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// Centred at actual size; the item's size in mm.
    Placed { item_mm: (f32, f32) },
    /// A full page scanned on a larger glass: a sheet-sized window taken from this offset (mm),
    /// pixels unchanged, nothing printed left out.
    Framed { offset_mm: (f32, f32) },
    /// The item is larger than the paper: left as it was (never scaled).
    TooLarge { item_mm: (f32, f32) },
    /// Nothing visible was found to place.
    Empty,
}

/// Puts the item at its actual size in the middle of a sheet of `paper_mm` (e.g. a receipt on
/// A4), with the paper colour around it. The item is `item` (from [`find_item`], measured on
/// the scan as acquired) when given; otherwise the whole image when it fits the sheet (it was
/// cropped to the page's edges), else the visible content plus 3 mm (the crop was the glass).
/// Whole pixels only: nothing is resampled.
pub fn place_on_paper(img: &mut Image16, dpi: f32, paper_mm: (f32, f32), item: Option<[usize; 4]>) -> Placement {
    place_on_paper_fed(img, dpi, paper_mm, item, false)
}

/// [`place_on_paper`] for a sheet that a feeder centred across the scan width (`fed`): the sheet
/// window starts centred instead of at the glass corner, and still moves only as far as needed
/// to keep every printed mark.
pub fn place_on_paper_fed(img: &mut Image16, dpi: f32, paper_mm: (f32, f32), item: Option<[usize; 4]>, fed: bool) -> Placement {
    place_on_paper_axes(img, (dpi, dpi), paper_mm, item, fed)
}

/// Keep the entire detected outline, even if its ink spans most of the sheet.
pub fn place_fitted(img: &mut Image16, dpi: f32, paper_mm: (f32, f32)) -> Placement {
    let full = [0, 0, img.width as usize, img.height as usize];
    // A card can lie either way around. Only turn the output if it cannot
    // accommodate the item in portrait and it fits in landscape.
    let (w, h) = paper_mm;
    let px = |mm: f32| (mm / 25.4 * dpi).round() as u32;
    let paper_mm = if img.width > px(w) && img.width <= px(h) && img.height <= px(w) { (h, w) } else { paper_mm };
    place(img, (dpi, dpi), paper_mm, Some(full), false, true)
}

/// Blends the whole item image onto a resolved white sheet buffer at `align`.
pub fn place_on_sheet_aligned(img: &mut Image16, dpi: f32, sheet_mm: (f32, f32), align: crate::SheetAlign) -> Placement {
    place_on_sheet_axes(img, (dpi, dpi), sheet_mm, align)
}

pub fn place_on_sheet_axes(img: &mut Image16, axes: (f32, f32), sheet_mm: (f32, f32), align: crate::SheetAlign) -> Placement {
    let (px, py) = (axes.0 / 25.4, axes.1 / 25.4);
    let (iw, ih) = (img.width as usize, img.height as usize);
    let item_mm = (iw as f32 / px, ih as f32 / py);
    let (pw, ph) = ((sheet_mm.0 * px).round() as usize, (sheet_mm.1 * py).round() as usize);
    if iw > pw || ih > ph {
        return Placement::TooLarge { item_mm };
    }
    let (ox_mm, oy_mm) = crate::sheet_offset_mm(sheet_mm, item_mm, align);
    let dx = (ox_mm * px).round().clamp(0.0, (pw - iw) as f32) as usize;
    let dy = (oy_mm * py).round().clamp(0.0, (ph - ih) as f32) as usize;
    let fill = paper_rgb(img);
    *img = laid_on(img, (pw, ph), fill, (0, 0), (dx, dy), (iw, ih));
    Placement::Placed { item_mm }
}

pub fn place_on_paper_axes(
    img: &mut Image16, axes: (f32, f32), paper_mm: (f32, f32), item: Option<[usize; 4]>, fed: bool,
) -> Placement {
    place(img, axes, paper_mm, item, fed, false)
}

fn place(img: &mut Image16, axes: (f32, f32), paper_mm: (f32, f32), item: Option<[usize; 4]>, fed: bool, fitted: bool) -> Placement {
    let (px, py) = (axes.0 / 25.4, axes.1 / 25.4);
    let dpi = (axes.0 + axes.1) / 2.0;
    let (fw, fh) = (img.width as usize, img.height as usize);
    // An image that doesn't fit the sheet is the whole glass (edges found were the scanner's
    // own borders), not the item: trim to the content instead.
    let fits = fw <= (paper_mm.0 * px).round() as usize && fh <= (paper_mm.1 * py).round() as usize;
    let [x0, y0, x1, y1] = if let Some([a, b, c, d]) = item {
        [a.min(fw), b.min(fh), c.min(fw), d.min(fh)]
    } else if !fits {
        let Some([a, b, c, d]) = content_bounds(img, dpi) else { return Placement::Empty };
        let (mx, my) = ((3.0 * px).round() as usize, (3.0 * py).round() as usize);
        [a.saturating_sub(mx), b.saturating_sub(my), (c + mx).min(fw), (d + my).min(fh)]
    } else {
        [0, 0, fw, fh]
    };
    let (iw, ih) = (x1 - x0, y1 - y0);
    let item_mm = (iw as f32 / px, ih as f32 / py);
    let (pw, ph) = ((paper_mm.0 * px).round() as usize, (paper_mm.1 * py).round() as usize);
    let fill = paper_rgb(img);
    // A full page (the printing spans most of the sheet) scanned on a larger glass: frame a
    // sheet-sized window over the scan, starting at the glass corner the page lies against and
    // moving only as far as needed to keep every printed mark. Small items are centred instead.
    let content = if fitted { None } else { content_bounds(img, dpi) };
    // A fed sheet is a whole sheet: its layout stays as printed (a lone note is not an "item"
    // to centre), so it is always framed, even when blank.
    let page_sized = fed || content.is_some_and(|[a, b, c, d]| (c - a) * 100 >= pw * 70 || (d - b) * 100 >= ph * 70);
    let (src, dst, size) = if page_sized {
        let start = if fed { fw.saturating_sub(pw) / 2 } else { 0 };
        let [a, b, c, d] = content.unwrap_or([start, 0, start.min(fw), 0]);
        if c - a > pw || d - b > ph {
            return Placement::TooLarge { item_mm: ((c - a) as f32 / px, (d - b) as f32 / py) };
        }
        // Window origin: as near the corner (0, 0) as possible while containing the content
        // plus a small breathing margin (fed sheets: as near the centre of the scan width).
        let c_pad = (c + (3.0 * px).round() as usize).min(fw);
        let d_pad = (d + (3.0 * py).round() as usize).min(fh);
        let (wx, wy) = (start.max(c_pad.saturating_sub(pw)).min(a), d_pad.saturating_sub(ph).min(b));
        ((wx, wy), (0, 0), ((fw - wx).min(pw), (fh - wy).min(ph)))
    } else {
        if iw > pw || ih > ph {
            return Placement::TooLarge { item_mm };
        }
        ((x0, y0), ((pw - iw) / 2, (ph - ih) / 2), (iw, ih))
    };
    *img = laid_on(img, (pw, ph), fill, src, dst, size);
    if page_sized {
        Placement::Framed { offset_mm: (src.0 as f32 / px, src.1 as f32 / py) }
    } else {
        Placement::Placed { item_mm }
    }
}

/// Where a small item (a receipt, a ticket) lies on a white lid: `rect` in pixels
/// `[x0, y0, x1, y1)`, and which edges (left, top, right, bottom) were actually seen; the rest
/// are 3 mm outside the printing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemEdges {
    pub rect: [usize; 4],
    pub found: [bool; 4],
}

wide! {
    /// Means over five values, two to each side: `at[2]` is the line itself.
    fn means_of_five(at: [&[f32]; 5], out: &mut [f32]) {
        let n = out.len();
        let [a, b, c, d, e] = at.map(|l| &l[..n]);
        for i in 0..n {
            out[i] = (a[i] + b[i] + c[i] + d[i] + e[i]) / 5.0;
        }
    }
}

wide! {
    /// How much darker the darkest of three smoothed lines is than those on both sides, where
    /// the page itself isn't ink.
    fn dip(sides: [&[f32]; 2], middle: [&[f32]; 3], page: &[f32], out: &mut [f32]) {
        let n = out.len();
        let ([s, t], [a, b, c], page) = (sides.map(|l| &l[..n]), middle.map(|l| &l[..n]), &page[..n]);
        for i in 0..n {
            let mid = b[i].min(a[i]).min(c[i]);
            let v = (s[i] + t[i]) / 2.0 - mid;
            out[i] = if page[i] < 0.6 { 0.0 } else { v };
        }
    }
}

/// Rows worked on at a time by [`ridges`].
const STRIP: usize = 32;

/// Where thin dark lines run along the rows, and along the columns: darker than both sides 3 px
/// away (smoothed over 5 px along the line to beat noise). Ink is excluded. `row` gives the
/// brightness.
fn ridges(row: &(impl Fn(usize, &mut [f32]) + Sync), w: usize, h: usize) -> [Vec<u8>; 2] {
    let strips = h.div_ceil(STRIP);
    // Threshold from the noise: 5 × the median ridge response (≥ 3/255), of every 17th place
    // along the lines. Many scanners clip the lid and the paper to one even white: then most places
    // answer nothing at all, those that do are the soft edges of the print, and there is no noise
    // to stay above. Holding the responses of a whole page would take longer than
    // working them out twice.
    let samples: Vec<[Vec<f32>; 2]> = (0..strips)
        .into_par_iter()
        .map_init(Strengths::default, |s, strip| {
            let ys = s.fill(row, w, h, strip);
            let mut some = [Vec::new(), Vec::new()];
            for (y, (along, down)) in ys.zip(s.along.chunks_exact(w).zip(s.down.chunks_exact(w))) {
                let first = (17 - y * w % 17) % 17;
                some[0].extend(along.iter().skip(first).step_by(17));
                let (first, step) = if h.is_multiple_of(17) {
                    (if y.is_multiple_of(17) { 0 } else { w }, 1)
                } else {
                    ((0..17).find(|x| (x * h + y).is_multiple_of(17)).unwrap_or(w), 17)
                };
                some[1].extend(down.iter().skip(first).step_by(step));
            }
            some
        })
        .collect();
    let limit = |d: usize| {
        let places: usize = samples.iter().map(|s| s[d].len()).sum();
        let sample: Vec<f32> = samples.iter().flat_map(|s| &s[d]).copied().filter(|v| *v > 0.0).collect();
        let med = if sample.len() * 4 <= places { 0.0 } else { nth(&sample, sample.len() / 2) };
        (med * 5.0).max(3.0 / 255.0)
    };
    let limits = [limit(0), limit(1)];
    let (mut along, mut down) = (vec![0u8; w * h], vec![0u8; w * h]);
    along.par_chunks_mut(w * STRIP).zip(down.par_chunks_mut(w * STRIP)).enumerate().for_each_init(Strengths::default, |s, (strip, (along, down))| {
        s.fill(row, w, h, strip);
        above(&s.along, limits[0], along);
        above(&s.down, limits[1], down);
    });
    [along, down]
}

wide! {
    fn above(values: &[f32], limit: f32, out: &mut [u8]) {
        out.iter_mut().zip(values).for_each(|(o, v)| *o = (*v > limit) as u8);
    }
}

/// How strongly the pixels of a strip look like lines along the rows and down the columns.
#[derive(Default)]
struct Strengths {
    light: Vec<f32>,
    smooth: Vec<f32>,
    along: Vec<f32>,
    down: Vec<f32>,
}

impl Strengths {
    fn fill(&mut self, read: &impl Fn(usize, &mut [f32]), w: usize, h: usize, strip: usize) -> std::ops::Range<usize> {
        let ys = strip * STRIP..((strip + 1) * STRIP).min(h);
        let (from, to) = (ys.start.saturating_sub(3), (ys.end + 3).min(h));
        self.light.resize((to - from) * w, 0.0);
        self.smooth.resize((to - from) * w, 0.0);
        for (y, out) in (from..to).zip(self.light.chunks_exact_mut(w)) {
            read(y, out);
        }
        let light = &self.light;
        let row = |y: usize| &light[(y - from) * w..][..w];
        for v in [&mut self.along, &mut self.down] {
            v.clear();
            v.resize(ys.len() * w, 0.0);
        }
        // At the ends there are fewer than five.
        let few = |n: usize, i: usize, at: &dyn Fn(usize) -> f32| {
            let (a, b) = (i.saturating_sub(2), (i + 2).min(n - 1));
            (a..=b).map(at).sum::<f32>() / (b - a + 1) as f32
        };
        for (y, s) in (from..to).zip(self.smooth.chunks_exact_mut(w)) {
            let l = row(y);
            if w > 4 {
                means_of_five([l, &l[1..], &l[2..], &l[3..], &l[4..]], &mut s[2..w - 2]);
            }
            for x in (0..w).filter(|&x| x < 2 || x + 2 >= w) {
                s[x] = few(w, x, &|x| l[x]);
            }
        }
        for (y, out) in ys.clone().zip(self.along.chunks_exact_mut(w)).filter(|(y, _)| *y >= 3 && y + 3 < h) {
            let s = |y: usize| &self.smooth[(y - from) * w..][..w];
            dip([s(y - 3), s(y + 3)], [s(y - 1), s(y), s(y + 1)], row(y), out);
        }
        if w > 6 {
            let s = &mut self.smooth[..w];
            for (y, out) in ys.clone().zip(self.down.chunks_exact_mut(w)) {
                if y >= 2 && y + 2 < h {
                    means_of_five([row(y - 2), row(y - 1), row(y), row(y + 1), row(y + 2)], s);
                } else {
                    (0..w).for_each(|x| s[x] = few(h, y, &|y| row(y)[x]));
                }
                dip([s, &s[6..]], [&s[2..], &s[3..], &s[4..]], &row(y)[3..], &mut out[3..w - 3]);
            }
        }
        ys
    }
}

/// Finds a white item's edges on a white lid, as a person does by exaggerating contrast: a
/// paper edge casts a faint shadow line under the scanner's lamp, a few levels darker than the
/// paper on both sides. Looks within 25 mm of the printing for long thin dark lines parallel to
/// it (torn edges may zigzag within 1 mm); when only the top and bottom (tear) lines are seen,
/// their length gives the width. A line beside the item that goes on past its ends is a streak
/// from the scanner, not an edge. The edge facing the lamp can shine instead (see [`lit_edge`]):
/// it is looked for opposite a shadow. Torn or tilted edges are cut just inside, by 2 mm at most
/// and never within 1 mm of the printing, so no part of the line stays on the page. Run it on the scan as acquired: cleaning whitens the shadows.
pub fn find_item(img: &Image16, dpi: f32) -> Option<ItemEdges> {
    let ppmm = dpi / 25.4;
    let (fw, fh) = (img.width as usize, img.height as usize);
    let [cx0, cy0, cx1, cy1] = content_bounds(img, dpi)?;
    let reach = (25.0 * ppmm) as usize;
    let (rx0, ry0) = (cx0.saturating_sub(reach), cy0.saturating_sub(reach));
    let (rx1, ry1) = ((cx1 + reach).min(fw), (cy1 + reach).min(fh));
    let (w, h) = (rx1 - rx0, ry1 - ry0);
    let row = |y: usize, out: &mut [f32]| brightness(&img.data[((ry0 + y) * fw + rx0) * 4..][..w * 4], out);
    let [hr, columns] = ridges(&row, w, h);
    let (lx0, lx1, ly0, ly1) = (cx0 - rx0, cx1 - rx0, cy0 - ry0, cy1 - ry0);
    let band = (1.0 * ppmm).ceil() as usize;
    let gap = (1.0 * ppmm) as usize;
    // The nearest line searched: what lies within the band around it must not touch the printing,
    // or a printed rule or frame passes for the paper's edge.
    let off = gap + band;
    // The mark at row `a` of column `c`.
    let column = |a: usize, c: usize| columns[a * w + c];
    // Only the lines searched are laid out: those beside the content.
    let mut vr = vec![0u8; w * h];
    vr.par_chunks_mut(h).enumerate().filter(|(c, _)| *c < lx0.saturating_sub(off) + band || c + band >= lx1 + off).for_each(|(c, line)| {
        line.iter_mut().enumerate().for_each(|(a, v)| *v = column(a, c));
    });
    // Best line across `cross` lines (rows or columns) at positions `range` (moving away from
    // the content), scored by the share of positions along [lo, hi) hit within ±band. `hits`
    // holds one line after the other. Lines that `streak` knows are passed over.
    let line = |hits: &[u8], horizontal: bool, range: Vec<usize>, lo: usize, hi: usize, streak: &(dyn Fn(usize) -> bool + Sync)| -> Option<Line> {
        let (along, limit) = if horizontal { (w, h) } else { (h, w) };
        // Following a torn edge can lead anywhere.
        let hit = |a: usize, c: usize| if horizontal { hits[c * w + a] != 0 } else { column(a, c) != 0 };
        let span = lo.min(along)..hi.min(along);
        // How many hits each position has within the band, kept up to date from line to line.
        let mut near = vec![0u16; span.len()];
        let mut held = 0..0;
        for c in range {
            let (c0, c1) = (c.saturating_sub(band), (c + band).min(limit - 1));
            let want = c0..c1 + 1;
            for cc in held.clone().filter(|cc| !want.contains(cc)) {
                near.iter_mut().zip(&hits[cc * along..][span.clone()]).for_each(|(n, &v)| *n -= v as u16);
            }
            for cc in want.clone().filter(|cc| !held.contains(cc)) {
                near.iter_mut().zip(&hits[cc * along..][span.clone()]).for_each(|(n, &v)| *n += v as u16);
            }
            held = want;
            if near.iter().map(|&n| (n != 0) as u32).sum::<u32>() as usize * 100 < (hi - lo) * 35 {
                continue;
            }
            let cols: Vec<usize> = span.clone().filter(|&a| near[a - span.start] != 0).collect();
            if cols.len() * 100 >= (hi - lo) * 35 {
                // Settle on the line itself: the row (column) with the most hits in the band.
                let count = |cc: usize| (lo.min(along)..hi.min(along)).filter(|&a| hit(a, cc)).count();
                let c = (c.saturating_sub(band)..=(c + band).min(limit - 1)).max_by_key(|&cc| count(cc)).unwrap_or(c);
                if streak(c) {
                    continue;
                }
                // Extent along the line: follow the run of hits outward past the content, letting
                // it drift with a torn edge (re-centring on each hit), across gaps up to 4 mm.
                let ext = |dir: i64| {
                    let mut a = if dir < 0 { cols[0] as i64 } else { *cols.last().unwrap() as i64 };
                    let (mut cur, mut miss) = (c, 0);
                    while a + dir >= 0 && ((a + dir) as usize) < along && miss < band * 4 {
                        a += dir;
                        let (k0, k1) = (cur.saturating_sub(band), (cur + band).min(limit - 1));
                        match (k0..=k1).filter(|&cc| hit(a as usize, cc)).min_by_key(|&cc| cc.abs_diff(cur)) {
                            Some(cc) => {
                                cur = cc;
                                miss = 0;
                            }
                            None => miss += 1,
                        }
                    }
                    (a - dir * miss as i64) as usize
                };
                let (from, to) = (ext(-1), ext(1));
                // How far the line itself strays to either side between its ends, but for the odd
                // fibre: one bump in a tear must not cost a strip along the whole edge.
                let start = cols.iter().copied().filter(|&a| hit(a, c)).min_by_key(|a| a.abs_diff((lo + hi) / 2)).unwrap_or(cols[0]);
                let mut places = vec![c];
                let mut follow = |along: &mut dyn Iterator<Item = usize>| {
                    let mut cur = c;
                    for a in along {
                        let near = cur.saturating_sub(band)..=(cur + band).min(limit - 1);
                        if let Some(cc) = near.filter(|&cc| hit(a, cc)).min_by_key(|&cc| cc.abs_diff(cur)) {
                            cur = cc;
                            places.push(cc);
                        }
                    }
                };
                follow(&mut (start..=to.max(start)).filter(|&a| a < along));
                follow(&mut (from.min(start)..start).rev());
                places.sort_unstable();
                let odd = places.len() / 50;
                let strays = [places[odd].min(c), places[places.len() - 1 - odd].max(c)];
                return Some(Line { at: c, from, to, strays });
            }
        }
        None
    };
    let (top, bottom) = rayon::join(
        || line(&hr, true, (0..ly0.saturating_sub(off)).rev().collect(), lx0, lx1, &|_| false),
        || line(&hr, true, (ly1 + off..h).collect(), lx0, lx1, &|_| false),
    );
    let (top, bottom) = match (top, bottom) {
        (None, Some(b)) => (lit_edge(&row, (w, h), ppmm, 0..ly0.saturating_sub(off), true, (b.from, b.to)), Some(b)),
        (Some(t), None) => (Some(t), lit_edge(&row, (w, h), ppmm, ly1 + off..h, false, (t.from, t.to))),
        both => both,
    };
    // A dirty or uneven sensor draws lines down the whole scan, but an item's own edges end with
    // it: at its top and bottom where those were seen, else somewhere before the last 5 mm of the
    // search. `None` where too little is left to tell.
    let (clear, last) = ((2.0 * ppmm) as usize, (5.0 * ppmm) as usize);
    let goes_on = |c: usize, rows: std::ops::Range<usize>| {
        let near = c.saturating_sub(band)..(c + band + 1).min(w);
        (rows.len() > clear).then(|| rows.clone().filter(|&a| near.clone().any(|cc| column(a, cc) != 0)).count() * 100 >= rows.len() * 35)
    };
    let streak = |c: usize| {
        let above = goes_on(c, 0..top.map_or(last.min(ly0), |t| t.at).saturating_sub(if top.is_some() { clear } else { 0 }));
        let below = goes_on(c, bottom.map_or(h.saturating_sub(last).max(ly1), |b| b.at + clear).min(h)..h);
        (top.is_some() && above == Some(true))
            || (bottom.is_some() && below == Some(true))
            || (above.or(below) == Some(true) && below.or(above) == Some(true))
    };
    let (left, right) = rayon::join(
        || line(&vr, false, (0..lx0.saturating_sub(off)).rev().collect(), ly0, ly1, &streak),
        || line(&vr, false, (lx1 + off..w).collect(), ly0, ly1, &streak),
    );
    let m = (3.0 * ppmm) as usize;
    let from_lines = |f: fn(&Line) -> usize, pick: fn(usize, usize) -> usize| {
        match (top.as_ref().map(f), bottom.as_ref().map(f)) {
            (Some(a), Some(b)) => Some(pick(a, b)),
            (a, b) => a.or(b),
        }
    };
    // Just inside the line, past the soft side of its shadow.
    let (soft, most) = ((0.15 * ppmm).ceil() as usize + 1, (2.0 * ppmm) as usize);
    let after = |l: Line, printing: usize| (l.strays[1] + 1 + soft).min(l.at + most).min(printing.saturating_sub(gap)).max(l.at);
    let before = |l: Line, printing: usize| l.strays[0].saturating_sub(soft).max(l.at.saturating_sub(most)).max(printing + gap).min(l.at + 1);
    let x0 = left.map(|l| after(l, lx0)).or_else(|| from_lines(|l| l.from, usize::min)).filter(|&x| x <= lx0).unwrap_or(lx0.saturating_sub(m));
    let x1 = right.map(|l| before(l, lx1)).or_else(|| from_lines(|l| l.to + 1, usize::max)).filter(|&x| x >= lx1).unwrap_or((lx1 + m).min(w));
    let y0 = top.map(|l| after(l, ly0)).unwrap_or(ly0.saturating_sub(m));
    let y1 = bottom.map(|l| before(l, ly1)).unwrap_or((ly1 + m).min(h));
    let found = [left.is_some() || top.is_some() || bottom.is_some(), top.is_some(), right.is_some() || top.is_some() || bottom.is_some(), bottom.is_some()];
    Some(ItemEdges { rect: [rx0 + x0, ry0 + y0, rx0 + x1, ry0 + y1], found })
}

/// An edge of an item: where it lies, its ends along the other axis, and how far it strays to
/// either side of `at` between them.
#[derive(Clone, Copy)]
struct Line {
    at: usize,
    from: usize,
    to: usize,
    strays: [usize; 2],
}

/// The top (`up`) or bottom edge of an item as a faint bright line: where the paper's edge faces
/// the lamp it catches the light, often by less than one level of 255 and smeared over a
/// millimetre or two, so means over 1 mm squares are compared with those 3 mm above and below.
/// That little says nothing by itself: the line must lie over at least 60 % of `ends`, the ends of
/// the opposite edge, and hardly go on past them. Looks through `rows`, away from the printing, and
/// gives the line's middle, its ends and both sides, like the lines in [`find_item`].
fn lit_edge(row: &(impl Fn(usize, &mut [f32]) + Sync), (w, h): (usize, usize), ppmm: f32, rows: std::ops::Range<usize>, up: bool, ends: (usize, usize)) -> Option<Line> {
    let cell = (ppmm.round() as usize).max(1);
    let (gw, gh) = (w / cell, h / cell);
    let (from, to) = (rows.start.div_ceil(cell), (rows.end / cell).min(gh));
    let (a, b) = (ends.0 / cell, (ends.1 / cell + 1).min(gw));
    if to < from + 7 || b < a + 10 {
        return None;
    }
    let mut mean = vec![0f32; gw * (to - from)];
    mean.par_chunks_mut(gw).enumerate().for_each_init(
        || vec![0f32; w],
        |line, (i, out)| {
            for y in (from + i) * cell..(from + i + 1) * cell {
                row(y, line);
                out.iter_mut().zip(line.chunks_exact(cell)).for_each(|(o, px)| *o += px.iter().sum::<f32>());
            }
            out.iter_mut().for_each(|o| *o /= (cell * cell) as f32);
        },
    );
    let n = to - from;
    let rise = |y: usize, x: usize| mean[y * gw + x] - mean[(y - 3) * gw + x].max(mean[(y + 3) * gw + x]);
    let noise: Vec<f32> = (3..n - 3).flat_map(|y| (0..gw).map(move |x| (y, x))).map(|(y, x)| rise(y, x).abs()).collect();
    let limit = (nth(&noise, noise.len() / 2) * 5.0).max(0.25 / 255.0);
    let lit = |y: usize, x: usize| rise(y, x) > limit;
    // How many of the columns have the line within 1 mm of row `y`.
    let count = |y: usize, xs: std::ops::Range<usize>| xs.filter(|&x| (y.max(4) - 1..=(y + 1).min(n - 4)).any(|y| lit(y, x))).count();
    // The edges of a tilted item end up to a few millimetres apart.
    let slack = 4;
    let is_edge = |y: usize| {
        let (l, r) = (a.saturating_sub(slack), (b + slack).min(gw));
        count(y, a..b) * 100 >= (b - a) * 60 && (count(y, 0..l) + count(y, r..gw)) * 100 <= (l + gw - r) * 20
    };
    let mut out: Vec<usize> = (3..n - 3).collect();
    if up {
        out.reverse();
    }
    let run: Vec<usize> = out.into_iter().skip_while(|&y| !is_edge(y)).take_while(|&y| is_edge(y)).collect();
    // Tilted lines cross several rows: those with a fair part of it.
    let fair: Vec<usize> = run.iter().copied().filter(|&y| (a..b).filter(|&x| lit(y, x)).count() * 10 >= b - a).collect();
    let (y0, y1) = (*fair.iter().min()?, *fair.iter().max()?);
    let on = |x: &usize| run.iter().any(|&y| lit(y, *x));
    let first = (a.saturating_sub(slack)..b).find(on)?;
    let last = (a..(b + slack).min(gw)).rev().find(on)?;
    // To the row: where the squares it lies in are brighter than the paper beyond them. Darker
    // spots count as paper.
    let rows = (from + y0 - 1) * cell..(from + y1 + 2) * cell;
    let paper = {
        let around: Vec<f32> = [y0 - 3, y1 + 3].iter().flat_map(|&y| &mean[y * gw + a..y * gw + b]).copied().collect();
        nth(&around, b - a)
    };
    let mut line = vec![0f32; w];
    let mut shine = |y: usize| {
        row(y, &mut line);
        line[a * cell..b * cell].iter().map(|v| (v - paper).max(0.0)).sum::<f32>()
    };
    let beyond = shine((from + if up { y1 + 3 } else { y0 - 3 }) * cell + cell / 2);
    let lights: Vec<f32> = rows.clone().map(|y| shine(y) - beyond).collect();
    let enough = lights.iter().copied().fold(0.0, f32::max) * 0.25;
    let bright = |(_, l): &(usize, &f32)| **l > enough;
    let strays = [rows.start + lights.iter().enumerate().find(bright)?.0, rows.start + lights.iter().enumerate().rev().find(bright)?.0];
    Some(Line { at: (strays[0] + strays[1]) / 2, from: first * cell, to: (last + 1) * cell - 1, strays })
}

#[cfg(test)]
mod item_edge_tests {
    use super::*;

    const PAPER: i32 = 62_000;

    /// A scan of a white lid at 100 dpi with a little noise, and lines of "printing" at
    /// x 260..440, y 300..600.
    fn scan() -> Image16 {
        let (w, h) = (700u32, 900u32);
        let mut img = Image16 { width: w, height: h, data: vec![u16::MAX; (w * h * 4) as usize], srgb: true };
        let mut seed = 7u32;
        for y in 0..h as usize {
            for x in 0..w as usize {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let ink = (260..440).contains(&x) && (300..600).contains(&y) && (y - 300) % 20 < 8 && x % 8 < 5;
                let v = if ink { 6_000 } else { PAPER + (seed % 512) as i32 - 256 };
                img.data[(y * w as usize + x) * 4..][..3].fill(v as u16);
            }
        }
        img
    }

    /// Darkens a line one pixel wide by 8 levels of 255.
    fn shadow(img: &mut Image16, xs: std::ops::Range<usize>, ys: std::ops::Range<usize>) {
        for y in ys {
            for x in xs.clone() {
                img.data[(y * img.width as usize + x) * 4..][..3].iter_mut().for_each(|v| *v -= 8 * 257);
            }
        }
    }

    fn turned(img: &Image16) -> Image16 {
        let (w, h) = (img.width as usize, img.height as usize);
        let data = (0..w).flat_map(|x| (0..h).flat_map(move |y| img.data[(y * w + x) * 4..][..4].iter().copied())).collect();
        Image16 { width: img.height, height: img.width, data, srgb: img.srgb }
    }

    fn near(a: usize, b: usize) -> bool {
        a.abs_diff(b) <= 4
    }

    #[test]
    fn side_edges_are_found_by_their_own_shadows() {
        let mut img = scan();
        shadow(&mut img, 200..201, 240..680);
        shadow(&mut img, 519..520, 240..680);
        let e = find_item(&img, 100.0).unwrap();
        assert_eq!(e.found, [true, false, true, false]);
        assert!(near(e.rect[0], 200) && near(e.rect[2], 520), "{e:?}");
    }

    #[test]
    fn an_item_lying_on_its_side_has_the_same_edges() {
        let mut img = scan();
        shadow(&mut img, 200..520, 240..241);
        shadow(&mut img, 200..520, 679..680);
        let up = find_item(&img, 100.0).unwrap();
        let side = find_item(&turned(&img), 100.0).unwrap();
        assert!(near(up.rect[1], 240) && near(up.rect[3], 680), "{up:?}");
        assert!(near(side.rect[0], 240) && near(side.rect[2], 680), "{side:?}");
    }

    #[test]
    fn streaks_down_the_whole_scan_are_not_edges() {
        // Alone they leave the usual margin.
        let plain = find_item(&scan(), 100.0).unwrap();
        assert_eq!(plain.found, [false; 4]);
        let mut img = scan();
        shadow(&mut img, 230..231, 0..900);
        shadow(&mut img, 470..471, 0..900);
        assert_eq!(find_item(&img, 100.0).unwrap(), plain);
        // The bottom edge still gives the width, and an edge behind a streak is still found.
        shadow(&mut img, 200..520, 679..680);
        let e = find_item(&img, 100.0).unwrap();
        assert!(near(e.rect[0], 200) && near(e.rect[2], 520) && near(e.rect[3], 680), "{e:?}");
        shadow(&mut img, 519..520, 240..680);
        let e = find_item(&img, 100.0).unwrap();
        assert!(near(e.rect[0], 200) && near(e.rect[2], 520), "{e:?}");
    }

    /// Brightens a band by `by` of 65535, sloping down 1 in 100.
    fn shine(img: &mut Image16, xs: std::ops::Range<usize>, y: usize, by: u16) {
        for x in xs.clone() {
            for y in y + (x - xs.start) / 100..y + (x - xs.start) / 100 + 6 {
                img.data[(y * img.width as usize + x) * 4..][..3].iter_mut().for_each(|v| *v += by);
            }
        }
    }

    #[test]
    fn an_edge_that_shines_is_found_opposite_a_shadow() {
        let mut img = scan();
        shadow(&mut img, 200..520, 679..680);
        shine(&mut img, 206..526, 240, 600);
        let e = find_item(&img, 100.0).unwrap();
        assert_eq!(e.found, [true; 4]);
        assert!((240..=254).contains(&e.rect[1]) && near(e.rect[0], 200) && e.rect[2].abs_diff(526) <= 6 && near(e.rect[3], 680), "{e:?}");
        // The same with the lamp on the other side.
        let mut img = scan();
        shadow(&mut img, 200..520, 240..241);
        shine(&mut img, 200..520, 650, 600);
        let e = find_item(&img, 100.0).unwrap();
        assert!(near(e.rect[1], 240) && (640..=659).contains(&e.rect[3]), "{e:?}");
    }

    #[test]
    fn other_bright_lines_are_not_edges() {
        let mut img = scan();
        shadow(&mut img, 200..520, 679..680);
        let plain = find_item(&img, 100.0).unwrap();
        assert_eq!(plain.found, [true, false, true, true]);
        // Across the whole glass, much shorter than the item, or beside it.
        for xs in [0..700, 200..300, 480..700] {
            let mut img = img.clone();
            shine(&mut img, xs.clone(), 240, 600);
            assert_eq!(find_item(&img, 100.0).unwrap(), plain, "{xs:?}");
        }
        // Without a shadow on the other side nothing says how long it should be.
        let mut img = scan();
        shine(&mut img, 200..520, 240, 600);
        assert_eq!(find_item(&img, 100.0).unwrap().found, [false; 4]);
    }

    #[test]
    fn a_printed_frame_is_not_the_paper() {
        let mut img = scan();
        let w = img.width as usize;
        for (x, y) in (240..460).flat_map(|x| [(x, 280), (x, 281), (x, 620), (x, 621)]).chain((280..622).flat_map(|y| [(240, y), (241, y), (460, y), (461, y)])) {
            img.data[(y * w + x) * 4..][..3].fill(6_000);
        }
        assert_eq!(find_item(&img, 100.0).unwrap().found, [false; 4]);
        shadow(&mut img, 200..201, 240..680);
        shadow(&mut img, 519..520, 240..680);
        let e = find_item(&img, 100.0).unwrap();
        assert!(near(e.rect[0], 200) && near(e.rect[2], 520), "{e:?}");
    }

    #[test]
    fn nothing_of_a_torn_edge_stays_on_the_page() {
        // A zigzag of 1.5 mm, sloping by another half.
        let mut img = scan();
        let tear = |x: usize| 660 + (x % 12).abs_diff(6usize) + (x - 200) / 160;
        for x in 200..520 {
            shadow(&mut img, x..x + 1, tear(x)..tear(x) + 1);
        }
        for (img, side) in [(img.clone(), 3), (turned(&img), 2)] {
            let e = find_item(&img, 100.0).unwrap();
            assert!(e.found[side] && (650..=660).contains(&e.rect[side]), "{e:?}");
        }
    }

    #[test]
    fn a_clean_white_scan_shows_its_edges_as_well() {
        // The scanner made lid and paper one even white; the print has soft edges.
        let mut img = scan();
        for p in img.data.chunks_exact_mut(4).filter(|p| p[0] > 50_000) {
            p[..3].fill(PAPER as u16);
        }
        let hard = img.clone();
        for i in (4..img.data.len() - 4).filter(|i| i % 4 != 3) {
            img.data[i] = ((hard.data[i - 4] as u32 + 2 * hard.data[i] as u32 + hard.data[i + 4] as u32) / 4) as u16;
        }
        assert_eq!(find_item(&img, 100.0).unwrap().found, [false; 4]);
        shadow(&mut img, 200..520, 660..661);
        let e = find_item(&img, 100.0).unwrap();
        assert!(e.found[3] && near(e.rect[3], 660) && near(e.rect[0], 200) && near(e.rect[2], 520), "{e:?}");
    }

    #[test]
    fn a_tilted_receipt_is_straightened_before_it_is_measured() {
        // 57 × 110 mm at 200 dpi, 3° askew, with print, a rule and two torn ends.
        let (w, h, mm) = (1000usize, 1400usize, 200.0 / 25.4);
        let (bw, bh) = (57.0 * mm, 110.0 * mm);
        let (s, c) = 3f32.to_radians().sin_cos();
        let mut data = vec![u16::MAX; w * h * 4];
        for (i, p) in data.chunks_exact_mut(4).enumerate() {
            let (dx, dy) = ((i % w) as f32 - 480.0, (i / w) as f32 - 690.0);
            let (u, v) = (dx * c + dy * s + bw / 2.0, dy * c - dx * s + bh / 2.0);
            let tear = (u % 12.0 - 6.0).abs() / 3.0;
            let print = (6.0 * mm..bw - 6.0 * mm).contains(&u) && (12.0 * mm..bh - 12.0 * mm).contains(&v);
            let on = (0.0..bw).contains(&u);
            p[..3].fill(if print && (v % 32.0 < 14.0 && u % 16.0 < 10.0 || v % 160.0 < 3.0) {
                9_000
            } else if on && ((v - tear).abs() < 1.0 || (v - bh + tear).abs() < 1.0) {
                62_000 - 10 * 257
            } else {
                62_000
            });
        }
        let img = Image16 { width: w as u32, height: h as u32, data, srgb: true };
        let opts = crate::PageOptions { straighten: true, crop: true, profile: crate::ItemProfile::Receipt, ..Default::default() };
        let (fit, _) = crate::fit_scan(&img, 200.0, opts);
        assert!((fit.angle_deg - 3.0).abs() < 0.1, "{fit:?}");
        let e = find_item(&crate::straighten(&img, &crate::PageFit { crop: [0.0, 0.0, w as f32, h as f32], ..fit }), 200.0).unwrap();
        let (ew, eh) = ((e.rect[2] - e.rect[0]) as f32 / mm, (e.rect[3] - e.rect[1]) as f32 / mm);
        assert!((ew - 57.0).abs() < 1.0 && (108.0..=110.0).contains(&eh), "{ew} × {eh} mm, {e:?}");
    }

    #[test]
    fn trimming_keeps_away_from_the_printing() {
        // Torn 1.5 mm below the printing, but at one corner right up to it.
        let mut img = scan();
        for x in 200..520 {
            let y = 589 + ((x - 200) / 10).min(4);
            shadow(&mut img, x..x + 1, y..y + 1);
        }
        let printing = content_bounds(&img, 100.0).unwrap()[3];
        let e = find_item(&img, 100.0).unwrap();
        assert!(e.found[3] && e.rect[3] >= printing + 3, "{printing} {e:?}");
    }

    #[test]
    fn printing_is_never_cut() {
        let mut img = scan();
        shadow(&mut img, 200..201, 240..680);
        shadow(&mut img, 350..351, 0..900);
        for e in [find_item(&img, 100.0).unwrap(), find_item(&turned(&img), 100.0).unwrap()] {
            let [a, b] = if e.rect[2] - e.rect[0] < e.rect[3] - e.rect[1] { [[260, 440], [300, 600]] } else { [[300, 600], [260, 440]] };
            assert!(e.rect[0] <= a[0] && e.rect[2] >= a[1] - 3 && e.rect[1] <= b[0] && e.rect[3] >= b[1] - 12, "{e:?}");
        }
    }
}

#[cfg(test)]
mod speck_scanline_tests {
    use super::*;

    fn white_page(w: u32, h: u32) -> Image16 {
        Image16 { width: w, height: h, data: vec![u16::MAX; (w * h * 4) as usize], srgb: true }
    }

    fn set_px(img: &mut Image16, x: u32, y: u32, v: u16) {
        let i = ((y * img.width + x) * 4) as usize;
        img.data[i] = v;
        img.data[i + 1] = v;
        img.data[i + 2] = v;
    }

    #[test]
    fn scanline_speck_detector_handles_checkerboards_solid_black_and_preserves_decimals() {
        // 1. Positive test: isolated 2×2 dust speck on clean white paper is removed.
        let mut img = white_page(200, 200);
        for y in 100..102 {
            for x in 100..102 {
                set_px(&mut img, x, y, 2000);
            }
        }
        // Preservation: tiny decimal point right beside a digit ("3.14") must stay untouched.
        for y in 40..60 {
            for x in 40..48 {
                set_px(&mut img, x, y, 1000);
            }
            for x in 56..64 {
                set_px(&mut img, x, y, 1000);
            }
        }
        // Decimal point 2×2 px at (51..53, 57..59) within reach of the digits.
        for y in 57..59 {
            for x in 51..53 {
                set_px(&mut img, x, y, 1000);
            }
        }
        // Preservation: 1-px checkerboard region (8-connected single large component) must not be erased.
        for y in 140..170 {
            for x in 20..50 {
                if (x + y) % 2 == 0 {
                    set_px(&mut img, x, y, 1000);
                }
            }
        }
        // Preservation: solid black block must not blow up stack or be erased.
        for y in 140..180 {
            for x in 140..180 {
                set_px(&mut img, x, y, 0);
            }
        }
        let removed = remove_specks_at(&mut img, 300.0, Strength::Normal);
        assert_eq!(removed, 1, "only the isolated dust speck should be removed");
        assert_eq!(img.data[(100 * 200 + 100) * 4], u16::MAX, "isolated speck must be whitened");
        assert_eq!(img.data[(57 * 200 + 51) * 4], 1000, "decimal point next to digits must stay");
        assert_eq!(img.data[(150 * 200 + 30) * 4], 1000, "8-connected checkerboard must stay");
        assert_eq!(img.data[(160 * 200 + 160) * 4], 0, "solid black region must stay");
    }
}
