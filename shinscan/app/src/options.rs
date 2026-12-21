//! Scanner acquisition and output options, plus the standard paper-size catalog.
//! Per-page adjustments live directly on each `doc::Page` (`page_state.rs`), never here.

use shinscan_devices::{Capabilities, ColorMode, ScanRequest, Source, SourceCaps, pixels};
use shinscan_settings::{Kind, Schema, Setting, SettingsPanel, Value};

pub const SOURCE: &str = "input.source";
pub const RES: &str = "input.resolution";
pub const BITS: &str = "input.bits";
pub const FOLDER: &str = "output.folder";
pub const ORIGINALS_FOLDER: &str = "output.originals_folder";
pub const NAME: &str = "output.name";
pub const KEEP: &str = "output.keep";
pub const SKIP_BLANK: &str = "input.skip_blank";
pub const AUTO_FEED: &str = "input.auto_feed";

pub const STRENGTHS: [&str; 3] = ["Gentle", "Normal", "Strong"];
pub const LEVELS4: [&str; 4] = ["Off", "Low", "Mid", "High"];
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

/// Scanner capture and output preferences only.
pub fn schema() -> Schema {
    Schema::new(vec![
        Setting::new(SOURCE, "Source", "Input", "Scanner", choice(&["(no scanner)"])),
        Setting::new(RES, "Scan resolution", "Input", "Scanner", choice(&["300 dpi"])),
        Setting::new(BITS, "Bits per sample", "Input", "Scanner", choice(&["8"])),
        Setting::new(AUTO_FEED, "Start when paper is loaded", "Input", "Scanner", Kind::Bool).default(Value::Bool(false)),
        Setting::new(SKIP_BLANK, "Leave out blank pages", "Input", "Scanner", Kind::Bool).default(Value::Bool(false)),
        Setting::new(FOLDER, "Folder", "Output", "Files", Kind::Text { placeholder: "Where scans are saved" }).default(Value::Text(default_folder())),
        Setting::new(ORIGINALS_FOLDER, "Originals folder", "Output", "Files", Kind::Text { placeholder: "Default: Originals subfolder" }).default(Value::Text(String::new())),
        Setting::new(NAME, "File name", "Output", "Files", Kind::Text { placeholder: "scan####" }).default(Value::Text("scan####".into())),
        Setting::new(KEEP, "Keep the original scan (lossless)", "Output", "Files", Kind::Bool).default(Value::Bool(true)),
    ])
}

/// Resolved folder where immutable lossless originals are stored.
/// Defaults to `<Folder>/Originals` when `ORIGINALS_FOLDER` is left blank.
pub fn resolved_originals_folder(p: &SettingsPanel) -> std::path::PathBuf {
    let custom = p.get::<String>(ORIGINALS_FOLDER).unwrap_or_default();
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        return std::path::PathBuf::from(trimmed);
    }
    let base = p.get::<String>(FOLDER).unwrap_or_else(default_folder);
    std::path::PathBuf::from(base).join("Originals")
}

