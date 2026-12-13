//! Straighten and crop document scans.
//!
//! The skew angle is the rotation that makes edge pixels line up best (sharpest projection
//! profile of horizontal and vertical edges: text lines, rules and page edges all count). Page
//! edges are long, unbroken lines in the straightened frame with nothing but lid outside them; a
//! side with no such line keeps the scan boundary, so a page that fills the glass, or white paper
//! on a white lid, is straightened but never cut into.

use rayon::prelude::*;

use crate::Image16;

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
    pub fn is_noop(&self, img: &Image16) -> bool {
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

fn work(img: &Image16) -> Work {
    let (fw, fh) = (img.width as usize, img.height as usize);
    let f = fw.max(fh).div_ceil(1000).max(1);
    let (w, h) = (fw / f, fh / f);
    let lum = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let mut s = 0u64;
            for yy in y * f..(y + 1) * f {
                for xx in x * f..(x + 1) * f {
                    let p = &img.data[(yy * fw + xx) * 4..];
                    s += (2126 * p[0] as u64 + 7152 * p[1] as u64 + 722 * p[2] as u64) / 10000;
                }
            }
            s as f32 / (f * f) as f32 / 65535.0
        })
        .collect();
    Work { w, h, f, lum }
}

/// Edge pixels: position and whether the edge is horizontal (a step in y).
fn edges(wk: &Work) -> Vec<(f32, f32, bool)> {
    let (w, h, l) = (wk.w, wk.h, &wk.lum);
    let mut out = Vec::new();
    for y in 2..h.saturating_sub(2) {
        for x in 2..w.saturating_sub(2) {
            let p = |dx: isize, dy: isize| l[(y as isize + dy) as usize * w + (x as isize + dx) as usize];
            let gx = (p(1, -1) + 2.0 * p(1, 0) + p(1, 1)) - (p(-1, -1) + 2.0 * p(-1, 0) + p(-1, 1));
            let gy = (p(-1, 1) + 2.0 * p(0, 1) + p(1, 1)) - (p(-1, -1) + 2.0 * p(0, -1) + p(1, -1));
            if gx * gx + gy * gy > 0.15 * 0.15 {
                out.push((x as f32 + 0.5, y as f32 + 0.5, gy.abs() > gx.abs()));
            }
        }
    }
    out
}

fn score(pts: &[(f32, f32, bool)], deg: f32, (cx, cy): (f32, f32), n: usize) -> f64 {
    let (s, c) = deg.to_radians().sin_cos();
    let (mut hb, mut vb) = (vec![0u32; n], vec![0u32; n]);
    for &(x, y, horiz) in pts {
        let (dx, dy) = (x - cx, y - cy);
        let (u, v) = (dx * c + dy * s, -dx * s + dy * c);
        let (b, bins) = if horiz { (v, &mut hb) } else { (u, &mut vb) };
        let i = (b + n as f32 / 2.0) as usize;
        if i < n {
            bins[i] += 1;
        }
    }
    hb.iter().chain(&vb).map(|&k| (k as f64).powi(2)).sum()
}

fn skew(pts: &[(f32, f32, bool)], wk: &Work) -> f32 {
    if pts.len() < 30 { return 0.0; }
    let centre = (wk.w as f32 / 2.0, wk.h as f32 / 2.0);
    let n = ((wk.w * wk.w + wk.h * wk.h) as f32).sqrt() as usize + 2;
    let best = |from: f32, to: f32, step: f32| {
        let k = ((to - from) / step).round() as i32;
        (0..=k).into_par_iter().map(|i| from + i as f32 * step).map(|d| (score(pts, d, centre, n), d)).reduce(|| (f64::MIN, 0.0), |a, b| if b.0 > a.0 { b } else { a }).1
    };
    let coarse = best(-MAX_SKEW, MAX_SKEW, 0.2);
    let fine = best(coarse - 0.25, coarse + 0.25, 0.01);
    if fine.abs() < 0.02 { 0.0 } else { fine }
}

/// The scanner frame can outvote the tilt of a small piece of paper.
pub(crate) fn item_skew(img: &Image16, [l, t, r, b]: [usize; 4]) -> f32 {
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum SheetMode {
    /// PDF page MediaBox is the chosen sheet while the embedded image keeps the
    /// item's exact cropped pixel boundaries at 1:1 physical size.
    #[default]
    Embed,
    /// Rasterizes and blends the item seamlessly onto a solid white sheet buffer.
    Blend,
}

/// Orientation of the output sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum SheetOrientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

/// Where a smaller item sits on the output sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum SheetAlign {
    #[default]
    Center,
    TopCenter,
    TopLeft,
}

