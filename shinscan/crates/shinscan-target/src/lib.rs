//! ShinScan test chart. One layout (millimetres, origin top-left of an A4 page, y down) drives
//! the printable PDF, a synthetic render for tests, and the analyser that measures a scan of it.

mod analyse;
mod feeder;
mod pdf;
mod render;

pub use analyse::{Report, analyse};
pub use feeder::feeder_pages;
pub use pdf::{Turn, pdf, pdf_pages};
pub use render::{Placement, render};

pub const PAGE_MM: (f32, f32) = (210.0, 297.0);
pub const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    /// The middle part, `keep` (0..1) of each side: sampling avoids edges and misregistration.
    pub fn inner(&self, keep: f32) -> Rect {
        let (dw, dh) = (self.w * (1.0 - keep) / 2.0, self.h * (1.0 - keep) / 2.0);
        Rect::new(self.x + dw, self.y + dh, self.w - 2.0 * dw, self.h - 2.0 * dh)
    }
}

#[derive(Clone, Debug)]
pub enum Shape {
    Rect(Rect),
    Circle { cx: f32, cy: f32, r: f32 },
    Poly(Vec<(f32, f32)>),
}

/// A filled shape in sRGB (0..1).
#[derive(Clone, Debug)]
pub struct Mark {
    pub shape: Shape,
    pub rgb: [f32; 3],
}

pub struct Text {
    pub x: f32,
    /// Baseline.
    pub y: f32,
    pub pt: f32,
    pub s: String,
}

/// Bars of one spatial frequency; `vertical` bars measure horizontal resolution.
pub struct Bars {
    pub area: Rect,
    pub lp_mm: f32,
    pub vertical: bool,
}

pub struct Layout {
    pub marks: Vec<Mark>,
    pub texts: Vec<Text>,
    /// Centres of the four corner circles: top-left, top-right, bottom-right, bottom-left.
    pub fiducials: [(f32, f32); 4],
    pub fiducial_r: f32,
    /// Grey steps, black to white, with their sRGB level.
    pub gray: Vec<(Rect, f32)>,
    pub colors: Vec<(Rect, [f32; 3])>,
    pub bars: Vec<Bars>,
    /// Plain fields for noise and levels: paper (no ink), mid-grey, black.
    pub fields: Vec<(&'static str, Rect, f32)>,
    pub ramp: Rect,
}

const BLACK: [f32; 3] = [0.0; 3];
pub const GRAY_STEPS: usize = 21;
pub const BAR_FREQS: [f32; 7] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0];

fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let f = |n: f32| {
        let k = (n + h / 60.0) % 6.0;
        v - v * s * (k.min(4.0 - k).clamp(0.0, 1.0))
    };
    [f(5.0), f(3.0), f(1.0)]
}

