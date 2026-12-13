//! The scan options shown in the settings panel, and how a device's capabilities fill them.

use shinscan_devices::{Capabilities, ColorMode, ScanRequest, Source, SourceCaps, pixels};
use shinscan_settings::{Kind, Schema, Setting, SettingsPanel, Value};

pub const SOURCE: &str = "input.source";
pub const MODE: &str = "input.mode";
pub const RES: &str = "input.resolution";
pub const BITS: &str = "input.bits";
pub const FOLDER: &str = "output.folder";
pub const NAME: &str = "output.name";
pub const KEEP: &str = "output.keep";
pub const SKIP_BLANK: &str = "input.skip_blank";
pub const AUTO_FEED: &str = "input.auto_feed";
pub const GRAY: &str = "page.gray";
pub const STRAIGHTEN: &str = "page.straighten";
pub const UPRIGHT: &str = "page.upright";
pub const CROP: &str = "page.crop";
pub const CLEAN: &str = "page.clean";
pub const STAINS: &str = "page.stains";
pub const SPECKS: &str = "page.specks";
pub const CENTER: &str = "page.center";
pub const STRENGTH: &str = "page.strength";
pub const STRENGTHS: [&str; 3] = ["Gentle", "Normal", "Strong"];
pub const DESCREEN: &str = "page.descreen";
pub const GRAIN: &str = "page.grain";
pub const SHARPEN: &str = "page.sharpen";
pub const LEVELS4: [&str; 4] = ["Off", "Low", "Mid", "High"];
pub const PAPER: &str = "page.paper";
pub(crate) const WIDTH: &str = "page.width";
pub(crate) const HEIGHT: &str = "page.height";
pub const CUSTOM: usize = PAPER_SIZES.len();
/// Page sizes a scan can be placed on, portrait, in mm (landscape items get the turned sheet).
/// First entry: no sheet, keep the cropped dimensions. ISO 216 / JIS, ANSI, photo and card sizes.
pub const PAPER_SIZES: [(&str, f32, f32); 27] = [
    ("No frame", 0.0, 0.0),
    ("A4", 210.0, 297.0),
    ("Letter", 215.9, 279.4),
    ("Legal", 215.9, 355.6),
    ("A5", 148.0, 210.0),
    ("A6", 105.0, 148.0),
    ("A3", 297.0, 420.0),
    ("B5 (JIS)", 182.0, 257.0),
    ("B5 (ISO)", 176.0, 250.0),
    ("B4 (JIS)", 257.0, 364.0),
    ("Executive", 184.15, 266.7),
    ("Half letter", 139.7, 215.9),
    ("Folio", 215.9, 330.2),
    ("Tabloid", 279.4, 431.8),
    ("Photo 3.5 × 5 in", 88.9, 127.0),
    ("Photo 4 × 6 in", 101.6, 152.4),
    ("Photo 5 × 7 in", 127.0, 177.8),
    ("Photo 8 × 10 in", 203.2, 254.0),
    ("Photo 10 × 15 cm", 100.0, 150.0),
    ("Photo 13 × 18 cm", 130.0, 180.0),
    ("ID or bank card", 53.98, 85.6),
    ("Business card", 55.0, 85.0),
    ("Postcard (JP)", 100.0, 148.0),
    ("Envelope DL", 110.0, 220.0),
    ("Envelope C5", 162.0, 229.0),
    ("Envelope #10", 104.8, 241.3),
    ("Invoice", 140.0, 210.0),
];
pub const PAPERS: [&str; CUSTOM + 1] = {
    let mut n = ["Custom"; CUSTOM + 1];
    let mut i = 0;
    while i < PAPER_SIZES.len() {
        n[i] = PAPER_SIZES[i].0;
        i += 1;
    }
    n
};

/// Scanner presets contain only acquisition settings.
pub const PURPOSES: [&str; 1] = ["Manual"];

fn choice(labels: &[&str]) -> Kind {
    Kind::Choice(labels.iter().map(|s| s.to_string()).collect())
}

pub fn default_folder() -> String {
    if let Ok(f) = std::env::var("SHINSCAN_FOLDER") {
        return f;
    }
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_else(|_| ".".into());
    std::path::Path::new(&home).join("Pictures").join("ShinScan").display().to_string()
}

