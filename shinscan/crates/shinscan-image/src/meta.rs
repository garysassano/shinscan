//! Trustworthy source measurements and provenance for scanned and opened pages.
//!
//! Working buffers in ShinScan are always RGBA16 (`Image16`). `SourceFacts` tracks what the
//! scanner or file actually delivered — resolution on both axes, sample depth, color model,
//! transport route, and how each value was established — so exports, physical sizing and UI
//! readouts never mistake a 16-bit working buffer or an assumed 300 dpi fallback for verified
//! source precision.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Fallback resolution when a file carries no usable density tag (or conflicting tags).
pub const DEFAULT_ASSUMED_DPI: f32 = 300.0;

/// Minimum and maximum finite density values accepted from file headers or drivers.
pub const MIN_VALID_DPI: f32 = 10.0;
pub const MAX_VALID_DPI: f32 = 20_000.0;

/// How a page's physical resolution (DPI) was established.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DpiProvenance {
    /// Confirmed by the scanner driver/helper or explicit PDF page geometry.
    Confirmed,
    /// Read from image file metadata (PNG pHYs, TIFF X/YResolution, JPEG EXIF/JFIF, BMP header).
    Header,
    /// Taken from the scan request because the backend/image did not confirm applied resolution.
    Requested,
    /// Missing, invalid, or conflicting metadata; fell back to [`DEFAULT_ASSUMED_DPI`].
    #[default]
    Assumed,
}

impl DpiProvenance {
    pub fn label(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Header => "from file header",
            Self::Requested => "requested (unconfirmed)",
            Self::Assumed => "assumed",
        }
    }
}

/// How a page's native sample bit depth was established.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DepthProvenance {
    /// Confirmed by the scanner driver/helper or decoded lossless stream.
    Confirmed,
    /// Read from the image file header (e.g. PNG IHDR, TIFF BitsPerSample, BMP bpp).
    Header,
    /// Taken from the scan request without independent confirmation.
    Requested,
    /// Unknown / assumed default.
    #[default]
    Assumed,
}

/// Native color model of the acquired or opened source (independent of RGBA16 working storage).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceColorModel {
    #[default]
    Rgb,
    Gray,
    BlackWhite,
}

impl SourceColorModel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Gray => "Grayscale",
            Self::BlackWhite => "B&W",
        }
    }
}

/// Immutable source facts captured when a page is scanned or opened.
/// Shared across duplicates and split items derived from the same original.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceFacts {
    pub dpi_x: f32,
    pub dpi_y: f32,
    pub dpi_provenance: DpiProvenance,
    pub requested_dpi: Option<u32>,
    /// Native bits per sample (1, 8, or 16).
    pub bits_per_sample: u8,
    pub depth_provenance: DepthProvenance,
    pub requested_bits: Option<u8>,
    pub color_model: SourceColorModel,
    /// Where the pixels came from (e.g. "eSCL (network)", "WIA", "TWAIN", "PNG", "TIFF", "PDF").
    pub route: Option<String>,
    /// True when the transfer or source file used lossy compression (e.g. JPEG).
    pub lossy_transport: bool,
    /// Human-readable diagnostic when axes differ, tags conflicted, or the device downgraded a setting.
    pub source_note: Option<String>,
    /// For imported PDF pages, the original PDF page box in millimetres (separate from render DPI).
    pub pdf_page_mm: Option<(f32, f32)>,
    /// Embedded ICC color profile bytes read from the source file (PNG `iCCP`, JPEG `APP2`, TIFF tag 34675).
    /// Skipped in JSON persistence so prefs/sidecars remain tiny.
    #[serde(skip)]
    pub icc_profile: Option<Arc<[u8]>>,
}

impl Default for SourceFacts {
    fn default() -> Self {
        Self::assumed(8, SourceColorModel::Rgb)
    }
}

