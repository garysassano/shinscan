//! Straighten and crop document scans.
//!
//! The skew angle is the rotation that makes edge pixels line up best (sharpest projection
//! profile of horizontal and vertical edges: text lines, rules and page edges all count). Page
//! edges are long, unbroken lines in the straightened frame with nothing but lid outside them; a
//! side with no such line keeps the scan boundary, so a page that fills the glass, or white paper
//! on a white lid, is straightened but never cut into.

use rayon::prelude::*;

use crate::{Image16, NativePixelLayout, Pixels};
use crate::wide::{to_u16, wide};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageFit {
    /// The page's measured clockwise tilt in the scan, in degrees (also when not straightening).
    pub measured_deg: f32,
    /// The rotation applied: `measured_deg` when straightening, otherwise 0.
    pub angle_deg: f32,
    /// Crop in the straightened frame (rotation about the image centre), full-resolution
    /// pixels: left, top, right, bottom.
    pub crop: [f32; 4],
    /// Which sides were cut at a detected page edge (left, top, right, bottom).
    pub edges: [bool; 4],
}

impl PageFit {
    pub fn is_noop<'a>(&self, img: impl Into<Pixels<'a>>) -> bool {
        let img = img.into();
        self.angle_deg.abs() < 0.05 && self.crop == [0.0, 0.0, img.width as f32, img.height as f32]
    }
}

/// Largest skew searched, in degrees.
const MAX_SKEW: f32 = 20.0;

struct Work {
    w: usize,
    h: usize,
    /// Full-resolution pixels per working pixel.
    f: usize,
    lum: Vec<f32>,
}

wide! {
    /// Adds the brightness of every `f` pixels of a row to one sum each.
    fn add_brightness(rgba: &[u16], f: usize, sums: &mut [u64]) {
        for (px, sum) in rgba.as_chunks::<4>().0.chunks_exact(f).zip(sums) {
            // Thirty pixels at 1200 dpi: far from overflowing.
            let s: u32 = px.iter().map(|p| (2126 * p[0] as u32 + 7152 * p[1] as u32 + 722 * p[2] as u32) / 10000).sum();
            *sum += s as u64;
        }
    }
}

fn work(img: Pixels) -> Work {
    let (fw, fh) = (img.width as usize, img.height as usize);
    let f = fw.max(fh).div_ceil(1000).max(1);
    let (w, h) = (fw / f, fh / f);
    let mut lum = vec![0f32; w * h];
    lum.par_chunks_mut(w.max(1)).enumerate().for_each_init(
        || (vec![0u64; w], Vec::new()),
        |(sums, room), (y, out)| {
            sums.fill(0);
            (y * f..(y + 1) * f).for_each(|yy| add_brightness(img.row(yy, 0, w * f, room), f, sums));
            out.iter_mut().zip(sums).for_each(|(o, s)| *o = *s as f32 / (f * f) as f32 / 65535.0);
        },
    );
    Work { w, h, f, lum }
}

/// Edge pixels: position and whether the edge is horizontal (a step in y).
fn edges(wk: &Work) -> Vec<(f32, f32, bool)> {
    let (w, h, l) = (wk.w, wk.h, &wk.lum);
    let rows: Vec<Vec<(f32, f32, bool)>> = (2..h.saturating_sub(2))
        .into_par_iter()
        .with_min_len(16)
        .map(|y| {
            let row = |y: usize| &l[y * w..][..w];
            let (a, b, c) = (row(y - 1), row(y), row(y + 1));
            let mut out = Vec::new();
            for x in 2..w.saturating_sub(2) {
                let gx = (a[x + 1] + 2.0 * b[x + 1] + c[x + 1]) - (a[x - 1] + 2.0 * b[x - 1] + c[x - 1]);
                let gy = (c[x - 1] + 2.0 * c[x] + c[x + 1]) - (a[x - 1] + 2.0 * a[x] + a[x + 1]);
                if gx * gx + gy * gy > 0.15 * 0.15 {
                    out.push((x as f32 + 0.5, y as f32 + 0.5, gy.abs() > gx.abs()));
                }
            }
            out
        })
        .collect();
    rows.concat()
}

/// Edge pixels as offsets from the centre: those of horizontal edges, then of vertical ones.
struct Offsets([(Vec<f32>, Vec<f32>); 2]);

impl Offsets {
    fn new(pts: &[(f32, f32, bool)], (cx, cy): (f32, f32)) -> Self {
        Self([true, false].map(|kind| pts.iter().filter(|p| p.2 == kind).map(|&(x, y, _)| (x - cx, y - cy)).unzip()))
    }
}

wide! {
    /// Counts points by `x·a + y·b`, from the middle of `bins`.
    fn project(xs: &[f32], ys: &[f32], a: f32, b: f32, bins: &mut [u32]) {
        let middle = bins.len() as f32 / 2.0;
        for (xs, ys) in xs.chunks(64).zip(ys.chunks(64)) {
            let mut at = [0i32; 64];
            for ((at, x), y) in at.iter_mut().zip(xs).zip(ys) {
                *at = (x * a + y * b + middle) as i32;
            }
            for &i in &at[..xs.len()] {
                if let Some(n) = bins.get_mut(i.max(0) as usize) {
                    *n += 1;
                }
            }
        }
    }
}