/// Resolves the output sheet dimensions (width, height in mm) for `orientation` and `item_mm`.
pub fn resolve_sheet_mm(paper: (f32, f32), orientation: SheetOrientation, item_mm: (f32, f32)) -> (f32, f32) {
    let (short, long) = (paper.0.min(paper.1), paper.0.max(paper.1));
    match orientation {
        SheetOrientation::Portrait => (short, long),
        SheetOrientation::Landscape => (long, short),
        SheetOrientation::Auto => {
            // Portrait unless the item cannot fit in portrait and fits in landscape.
            if item_mm.0 > short + 0.5 && item_mm.0 <= long + 0.5 && item_mm.1 <= short + 0.5 {
                (long, short)
            } else {
                (short, long)
            }
        }
    }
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum OutputColor {
    /// Keep full RGB color (default whenever meaningful color is present).
    #[default]
    Color,
    /// Neutral 256-level grayscale (preserves anti-aliased text and shaded tones).
    Gray,
    /// High-contrast crisp black-and-white document mode (pure white paper, solid black ink).
    BlackAndWhite,
}

/// Converts `img` in place to crisp high-contrast black & white, normalizing against local
/// illumination so folded or slightly shaded paper stays clean white while text stays sharp.
pub fn to_black_and_white(img: &mut Image16, dpi: f32) {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 {
        return;
    }
    // Downsample luminance by ~4x (min 1) to estimate smooth local paper background quickly.
    let stride = ((dpi / 75.0).round() as usize).clamp(1, 8);
    let (sw, sh) = (w.div_ceil(stride), h.div_ceil(stride));
    let mut bg = vec![1.0f32; sw * sh];
    for sy in 0..sh {
        let y0 = sy * stride;
        let y1 = (y0 + stride).min(h);
        for sx in 0..sw {
            let x0 = sx * stride;
            let x1 = (x0 + stride).min(w);
            let mut max_l = 0.0f32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = &img.data[(y * w + x) * 4..];
                    let l = (54.0 * p[0] as f32 + 183.0 * p[1] as f32 + 19.0 * p[2] as f32) / (256.0 * 65535.0);
                    if l > max_l {
                        max_l = l;
                    }
                }
            }
            bg[sy * sw + sx] = max_l;
        }
    }
    // Separable ~10 mm window max/mean blur on downsampled background to bridge thick black text.
    let rad = (((10.0 * dpi / 25.4) / stride as f32).round() as usize).clamp(2, 24);
    let mut tmp = vec![1.0f32; sw * sh];
    for y in 0..sh {
        let row = &bg[y * sw..(y + 1) * sw];
        let out = &mut tmp[y * sw..(y + 1) * sw];
        for x in 0..sw {
            let (a, b) = (x.saturating_sub(rad), (x + rad).min(sw - 1));
            let mut sum = 0.0f32;
            let mut cnt = 0usize;
            for &v in &row[a..=b] {
                if v > 0.35 {
                    sum += v;
                    cnt += 1;
                }
            }
            out[x] = if cnt > 0 { sum / cnt as f32 } else { 0.85 };
        }
    }
    let mut smooth = vec![1.0f32; sw * sh];
    for y in 0..sh {
        let (a, b) = (y.saturating_sub(rad), (y + rad).min(sh - 1));
        for x in 0..sw {
            let mut sum = 0.0f32;
            for yy in a..=b {
                sum += tmp[yy * sw + x];
            }
            smooth[y * sw + x] = (sum / (b - a + 1) as f32).clamp(0.45, 1.0);
        }
    }
    // Crisp soft-knee threshold: ink below 0.56 of local paper -> pure black, above 0.72 -> pure white.
    for y in 0..h {
        let sy = (y / stride).min(sh - 1);
        for x in 0..w {
            let sx = (x / stride).min(sw - 1);
            let local_paper = smooth[sy * sw + sx];
            let p = &mut img.data[(y * w + x) * 4..];
            let l = (54.0 * p[0] as f32 + 183.0 * p[1] as f32 + 19.0 * p[2] as f32) / (256.0 * 65535.0);
            let rel = l / local_paper;
            let out = ((rel - 0.56) / (0.72 - 0.56)).clamp(0.0, 1.0);
            let v = (out * 65535.0).round() as u16;
            p[0] = v;
            p[1] = v;
            p[2] = v;
        }
    }
}

/// What to fix: either part can be turned off.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[derive(serde::Serialize)]
pub struct PageOptions {
    /// A physical item on the glass, independent of the output sheet.
    pub profile: crate::ItemProfile,
    /// Per-page output color mode (`Color`, `Gray`, or `BlackAndWhite`).
    pub color: OutputColor,
    pub straighten: bool,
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
    /// Whiten small isolated marks (dust, specks) ([`crate::remove_specks`]).
    pub despeckle: bool,
    /// Paper to white and ink to black ([`crate::clean_document`]).
    pub clean: bool,
    /// How hard paper/ink clean-up and dust removal work.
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
        self.color != OutputColor::Color || self.straighten || self.upright || self.crop || self.stains || self.despeckle || self.clean || self.center || self.paper.is_some()
    }
}

