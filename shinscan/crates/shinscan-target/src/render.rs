//! Synthetic scan of the chart (shapes only, no text), for testing the analyser.

use shinscan_image::Image16;

use crate::{Layout, PAGE_MM, Shape};

/// Where the page lands in the scan.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub dpi: f32,
    /// Scanner scale error (1.0 = exact) per axis.
    pub scale: (f32, f32),
    /// Page rotation in degrees (clockwise in the image).
    pub degrees: f32,
    /// Page top-left corner, in pixels.
    pub offset: (f32, f32),
    /// Brightness of the lid around the page (paper is 1.0).
    pub lid: f32,
}

impl Placement {
    pub fn to_px(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let (sx, sy) = (x * self.dpi / 25.4 * self.scale.0, y * self.dpi / 25.4 * self.scale.1);
        let a = self.degrees.to_radians();
        (self.offset.0 + sx * a.cos() - sy * a.sin(), self.offset.1 + sx * a.sin() + sy * a.cos())
    }
    fn to_mm(&self, (px, py): (f32, f32)) -> (f32, f32) {
        let (dx, dy) = (px - self.offset.0, py - self.offset.1);
        let a = self.degrees.to_radians();
        let (sx, sy) = (dx * a.cos() + dy * a.sin(), -dx * a.sin() + dy * a.cos());
        (sx / (self.dpi / 25.4 * self.scale.0), sy / (self.dpi / 25.4 * self.scale.1))
    }
}

fn inside(shape: &Shape, (x, y): (f32, f32)) -> bool {
    match shape {
        Shape::Rect(r) => x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h,
        Shape::Circle { cx, cy, r } => (x - cx).powi(2) + (y - cy).powi(2) <= r * r,
        Shape::Poly(p) => {
            let mut c = false;
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if (a.1 > y) != (b.1 > y) && x < a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0) {
                    c = !c;
                }
            }
            c
        }
    }
}

fn bounds(shape: &Shape) -> [(f32, f32); 2] {
    match shape {
        Shape::Rect(r) => [(r.x, r.y), (r.x + r.w, r.y + r.h)],
        Shape::Circle { cx, cy, r } => [(cx - r, cy - r), (cx + r, cy + r)],
        Shape::Poly(p) => p.iter().fold([(f32::MAX, f32::MAX), (f32::MIN, f32::MIN)], |[lo, hi], &(x, y)| [(lo.0.min(x), lo.1.min(y)), (hi.0.max(x), hi.1.max(y))]),
    }
}

/// White canvas `size` px with the page drawn at `p`; 2×2 supersampled. Values are the sRGB
/// levels as printed, scaled to 16 bits (no printer or scanner response).
pub fn render(l: &Layout, p: Placement, size: (u32, u32)) -> Image16 {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let mut rgb = vec![[1.0f32; 3]; w * h];
    // Paper is white; the area outside the page is a darker grey like a scanner lid.
    for (i, px) in rgb.iter_mut().enumerate() {
        let mm = p.to_mm(((i % w) as f32 + 0.5, (i / w) as f32 + 0.5));
        if mm.0 < 0.0 || mm.1 < 0.0 || mm.0 > PAGE_MM.0 || mm.1 > PAGE_MM.1 {
            *px = [p.lid; 3];
        }
    }
    for m in &l.marks {
        let [lo, hi] = bounds(&m.shape);
        let corners = [lo, (hi.0, lo.1), hi, (lo.0, hi.1)].map(|c| p.to_px(c));
        let x0 = corners.iter().map(|c| c.0).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
        let x1 = (corners.iter().map(|c| c.0).fold(f32::MIN, f32::max).ceil() as usize + 1).min(w);
        let y0 = corners.iter().map(|c| c.1).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
        let y1 = (corners.iter().map(|c| c.1).fold(f32::MIN, f32::max).ceil() as usize + 1).min(h);
        for y in y0..y1 {
            for x in x0..x1 {
                let mut cover = 0;
                for (sx, sy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    cover += inside(&m.shape, p.to_mm((x as f32 + sx, y as f32 + sy))) as u32;
                }
                if cover > 0 {
                    let t = cover as f32 / 4.0;
                    let px = &mut rgb[y * w + x];
                    for c in 0..3 {
                        px[c] = px[c] * (1.0 - t) + m.rgb[c] * t;
                    }
                }
            }
        }
    }
    let data = rgb.iter().flat_map(|c| [c[0], c[1], c[2], 1.0].map(|v| (v.clamp(0.0, 1.0) * 65535.0).round() as u16)).collect();
    Image16 { width: size.0, height: size.1, data, srgb: true }
}