/// How sharply edges line up when turned back by `deg`.
fn score(Offsets([level, upright]): &Offsets, deg: f32, n: usize) -> f64 {
    let (s, c) = deg.to_radians().sin_cos();
    let mut sum = 0;
    for ((xs, ys), a, b) in [(level, -s, c), (upright, c, s)] {
        let mut bins = vec![0u32; n];
        project(xs, ys, a, b, &mut bins);
        sum += bins.iter().map(|&k| k as u64 * k as u64).sum::<u64>();
    }
    sum as f64
}

fn skew(pts: &[(f32, f32, bool)], wk: &Work) -> f32 {
    if pts.len() < 30 { return 0.0; }
    let pts = Offsets::new(pts, (wk.w as f32 / 2.0, wk.h as f32 / 2.0));
    let n = ((wk.w * wk.w + wk.h * wk.h) as f32).sqrt() as usize + 2;
    let best = |from: f32, to: f32, step: f32| {
        let k = ((to - from) / step).round() as i32;
        (0..=k).into_par_iter().map(|i| from + i as f32 * step).map(|d| (score(&pts, d, n), d)).reduce(|| (f64::MIN, 0.0), |a, b| if b.0 > a.0 { b } else { a }).1
    };
    let coarse = best(-MAX_SKEW, MAX_SKEW, 0.2);
    let fine = best(coarse - 0.25, coarse + 0.25, 0.01);
    if fine.abs() < 0.02 { 0.0 } else { fine }
}

/// The scanner frame can outvote the tilt of a small piece of paper.
pub(crate) fn item_skew(img: Pixels, [l, t, r, b]: [usize; 4]) -> f32 {
    let wk = work(img);
    let mut pts = edges(&wk);
    pts.retain(|&(x, y, _)| {
        let (x, y) = (x as usize * wk.f, y as usize * wk.f);
        (l..r).contains(&x) && (t..b).contains(&y)
    });
    skew(&pts, &wk)
}

/// Longest run of set cells along a line, bridging gaps up to `gap`.
fn longest_run(cells: impl Iterator<Item = bool>, gap: usize) -> usize {
    let (mut best, mut run, mut miss) = (0, 0, 0);
    for on in cells {
        if on {
            run += 1 + miss;
            miss = 0;
            best = best.max(run);
        } else if run > 0 {
            miss += 1;
            if miss > gap {
                run = 0;
                miss = 0;
            }
        }
    }
    best
}

/// How an item placed on a sheet (e.g. a receipt on A4) is stored and exported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SheetMode {
    /// PDF page MediaBox is the chosen sheet while the embedded image keeps the
    /// item's exact cropped pixel boundaries at 1:1 physical size.
    #[default]
    Embed,
    /// Rasterizes and blends the item seamlessly onto a solid white sheet buffer.
    Blend,
}

/// Orientation of the output sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SheetOrientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

/// Where a smaller item sits on the output sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SheetAlign {
    #[default]
    Center,
    TopCenter,
    TopLeft,
}

/// Whether an item fits a sheet, half a millimetre over allowed.
pub fn fits_sheet(sheet_mm: (f32, f32), item_mm: (f32, f32)) -> bool {
    item_mm.0 <= sheet_mm.0 + 0.5 && item_mm.1 <= sheet_mm.1 + 0.5
}

/// Resolves the output sheet dimensions (width, height in mm) for `orientation` and `item_mm`.
/// An item that only fits the other way around gets the sheet that way: nothing is ever scaled,
/// so the asked one could not hold it.
pub fn resolve_sheet_mm(paper: (f32, f32), orientation: SheetOrientation, item_mm: (f32, f32)) -> (f32, f32) {
    let (short, long) = (paper.0.min(paper.1), paper.0.max(paper.1));
    let (asked, other) = match orientation {
        SheetOrientation::Landscape => ((long, short), (short, long)),
        SheetOrientation::Portrait | SheetOrientation::Auto => ((short, long), (long, short)),
    };
    if !fits_sheet(asked, item_mm) && fits_sheet(other, item_mm) { other } else { asked }
}

/// Top-left offset (in mm) of an `item_mm` rectangle placed inside `sheet_mm` according to `align`.
pub fn sheet_offset_mm(sheet_mm: (f32, f32), item_mm: (f32, f32), align: SheetAlign) -> (f32, f32) {
    let rem_x = (sheet_mm.0 - item_mm.0).max(0.0);
    let rem_y = (sheet_mm.1 - item_mm.1).max(0.0);
    let margin = 10.0_f32;
    match align {
        SheetAlign::Center => (rem_x * 0.5, rem_y * 0.5),
        SheetAlign::TopCenter => (rem_x * 0.5, margin.min(rem_y * 0.5)),
        SheetAlign::TopLeft => (margin.min(rem_x * 0.5), margin.min(rem_y * 0.5)),
    }
}

/// Per-page output color mode applied non-destructively from the raw original scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OutputColor {
    /// Keep full RGB color (default whenever meaningful color is present).
    #[default]
    Color,
    /// Neutral 256-level grayscale (preserves anti-aliased text and shaded tones).
    Gray,
    /// High-contrast crisp black-and-white document mode (pure white paper, solid black ink).
    BlackAndWhite,
}

/// Brightness of the paper around each cell of `stride`² pixels, bridging thick black text over
/// about 10 mm. `row` gives the brightness of a row of pixels.
pub(crate) struct LocalPaper {
    stride: usize,
    w: usize,
    level: Vec<f32>,
}

