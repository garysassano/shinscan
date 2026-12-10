//! Spike 2: the shared "heavy UI" content every viewer shows: ~200 scan options (modelled on
//! VueScan's tabs), a 1,000-row scan-queue table, a filename field and a menu bar. Also the CPU
//! develop path for frameworks that can't run our shaders on Windows.

use crate::{Image16, Tone, View};
use rayon::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Int { min: i64, max: i64 },
    Float { min: f32, max: f32 },
    Choice(Vec<&'static str>),
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f32),
    Choice(usize),
    Text(String),
}

#[derive(Clone, Debug)]
pub struct OptionSpec {
    pub key: String,
    pub group: &'static str,
    pub label: String,
    pub kind: Kind,
}

pub const GROUPS: [&str; 6] = ["Input", "Crop", "Filter", "Color", "Output", "Prefs"];

fn kind_for(label: &str) -> Kind {
    let l = label.to_lowercase();
    let choice = |v: &[&'static str]| Kind::Choice(v.to_vec());
    if l.contains("mode") || l.contains("type") {
        choice(&["Auto", "Manual", "Off", "Custom"])
    } else if l.contains("format") || l.contains("profile") || l.contains("space") {
        choice(&["sRGB", "Adobe RGB", "ProPhoto RGB", "Wide Gamut", "Device"])
    } else if l.contains("name") || l.contains("folder") || l.contains("author") || l.contains("description") || l.contains("tag") {
        Kind::Text
    } else if l.contains("passes") || l.contains("count") || l.contains("dpi") || l.contains("number") || l.contains("frame") || l.contains("quality") {
        Kind::Int { min: 0, max: 100 }
    } else if l.contains("enable") || l.starts_with("auto ") || l.contains("lock") || l.contains("show") || l.contains("use ") || l.ends_with(" on") {
        Kind::Bool
    } else {
        Kind::Float { min: 0.0, max: 1.0 }
    }
}

/// The ~200 options, deterministic order.
pub fn option_specs() -> Vec<OptionSpec> {
    let mut v: Vec<(&'static str, String)> = Vec::new();
    for s in [
        "Task mode", "Source type", "Media type", "Bits per pixel number", "Preview dpi", "Scan dpi", "Auto scan", "Auto focus",
        "Multi exposure enable", "Number of passes", "Number of samples", "Lock exposure", "RGB exposure", "IR exposure",
        "Lock film base", "Frame number", "Frame offset", "Batch scan mode", "Auto repeat", "Auto rotate", "Lamp warmup",
        "Lamp off time", "Show preview", "Auto skip blank", "Duplex mode", "Strip length count", "Calibration type",
        "Use IR channel", "Long exposure pass on", "Focus offset", "Scan delay", "Feeder delay", "Page count", "Device profile",
    ] {
        v.push(("Input", s.into()));
    }
    for edge in ["Left", "Right", "Top", "Bottom"] {
        for q in ["offset", "border", "auto threshold", "lock"] {
            v.push(("Crop", format!("{edge} {q}")));
        }
    }
    for s in ["Crop size mode", "Multi crop count", "Rotation angle", "Auto crop", "Auto deskew", "Show grid", "Buffer", "X size", "Y size", "Aspect ratio mode", "Border padding", "Crop box frame number", "Lock aspect", "Auto straighten", "Edge sensitivity", "Show crop numbers"] {
        v.push(("Crop", s.into()));
    }
    for f in ["Infrared clean", "Grain reduction", "Sharpen", "Descreen", "Restore colors", "Restore fading", "Brighten shadows", "Fix scratches"] {
        for q in [" enable", " amount", " radius", " threshold"] {
            v.push(("Filter", format!("{f}{q}")));
        }
    }
    for ch in ["Red", "Green", "Blue", "Infrared"] {
        for q in ["black point", "white point", "gamma", "curve low", "curve high", "brightness", "exposure", "offset"] {
            v.push(("Color", format!("{ch} {q}")));
        }
    }
    for s in ["Color balance mode", "Neutral point", "Film type", "Film vendor profile", "Scanner color space", "Output color space", "Lock color balance", "Use ICC profile"] {
        v.push(("Color", s.into()));
    }
    for fmt in ["TIFF", "JPEG", "PDF", "RAW"] {
        for q in [" enable", " file name", " format", " quality", " compression amount", " multi page on"] {
            v.push(("Output", format!("{fmt}{q}")));
        }
    }
    for s in ["Default folder", "Author", "Description", "Copyright tag", "Auto file name", "Overwrite mode", "Use date in name"] {
        v.push(("Output", s.into()));
    }
    for s in [
        "Show advanced", "Use metric units", "Show tooltips", "Graph type", "Window layout mode", "Use GPU", "Memory limit", "Thread count",
        "Auto save settings", "Show log", "Log level number", "Sound on", "Language profile", "Theme mode", "Preview quality",
        "Zoom step", "Pan inertia", "Show histogram", "Show pixel values", "Auto check updates",
        "Show rulers", "Ruler units mode", "Cache size", "Use raw cache", "Show clipping", "Clipping threshold", "Undo count",
        "Auto save interval", "Show status bar", "Font scale", "Use system theme",
    ] {
        v.push(("Prefs", s.into()));
    }
    v.into_iter()
        .enumerate()
        .map(|(i, (group, label))| OptionSpec { key: format!("opt{i}"), group, kind: kind_for(&label), label })
        .collect()
}

pub fn default_value(kind: &Kind) -> Value {
    match kind {
        Kind::Bool => Value::Bool(false),
        Kind::Int { min, max } => Value::Int((min + max) / 2),
        Kind::Float { min, max } => Value::Float((min + max) / 2.0),
        Kind::Choice(_) => Value::Choice(0),
        Kind::Text => Value::Text(String::new()),
    }
}

pub fn default_values(specs: &[OptionSpec]) -> Vec<Value> {
    specs.iter().map(|s| default_value(&s.kind)).collect()
}

/// Benchmark: change one option per frame, cycling through all of them.
pub fn bench_option_step(frame: u64, specs: &[OptionSpec], values: &mut [Value]) {
    let i = (frame as usize * 7) % specs.len();
    values[i] = match (&specs[i].kind, &values[i]) {
        (Kind::Bool, Value::Bool(b)) => Value::Bool(!b),
        (Kind::Int { min, max }, Value::Int(v)) => Value::Int(if *v >= *max { *min } else { v + 1 }),
        (Kind::Float { min, max }, Value::Float(v)) => Value::Float(if *v >= *max { *min } else { (v + 0.01).min(*max) }),
        (Kind::Choice(c), Value::Choice(v)) => Value::Choice((v + 1) % c.len()),
        (Kind::Text, Value::Text(t)) => Value::Text(if t.len() > 12 { String::new() } else { format!("{t}a") }),
        (k, _) => default_value(k),
    };
}

/// One row of the scan queue table.
pub struct Row {
    pub frame: u32,
    pub file: String,
    pub size: String,
    pub dpi: u32,
    pub status: &'static str,
}

pub const TABLE_ROWS: usize = 1000;
pub const TABLE_COLUMNS: [&str; 5] = ["#", "File", "Size", "DPI", "Status"];

pub fn rows() -> Vec<Row> {
    (0..TABLE_ROWS as u32)
        .map(|i| Row {
            frame: i + 1,
            file: format!("scan{:04}.tif", i + 1),
            size: format!("{}×{}", 8000 - (i % 7) * 100, 5600 - (i % 5) * 100),
            dpi: [2400, 3600, 4000, 7200][i as usize % 4],
            status: ["Scanned", "Queued", "Scanning", "Failed"][(i as usize * 13) % 4],
        })
        .collect()
}

impl Row {
    pub fn cell(&self, c: usize) -> String {
        match c {
            0 => self.frame.to_string(),
            1 => self.file.clone(),
            2 => self.size.clone(),
            3 => self.dpi.to_string(),
            _ => self.status.to_string(),
        }
    }
}

/// Menu bar: (menu, items).
pub const MENUS: [(&str, &[&str]); 4] = [
    ("File", &["Open…", "Save", "Save as…", "Print…", "Quit"]),
    ("Edit", &["Undo", "Redo", "Copy image", "Preferences…"]),
    ("Scan", &["Preview", "Scan", "Batch scan", "Abort"]),
    ("Help", &["Documentation", "About"]),
];

// ---------------------------------------------------------------------------------------------
// CPU develop path (for frameworks without a GPU hook on Windows). Mirrors the WGSL exactly.
// ---------------------------------------------------------------------------------------------

#[inline]
fn develop_px(raw: [f32; 3], t: &Tone) -> [f32; 3] {
    let mut out = [0.0; 3];
    for c in 0..3 {
        let mut v = if t.invert {
            let d = (t.base[c].max(1e-6) / raw[c].max(1e-6)).log2();
            d.max(0.0) / t.dmax.max(1e-3)
        } else {
            raw[c].max(0.0).powf(1.0 / 2.2)
        };
        v *= t.exposure.exp2();
        v = ((v - t.black) / (t.white - t.black).max(1e-4)).clamp(0.0, 1.0);
        out[c] = v.powf(1.0 / t.gamma.max(1e-3));
    }
    out
}

/// Develops the visible part of the image into a `w`×`h` BGRA8 buffer (box filter when zoomed
/// out, nearest when zoomed in), in parallel rows. Returns display-encoded pixels.
pub fn develop_viewport(img: &Image16, view: View, tone: &Tone, w: u32, h: u32, bgra: &mut Vec<u8>) {
    bgra.resize(w as usize * h as usize * 4, 0);
    let (iw, ih) = (img.width as i64, img.height as i64);
    let foot = 1.0 / view.zoom;
    let n = (foot.ceil() as i64).clamp(1, 6);
    let step = foot / n as f32;
    bgra.par_chunks_mut(w as usize * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w as usize {
            let ip = view.to_image([x as f32 + 0.5, y as f32 + 0.5], (w as f32, h as f32));
            let px = &mut row[x * 4..x * 4 + 4];
            if ip[0] < 0.0 || ip[1] < 0.0 || ip[0] >= iw as f32 || ip[1] >= ih as f32 {
                px.copy_from_slice(&[28, 28, 28, 255]);
                continue;
            }
            let mut acc = [0f32; 3];
            for sy in 0..n {
                for sx in 0..n {
                    let ox = ip[0] + (sx as f32 + 0.5) * step - foot * 0.5;
                    let oy = ip[1] + (sy as f32 + 0.5) * step - foot * 0.5;
                    let (xx, yy) = ((ox.floor() as i64).clamp(0, iw - 1), (oy.floor() as i64).clamp(0, ih - 1));
                    let i = ((yy * iw + xx) * 4) as usize;
                    for c in 0..3 {
                        acc[c] += img.data[i + c] as f32;
                    }
                }
            }
            let k = 1.0 / (65535.0 * (n * n) as f32);
            let c = develop_px([acc[0] * k, acc[1] * k, acc[2] * k], tone);
            px[0] = (c[2] * 255.0 + 0.5) as u8;
            px[1] = (c[1] * 255.0 + 0.5) as u8;
            px[2] = (c[0] * 255.0 + 0.5) as u8;
            px[3] = 255;
        }
    });
}

/// 3×256 histogram of the developed image, every `HIST_STRIDE` pixels, in parallel.
pub fn histogram(img: &Image16, tone: &Tone) -> Vec<u32> {
    let s = crate::HIST_STRIDE as usize;
    let w = img.width as usize;
    (0..img.height as usize)
        .into_par_iter()
        .step_by(s)
        .fold(
            || vec![0u32; 768],
            |mut bins, y| {
                for x in (0..w).step_by(s) {
                    let i = (y * w + x) * 4;
                    let raw = [img.data[i] as f32 / 65535.0, img.data[i + 1] as f32 / 65535.0, img.data[i + 2] as f32 / 65535.0];
                    let c = develop_px(raw, tone);
                    for ch in 0..3 {
                        bins[ch * 256 + ((c[ch] * 255.0 + 0.5) as usize).min(255)] += 1;
                    }
                }
                bins
            },
        )
        .reduce(|| vec![0u32; 768], |mut a, b| {
            for (x, y) in a.iter_mut().zip(b) {
                *x += y;
            }
            a
        })
}

/// Draws a histogram into a `w`×`h` BGRA8 buffer (same look as hist_draw.wgsl).
pub fn draw_histogram(bins: &[u32], w: u32, h: u32, bgra: &mut Vec<u8>) {
    bgra.resize(w as usize * h as usize * 4, 0);
    let top = (1..255).map(|i| bins[i].max(bins[256 + i]).max(bins[512 + i])).max().unwrap_or(1).max(1) as f32;
    for y in 0..h as usize {
        let hh = 1.0 - (y as f32 + 0.5) / h as f32;
        for x in 0..w as usize {
            let b = ((x as f32 + 0.5) / w as f32 * 256.0) as usize;
            let on = |ch: usize| if bins[ch * 256 + b.min(255)] as f32 / top > hh { 0.8 } else { 0.0 };
            let (r, g, bl) = (0.09 + on(0), 0.09 + on(1), 0.09 + on(2));
            let i = (y * w as usize + x) * 4;
            bgra[i..i + 4].copy_from_slice(&[(bl * 255.0) as u8, (g * 255.0) as u8, (r * 255.0) as u8, 255]);
        }
    }
}

/// Index of a choice label within its option's list (every choice list starts at index 0).
pub fn option_specs_choice_index(label: &str) -> usize {
    for list in [&["Auto", "Manual", "Off", "Custom"][..], &["sRGB", "Adobe RGB", "ProPhoto RGB", "Wide Gamut", "Device"][..]] {
        if let Some(i) = list.iter().position(|x| *x == label) {
            return i;
        }
    }
    0
}