impl SourceFacts {
    /// Validates a candidate DPI value (finite and within realistic scan/print bounds).
    pub fn valid_dpi(dpi: f32) -> Option<f32> {
        (dpi.is_finite() && (MIN_VALID_DPI..=MAX_VALID_DPI).contains(&dpi)).then_some(dpi)
    }

    /// Creates assumed facts at [`DEFAULT_ASSUMED_DPI`].
    pub fn assumed(bits_per_sample: u8, color_model: SourceColorModel) -> Self {
        Self {
            dpi_x: DEFAULT_ASSUMED_DPI,
            dpi_y: DEFAULT_ASSUMED_DPI,
            dpi_provenance: DpiProvenance::Assumed,
            requested_dpi: None,
            bits_per_sample,
            depth_provenance: DepthProvenance::Assumed,
            requested_bits: None,
            color_model,
            route: None,
            lossy_transport: false,
            source_note: None,
            pdf_page_mm: None,
            icc_profile: None,
        }
    }

    /// Creates confirmed scanner facts (e.g. synthetic scanner or helper-confirmed capture).
    pub fn confirmed(dpi: f32, bits_per_sample: u8, color_model: SourceColorModel, route: impl Into<String>) -> Self {
        let (dpi, prov) = match Self::valid_dpi(dpi) {
            Some(d) => (d, DpiProvenance::Confirmed),
            None => (DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed),
        };
        Self {
            dpi_x: dpi,
            dpi_y: dpi,
            dpi_provenance: prov,
            requested_dpi: Some(dpi.round() as u32),
            bits_per_sample,
            depth_provenance: DepthProvenance::Confirmed,
            requested_bits: Some(bits_per_sample),
            color_model,
            route: Some(route.into()),
            lossy_transport: false,
            source_note: None,
            pdf_page_mm: None,
            icc_profile: None,
        }
    }

    /// Creates facts from a scan request when the backend cannot independently confirm applied values.
    pub fn from_request(dpi: u32, bits_per_sample: u8, color_model: SourceColorModel, route: impl Into<String>) -> Self {
        let (d, prov) = match Self::valid_dpi(dpi as f32) {
            Some(v) => (v, DpiProvenance::Requested),
            None => (DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed),
        };
        Self {
            dpi_x: d,
            dpi_y: d,
            dpi_provenance: prov,
            requested_dpi: Some(dpi),
            bits_per_sample,
            depth_provenance: DepthProvenance::Requested,
            requested_bits: Some(bits_per_sample),
            color_model,
            route: Some(route.into()),
            lossy_transport: false,
            source_note: None,
            pdf_page_mm: None,
            icc_profile: None,
        }
    }

    /// Primary scalar DPI (horizontal axis when square; average if slightly anisotropic).
    pub fn dpi(&self) -> f32 {
        let x = Self::valid_dpi(self.dpi_x).unwrap_or(DEFAULT_ASSUMED_DPI);
        let y = Self::valid_dpi(self.dpi_y).unwrap_or(x);
        if (x - y).abs() <= 0.5 { x } else { 0.5 * (x + y) }
    }

    /// True when horizontal and vertical resolutions differ meaningfully.
    pub fn is_anisotropic(&self) -> bool {
        (self.dpi_x - self.dpi_y).abs() > 0.5
    }

    /// True when DPI fell back to an assumed value rather than coming from the device or file.
    pub fn is_assumed(&self) -> bool {
        self.dpi_provenance == DpiProvenance::Assumed
    }

    /// Physical extent in millimetres for `width × height` pixels using per-axis DPI.
    pub fn extent_mm(&self, width: u32, height: u32) -> (f32, f32) {
        let dx = Self::valid_dpi(self.dpi_x).unwrap_or(DEFAULT_ASSUMED_DPI);
        let dy = Self::valid_dpi(self.dpi_y).unwrap_or(dx);
        (width as f32 * 25.4 / dx, height as f32 * 25.4 / dy)
    }