wide! {
    /// Sums the values above 0.35 within `r` of each place, and counts them.
    fn bright_along(row: &[f32], r: usize, sum: &mut [f32], count: &mut [f32]) {
        // Beyond the ends nothing is added.
        let mut wide = vec![0f32; row.len() + 2 * r];
        wide[r..r + row.len()].copy_from_slice(row);
        sum.fill(0.0);
        count.fill(0.0);
        for d in 0..=2 * r {
            for ((s, n), v) in sum.iter_mut().zip(&mut *count).zip(&wide[d..]) {
                let on = *v > 0.35;
                *s += if on { *v } else { 0.0 };
                *n += if on { 1.0 } else { 0.0 };
            }
        }
    }
}

wide! {
    fn add(sum: &mut [f32], row: &[f32]) {
        sum.iter_mut().zip(row).for_each(|(s, v)| *s += v);
    }
}

impl LocalPaper {
    pub fn new(w: usize, h: usize, dpi: f32, row: impl Fn(usize, &mut [f32]) + Sync) -> Self {
        // Downsample luminance to about 75 dpi: the brightest pixel of each cell.
        let stride = ((dpi / 75.0).round() as usize).clamp(1, 8);
        let (sw, sh) = (w.div_ceil(stride), h.div_ceil(stride));
        let r = (((10.0 * dpi / 25.4) / stride as f32).round() as usize).clamp(2, 24);
        let mut along = vec![0f32; sw * sh];
        along.par_chunks_mut(sw).enumerate().for_each_init(
            || (vec![0f32; w], vec![0f32; w], vec![0f32; sw], vec![0f32; sw]),
            |(line, most, cells, count), (sy, out)| {
                most.fill(0.0);
                for y in sy * stride..((sy + 1) * stride).min(h) {
                    row(y, line);
                    crate::planes::higher(most, line);
                }
                for (cell, px) in cells.iter_mut().zip(most.chunks(stride)) {
                    *cell = px.iter().fold(0.0, |a: f32, &b| if b > a { b } else { a });
                }
                bright_along(cells, r, out, count);
                out.iter_mut().zip(count).for_each(|(s, n)| *s = if *n > 0.0 { *s / *n } else { 0.85 });
            },
        );
        let mut level = vec![0f32; sw * sh];
        level.par_chunks_mut(sw).enumerate().for_each(|(y, out)| {
            let (a, b) = (y.saturating_sub(r), (y + r).min(sh - 1));
            (a..=b).for_each(|y| add(out, &along[y * sw..][..sw]));
            out.iter_mut().for_each(|v| *v = (*v / (b - a + 1) as f32).clamp(0.45, 1.0));
        });
        Self { stride, w: sw, level }
    }

    /// The level for every pixel of row `y`.
    pub fn row(&self, y: usize, out: &mut [f32]) {
        let cells = &self.level[y / self.stride * self.w..][..self.w];
        out.chunks_mut(self.stride).zip(cells).for_each(|(px, v)| px.fill(*v));
    }
}

wide! {
    /// The brightness black and white goes by, of pixels of `N` samples.
    pub(crate) fn weigh<const N: usize>(px: &[u16], out: &mut [f32]) {
        for (p, out) in px.as_chunks::<N>().0.iter().zip(out) {
            *out = (54.0 * p[0] as f32 + 183.0 * p[1] as f32 + 19.0 * p[2] as f32) / (256.0 * 65535.0);
        }
    }
}

wide! {
    fn black_or_white(px: &mut [u16], light: &[f32], paper: &[f32]) {
        for ((p, l), paper) in px.as_chunks_mut::<4>().0.iter_mut().zip(light).zip(paper) {
            let out = ((l / paper - 0.56) / (0.72 - 0.56)).clamp(0.0, 1.0);
            let v = to_u16(out * 65535.0);
            *p = [v, v, v, p[3]];
        }
    }
}

/// Gives every pixel its brightness as its color.
pub fn to_gray(img: &mut Image16) {
    img.data.par_chunks_mut(1 << 16).for_each(gray);
}

wide! {
    pub(crate) fn gray(rgba: &mut [u16]) {
        for p in rgba.as_chunks_mut::<4>().0 {
            let gray = ((54 * p[0] as u32 + 183 * p[1] as u32 + 19 * p[2] as u32 + 128) / 256) as u16;
            *p = [gray, gray, gray, p[3]];
        }
    }
}

/// Converts `img` in place to crisp high-contrast black & white, normalizing against local
/// illumination so folded or slightly shaded paper stays clean white while text stays sharp.
pub fn to_black_and_white(img: &mut Image16, dpi: f32) {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 {
        return;
    }
    let paper = LocalPaper::new(w, h, dpi, |y, out| weigh::<4>(&img.data[y * w * 4..][..w * 4], out));
    // Crisp soft-knee threshold: ink below 0.56 of local paper -> pure black, above 0.72 -> pure white.
    img.data.par_chunks_mut(w * 4).enumerate().for_each_init(
        || (vec![0f32; w], vec![0f32; w]),
        |(light, level), (y, row)| {
            weigh::<4>(row, light);
            paper.row(y, level);
            black_or_white(row, light, level);
        },
    );
}

