//! Measures a scan of the chart: geometry from the corner circles, then every patch sampled
//! through that mapping.

use std::fmt;

use shinscan_image::Image16;

use crate::{Layout, Rect};

pub struct Report {
    pub requested_dpi: f32,
    /// Effective resolution along the scanner's horizontal and vertical axes (includes the
    /// printer's own scale error).
    pub dpi: (f32, f32),
    /// Page rotation in the scan, 0/90/180/270, and the remaining skew in degrees.
    pub orientation: u32,
    pub skew_deg: f32,
    /// Angle between the page axes minus 90 degrees (should be ~0).
    pub shear_deg: f32,
    /// RMS distance of the corner circles from the fitted mapping, in pixels.
    pub fit_px: f32,
    /// Where the page's top-left corner lies in the scan, in mm.
    pub page_origin_mm: (f32, f32),
    /// Grey steps: nominal and measured level (0..255).
    pub gray: Vec<(f32, f32)>,
    /// Colour patches: nominal and measured sRGB (0..255) and ΔE*ab (CIE76).
    pub colors: Vec<([f32; 3], [f32; 3], f32)>,
    /// Bars: lp/mm, Michelson contrast of vertical bars (horizontal resolution) and horizontal bars.
    pub bars: Vec<(f32, f32, f32)>,
    /// Plain fields: name, mean sRGB (0..255), noise (standard deviation of luminance, 0..255).
    pub fields: Vec<(&'static str, [f32; 3], f32)>,
    /// Distinct 8-bit levels across the grey ramp (posterisation shows as few levels).
    pub ramp_levels: usize,
}

struct Blob {
    area: usize,
    cx: f64,
    cy: f64,
    bbox: [usize; 4],
}

/// Dark connected regions (4-connected).
fn blobs(dark: &[bool], w: usize, h: usize) -> Vec<Blob> {
    let mut seen = vec![false; dark.len()];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..dark.len() {
        if !dark[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut b = Blob { area: 0, cx: 0.0, cy: 0.0, bbox: [usize::MAX, usize::MAX, 0, 0] };
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            b.area += 1;
            b.cx += x as f64;
            b.cy += y as f64;
            b.bbox = [b.bbox[0].min(x), b.bbox[1].min(y), b.bbox[2].max(x), b.bbox[3].max(y)];
            let mut push = |j: usize| {
                if dark[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 { push(i - 1) }
            if x + 1 < w { push(i + 1) }
            if y > 0 { push(i - w) }
            if y + 1 < h { push(i + w) }
        }
        b.cx = b.cx / b.area as f64 + 0.5;
        b.cy = b.cy / b.area as f64 + 0.5;
        out.push(b);
    }
    out
}

/// x' = a·x + b·y + c and y' = d·x + e·y + f, least squares.
#[derive(Clone, Copy, Debug)]
struct Affine([f64; 6]);

impl Affine {
    fn fit(pairs: &[((f64, f64), (f64, f64))]) -> Option<Affine> {
        let mut m = [[0f64; 3]; 3];
        let (mut bx, mut by) = ([0f64; 3], [0f64; 3]);
        for &((x, y), (u, v)) in pairs {
            let r = [x, y, 1.0];
            for i in 0..3 {
                for j in 0..3 {
                    m[i][j] += r[i] * r[j];
                }
                bx[i] += r[i] * u;
                by[i] += r[i] * v;
            }
        }
        let (p, q) = (solve3(m, bx)?, solve3(m, by)?);
        Some(Affine([p[0], p[1], p[2], q[0], q[1], q[2]]))
    }
    fn apply(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let a = self.0;
        (a[0] * x + a[1] * y + a[2], a[3] * x + a[4] * y + a[5])
    }
}

fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: [[f64; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let d = det(m);
    if d.abs() < 1e-12 {
        return None;
    }
    let mut out = [0.0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let mut mk = m;
        for i in 0..3 {
            mk[i][k] = b[i];
        }
        *o = det(mk) / d;
    }
    Some(out)
}

struct Sampler<'a> {
    img: &'a Image16,
    map: Affine,
    /// Pixels per mm (for the sampling step).
    ppmm: f64,
}

impl Sampler<'_> {
    fn px(&self, mm: (f64, f64)) -> Option<[f32; 3]> {
        let (x, y) = self.map.apply(mm);
        if x < 0.0 || y < 0.0 || x >= self.img.width as f64 || y >= self.img.height as f64 {
            return None;
        }
        let i = (y as usize * self.img.width as usize + x as usize) * 4;
        let d = &self.img.data[i..i + 3];
        Some([d[0], d[1], d[2]].map(|v| v as f32 / 65535.0))
    }
    /// Mean colour and luminance standard deviation over a rectangle, one sample per pixel.
    fn area(&self, r: Rect) -> Option<([f32; 3], f32)> {
        let step = 1.0 / self.ppmm;
        let (nx, ny) = ((r.w as f64 / step).max(1.0) as usize, (r.h as f64 / step).max(1.0) as usize);
        let (mut sum, mut lum, mut lum2, mut n) = ([0f64; 3], 0f64, 0f64, 0usize);
        for j in 0..ny {
            for i in 0..nx {
                let p = self.px((r.x as f64 + (i as f64 + 0.5) * step, r.y as f64 + (j as f64 + 0.5) * step))?;
                for c in 0..3 {
                    sum[c] += p[c] as f64;
                }
                let l = luma(p) as f64;
                lum += l;
                lum2 += l * l;
                n += 1;
            }
        }
        let n = n as f64;
        let var = (lum2 / n - (lum / n).powi(2)).max(0.0);
        Some((sum.map(|s| (s / n) as f32), var.sqrt() as f32))
    }
    /// Mean luminance profile across `r`, one value per pixel step along x (or y).
    fn profile(&self, r: Rect, along_x: bool) -> Option<Vec<f32>> {
        let step = 1.0 / self.ppmm;
        let (len, across) = if along_x { (r.w, r.h) } else { (r.h, r.w) };
        let (n, m) = ((len as f64 / step) as usize, (across as f64 / step).max(1.0) as usize);
        (0..n)
            .map(|i| {
                let t = (i as f64 + 0.5) * step;
                let mut s = 0.0;
                for j in 0..m {
                    let u = (j as f64 + 0.5) * step;
                    let mm = if along_x { (r.x as f64 + t, r.y as f64 + u) } else { (r.x as f64 + u, r.y as f64 + t) };
                    s += luma(self.px(mm)?);
                }
                Some(s / m as f32)
            })
            .collect()
    }
}

fn luma(p: [f32; 3]) -> f32 {
    0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]
}

fn lab(rgb: [f32; 3]) -> [f32; 3] {
    let lin = rgb.map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
    let xyz = [
        (0.4124 * lin[0] + 0.3576 * lin[1] + 0.1805 * lin[2]) / 0.95047,
        0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2],
        (0.0193 * lin[0] + 0.1192 * lin[1] + 0.9505 * lin[2]) / 1.08883,
    ];
    let f = xyz.map(|t| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 });
    [116.0 * f[1] - 16.0, 500.0 * (f[0] - f[1]), 200.0 * (f[1] - f[2])]
}