    /// Reconciles decoded/header facts against a scanner request, recording requested values,
    /// upgrading missing header DPI to `Requested`, and noting any downgrade.
    pub fn reconcile_request(&mut self, req_dpi: u32, req_bits: u8, route: impl Into<String>) {
        self.requested_dpi = Some(req_dpi);
        self.requested_bits = Some(req_bits);
        self.route = Some(route.into());

        let mut notes: Vec<String> = self.source_note.take().into_iter().collect();

        if self.dpi_provenance == DpiProvenance::Assumed {
            if let Some(rd) = Self::valid_dpi(req_dpi as f32) {
                self.dpi_x = rd;
                self.dpi_y = rd;
                self.dpi_provenance = DpiProvenance::Requested;
            }
        } else if let Some(rd) = Self::valid_dpi(req_dpi as f32) {
            if (self.dpi_x - rd).abs() > 2.0 || (self.dpi_y - rd).abs() > 2.0 {
                if self.is_anisotropic() {
                    notes.push(format!("requested {req_dpi} dpi, delivered {:.0}×{:.0} dpi", self.dpi_x, self.dpi_y));
                } else {
                    notes.push(format!("requested {req_dpi} dpi, delivered {:.0} dpi", self.dpi_x));
                }
            }
        }

        if req_bits > 0 && self.bits_per_sample < req_bits {
            notes.push(format!("requested {req_bits}-bit, delivered {}-bit", self.bits_per_sample));
        }

        if self.lossy_transport {
            notes.push("lossy transport (JPEG)".into());
        }

        if self.is_anisotropic() {
            let aniso = format!("unequal axes ({:.0}×{:.0} dpi)", self.dpi_x, self.dpi_y);
            if !notes.iter().any(|n| n.contains("×")) {
                notes.push(aniso);
            }
        }

        if !notes.is_empty() {
            self.source_note = Some(notes.join("; "));
        }
    }

    /// Appends a diagnostic note without overwriting an existing one.
    pub fn push_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if note.is_empty() {
            return;
        }
        match &mut self.source_note {
            Some(existing) if !existing.is_empty() => {
                existing.push_str("; ");
                existing.push_str(&note);
            }
            slot => *slot = Some(note),
        }
    }

    /// Compact DPI label for status bars and input readouts.
    pub fn dpi_label(&self) -> String {
        let base = if self.is_anisotropic() {
            format!("{:.0}×{:.0} dpi", self.dpi_x, self.dpi_y)
        } else {
            format!("{:.0} dpi", self.dpi())
        };
        match self.dpi_provenance {
            DpiProvenance::Assumed => format!("{base} (assumed)"),
            DpiProvenance::Requested => format!("{base} (unconfirmed)"),
            DpiProvenance::Confirmed | DpiProvenance::Header => base,
        }
    }

    /// Multi-field technical summary for tooltips and input readouts.
    pub fn detail_label(&self) -> String {
        let mut parts = vec![self.dpi_label(), format!("{}-bit {}", self.bits_per_sample, self.color_model.label())];
        if let Some(icc) = self.icc_profile.as_deref() {
            if !crate::icc::is_srgb_named(icc) {
                if let Some(desc) = crate::icc::parse_icc_description(icc) {
                    parts.push(desc);
                }
            }
        }
        if let Some(route) = &self.route {
            if !route.is_empty() {
                parts.push(route.clone());
            }
        }
        if let Some(note) = &self.source_note {
            if !note.is_empty() {
                parts.push(note.clone());
            }
        }
        parts.join(" · ")
    }
}