/// What to fix: either part can be turned off.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PageOptions {
    /// A physical item on the glass, independent of the output sheet.
    pub profile: crate::ItemProfile,
    /// Per-page output color mode (`Color`, `Gray`, or `BlackAndWhite`).
    pub color: OutputColor,
    pub straighten: bool,
    /// Explicit manual clockwise tilt correction in degrees (`-15.0..=15.0`).
    /// When `Some`, overrides auto-straighten's measured skew (even if `straighten` is false).
    pub manual_angle_deg: Option<f32>,
    pub crop: bool,
    /// Place the page at actual size on paper of this size in mm (e.g. a receipt on A4).
    pub paper: Option<(f32, f32)>,
    /// Embed the cropped item inside the PDF sheet or blend it onto a white sheet buffer.
    pub sheet_mode: SheetMode,
    /// Auto, Portrait, or Landscape sheet orientation.
    pub sheet_orientation: SheetOrientation,
    /// Where a smaller item sits on the sheet.
    pub sheet_align: SheetAlign,
    /// Remove muted warm stains: staple rust, foxing ([`crate::remove_stains`]).
    pub stains: bool,
    /// Whiten dust, specks and hairs ([`crate::remove_dust`]).
    pub despeckle: bool,
    /// Paper to white ([`crate::PaperInk::whiten`]).
    pub clean: bool,
    /// The darkest ink to black ([`crate::PaperInk::darken`]).
    pub darken: bool,
    /// How hard `clean` and `darken` work.
    pub strength: crate::Strength,
    /// Descreen, grain reduction and sharpening, after every page fix ([`crate::apply_filters`]).
    pub filters: crate::Filters,
    /// Move the content to the middle of the page ([`crate::center_content`]).
    pub center: bool,
    /// The sheet was fed through a feeder that centres it across the scan width, rather than
    /// laid in the glass corner: page framing centres the sheet window ([`crate::place_on_paper`]).
    pub fed: bool,
    /// Turn the page so its text is upright (whole quarter turns, lossless; [`crate::upright`]).
    pub upright: bool,
}

impl PageOptions {
    /// Whether any page fix (not counting filters) is asked for.
    pub fn fixes(&self) -> bool {
        self.color != OutputColor::Color
            || self.straighten
            || self.manual_angle_deg.is_some_and(|a| a.abs() >= 0.005)
            || self.upright
            || self.crop
            || self.stains
            || self.despeckle
            || self.clean
            || self.darken
            || self.center
            || self.paper.is_some()
    }
}

pub fn find_page<'a>(img: impl Into<Pixels<'a>>) -> PageFit {
    find_page_with(img, PageOptions { straighten: true, crop: true, paper: None, stains: false, despeckle: false, clean: false, center: false, fed: false, upright: false, ..Default::default() })
}

pub fn find_page_with<'a>(img: impl Into<Pixels<'a>>, opts: PageOptions) -> PageFit {
    find_page_at(img.into(), opts, None)
}