pub fn delta_e(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (a, b) = (lab(a), lab(b));
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn pearson(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len() as f32;
    let (ma, mb) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
    let (mut s, mut sa, mut sb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        s += (x - ma) * (y - mb);
        sa += (x - ma).powi(2);
        sb += (y - mb).powi(2);
    }
    s / (sa * sb).sqrt().max(1e-9)
}

pub fn analyse(img: &Image16, requested_dpi: f32, l: &Layout) -> Result<Report, String> {
    let (w, h) = (img.width as usize, img.height as usize);
    let ppmm = requested_dpi as f64 / 25.4;
    let dark: Vec<bool> = img.data.chunks_exact(4).map(|p| luma([p[0], p[1], p[2]].map(|v| v as f32 / 65535.0)) < 0.4).collect();
    // Corner circles: right size, round, mostly filled bounding box.
    let want = std::f64::consts::PI * (l.fiducial_r as f64 * ppmm).powi(2);
    let found: Vec<Blob> = blobs(&dark, w, h)
        .into_iter()
        .filter(|b| {
            let (bw, bh) = ((b.bbox[2] - b.bbox[0] + 1) as f64, (b.bbox[3] - b.bbox[1] + 1) as f64);
            let a = b.area as f64;
            a > want * 0.55 && a < want * 1.6 && (0.75..1.33).contains(&(bw / bh)) && (0.6..0.92).contains(&(a / (bw * bh)))
        })
        .collect();
    if found.len() < 4 {
        return Err(format!("found {} of the 4 corner circles: is the whole chart on the glass and the dpi right?", found.len()));
    }
    let pick = |key: &dyn Fn(&Blob) -> f64| found.iter().max_by(|a, b| key(a).total_cmp(&key(b))).map(|b| (b.cx, b.cy)).unwrap();
    // Image corners clockwise from top-left.
    let corners = [pick(&|b| -(b.cx + b.cy)), pick(&|b| b.cx - b.cy), pick(&|b| b.cx + b.cy), pick(&|b| b.cy - b.cx)];

    // Try the four page rotations; the right one makes the grey steps run black to white.
    let nominal: Vec<f32> = l.gray.iter().map(|g| g.1).collect();
    let mut best: Option<(f32, u32, Affine)> = None;
    for k in 0..4 {
        let pairs: Vec<_> = (0..4).map(|i| ((l.fiducials[i].0 as f64, l.fiducials[i].1 as f64), corners[(i + k) % 4])).collect();
        let Some(map) = Affine::fit(&pairs) else { continue };
        let s = Sampler { img, map, ppmm };
        let Some(meas) = l.gray.iter().map(|g| s.area(g.0.inner(0.6)).map(|a| luma(a.0))).collect::<Option<Vec<f32>>>() else { continue };
        let r = pearson(&nominal, &meas);
        if best.as_ref().is_none_or(|b| r > b.0) {
            best = Some((r, k as u32 * 90, map));
        }
    }
    let Some((corr, orientation, map)) = best else { return Err("could not map the chart onto the scan".into()) };
    if corr < 0.8 {
        return Err(format!("the grey steps don't match (correlation {corr:.2}): is this the ShinScan chart?"));
    }
    let a = map.0;
    let k = orientation / 90;
    let fit_px = ((0..4)
        .map(|i| {
            let p = map.apply((l.fiducials[i].0 as f64, l.fiducials[i].1 as f64));
            let c = corners[(i + k as usize) % 4];
            (p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)
        })
        .sum::<f64>()
        / 4.0)
        .sqrt() as f32;
    let (page_x, page_y) = (a[0].hypot(a[3]) * 25.4, a[1].hypot(a[4]) * 25.4);
    let dpi = if k % 2 == 0 { (page_x as f32, page_y as f32) } else { (page_y as f32, page_x as f32) };
    let rot = a[3].atan2(a[0]).to_degrees() as f32;
    let skew_deg = (rot - orientation as f32 + 540.0) % 360.0 - 180.0;
    let shear_deg = ((a[0] * a[1] + a[3] * a[4]) / (page_x * page_y / 645.16)).acos().to_degrees() as f32 - 90.0;
    let o = map.apply((0.0, 0.0));
    let page_origin_mm = ((o.0 / ppmm) as f32, (o.1 / ppmm) as f32);

    let s = Sampler { img, map, ppmm };
    let get = |r: Rect| s.area(r).ok_or_else(|| "part of the chart is outside the scan".to_string());
    let to255 = |c: [f32; 3]| c.map(|v| v * 255.0);
    let mut gray = Vec::new();
    for (r, v) in &l.gray {
        gray.push((v * 255.0, luma(get(r.inner(0.6))?.0) * 255.0));
    }
    let mut colors = Vec::new();
    for (r, c) in &l.colors {
        let m = get(r.inner(0.6))?.0;
        colors.push((to255(*c), to255(m), delta_e(*c, m)));
    }
    let contrast = |p: Vec<f32>| {
        let mut p = p;
        p.sort_by(f32::total_cmp);
        let (lo, hi) = (p[p.len() * 5 / 100], p[p.len() * 95 / 100]);
        (hi - lo) / (hi + lo).max(1e-6)
    };
    let mut bars = Vec::new();
    for b in l.bars.iter().filter(|b| b.vertical) {
        let hb = l.bars.iter().find(|h| !h.vertical && h.lp_mm == b.lp_mm).unwrap();
        let v = s.profile(b.area.inner(0.85), true).ok_or("bars outside the scan")?;
        let hp = s.profile(hb.area.inner(0.85), false).ok_or("bars outside the scan")?;
        bars.push((b.lp_mm, contrast(v), contrast(hp)));
    }
    let mut fields = Vec::new();
    for (name, r, _) in &l.fields {
        let (m, sd) = get(r.inner(0.7))?;
        fields.push((*name, to255(m), sd * 255.0));
    }
    let ramp = s.profile(Rect::new(l.ramp.x + 1.0, l.ramp.y + 3.0, l.ramp.w - 2.0, 4.0), true).ok_or("ramp outside the scan")?;
    let mut levels: Vec<u8> = ramp.iter().map(|v| (v * 255.0).round() as u8).collect();
    levels.sort();
    levels.dedup();
    Ok(Report { requested_dpi, dpi, orientation, skew_deg, shear_deg, fit_px, page_origin_mm, gray, colors, bars, fields, ramp_levels: levels.len() })
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pct = |d: f32| (d / self.requested_dpi - 1.0) * 100.0;
        writeln!(f, "Geometry")?;
        writeln!(f, "  resolution   {:.2} x {:.2} dpi (asked {}; {:+.2}% / {:+.2}%, includes print scale)", self.dpi.0, self.dpi.1, self.requested_dpi, pct(self.dpi.0), pct(self.dpi.1))?;
        writeln!(f, "  placement    page turned {} deg, skew {:+.2} deg, shear {:+.3} deg, fit {:.2} px", self.orientation, self.skew_deg, self.shear_deg, self.fit_px)?;
        writeln!(f, "  page corner  {:.1}, {:.1} mm from the scan's top-left", self.page_origin_mm.0, self.page_origin_mm.1)?;
        writeln!(f, "Grey steps (printed level -> scanned)")?;
        let mono = self.gray.windows(2).all(|p| p[1].1 >= p[0].1 - 0.5);
        let line: Vec<String> = self.gray.iter().map(|g| format!("{:.0}", g.1)).collect();
        writeln!(f, "  {}", line.join(" "))?;
        writeln!(f, "  black {:.0}, white {:.0}, monotonic {}", self.gray[0].1, self.gray.last().unwrap().1, if mono { "yes" } else { "NO" })?;
        let des: Vec<f32> = self.colors.iter().map(|c| c.2).collect();
        writeln!(f, "Colours (dE76 against the file's values, so it includes the printer)")?;
        writeln!(f, "  mean {:.1}, max {:.1}", des.iter().sum::<f32>() / des.len() as f32, des.iter().cloned().fold(0.0, f32::max))?;
        for row in self.colors.chunks(12) {
            writeln!(f, "  {}", row.iter().map(|c| format!("{:>4.0}", c.2)).collect::<Vec<_>>().join(""))?;
        }
        let nyquist = self.requested_dpi / 25.4 / 2.0;
        writeln!(f, "Sharpness (bar contrast; vertical bars / horizontal bars; this dpi resolves up to {nyquist:.1} lp/mm)")?;
        for b in &self.bars {
            let note = if b.0 > nyquist { "   beyond resolution: any contrast is aliasing" } else { "" };
            writeln!(f, "  {:>3} lp/mm   {:>4.0}% / {:>4.0}%{note}", b.0, b.1 * 100.0, b.2 * 100.0)?;
        }
        writeln!(f, "Fields (mean RGB, noise as luminance std dev, 0-255)")?;
        for (n, m, sd) in &self.fields {
            writeln!(f, "  {:<9} {:>5.1} {:>5.1} {:>5.1}   noise {:.2}", n, m[0], m[1], m[2], sd)?;
        }
        write!(f, "Grey ramp: {} distinct 8-bit levels", self.ramp_levels)
    }
}