/// Parses JFIF (APP0) and EXIF (APP1) resolution tags from a JPEG byte stream.
///
/// Returns `(Some((dpi_x, dpi_y)), note)` when a consistent, valid density is found, or
/// `(None, Some(conflict_note))` when JFIF and EXIF both provide valid densities that disagree.
pub fn parse_jpeg_dpi(bytes: &[u8]) -> (Option<(f32, f32)>, Option<String>) {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return (None, None);
    }
    let mut jfif: Option<(f32, f32)> = None;
    let mut exif: Option<(f32, f32)> = None;

    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        // Skip padding 0xFF bytes.
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        // Start of Scan or End of Image: metadata headers are over.
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // Standalone markers without length.
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[i + 2..i + seg_len];
        if marker == 0xE0 && jfif.is_none() {
            jfif = parse_jfif_app0(payload);
        } else if marker == 0xE1 && exif.is_none() {
            exif = parse_exif_app1(payload);
        }
        i += seg_len;
    }

    match (jfif, exif) {
        (Some(j), Some(e)) => {
            if (j.0 - e.0).abs() > 1.5 || (j.1 - e.1).abs() > 1.5 {
                (
                    None,
                    Some(format!(
                        "conflicting JPEG resolution tags (JFIF {:.0}×{:.0}, EXIF {:.0}×{:.0} dpi)",
                        j.0, j.1, e.0, e.1
                    )),
                )
            } else {
                (Some(e), None)
            }
        }
        (None, Some(e)) => (Some(e), None),
        (Some(j), None) => (Some(j), None),
        (None, None) => (None, None),
    }
}

fn parse_jfif_app0(payload: &[u8]) -> Option<(f32, f32)> {
    // "JFIF\0" (5) + version (2) + units (1) + xDensity (2) + yDensity (2) = 12 bytes
    if payload.len() < 12 || &payload[..5] != b"JFIF\0" {
        return None;
    }
    let units = payload[7];
    let x = u16::from_be_bytes([payload[8], payload[9]]) as f32;
    let y = u16::from_be_bytes([payload[10], payload[11]]) as f32;
    let scale = match units {
        1 => 1.0,  // pixels per inch
        2 => 2.54, // pixels per cm -> dpi
        _ => return None, // 0 = aspect ratio only, not physical resolution
    };
    let dx = SourceFacts::valid_dpi(x * scale)?;
    let dy = SourceFacts::valid_dpi(y * scale)?;
    Some((dx, dy))
}

fn parse_exif_app1(payload: &[u8]) -> Option<(f32, f32)> {
    if payload.len() < 14 || &payload[..6] != b"Exif\0\0" {
        return None;
    }
    parse_exif_tiff_dpi(&payload[6..])
}