/// Keep a reliable local angle even if the item's faint outline was incomplete.
/// The edge maps and crop must be built in the same rotated coordinate system.
pub(crate) fn find_page_at(img: Pixels, opts: PageOptions, local_angle: Option<f32>) -> PageFit {
    let full = [0.0, 0.0, img.width as f32, img.height as f32];
    let wk = work(img);
    if wk.w < 32 || wk.h < 32 {
        return PageFit { measured_deg: 0.0, angle_deg: 0.0, crop: full, edges: [false; 4] };
    }
    let pts = edges(&wk);
    let measured = local_angle.unwrap_or_else(|| {
        let all = skew(&pts, &wk);
        // Glass ends in dark straight lines, and they outvote a sheet with little on it.
        let rim = (wk.w.min(wk.h) / 80) as f32;
        let own = |p: &(f32, f32, bool)| p.0 >= rim && p.1 >= rim && p.0 < wk.w as f32 - rim && p.1 < wk.h as f32 - rim;
        if opts.fed || all.abs() >= 0.2 || pts.iter().filter(|p| !own(p)).count() * 20 < pts.len() {
            return all;
        }
        let own: Vec<_> = pts.iter().copied().filter(own).collect();
        let tilt = skew(&own, &wk);
        if tilt.abs() >= 0.3 { tilt } else { all }
    });
    let angle = if let Some(manual) = opts.manual_angle_deg {
        manual.clamp(-15.0, 15.0)
    } else if opts.straighten {
        measured
    } else {
        0.0
    };
    if !opts.crop {
        return PageFit { measured_deg: measured, angle_deg: angle, crop: full, edges: [false; 4] };
    }

    // Edge maps in the straightened frame (same size as the working image).
    let (w, h) = (wk.w, wk.h);
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let (s, c) = angle.to_radians().sin_cos();
    let (mut hmap, mut vmap) = (vec![false; w * h], vec![false; w * h]);
    let (mut colsum, mut rowsum) = (vec![0u32; w], vec![0u32; h]);
    for &(x, y, horiz) in &pts {
        let (dx, dy) = (x - cx, y - cy);
        let (u, v) = (cx + dx * c + dy * s, cy - dx * s + dy * c);
        if u < 0.0 || v < 0.0 || u >= w as f32 || v >= h as f32 {
            continue;
        }
        let (u, v) = (u as usize, v as usize);
        if horiz { hmap[v * w + u] = true } else { vmap[v * w + u] = true }
        colsum[u] += 1;
        rowsum[v] += 1;
    }
    let total = pts.len().max(1) as f32;
    let colrun: Vec<usize> = (0..w).map(|x| longest_run((0..h).map(|y| vmap[y * w + x] || (x > 0 && vmap[y * w + x - 1])), 3)).collect();
    let rowrun: Vec<usize> = (0..h).map(|y| longest_run((0..w).map(|x| hmap[y * w + x] || (y > 0 && hmap[(y - 1) * w + x])), 3)).collect();

    // Mean brightness of a strip in the straightened frame (nearest working pixel).
    let lum_at = |u: f32, v: f32| -> Option<f32> {
        let (du, dv) = (u - cx, v - cy);
        let (x, y) = (cx + du * c - dv * s, cy + du * s + dv * c);
        (x >= 0.0 && y >= 0.0 && x < w as f32 && y < h as f32).then(|| wk.lum[y as usize * w + x as usize])
    };
    let strip = |vertical: bool, from: isize, to: isize| -> Option<f32> {
        let (along, n) = if vertical { (h, w) } else { (w, h) };
        let (mut sum, mut k) = (0.0, 0usize);
        for i in from.max(0)..to.min(n as isize) {
            for j in (along / 10..along * 9 / 10).step_by(2) {
                let (u, v) = if vertical { (i as f32 + 0.5, j as f32 + 0.5) } else { (j as f32 + 0.5, i as f32 + 0.5) };
                if let Some(l) = lum_at(u, v) {
                    sum += l;
                    k += 1;
                }
            }
        }
        (k > 0).then(|| sum / k as f32)
    };
    // A page (or photo) edge: the outermost long line with nothing beyond it, and different
    // brightness on its two sides (lid vs paper, or lid vs picture). A printed rule on white
    // paper, or white paper on a white lid, has the same white on both sides and is kept.
    let side = |runs: &[usize], sums: &[u32], vertical: bool, order: &mut dyn Iterator<Item = usize>, towards: isize| -> Option<usize> {
        let (len, n) = if vertical { (h, w) } else { (w, h) };
        let long = (len as f32 * 0.12).max(24.0) as usize;
        let band = (n / 150).max(3) as isize;
        let width = (n / 100).max(4) as isize;
        let mut outside = 0u32;
        for i in order {
            if runs[i] >= long && (outside as f32) <= total * 0.0015 {
                let i2 = i as isize;
                let (out, inn) = if towards > 0 {
                    (strip(vertical, i2 - band - width, i2 - band), strip(vertical, i2 + band, i2 + band + width))
                } else {
                    (strip(vertical, i2 + band + 1, i2 + band + width + 1), strip(vertical, i2 - band - width + 1, i2 - band + 1))
                };
                // At the scan border there is no outside strip: the line itself is the edge.
                let differs = match (out, inn) {
                    (Some(o), Some(n)) => (o - n).abs() > 0.03,
                    (None, Some(_)) => true,
                    _ => false,
                };
                if differs {
                    return Some(i);
                }
            }
            outside += sums[i];
        }
        None
    };
    // Skip the rest of the edge's shadow band so the cut lands on clean paper.
    let inset = |i: Option<usize>, towards: isize, n: usize, runs: &[usize]| -> Option<f32> {
        let first = i?;
        let band = (n / 150).max(3) as isize;
        let long = runs[first] / 2;
        let mut last = first as isize;
        for k in 1..=band {
            let j = first as isize + towards * k;
            if j < 0 || j >= n as isize {
                break;
            }
            if runs[j as usize] >= long {
                last = j;
            }
        }
        Some((last + towards * 2) as f32)
    };
    let left = inset(side(&colrun, &colsum, true, &mut (0..w / 2), 1), 1, w, &colrun);
    let right = inset(side(&colrun, &colsum, true, &mut (w / 2..w).rev(), -1), -1, w, &colrun);
    let top = inset(side(&rowrun, &rowsum, false, &mut (0..h / 2), 1), 1, h, &rowrun);
    let bottom = inset(side(&rowrun, &rowsum, false, &mut (h / 2..h).rev(), -1), -1, h, &rowrun);

    // Back to full resolution; the straightened frame shares the image centre.
    let f = wk.f as f32;
    let (fw, fh) = (img.width as f32, img.height as f32);
    let (ox, oy) = ((fw - w as f32 * f) / 2.0, (fh - h as f32 * f) / 2.0);
    let crop = [
        left.map(|x| x * f + ox).unwrap_or(0.0).max(0.0),
        top.map(|y| y * f + oy).unwrap_or(0.0).max(0.0),
        right.map(|x| (x + 1.0) * f + ox).unwrap_or(fw).min(fw),
        bottom.map(|y| (y + 1.0) * f + oy).unwrap_or(fh).min(fh),
    ];
    let edges = [left.is_some(), top.is_some(), right.is_some(), bottom.is_some()];
    if crop[2] - crop[0] < fw * 0.1 || crop[3] - crop[1] < fh * 0.1 {
        return PageFit { measured_deg: measured, angle_deg: angle, crop: full, edges: [false; 4] };
    }
    PageFit { measured_deg: measured, angle_deg: angle, crop, edges }
}