pub fn schema() -> Schema {
    Schema::new(vec![
        Setting::new(SOURCE, "Source", "Input", "Scanner", choice(&["(no scanner)"])),
        Setting::new(MODE, "Color mode", "Input", "Scanner", choice(&["Color"])),
        Setting::new(RES, "Resolution", "Input", "Scanner", choice(&["300 dpi"])),
        Setting::new(BITS, "Bits per sample", "Input", "Scanner", choice(&["8"])),
        Setting::new(AUTO_FEED, "Start when paper is loaded", "Input", "Scanner", Kind::Bool).default(Value::Bool(false)),
        Setting::new(SKIP_BLANK, "Leave out blank pages", "Input", "Scanner", Kind::Bool).default(Value::Bool(false)),
        Setting::new(GRAY, "Grayscale output", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(STRAIGHTEN, "Straighten pages", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(UPRIGHT, "Turn pages upright", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(CROP, "Crop to page edges", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(CLEAN, "Clean up paper and ink", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(STAINS, "Remove rust and stains", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(SPECKS, "Remove dust and specks", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(STRENGTH, "Clean-up strength", "Input", "Page", choice(&STRENGTHS)).default(Value::Choice(1)),
        Setting::new(DESCREEN, "Remove printing dots", "Input", "Filters", Kind::Bool).default(Value::Bool(false)),
        Setting::new(GRAIN, "Reduce grain and noise", "Input", "Filters", choice(&LEVELS4)).default(Value::Choice(0)),
        Setting::new(SHARPEN, "Sharpen", "Input", "Filters", choice(&LEVELS4)).default(Value::Choice(0)),
        Setting::new(PAPER, "Place on page", "Input", "Page", choice(&PAPERS)).default(Value::Choice(0)),
        Setting::new(WIDTH, "Width (mm)", "Input", "Page", Kind::Float { min: 10., max: 600., decimals: 2 }).default(Value::Float(shinscan_settings::OrdF32(210.))),
        Setting::new(HEIGHT, "Height (mm)", "Input", "Page", Kind::Float { min: 10., max: 600., decimals: 2 }).default(Value::Float(shinscan_settings::OrdF32(297.))),
        Setting::new(CENTER, "Centre content", "Input", "Page", Kind::Bool).default(Value::Bool(false)),
        Setting::new(FOLDER, "Folder", "Output", "Files", Kind::Text { placeholder: "Where scans are saved" }).default(Value::Text(default_folder())),
        Setting::new(NAME, "File name", "Output", "Files", Kind::Text { placeholder: "scan####" }).default(Value::Text("scan####".into())),
        Setting::new(KEEP, "Keep the original scan (lossless)", "Output", "Files", Kind::Bool).default(Value::Bool(true)),
    ])
}

/// One line for the top bar: "Flatbed · 300 dpi · Colour".
pub fn summary(p: &SettingsPanel) -> String {
    let src = p.choice_label(SOURCE).unwrap_or("");
    let src = match src {
        s if s.starts_with("Film") => "Film",
        s => s,
    };
    let mode = p.choice_label(MODE).unwrap_or("");
    let bits = p.choice_label(BITS).filter(|b| *b == "16").map(|_| " · 16-bit").unwrap_or("");
    format!("{src} · {} · {mode}{bits}", p.choice_label(RES).unwrap_or(""))
}

/// The source the panel has selected, among the device's.
pub fn current_source<'c>(p: &SettingsPanel, caps: &'c Capabilities) -> Option<&'c SourceCaps> {
    caps.sources.get(p.get::<usize>(SOURCE)?)
}

/// Fills the source list from a newly opened device, then the dependent options.
pub fn apply_caps(p: &mut SettingsPanel, caps: &Capabilities) {
    let labels: Vec<String> = caps.sources.iter().map(|s| s.source.label().to_owned()).collect();
    p.set_choices(SOURCE, labels, None);
    apply_source(p, caps);
}

/// Fills mode, resolution and bit depth for the selected source.
pub fn apply_source(p: &mut SettingsPanel, caps: &Capabilities) {
    let Some(sc) = current_source(p, caps).cloned() else { return };
    let film = sc.source == Source::Film;
    let modes: Vec<String> = sc.color_modes.iter().map(|m| m.label().to_owned()).collect();
    p.set_choices(MODE, modes, None);
    let res: Vec<String> = sc.resolutions.iter().map(|r| format!("{r} dpi")).collect();
    // Film wants detail; documents and prints are fine at 300.
    let want = if film { 2400 } else { 300 };
    let pick = sc.resolutions.iter().position(|&r| r >= want).unwrap_or(sc.resolutions.len().saturating_sub(1));
    p.set_choices(RES, res, Some(pick));
    let bits: Vec<String> = sc.bit_depths.iter().map(|b| b.to_string()).collect();
    let deepest = sc.bit_depths.len().saturating_sub(1);
    p.set_choices(BITS, bits, Some(if film { deepest } else { 0 }));
}

fn leading_number(label: &str) -> Option<u32> {
    label.split_whitespace().next()?.parse().ok()
}

/// The scan the panel describes.
pub fn request(p: &SettingsPanel, caps: &Capabilities) -> Option<ScanRequest> {
    let sc = current_source(p, caps)?;
    // Only a user-drawn preview area can restrict acquisition.
    let area_mm = None;
    let mode = p.choice_label(MODE).and_then(|l| sc.color_modes.iter().copied().find(|m| m.label() == l)).unwrap_or(ColorMode::Color);
    Some(ScanRequest {
        source: sc.source,
        resolution: p.choice_label(RES).and_then(leading_number).unwrap_or(sc.resolutions[0]),
        color_mode: mode,
        bit_depth: p.choice_label(BITS).and_then(|b| b.parse().ok()).unwrap_or(8),
        area_mm,
    })
}

/// The chosen paper size in mm, `None` for "No frame".
pub fn paper(p: &SettingsPanel) -> Option<(f32, f32)> {
    match p.get::<usize>(PAPER)? {
        0 => None,
        CUSTOM => Some((p.get(WIDTH)?, p.get(HEIGHT)?)),
        i => PAPER_SIZES.get(i).map(|s| (s.1, s.2)),
    }
}

pub fn set_paper(p: &mut SettingsPanel, sheet: Option<(f32, f32)>) {
    let index = paper_index(sheet);
    if let Some((w, h)) = sheet.filter(|_| index == CUSTOM) {
        p.set(WIDTH, Value::Float(shinscan_settings::OrdF32(w)));
        p.set(HEIGHT, Value::Float(shinscan_settings::OrdF32(h)));
    }
    p.set(PAPER, Value::Choice(index));
}

/// The size list's entry for a sheet in mm (either way round), 0 ("No frame") for none.
pub fn paper_index(paper: Option<(f32, f32)>) -> usize {
    let Some((w, h)) = paper else { return 0 };
    let (a, b) = (w.min(h), w.max(h));
    PAPER_SIZES.iter().position(|s| s.1 == a && s.2 == b).unwrap_or(CUSTOM)
}

/// A quick preview: the lowest resolution that still gives ~1,500 px on the long side, 8-bit.
pub fn preview_request(p: &SettingsPanel, caps: &Capabilities) -> Option<ScanRequest> {
    let mut req = request(p, caps)?;
    let sc = current_source(p, caps)?;
    req.resolution = sc.resolutions.iter().copied().find(|&r| {
        let (w, h) = pixels(sc.max_area_mm, r);
        w.max(h) >= 1500
    })
    .unwrap_or(*sc.resolutions.last()?);
    req.bit_depth = sc.bit_depths[0];
    Some(req)
}

/// The page fixes for paper sources (film has its own framing) and the filters for any source;
/// `None` when nothing is asked for.
pub fn page_options(p: &SettingsPanel, source: Source) -> Option<shinscan_image::PageOptions> {
    let on = |id: &str, default: bool| p.get::<bool>(id).unwrap_or(default);
    let filters = shinscan_image::Filters {
        descreen: source != Source::Film && on(DESCREEN, false),
        grain: p.get::<usize>(GRAIN).unwrap_or(0).min(3) as u8,
        sharpen: p.get::<usize>(SHARPEN).unwrap_or(0).min(3) as u8,
        negative: source == Source::Film,
    };
    if source == Source::Film {
        return filters.any().then(|| shinscan_image::PageOptions { filters, ..Default::default() });
    }
    let o = shinscan_image::PageOptions {
        profile: Default::default(),
        grayscale: on(GRAY, false),
        straighten: on(STRAIGHTEN, false),
        upright: on(UPRIGHT, true),
        crop: on(CROP, true),
        stains: on(STAINS, false),
        despeckle: on(SPECKS, true),
        clean: on(CLEAN, true),
        strength: match p.get::<usize>(STRENGTH).unwrap_or(1) {
            0 => shinscan_image::Strength::Gentle,
            2 => shinscan_image::Strength::Strong,
            _ => shinscan_image::Strength::Normal,
        },
        center: on(CENTER, false),
        fed: matches!(source, Source::Adf | Source::AdfDuplex),
        paper: paper(p),
        filters,
    };
    (o.fixes() || filters.any() || o.strength != Default::default()).then_some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_sizes_are_found_either_way_round() {
        assert_eq!(paper_index(None), 0);
        assert_eq!(PAPERS[paper_index(Some((210.0, 297.0)))], "A4");
        assert_eq!(PAPERS[paper_index(Some((297.0, 210.0)))], "A4");
        assert_eq!(PAPERS[paper_index(Some((215.9, 279.4)))], "Letter");
        assert_eq!(PAPERS[paper_index(Some((152.4, 101.6)))], "Photo 4 × 6 in");
        assert_eq!(paper_index(Some((123.0, 456.0))), CUSTOM);
        let mut panel = SettingsPanel::new(schema());
        for size in [Some((210.1, 297.)), None, Some((57., 116.6)), Some((210., 297.))] {
            set_paper(&mut panel, size);
            assert_eq!(paper(&panel), size);
        }
        // Every size is portrait and named once.
        for (i, s) in PAPER_SIZES.iter().enumerate().skip(1) {
            assert!(s.1 <= s.2, "{} is not portrait", s.0);
            assert_eq!(paper_index(Some((s.1, s.2))), i, "{} found as another size", s.0);
        }
    }
}