pub fn find_page(img: &Image16) -> PageFit {
    find_page_with(img, PageOptions { straighten: true, crop: true, paper: None, stains: false, despeckle: false, clean: false, center: false, fed: false, upright: false, ..Default::default() })
}

pub fn find_page_with(img: &Image16, opts: PageOptions) -> PageFit {
    find_page_at(img, opts, None)
}

/// Keep a reliable local angle even if the item's faint outline was incomplete.
/// The edge maps and crop must be built in the same rotated coordinate system.
pub(crate) fn find_page_at(img: &Image16, opts: PageOptions, local_angle: Option<f32>) -> PageFit {
    let full = [0.0, 0.0, img.width as f32, img.height as f32];
    let wk = work(img);
    if wk.w < 32 || wk.h < 32 {
        return PageFit { measured_deg: 0.0, angle_deg: 0.0, crop: full, edges: [false; 4] };
    }
    let pts = edges(&wk);
    let measured = local_angle.unwrap_or_else(|| skew(&pts, &wk));
    let angle = if opts.straighten { measured } else { 0.0 };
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
pub fn straighten(img: &Image16, fit: &PageFit) -> Image16 {
    let (fw, fh) = (img.width as usize, img.height as usize);
    let [x0, y0, x1, y1] = fit.crop.map(|v| v.round());
    let (w, h) = ((x1 - x0).max(1.0) as usize, (y1 - y0).max(1.0) as usize);
    let mut data = vec![0u16; w * h * 4];
    if fit.angle_deg == 0.0 {
        let (sx, sy) = (x0 as usize, y0 as usize);
        data.par_chunks_mut(w * 4).enumerate().for_each(|(v, row)| {
            let src = ((sy + v).min(fh - 1) * fw + sx) * 4;
            row.copy_from_slice(&img.data[src..src + w * 4]);
        });
        return Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb };
    }
    let fill_paper = (crate::document::paper_level(img) >= 0.55).then(|| crate::document::paper_rgb(img));
    let (cx, cy) = (fw as f32 / 2.0, fh as f32 / 2.0);
    let (s, c) = fit.angle_deg.to_radians().sin_cos();
    // Catmull-Rom weights for the four taps around a fractional position.
    let weights = |t: f32| {
        let (t2, t3) = (t * t, t * t * t);
        [(-t3 + 2.0 * t2 - t) / 2.0, (3.0 * t3 - 5.0 * t2 + 2.0) / 2.0, (-3.0 * t3 + 4.0 * t2 + t) / 2.0, (t3 - t2) / 2.0]
    };
    let (fw_f, fh_f) = (fw as f32 - 1.0, fh as f32 - 1.0);
    data.par_chunks_mut(w * 4).enumerate().for_each(|(v, row)| {
        for u in 0..w {
            // Straightened-frame point → scan point (inverse of the forward rotation).
            let (du, dv) = (x0 + u as f32 + 0.5 - cx, y0 + v as f32 + 0.5 - cy);
            let (x, y) = (cx + du * c - dv * s - 0.5, cy + du * s + dv * c - 0.5);
            // Distance inside the valid source scan (negative when in a rotated empty corner wedge).
            let inset = x.min(y).min(fw_f - x).min(fh_f - y);
            if let Some(fill) = fill_paper {
                if inset <= 0.0 {
                    row[u * 4] = fill[0];
                    row[u * 4 + 1] = fill[1];
                    row[u * 4 + 2] = fill[2];
                    row[u * 4 + 3] = 65535;
                    continue;
                }
            }
            let (xi, yi) = (x.floor() as isize, y.floor() as isize);
            let (wx, wy) = (weights(x - xi as f32), weights(y - yi as f32));
            let mut acc = [0f32; 4];
            for (j, wyj) in wy.iter().enumerate() {
                let sy = (yi - 1 + j as isize).clamp(0, fh as isize - 1) as usize;
                for (i, wxi) in wx.iter().enumerate() {
                    let sx = (xi - 1 + i as isize).clamp(0, fw as isize - 1) as usize;
                    let p = &img.data[(sy * fw + sx) * 4..][..4];
                    let k = wxi * wyj;
                    for ch in 0..4 {
                        acc[ch] += p[ch] as f32 * k;
                    }
                }
            }
            if let Some(fill) = fill_paper {
                if inset < 1.5 {
                    let t = (inset / 1.5).clamp(0.0, 1.0);
                    let smooth = t * t * (3.0 - 2.0 * t);
                    for ch in 0..3 {
                        acc[ch] = acc[ch] * smooth + fill[ch] as f32 * (1.0 - smooth);
                    }
                }
            }
            for ch in 0..4 {
                row[u * 4 + ch] = acc[ch].round().clamp(0.0, 65535.0) as u16;
            }
        }
    });
    Image16 { width: w as u32, height: h as u32, data, srgb: img.srgb }
}