/// Rotates by `-angle` about the image centre and cuts out `crop`. Without rotation it is an
/// exact pixel copy (lossless). With rotation it resamples with Catmull-Rom, which keeps text
/// edges much crisper than bilinear, and fills empty corner wedges beyond the source bounds
/// seamlessly with the page's clean paper color (or edge-clamped pixels on dark photos/film)
/// instead of smearing dark scanner borders into the corners.
pub fn straighten<'a>(img: impl Into<Pixels<'a>>, fit: &PageFit) -> Image16 {
    let img = img.into();
    let (fw, fh) = (img.width as usize, img.height as usize);
    let [x0, y0, x1, y1] = fit.crop.map(|v| v.round());
    let (w, h) = ((x1 - x0).max(1.0) as usize, (y1 - y0).max(1.0) as usize);
    let mut data = vec![0u16; w * h * 4];
    if fit.angle_deg == 0.0 {
        let (sx, sy) = (x0 as usize, y0 as usize);
        data.par_chunks_mut(w * 4).enumerate().for_each(|(v, row)| {
            row.copy_from_slice(img.row((sy + v).min(fh - 1), sx, sx + w, &mut Vec::new()));
        });
        return Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb };
    }
    let (level, color) = crate::document::paper(img);
    let fill_paper = (level >= 0.55).then_some(color);
    let (cx, cy) = (fw as f32 / 2.0, fh as f32 / 2.0);
    let (s, c) = fit.angle_deg.to_radians().sin_cos();
    let place = Turned { x0, y0, cx, cy, s, c };
    let (bytes, row) = match img.packed() {
        Ok(wide) => (bytemuck::cast_slice(wide), turned_row::<RGBA16> as RowOf),
        Err((layout, bytes)) => (bytes, match layout {
            NativePixelLayout::Gray8 => turned_row::<GRAY8> as RowOf,
            NativePixelLayout::Gray16 => turned_row::<GRAY16>,
            NativePixelLayout::Rgb8 => turned_row::<RGB8>,
            NativePixelLayout::Rgb16 => turned_row::<RGB16>,
            NativePixelLayout::Rgba16 => turned_row::<RGBA16>,
        }),
    };
    data.par_chunks_mut(w * 4).enumerate().for_each(|(v, out)| row(bytes, fw, fh, &place, v, fill_paper, out));
    Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb }
}

/// Where the pixels of a straightened page come from: its corner in the straightened frame, the
/// centre of the turn, and its sine and cosine.
struct Turned {
    x0: f32,
    y0: f32,
    cx: f32,
    cy: f32,
    s: f32,
    c: f32,
}

/// Pixels worked on together.
const STEP: usize = 16;

type RowOf = fn(&[u8], usize, usize, &Turned, usize, Option<[u16; 3]>, &mut [u16]);

/// How the pixels read are stored, as their bytes each.
const GRAY8: usize = 1;
const GRAY16: usize = 2;
const RGB8: usize = 3;
const RGB16: usize = 6;
const RGBA16: usize = 8;

/// Pixel `i` as RGBA.
#[inline(always)]
fn load<const EACH: usize>(data: &[u8], i: usize) -> [u16; 4] {
    let from = &data[i * EACH..][..EACH];
    let wide = |c: usize| u16::from_ne_bytes([from[c * 2], from[c * 2 + 1]]);
    match EACH {
        GRAY8 | RGB8 => [from[0], from[1 % EACH], from[2 % EACH], u8::MAX].map(|v| v as u16 * 257),
        GRAY16 => [wide(0), wide(0), wide(0), u16::MAX],
        RGB16 => [wide(0), wide(1), wide(2), u16::MAX],
        _ => [wide(0), wide(1), wide(2), wide(3)],
    }
}

type Four = [f32; 4];

#[inline(always)]
fn four(f: impl Fn(usize) -> f32) -> Four {
    [f(0), f(1), f(2), f(3)]
}

/// Catmull-Rom weights for the four taps around a fractional position:
/// `(−t³ + 2t² − t) / 2`, `(3t³ − 5t² + 2) / 2`, `(−3t³ + 4t² + t) / 2` and `(t³ − t²) / 2`.
#[inline(always)]
fn taps(t: f32) -> Four {
    const CUBE: Four = [-1.0, 3.0, -3.0, 1.0];
    const SQUARE: Four = [2.0, -5.0, 4.0, -1.0];
    let (t2, t3) = (t * t, t * t * t);
    let rest = [-t, 2.0, t, 0.0];
    let sum = four(|i| CUBE[i] * t3 + SQUARE[i] * t2);
    four(|i| (sum[i] + rest[i]) / 2.0)
}