/// One line for tooltips: "Flatbed · 300 dpi".
pub fn summary(p: &SettingsPanel) -> String {
    let src = p.choice_label(SOURCE).unwrap_or("");
    let src = match src {
        s if s.starts_with("Film") => "Film",
        s => s,
    };
    let bits = p.choice_label(BITS).filter(|b| *b == "16").map(|_| " · 16-bit").unwrap_or("");
    format!("{src} · {}{bits}", p.choice_label(RES).unwrap_or(""))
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

/// Preferred capture color mode for a source (always Color when supported so every page keeps
/// full RGB for non-destructive editing).
pub fn preferred_color_mode(sc: &SourceCaps) -> ColorMode {
    if sc.color_modes.contains(&ColorMode::Color) {
        ColorMode::Color
    } else if sc.color_modes.contains(&ColorMode::Gray) {
        ColorMode::Gray
    } else {
        sc.color_modes.first().copied().unwrap_or(ColorMode::Color)
    }
}

/// Fills resolution and bit depth for the selected source, honoring valid `(mode, depth, dpi)` combinations.
pub fn apply_source(p: &mut SettingsPanel, caps: &Capabilities) {
    let Some(sc) = current_source(p, caps).cloned() else { return };
    let film = sc.source == Source::Film;
    let mode = preferred_color_mode(&sc);
    let mut avail_bits = sc.bit_depths_for(mode);
    if avail_bits.is_empty() {
        avail_bits.push(if mode == ColorMode::BlackWhite { 1 } else { 8 });
    }
    let bits_labels: Vec<String> = avail_bits.iter().map(|b| b.to_string()).collect();
    let deepest = avail_bits.len().saturating_sub(1);
    let pick_bits_idx = if film { deepest } else { 0 };
    p.set_choices(BITS, bits_labels, Some(pick_bits_idx));
    apply_bit_depth(p, caps);
}

/// Refreshes available scan resolutions for the currently selected `(source, bit_depth)` combination.
pub fn apply_bit_depth(p: &mut SettingsPanel, caps: &Capabilities) {
    let Some(sc) = current_source(p, caps).cloned() else { return };
    let film = sc.source == Source::Film;
    let mode = preferred_color_mode(&sc);
    let chosen_bits = p
        .choice_label(BITS)
        .and_then(|b| b.parse::<u8>().ok())
        .unwrap_or(if mode == ColorMode::BlackWhite { 1 } else { 8 });
    let mut avail_res = sc.resolutions_for(mode, chosen_bits);
    if avail_res.is_empty() {
        avail_res = sc.resolutions.clone();
    }
    if avail_res.is_empty() {
        avail_res.push(300);
    }
    let prev_res = p.choice_label(RES).and_then(leading_number);
    let want = prev_res.filter(|r| avail_res.contains(r)).unwrap_or(if film { 2400 } else { 300 });
    let pick = avail_res.iter().position(|&r| r >= want).unwrap_or(avail_res.len().saturating_sub(1));
    let res: Vec<String> = avail_res.iter().map(|r| format!("{r} dpi")).collect();
    p.set_choices(RES, res, Some(pick));
}

fn leading_number(label: &str) -> Option<u32> {
    label.split_whitespace().next()?.parse().ok()
}

/// The scan the panel describes. Always captures in full Color when the scanner supports it
/// so originals keep full RGB data for non-destructive Color / Grayscale switching and chroma detection.
pub fn request(p: &SettingsPanel, caps: &Capabilities) -> Option<ScanRequest> {
    let sc = current_source(p, caps)?;
    let area_mm = None;
    let mode = preferred_color_mode(sc);
    let avail_bits = sc.bit_depths_for(mode);
    let default_bits = avail_bits.first().copied().unwrap_or(if mode == ColorMode::BlackWhite { 1 } else { 8 });
    let bit_depth = p
        .choice_label(BITS)
        .and_then(|b| b.parse::<u8>().ok())
        .filter(|b| avail_bits.is_empty() || avail_bits.contains(b))
        .unwrap_or(default_bits);
    let avail_res = sc.resolutions_for(mode, bit_depth);
    let res_list = if avail_res.is_empty() { &sc.resolutions } else { &avail_res };
    let default_res = res_list.first().copied().unwrap_or(300);
    let resolution = p
        .choice_label(RES)
        .and_then(leading_number)
        .filter(|r| res_list.is_empty() || res_list.contains(r))
        .unwrap_or(default_res);
    Some(ScanRequest {
        source: sc.source,
        resolution,
        color_mode: mode,
        bit_depth,
        area_mm,
    })
}

/// The size list's entry for a sheet in mm (either way round), 0 ("No frame") for none.
pub fn paper_index(paper: Option<(f32, f32)>) -> usize {
    let Some((w, h)) = paper else { return 0 };
    let (a, b) = (w.min(h), w.max(h));
    PAPER_SIZES.iter().position(|s| s.1 == a && s.2 == b).unwrap_or(CUSTOM)
}

/// A quick preview: the lowest resolution that still gives ~1,500 px on the long side, at lowest depth.
pub fn preview_request(p: &SettingsPanel, caps: &Capabilities) -> Option<ScanRequest> {
    let mut req = request(p, caps)?;
    let sc = current_source(p, caps)?;
    let avail_bits = sc.bit_depths_for(req.color_mode);
    req.bit_depth = avail_bits.first().copied().unwrap_or(if req.color_mode == ColorMode::BlackWhite { 1 } else { 8 });
    let avail_res = sc.resolutions_for(req.color_mode, req.bit_depth);
    let res_list = if avail_res.is_empty() { &sc.resolutions } else { &avail_res };
    req.resolution = res_list
        .iter()
        .copied()
        .find(|&r| {
            let (w, h) = pixels(sc.max_area_mm, r);
            w.max(h) >= 1500
        })
        .or_else(|| res_list.last().copied())?;
    Some(req)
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
        // Every size is portrait and named once.
        for (i, s) in PAPER_SIZES.iter().enumerate().skip(1) {
            assert!(s.1 <= s.2, "{} is not portrait", s.0);
            assert_eq!(paper_index(Some((s.1, s.2))), i, "{} found as another size", s.0);
        }
    }

    #[test]
    fn bw_only_source_with_empty_bit_depths_handles_apply_and_preview() {
        let caps = Capabilities {
            sources: vec![SourceCaps {
                source: Source::Flatbed,
                resolutions: vec![150, 300],
                color_modes: vec![ColorMode::BlackWhite],
                bit_depths: vec![],
                max_area_mm: (215.9, 297.0),
                infrared: false,
                profiles: vec![],
            }],
        };
        let mut p = SettingsPanel::new(schema());
        apply_caps(&mut p, &caps);
        let req = request(&p, &caps).unwrap();
        assert_eq!(req.color_mode, ColorMode::BlackWhite);
        assert_eq!(req.bit_depth, 1);
        assert!(caps.allows(&req));
        let pre = preview_request(&p, &caps).unwrap();
        assert_eq!(pre.color_mode, ColorMode::BlackWhite);
        assert_eq!(pre.bit_depth, 1);
        assert!(caps.allows(&pre));
    }

    #[test]
    fn color_mode_never_offers_gray_only_16_bit_depth() {
        let caps = Capabilities {
            sources: vec![SourceCaps {
                source: Source::Flatbed,
                resolutions: vec![300, 600],
                color_modes: vec![ColorMode::Color, ColorMode::Gray],
                bit_depths: vec![8, 16],
                max_area_mm: (215.9, 297.0),
                infrared: false,
                profiles: vec![shinscan_devices::CaptureProfile {
                    resolutions: vec![300, 600],
                    mode_depths: vec![(ColorMode::Color, 8), (ColorMode::Gray, 16)],
                }],
            }],
        };
        let mut p = SettingsPanel::new(schema());
        apply_caps(&mut p, &caps);
        let req = request(&p, &caps).unwrap();
        assert_eq!(req.color_mode, ColorMode::Color);
        assert_eq!(req.bit_depth, 8);
        assert!(caps.allows(&req));
        // 16-bit must not be in BITS choices for Color capture.
        assert!(!p.set_choice_label(BITS, "16"));
    }
}