/// Parses XResolution / YResolution / ResolutionUnit from a raw TIFF/EXIF header block
/// (starting at `"II"` or `"MM"`). Used by JPEG APP1, WebP `EXIF`, and ISO-BMFF/JXL EXIF boxes.
pub fn parse_exif_tiff_dpi(tiff: &[u8]) -> Option<(f32, f32)> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd0 = u32_at(4)? as usize;
    let count = u16_at(ifd0)? as usize;

    let mut xres: Option<f32> = None;
    let mut yres: Option<f32> = None;
    let mut unit: Option<u16> = None;

    for idx in 0..count.min(256) {
        let entry = ifd0 + 2 + idx * 12;
        if entry + 12 > tiff.len() {
            break;
        }
        let tag = u16_at(entry)?;
        let ty = u16_at(entry + 2)?;
        let cnt = u32_at(entry + 4)?;
        match tag {
            282 | 283 if ty == 5 && cnt >= 1 => {
                // RATIONAL (two u32s at offset)
                let off = u32_at(entry + 8)? as usize;
                let (num, den) = (u32_at(off)?, u32_at(off + 4)?);
                if den > 0 {
                    let v = num as f32 / den as f32;
                    if tag == 282 {
                        xres = Some(v);
                    } else {
                        yres = Some(v);
                    }
                }
            }
            296 if ty == 3 && cnt >= 1 => {
                // SHORT inline at entry + 8
                unit = u16_at(entry + 8);
            }
            _ => {}
        }
    }

    // EXIF ResolutionUnit defaults to 2 (inches) when omitted.
    let scale = match unit.unwrap_or(2) {
        2 => 1.0,
        3 => 2.54,
        _ => return None,
    };
    let (xr, yr) = match (xres, yres) {
        (Some(x), Some(y)) => (x, y),
        (Some(x), None) => (x, x),
        (None, Some(y)) => (y, y),
        (None, None) => return None,
    };
    let dx = SourceFacts::valid_dpi(xr * scale)?;
    let dy = SourceFacts::valid_dpi(yr * scale)?;
    Some((dx, dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jfif_jpeg(units: u8, x: u16, y: u16) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 16];
        b.extend_from_slice(b"JFIF\0");
        b.extend_from_slice(&[1, 1, units]);
        b.extend_from_slice(&x.to_be_bytes());
        b.extend_from_slice(&y.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0xFF, 0xD9]);
        b
    }

    fn exif_segment(x_dpi: u32, y_dpi: u32, unit: u16) -> Vec<u8> {
        // Minimal little-endian TIFF header + 3 IFD0 entries (XRes, YRes, ResUnit).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8
        tiff.extend_from_slice(&3u16.to_le_bytes()); // 3 entries
        let rat_x_off = 8 + 2 + 3 * 12 + 4;
        let rat_y_off = rat_x_off + 8;
        // Tag 282 XResolution (RATIONAL=5)
        tiff.extend_from_slice(&282u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(rat_x_off as u32).to_le_bytes());
        // Tag 283 YResolution (RATIONAL=5)
        tiff.extend_from_slice(&283u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(rat_y_off as u32).to_le_bytes());
        // Tag 296 ResolutionUnit (SHORT=3)
        tiff.extend_from_slice(&296u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&unit.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        // Next IFD offset = 0
        tiff.extend_from_slice(&0u32.to_le_bytes());
        // Rationals
        tiff.extend_from_slice(&x_dpi.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&y_dpi.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());

        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff);
        let len = (payload.len() + 2) as u16;
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&len.to_be_bytes());
        seg.extend_from_slice(&payload);
        seg
    }

    #[test]
    fn parses_jfif_exif_and_flags_conflicts() {
        assert_eq!(parse_jpeg_dpi(&jfif_jpeg(1, 600, 600)), (Some((600.0, 600.0)), None));
        // Units 0 (aspect ratio) is not a physical DPI.
        assert_eq!(parse_jpeg_dpi(&jfif_jpeg(0, 1, 1)), (None, None));
        // Units 2 = pixels per cm (118 px/cm ≈ 299.72 dpi).
        let (d, note) = parse_jpeg_dpi(&jfif_jpeg(2, 118, 118));
        assert!(note.is_none());
        assert!((d.unwrap().0 - 299.72).abs() < 0.1);

        // Conflicting JFIF (300) and EXIF (600) must fall back to None + conflict note.
        let mut conflict = jfif_jpeg(1, 300, 300);
        conflict.truncate(conflict.len() - 2); // strip EOI
        conflict.extend_from_slice(&exif_segment(600, 600, 2));
        conflict.extend_from_slice(&[0xFF, 0xD9]);
        let (d, note) = parse_jpeg_dpi(&conflict);
        assert!(d.is_none(), "conflicting DPI tags must not pick silently");
        assert!(note.unwrap().contains("conflicting"));
    }

    #[test]
    fn reconcile_reports_downgrades_and_preserves_unconfirmed_requests() {
        let mut f = SourceFacts::assumed(8, SourceColorModel::Rgb);
        f.reconcile_request(600, 16, "eSCL (network)");
        assert_eq!(f.dpi(), 600.0);
        assert_eq!(f.dpi_provenance, DpiProvenance::Requested);
        assert!(f.source_note.as_deref().unwrap().contains("requested 16-bit, delivered 8-bit"));
    }
}