/// Adds the four pixels from the `i`th on, one after the other: the order decides the last bit.
/// Only pixels of four channels have a meaningful fourth sum.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn add_taps<const EACH: usize>(acc: Four, data: &[u8], i: usize, k: Four) -> Four {
    use std::arch::x86_64::*;
    let at = i * EACH;
    let near = &data[at..][..4 * EACH];
    // SAFETY: SSE2 is part of x86-64, and the loads stay inside `near`, or inside `data` where
    // 16 bytes are left of it.
    unsafe {
        let (p, z) = (near.as_ptr(), _mm_setzero_si128());
        // The low half as whole numbers: 16-bit samples, and 8-bit ones, which are × 257.
        let wide = |v| _mm_unpacklo_epi16(v, z);
        let twice = |v| wide(_mm_unpacklo_epi8(v, v));
        let four = |v| {
            let v = _mm_cvtepi32_ps(v);
            [_mm_shuffle_ps::<0x00>(v, v), _mm_shuffle_ps::<0x55>(v, v), _mm_shuffle_ps::<0xAA>(v, v), _mm_shuffle_ps::<0xFF>(v, v)]
        };
        let px = match EACH {
            GRAY8 => four(twice(_mm_cvtsi32_si128(p.cast::<i32>().read_unaligned()))),
            GRAY16 => four(wide(_mm_loadl_epi64(p.cast()))),
            RGB8 => {
                let v = if at + 16 <= data.len() {
                    _mm_loadu_si128(p.cast())
                } else {
                    _mm_unpacklo_epi64(_mm_loadl_epi64(p.cast()), _mm_cvtsi32_si128(p.add(8).cast::<i32>().read_unaligned()))
                };
                [v, _mm_srli_si128::<3>(v), _mm_srli_si128::<6>(v), _mm_srli_si128::<9>(v)].map(|v| _mm_cvtepi32_ps(twice(v)))
            }
            RGB16 => {
                let (a, b) = (_mm_loadu_si128(p.cast()), _mm_loadu_si128(p.add(8).cast()));
                [a, _mm_srli_si128::<6>(a), _mm_srli_si128::<4>(b), _mm_srli_si128::<10>(b)].map(|v| _mm_cvtepi32_ps(wide(v)))
            }
            _ => {
                let (a, b) = (_mm_loadu_si128(p.cast()), _mm_loadu_si128(p.add(16).cast()));
                [wide(a), _mm_unpackhi_epi16(a, z), wide(b), _mm_unpackhi_epi16(b, z)].map(|v| _mm_cvtepi32_ps(v))
            }
        };
        let mut acc = _mm_loadu_ps(acc.as_ptr());
        for t in 0..4 {
            acc = _mm_add_ps(acc, _mm_mul_ps(px[t], _mm_set1_ps(k[t])));
        }
        std::mem::transmute(acc)
    }
}

/// Adds the four pixels from the `i`th on, one after the other: the order decides the last bit.
#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn add_taps<const EACH: usize>(mut acc: Four, data: &[u8], i: usize, k: Four) -> Four {
    for t in 0..4 {
        let px = load::<EACH>(data, i + t);
        acc = four(|c| acc[c] + px[c] as f32 * k[t]);
    }
    acc
}

wide! {
    /// Row `v` of the straightened page.
    fn turned_row<const EACH: usize>(data: &[u8], fw: usize, fh: usize, at: &Turned, v: usize, fill: Option<[u16; 3]>, row: &mut [u16]) {
        let &Turned { x0, y0, cx, cy, s, c } = at;
        let (fw_f, fh_f) = (fw as f32 - 1.0, fh as f32 - 1.0);
        let dv = y0 + v as f32 + 0.5 - cy;
        for (k, out) in row.as_chunks_mut::<4>().0.chunks_mut(STEP).enumerate() {
            // Straightened-frame point → scan point (inverse of the forward rotation).
            let mut xs = [0f32; STEP];
            let mut ys = [0f32; STEP];
            for i in 0..STEP {
                let du = x0 + (k * STEP + i) as f32 + 0.5 - cx;
                xs[i] = cx + du * c - dv * s - 0.5;
                ys[i] = cy + du * s + dv * c - 0.5;
            }
            let mut left = [0f32; STEP];
            let mut top = [0f32; STEP];
            for i in 0..STEP {
                left[i] = xs[i].floor();
                top[i] = ys[i].floor();
            }
            // Positions only ever grow or shrink along a row, so its ends speak for a whole step.
            let inside = |i: usize| xs[i] >= 1.5 && ys[i] >= 1.5 && xs[i] <= fw_f - 2.0 && ys[i] <= fh_f - 2.0;
            if out.len() == STEP && inside(0) && inside(STEP - 1) {
                let mut wx = [[0f32; STEP]; 4];
                let mut wy = [[0f32; STEP]; 4];
                for i in 0..STEP {
                    let (a, b) = (taps(xs[i] - left[i]), taps(ys[i] - top[i]));
                    for t in 0..4 {
                        wx[t][i] = a[t];
                        wy[t][i] = b[t];
                    }
                }
                let mut k = [[[0f32; STEP]; 4]; 4];
                for (k, wy) in k.iter_mut().zip(&wy) {
                    for (k, wx) in k.iter_mut().zip(&wx) {
                        for i in 0..STEP {
                            k[i] = wx[i] * wy[i];
                        }
                    }
                }
                let mut sums = [[0f32; 4]; STEP];
                for i in 0..STEP {
                    // Both are small positive whole numbers here.
                    let from = (top[i] as i32 as usize - 1) * fw + left[i] as i32 as usize - 1;
                    let mut acc = [0f32; 4];
                    for j in 0..4 {
                        acc = add_taps::<EACH>(acc, data, from + j * fw, [k[j][0][i], k[j][1][i], k[j][2][i], k[j][3][i]]);
                    }
                    sums[i] = acc;
                }
                let mut whole = [0u16; STEP * 4];
                for (o, v) in whole.iter_mut().zip(sums.as_flattened()) {
                    *o = to_u16(*v);
                }
                if EACH != RGBA16 {
                    whole.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = u16::MAX);
                }
                out.as_flattened_mut().copy_from_slice(&whole);
                continue;
            }
            for (i, out) in out.iter_mut().enumerate() {
                let (x, y) = (xs[i], ys[i]);
                // Distance inside the valid source scan (negative in a rotated empty corner wedge).
                let inset = x.min(y).min(fw_f - x).min(fh_f - y);
                if let Some([r, g, b]) = fill.filter(|_| inset <= 0.0) {
                    *out = [r, g, b, 65535];
                    continue;
                }
                let (xi, yi) = (left[i] as isize, top[i] as isize);
                let (wx, wy) = (taps(x - left[i]), taps(y - top[i]));
                let mut acc = [0f32; 4];
                if xi >= 1 && yi >= 1 && xi + 2 < fw as isize && yi + 2 < fh as isize {
                    let from = (yi as usize - 1) * fw + xi as usize - 1;
                    for j in 0..4 {
                        acc = add_taps::<EACH>(acc, data, from + j * fw, four(|t| wx[t] * wy[j]));
                    }
                } else {
                    for j in 0..4 {
                        let sy = (yi - 1 + j as isize).clamp(0, fh as isize - 1) as usize;
                        for t in 0..4 {
                            let sx = (xi - 1 + t as isize).clamp(0, fw as isize - 1) as usize;
                            let (px, k) = (load::<EACH>(data, sy * fw + sx), wx[t] * wy[j]);
                            acc = four(|c| acc[c] + px[c] as f32 * k);
                        }
                    }
                }
                if let Some(fill) = fill.filter(|_| inset < 1.5) {
                    let t = (inset / 1.5).clamp(0.0, 1.0);
                    let smooth = t * t * (3.0 - 2.0 * t);
                    for ch in 0..3 {
                        acc[ch] = acc[ch] * smooth + fill[ch] as f32 * (1.0 - smooth);
                    }
                }
                for ch in 0..4 {
                    out[ch] = to_u16(acc[ch]);
                }
                if EACH != RGBA16 {
                    out[3] = u16::MAX;
                }
            }
        }
    }
}