pub fn layout() -> Layout {
    let mut marks = Vec::new();
    let mut texts = Vec::new();
    let rect = |marks: &mut Vec<Mark>, r: Rect, rgb: [f32; 3]| marks.push(Mark { shape: Shape::Rect(r), rgb });
    let text = |texts: &mut Vec<Text>, x: f32, y: f32, pt: f32, s: &str| texts.push(Text { x, y, pt, s: s.into() });

    // Corner circles: the analyser finds these and maps the page to the scan.
    let fiducials = [(12.0, 12.0), (198.0, 12.0), (198.0, 285.0), (12.0, 285.0)];
    let fiducial_r = 2.5;
    for &(cx, cy) in &fiducials {
        marks.push(Mark { shape: Shape::Circle { cx, cy, r: fiducial_r }, rgb: BLACK });
    }
    text(&mut texts, 20.0, 11.0, 11.0, &format!("ShinScan test chart v{VERSION}"));
    text(&mut texts, 20.0, 16.0, 6.5, "Print on A4 at Actual size (100%, no fit to page). The corner circles are 186 x 273 mm apart (centre to centre): measure them to check the print.");

    // Rulers: 1 mm ticks, numbered every 10 mm.
    for i in 0..=170 {
        let len = if i % 10 == 0 { 4.0 } else if i % 5 == 0 { 2.5 } else { 1.5 };
        rect(&mut marks, Rect::new(20.0 + i as f32 - 0.075, 21.0, 0.15, len), BLACK);
        if i % 10 == 0 {
            text(&mut texts, 20.6 + i as f32, 26.0, 5.0, &i.to_string());
        }
    }
    rect(&mut marks, Rect::new(20.0, 20.85, 170.0, 0.15), BLACK);
    for i in 0..=240 {
        let len = if i % 10 == 0 { 4.0 } else if i % 5 == 0 { 2.5 } else { 1.5 };
        rect(&mut marks, Rect::new(4.0, 30.0 + i as f32 - 0.075, len, 0.15), BLACK);
        if i % 10 == 0 && i > 0 {
            text(&mut texts, 8.8, 31.2 + i as f32, 4.5, &i.to_string());
        }
    }
    rect(&mut marks, Rect::new(3.85, 30.0, 0.15, 240.0), BLACK);

    // Grey steps, black to white.
    text(&mut texts, 21.0, 34.0, 6.0, "Grey steps: sRGB 0 to 255 in 21 steps");
    let mut gray = Vec::new();
    for i in 0..GRAY_STEPS {
        let v = i as f32 / (GRAY_STEPS - 1) as f32;
        let r = Rect::new(21.0 + i as f32 * 8.0, 36.0, 8.0, 14.0);
        if i + 1 < GRAY_STEPS {
            rect(&mut marks, r, [v; 3]);
        }
        gray.push((r, v));
    }
    rect(&mut marks, Rect::new(20.85, 35.85, 168.3, 0.15), BLACK); // frame so the white step shows
    rect(&mut marks, Rect::new(20.85, 50.0, 168.3, 0.15), BLACK);

    // Colours: 12 hues, full / pastel / dark.
    text(&mut texts, 21.0, 56.0, 6.0, "Colours: 12 hues at full saturation, 50% saturation, 50% value");
    let mut colors = Vec::new();
    for (row, (s, v)) in [(1.0, 1.0), (0.5, 1.0), (1.0, 0.5)].into_iter().enumerate() {
        for i in 0..12 {
            let c = hsv(i as f32 * 30.0, s, v);
            let r = Rect::new(21.0 + i as f32 * 14.0, 58.0 + row as f32 * 10.0, 14.0, 10.0);
            rect(&mut marks, r, c);
            colors.push((r, c));
        }
    }

    // Resolution bars: vertical bars (horizontal resolution) then horizontal bars.
    text(&mut texts, 21.0, 93.0, 6.0, "Line pairs per mm (top row: vertical bars, bottom row: horizontal bars)");
    let mut bars = Vec::new();
    for (k, &f) in BAR_FREQS.iter().enumerate() {
        let x = 21.0 + k as f32 * 16.0;
        text(&mut texts, x, 97.5, 5.0, &format!("{f}"));
        for (row, vertical) in [(0, true), (1, false)] {
            let area = Rect::new(x, 99.0 + row as f32 * 16.0, 12.0, 12.0);
            let p = 1.0 / f;
            let n = (12.0 / p).floor() as usize;
            for b in 0..n {
                let o = b as f32 * p;
                let r = if vertical { Rect::new(area.x + o, area.y, p / 2.0, area.h) } else { Rect::new(area.x, area.y + o, area.w, p / 2.0) };
                rect(&mut marks, r, BLACK);
            }
            bars.push(Bars { area, lp_mm: f, vertical });
        }
    }

    // Slanted edge (5 degrees) for a later sharpness (MTF) measurement.
    let (cx, cy, h, a) = (168.0f32, 112.0f32, 10.0f32, 5.0f32.to_radians());
    let pts = [(-h, -h), (h, -h), (h, h), (-h, h)].map(|(x, y)| (cx + x * a.cos() - y * a.sin(), cy + x * a.sin() + y * a.cos()));
    marks.push(Mark { shape: Shape::Poly(pts.to_vec()), rgb: BLACK });

    // Plain fields: paper, 18% grey (sRGB 118), black.
    text(&mut texts, 21.0, 136.0, 6.0, "Paper (no ink), 18% grey, black: noise and levels");
    let mut fields = Vec::new();
    for (k, (name, v)) in [("paper", 1.0), ("18% grey", 118.0 / 255.0), ("black", 0.0)].into_iter().enumerate() {
        let r = Rect::new(21.0 + k as f32 * 57.0, 138.0, 52.0, 30.0);
        if v < 1.0 {
            rect(&mut marks, r, [v; 3]);
        }
        fields.push((name, r, v));
    }
    rect(&mut marks, Rect::new(21.0, 138.0, 52.0, 0.15), BLACK);
    rect(&mut marks, Rect::new(21.0, 167.85, 52.0, 0.15), BLACK);

    // Ramps: grey and R, G, B, in 0.5 mm strips (banding / posterisation).
    text(&mut texts, 21.0, 174.0, 6.0, "Ramps: grey, red, green, blue");
    let ramp = Rect::new(21.0, 176.0, 168.0, 10.0);
    for (row, ch) in [None, Some(0), Some(1), Some(2)].into_iter().enumerate() {
        let y = 176.0 + row as f32 * 11.0;
        let n = 336;
        for i in 0..n {
            let v = i as f32 / (n - 1) as f32;
            let c = match ch {
                None => [v; 3],
                Some(c) => {
                    let mut k = [0.0; 3];
                    k[c] = v;
                    k
                }
            };
            rect(&mut marks, Rect::new(21.0 + i as f32 * 0.5, y, 0.52, if ch.is_none() { 10.0 } else { 10.0 }), c);
        }
    }

    // Text sizes.
    let mut y = 228.0;
    for pt in [4.0, 5.0, 6.0, 8.0, 10.0, 12.0] {
        text(&mut texts, 21.0, y, pt, &format!("{pt} pt: The quick brown fox jumps over the lazy dog 0123456789"));
        y += pt * 0.3528 * 1.6 + 1.0;
    }
    text(&mut texts, 21.0, 281.0, 6.5, "Place face down in the top-left corner of the glass. Scan in Color at 300 dpi or more, then run: shinscan-target analyse.");
    Layout { marks, texts, fiducials, fiducial_r, gray, colors, bars, fields, ramp }
}