#[cfg(test)]
mod manual_angle_tests {
    use super::*;

    fn synthetic_line_page(w: u32, h: u32, tilt_deg: f32) -> Image16 {
        let mut data = vec![65535u16; w as usize * h as usize * 4];
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let tan = tilt_deg.to_radians().tan();
        for x in 40..w.saturating_sub(40) {
            let y_center = cy + (x as f32 - cx) * tan;
            for dy in -2i32..=2 {
                let y = (y_center.round() as i32 + dy).clamp(0, h as i32 - 1) as usize;
                let idx = (y * w as usize + x as usize) * 4;
                data[idx] = 0;
                data[idx + 1] = 0;
                data[idx + 2] = 0;
            }
        }
        Image16 { width: w, height: h, data, srgb: true }
    }

    fn dark_y_span(img: &Image16) -> f32 {
        let (mut lo, mut hi) = (u32::MAX, 0u32);
        for y in 0..img.height {
            for x in 0..img.width {
                let idx = (y as usize * img.width as usize + x as usize) * 4;
                if img.data[idx] < 32768 {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
            }
        }
        if lo == u32::MAX { 0.0 } else { (hi - lo) as f32 }
    }

    #[test]
    fn manual_angle_levels_tilted_line_and_clamps_range() {
        let tilted = synthetic_line_page(400, 300, 4.0);
        let before_span = dark_y_span(&tilted);
        assert!(before_span > 20.0, "expected tilted line to span many rows, got {before_span}");

        let opts = PageOptions {
            straighten: false,
            manual_angle_deg: Some(4.0),
            ..Default::default()
        };
        assert!(opts.fixes());
        let (fit, _) = crate::fit_scan(&tilted, 150.0, opts);
        assert!((fit.angle_deg - 4.0).abs() < 1e-4);
        let leveled = straighten(&tilted, &fit);
        let after_span = dark_y_span(&leveled);
        assert!(after_span < before_span * 0.4, "manual angle should level line ({before_span} -> {after_span})");

        let clamped_opts = PageOptions { manual_angle_deg: Some(42.0), ..Default::default() };
        let (clamped_fit, _) = crate::fit_scan(&tilted, 150.0, clamped_opts);
        assert!((clamped_fit.angle_deg - 15.0).abs() < 1e-4);
    }

    #[test]
    fn manual_angle_none_and_zero_do_no_harm() {
        let straight = synthetic_line_page(320, 240, 0.0);
        let (fit_default, _) = crate::fit_scan(&straight, 150.0, PageOptions::default());
        let (fit_none, _) = crate::fit_scan(&straight, 150.0, PageOptions { manual_angle_deg: None, ..Default::default() });
        assert_eq!(fit_default, fit_none);
        let out_default = straighten(&straight, &fit_default);
        let out_none = straighten(&straight, &fit_none);
        assert_eq!(out_default.data, out_none.data);

        let (fit_zero, _) = crate::fit_scan(&straight, 150.0, PageOptions { manual_angle_deg: Some(0.0), ..Default::default() });
        assert!(fit_zero.is_noop(&straight));
        let out_zero = straighten(&straight, &fit_zero);
        assert_eq!(out_zero.data, straight.data);
    }
}
