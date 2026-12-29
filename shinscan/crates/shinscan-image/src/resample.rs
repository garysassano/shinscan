//! High-precision output resampling, export resolution/format/encoding policies,
//! outward-rounded redaction enforcement, and 1-bit B&W packing.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::page::{LocalPaper, weigh};
use crate::wide::{to_u16, wide};
use crate::{CropRect, JPEG_QUALITY, PDF_JPEG_QUALITY};

/// Authoritative export file format (replaces raw numeric indices).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExportFormat {
    #[default]
    Pdf,
    Tiff,
    Png,
    Jpeg,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 4] = [Self::Pdf, Self::Tiff, Self::Png, Self::Jpeg];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Tiff => "TIFF",
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
        }
    }

    pub fn filter_label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Tiff => "TIFF",
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Tiff => "tif",
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Tiff => "tiff",
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        match k.trim().to_ascii_lowercase().as_str() {
            "pdf" => Some(Self::Pdf),
            "tif" | "tiff" => Some(Self::Tiff),
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Pdf => 0,
            Self::Tiff => 1,
            Self::Png => 2,
            Self::Jpeg => 3,
        }
    }

    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Tiff,
            2 => Self::Png,
            3 => Self::Jpeg,
            _ => Self::Pdf,
        }
    }

    /// Format/encoding compatibility matrix (EXPORT-PLAN §4).
    /// Returns `Ok(())` when supported, or `Err(reason)` explaining why disabled.
    pub fn check_encoding(self, enc: ExportEncoding) -> Result<(), &'static str> {
        use ExportEncoding::*;
        match (self, enc) {
            (_, MatchPage) => Ok(()),
            (Self::Pdf, Rgb8 | Gray8 | Bw1) => Ok(()),
            (Self::Pdf, Rgb16 | Gray16) => Err("16-bit PDF image streams are not enabled in this release (use PNG or TIFF for 16-bit)"),
            (Self::Png, Rgb8 | Rgb16 | Gray8 | Gray16 | Bw1) => Ok(()),
            (Self::Tiff, Rgb8 | Rgb16 | Gray8 | Gray16) => Ok(()),
            (Self::Tiff, Bw1) => Err("1-bit packed TIFF is deferred until reader interoperability is verified (use PDF or PNG for B&W 1)"),
            (Self::Jpeg, Rgb8 | Gray8) => Ok(()),
            (Self::Jpeg, Rgb16 | Gray16) => Err("JPEG is an 8-bit lossy format (use PNG or TIFF for 16-bit)"),
            (Self::Jpeg, Bw1) => Err("JPEG does not support 1-bit black & white (use PDF or PNG for B&W 1)"),
        }
    }
}

/// Output resolution policy, independent of scanner capture resolution.
/// Default is [`ExportDpi::Original`] so upgrades never silently reduce files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExportDpi {
    #[default]
    Original,
    /// Cap each page independently at `min(source_dpi, cap)`; never upscales.
    Max(u32),
}

impl ExportDpi {
    pub const PRESETS: [ExportDpi; 6] = [
        Self::Original,
        Self::Max(150),
        Self::Max(200),
        Self::Max(300),
        Self::Max(400),
        Self::Max(600),
    ];

    pub fn label(self) -> String {
        match self {
            Self::Original => "Original".into(),
            Self::Max(d) => format!("Up to {d} dpi"),
        }
    }

    pub fn short_label(self) -> String {
        match self {
            Self::Original => "Original".into(),
            Self::Max(d) => format!("{d} dpi"),
        }
    }

    pub fn key(self) -> String {
        match self {
            Self::Original => "original".into(),
            Self::Max(d) => d.to_string(),
        }
    }

    pub fn from_key(k: &str) -> Self {
        let t = k.trim().to_ascii_lowercase();
        if t.is_empty() || t == "original" {
            Self::Original
        } else if let Ok(d) = t.parse::<u32>() {
            if (72..=4800).contains(&d) {
                Self::Max(d)
            } else {
                Self::Original
            }
        } else {
            Self::Original
        }
    }

    /// Effective per-axis output DPI for a page at `(src_dpi_x, src_dpi_y)`. Never upscales.
    pub fn resolve_axes(self, src_dpi_x: f32, src_dpi_y: f32) -> (f32, f32) {
        let sx = src_dpi_x.max(1.0);
        let sy = src_dpi_y.max(1.0);
        match self {
            Self::Original => (sx, sy),
            Self::Max(cap) => {
                let c = cap.max(1) as f32;
                (sx.min(c), sy.min(c))
            }
        }
    }

    /// Computes `(dst_px, phys_mm, out_dpi)` for one export page.
    ///
    /// - Preserves exact pixels when `Original` or when the cap does not reduce either axis.
    /// - Uses `blended_sheet_mm` for an uncropped, successfully blended sheet (so 600→300 A4
    ///   rounds `210 × 300 / 25.4` = `2480` and `297 × 300 / 25.4` = `3508` directly, avoiding
    ///   off-by-one halving of 4961).
    /// - Uses retained pixels / source DPI for items and hand crops.
    pub fn target_geometry(
        self,
        src_w: u32,
        src_h: u32,
        src_dpi_x: f32,
        src_dpi_y: f32,
        blended_sheet_mm: Option<(f32, f32)>,
    ) -> ((u32, u32), (f32, f32), (f32, f32)) {
        let sx = src_dpi_x.max(1.0);
        let sy = src_dpi_y.max(1.0);
        let phys_mm = blended_sheet_mm.unwrap_or((src_w as f32 * 25.4 / sx, src_h as f32 * 25.4 / sy));
        let (ox, oy) = self.resolve_axes(sx, sy);
        if (ox - sx).abs() < 0.05 && (oy - sy).abs() < 0.05 {
            return ((src_w, src_h), phys_mm, (sx, sy));
        }
        let dst_w = ((phys_mm.0 * ox / 25.4).round() as u32).max(1);
        let dst_h = ((phys_mm.1 * oy / 25.4).round() as u32).max(1);
        ((dst_w, dst_h), phys_mm, (ox, oy))
    }
}

/// Output sample encoding chosen for an export job.
/// Default is [`ExportEncoding::MatchPage`], preserving existing behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExportEncoding {
    #[default]
    MatchPage,
    Rgb8,
    Rgb16,
    Gray8,
    Gray16,
    Bw1,
}

impl ExportEncoding {
    pub const ALL: [ExportEncoding; 6] = [
        Self::MatchPage,
        Self::Gray8,
        Self::Gray16,
        Self::Bw1,
        Self::Rgb8,
        Self::Rgb16,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::MatchPage => "Match page",
            Self::Rgb8 => "RGB 8",
            Self::Rgb16 => "RGB 16",
            Self::Gray8 => "Grayscale 8",
            Self::Gray16 => "Grayscale 16",
            Self::Bw1 => "B&W 1",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::MatchPage => "match",
            Self::Rgb8 => "rgb8",
            Self::Rgb16 => "rgb16",
            Self::Gray8 => "gray8",
            Self::Gray16 => "gray16",
            Self::Bw1 => "bw1",
        }
    }

    pub fn from_key(k: &str) -> Self {
        match k.trim().to_ascii_lowercase().as_str() {
            "rgb8" => Self::Rgb8,
            "rgb16" => Self::Rgb16,
            "gray8" => Self::Gray8,
            "gray16" => Self::Gray16,
            "bw1" => Self::Bw1,
            _ => Self::MatchPage,
        }
    }

    pub fn is_monochrome(self) -> bool {
        matches!(self, Self::Gray8 | Self::Gray16 | Self::Bw1)
    }
}

/// Typed snapshot of all export job settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub dpi: ExportDpi,
    pub encoding: ExportEncoding,
    /// For JPEG files, and for the images of a PDF with `pdf_jpeg`.
    pub jpeg_quality: u8,
    /// PDF only: store color and gray images as JPEG where that is smaller. Off by default, so a PDF holds every pixel as it was.
    #[serde(default)]
    pub pdf_jpeg: bool,
    /// PDF and TIFF only: a file for each page instead of one multi-page file for all.
    #[serde(default)]
    pub separate: bool,
    /// Relative luminance threshold against local paper background for `Bw1` (default 0.64).
    pub bw_threshold: f32,
    /// PDF only: run offline OCR on the final post-redacted raster and embed an invisible (`3 Tr`)
    /// searchable text layer. Off by default.
    #[serde(default)]
    pub searchable_pdf: bool,
    /// PDF only: emit archival PDF/A-2b (PDF 1.7, sRGB `/OutputIntents`, XMP `pdfaid:part=2`,
    /// trailer `/ID`, and embedded Type 3 text fonts). Off by default.
    #[serde(default)]
    pub pdf_a: bool,
    /// PDF only: Mixed Raster Content (1-bit lossless text mask + smooth downsampled background
    /// and foreground layers) applied strictly post-redaction. Off by default.
    #[serde(default)]
    pub pdf_mrc: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Pdf,
            dpi: ExportDpi::Original,
            encoding: ExportEncoding::MatchPage,
            jpeg_quality: ExportFormat::Pdf.jpeg_quality(),
            pdf_jpeg: false,
            separate: false,
            bw_threshold: Self::BW_THRESHOLD,
            searchable_pdf: false,
            pdf_a: false,
            pdf_mrc: false,
        }
    }
}

impl ExportFormat {
    /// The JPEG quality used unless another one is chosen.
    pub fn jpeg_quality(self) -> u8 {
        if self == Self::Pdf { PDF_JPEG_QUALITY } else { JPEG_QUALITY }
    }
}

impl ExportOptions {
    /// The JPEG qualities offered: below, text gets visible halos.
    pub const JPEG_QUALITIES: std::ops::RangeInclusive<u8> = 50..=100;
    /// Darkness of black and white: how light a spot may be, next to its paper, and still turn black.
    pub const BW_THRESHOLDS: std::ops::RangeInclusive<f32> = 0.4..=0.85;
    pub const BW_THRESHOLD: f32 = 0.64;

    /// How many files `pages` pages become. Both PDF and TIFF support multi-page single files
    /// when `separate` is `false`.
    pub fn files(&self, pages: usize) -> usize {
        if matches!(self.format, ExportFormat::Pdf | ExportFormat::Tiff) && !self.separate {
            pages.min(1)
        } else {
            pages
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.format
            .check_encoding(self.encoding)
            .map_err(|msg| format!("{} does not support {}: {msg}", self.format.label(), self.encoding.label()))
    }
}

/// Resampling kernel used for high-precision output downsampling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResampleMethod {
    /// Separable Lanczos-3 with local 4-tap min/max anti-ringing clamp (0% overshoot on edges
    /// while retaining ~98% detail and faint 1-px lines).
    #[default]
    Lanczos3AntiRing,
    /// Exact fractional area-weighted box coverage (reference method).
    Area,
}

fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        return 1.0;
    }
    if ax >= 3.0 {
        return 0.0;
    }
    let pi_x = std::f32::consts::PI * ax;
    let pi_x_3 = pi_x / 3.0;
    (pi_x.sin() / pi_x) * (pi_x_3.sin() / pi_x_3)
}

struct TapTable {
    starts: Vec<usize>,
    counts: Vec<usize>,
    /// Start index of the 4 nearest taps (for anti-ringing local clamp).
    clamp_starts: Vec<usize>,
    clamp_counts: Vec<usize>,
    weights: Vec<f32>,
    offsets: Vec<usize>,
}

fn build_taps(src_len: usize, dst_len: usize, method: ResampleMethod) -> TapTable {
    let scale = src_len as f32 / dst_len as f32;
    let filter_scale = scale.max(1.0);
    let support = match method {
        ResampleMethod::Lanczos3AntiRing => 3.0 * filter_scale,
        ResampleMethod::Area => 0.5 * filter_scale,
    };

    let mut starts = Vec::with_capacity(dst_len);
    let mut counts = Vec::with_capacity(dst_len);
    let mut clamp_starts = Vec::with_capacity(dst_len);
    let mut clamp_counts = Vec::with_capacity(dst_len);
    let mut weights = Vec::new();
    let mut offsets = Vec::with_capacity(dst_len);

    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * scale - 0.5;
        let left = (center - support).floor().max(0.0) as usize;
        let right = ((center + support).ceil() as isize).min(src_len as isize - 1).max(left as isize) as usize;

        offsets.push(weights.len());
        starts.push(left);

        // Local 4-tap window around `center` for anti-ringing clamp.
        let c_left = (center - 1.5 * (filter_scale * 0.5).max(1.0)).floor().max(left as f32) as usize;
        let c_right = ((center + 1.5 * (filter_scale * 0.5).max(1.0)).ceil() as isize)
            .min(right as isize)
            .max(c_left as isize) as usize;
        clamp_starts.push(c_left);
        clamp_counts.push(c_right - c_left + 1);

        let mut sum = 0.0f32;
        let w_start = weights.len();
        match method {
            ResampleMethod::Lanczos3AntiRing => {
                for s in left..=right {
                    let w = lanczos3((s as f32 - center) / filter_scale);
                    weights.push(w);
                    sum += w;
                }
            }
            ResampleMethod::Area => {
                let d0 = d as f32 * scale;
                let d1 = (d + 1) as f32 * scale;
                for s in left..=right {
                    let s0 = s as f32;
                    let s1 = (s + 1) as f32;
                    let cov = (d1.min(s1) - d0.max(s0)).max(0.0);
                    weights.push(cov);
                    sum += cov;
                }
            }
        }
        let cnt = right - left + 1;
        counts.push(cnt);
        if sum.abs() > 1e-8 {
            let inv = 1.0 / sum;
            for w in &mut weights[w_start..w_start + cnt] {
                *w *= inv;
            }
        } else if cnt > 0 {
            weights[w_start] = 1.0;
        }
    }

    TapTable { starts, counts, clamp_starts, clamp_counts, weights, offsets }
}

/// Resamples interleaved display-encoded 16-bit RGB (`3 * src_w * src_h`) to `(dst_w, dst_h)`
/// in high-precision `f32` using a separable two-pass filter.
/// Returns a direct clone when dimensions already match.
pub fn resample_rgb16(
    src_w: u32,
    src_h: u32,
    rgb16: &[u16],
    dst_w: u32,
    dst_h: u32,
    method: ResampleMethod,
) -> Vec<u16> {
    if src_w == dst_w && src_h == dst_h {
        return rgb16.to_vec();
    }
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    // Aim for 8 MiB of horizontal rows, plus the filter's overlap. Even
    // extreme reductions need at least one vertical footprint at a time.
    let budget_rows = (8 << 20) / (dw * 3 * size_of::<f32>());
    let band = (budget_rows * dh / sh).clamp(1, 128);
    resample_bands(rgb16, (sw, sh), (dw, dh), method, band)
}

fn resample_bands(
    rgb16: &[u16], (sw, sh): (usize, usize), (dw, dh): (usize, usize),
    method: ResampleMethod, band: usize,
) -> Vec<u16> {
    let anti_ring = method == ResampleMethod::Lanczos3AntiRing;
    let h_taps = build_taps(sw, dw, method);
    let v_taps = build_taps(sh, dh, method);

    let mut out = vec![0u16; dh * dw * 3];
    let mut temp = Vec::new();
    for (index, rows) in out.chunks_mut(band * dw * 3).enumerate() {
        let base = index * band;
        let last = (base + band).min(dh) - 1;
        // Tap windows advance monotonically and include the anti-ring clamp.
        let first = v_taps.starts[base];
        let end = v_taps.starts[last] + v_taps.counts[last];
        temp.resize((end - first) * dw * 3, 0.0f32);
        horizontal_resample_rows(&rgb16[first * sw * 3..end * sw * 3], sw, dw, &h_taps, anti_ring, &mut temp);
        vertical_resample_rows(&temp, first, dw, &v_taps, anti_ring, base, rows);
    }
    out
}

/// Like [`stream_export_rgb16_bands`], taking an exact pixel crop rectangle `crop_px`
/// (`[x0, y0, x1, y1]` in `img` pixels) without fractional rounding — used for exact-white outer
/// margin omission in sparse Blend PDFs at 1:1 resolution.
#[allow(clippy::too_many_arguments)]
pub fn stream_export_rgb16_bands_exact_px<'a>(
    img: impl Into<crate::Pixels<'a>>,
    crop_px: [u32; 4],
    tone: &crate::Tone,
    redactions: &[CropRect],
    force_gray: bool,
    cancel: &std::sync::atomic::AtomicBool,
    mut sink: impl FnMut(usize, usize, &[u16]) -> Result<(), String>,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let img = img.into();
    let [cx0, cy0, cx1, cy1] = crop_px;
    let dw = (cx1 - cx0) as usize;
    let dh = (cy1 - cy0) as usize;
    if dw == 0 || dh == 0 {
        return Ok(());
    }
    let budget_rows = (8 << 20) / (dw * 3 * size_of::<f32>()).max(1);
    let band = budget_rows.clamp(1, 128);
    let (fw, fh) = (img.width as f32, img.height as f32);
    let mut out_redacts = Vec::new();
    for &[rl, rt, rr, rb] in redactions {
        let bx0 = (rl * fw).floor().max(cx0 as f32) as usize;
        let by0 = (rt * fh).floor().max(cy0 as f32) as usize;
        let bx1 = (rr * fw).ceil().min(cx1 as f32) as usize;
        let by1 = (rb * fh).ceil().min(cy1 as f32) as usize;
        if bx1 > bx0 && by1 > by0 {
            out_redacts.push([bx0 - cx0 as usize, by0 - cy0 as usize, bx1 - cx0 as usize, by1 - cy0 as usize]);
        }
    }
    let mut dev_band = Vec::new();
    let mut y0 = 0usize;
    while y0 < dh {
        if cancel.load(Ordering::Relaxed) {
            return Err("Export cancelled.".into());
        }
        let y1 = (y0 + band).min(dh);
        crate::develop_crop_rows_rgb16(img, crop_px, y0, y1, tone, &mut dev_band);
        apply_redaction_rects_band(&mut dev_band, dw, y0, y1, &out_redacts);
        if force_gray {
            rgb16_to_gray_in_place(&mut dev_band);
        }
        sink(y0, y1, &dev_band)?;
        y0 = y1;
    }
    Ok(())
}

/// Streams cropped, tone-developed, optionally resampled, outward-redacted RGB16 bands
/// (`y0..y1`, `dst_w * (y1 - y0) * 3` samples) directly into `sink` without materializing
/// full-page cropped, developed, or resampled buffers.
///
/// Output samples are bit-for-bit identical to `crop_fraction -> develop_rgb16 -> resample_rgb16
/// -> reapply_redactions_rgb16 -> rgb16_to_gray_in_place`.
#[allow(clippy::too_many_arguments)]
pub fn stream_export_rgb16_bands<'a>(
    img: impl Into<crate::Pixels<'a>>,
    crop: Option<CropRect>,
    tone: &crate::Tone,
    dst_w: u32,
    dst_h: u32,
    method: ResampleMethod,
    redactions: &[CropRect],
    force_gray: bool,
    cancel: &std::sync::atomic::AtomicBool,
    mut sink: impl FnMut(usize, usize, &[u16]) -> Result<(), String>,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let img = img.into();
    let crop_px = crop.map_or([0, 0, img.width, img.height], |c| crate::crop_pixels(c, img.width, img.height));
    let sw = (crop_px[2] - crop_px[0]) as usize;
    let sh = (crop_px[3] - crop_px[1]) as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Ok(());
    }

    // Target ~8 MiB scratch window per band.
    let budget_rows = (8 << 20) / (dw * 3 * size_of::<f32>()).max(1);
    let band = (budget_rows * dh / sh.max(1)).clamp(1, 128);

    // Precompute output-space outward-rounded redaction pixel rects once.
    let out_redacts = compute_redaction_rects(dst_w, dst_h, crop, redactions);

    if (sw, sh) == (dw, dh) {
        let mut dev_band = Vec::new();
        let mut y0 = 0usize;
        while y0 < dh {
            if cancel.load(Ordering::Relaxed) {
                return Err("Export cancelled.".into());
            }
            let y1 = (y0 + band).min(dh);
            crate::develop_crop_rows_rgb16(img, crop_px, y0, y1, tone, &mut dev_band);
            apply_redaction_rects_band(&mut dev_band, dw, y0, y1, &out_redacts);
            if force_gray {
                rgb16_to_gray_in_place(&mut dev_band);
            }
            sink(y0, y1, &dev_band)?;
            y0 = y1;
        }
        return Ok(());
    }

    let anti_ring = method == ResampleMethod::Lanczos3AntiRing;
    let h_taps = build_taps(sw, dw, method);
    let v_taps = build_taps(sh, dh, method);

    // Rolling horizontal-resampled row window: source rows [win_first..win_end) stored as f32 RGB.
    let mut win_first = 0usize;
    let mut win_end = 0usize;
    let mut h_window: Vec<f32> = Vec::new();
    let mut dev_scratch: Vec<u16> = Vec::new();
    let mut out_band: Vec<u16> = Vec::new();

    let mut y0 = 0usize;
    while y0 < dh {
        if cancel.load(Ordering::Relaxed) {
            return Err("Export cancelled.".into());
        }
        let y1 = (y0 + band).min(dh);
        let first = v_taps.starts[y0];
        let end = v_taps.starts[y1 - 1] + v_taps.counts[y1 - 1];

        // Shift overlapping rows already horizontally resampled from the previous band.
        let overlap_start = first.max(win_first);
        let overlap_end = end.min(win_end);
        let new_len = (end - first) * dw * 3;
        if overlap_start < overlap_end && overlap_start == first {
            let keep_rows = overlap_end - overlap_start;
            let src_off = (overlap_start - win_first) * dw * 3;
            h_window.copy_within(src_off..src_off + keep_rows * dw * 3, 0);
            h_window.resize(new_len, 0.0);
            let need_start = overlap_end;
            if need_start < end {
                crate::develop_crop_rows_rgb16(img, crop_px, need_start, end, tone, &mut dev_scratch);
                let dst_slice = &mut h_window[keep_rows * dw * 3..];
                horizontal_resample_rows(&dev_scratch, sw, dw, &h_taps, anti_ring, dst_slice);
            }
        } else {
            h_window.resize(new_len, 0.0);
            crate::develop_crop_rows_rgb16(img, crop_px, first, end, tone, &mut dev_scratch);
            horizontal_resample_rows(&dev_scratch, sw, dw, &h_taps, anti_ring, &mut h_window);
        }
        win_first = first;
        win_end = end;

        out_band.resize((y1 - y0) * dw * 3, 0);
        vertical_resample_rows(&h_window, first, dw, &v_taps, anti_ring, y0, &mut out_band);

        apply_redaction_rects_band(&mut out_band, dw, y0, y1, &out_redacts);
        if force_gray {
            rgb16_to_gray_in_place(&mut out_band);
        }
        sink(y0, y1, &out_band)?;
        y0 = y1;
    }
    Ok(())
}

fn horizontal_resample_rows(
    src_rgb16: &[u16],
    sw: usize,
    dw: usize,
    h_taps: &TapTable,
    anti_ring: bool,
    dst_f32: &mut [f32],
) {
    dst_f32.par_chunks_mut(dw * 3).zip(src_rgb16.par_chunks(sw * 3)).for_each_init(
        || vec![[0f32; 4]; sw],
        |wide, (out, row)| {
            for (to, p) in wide.iter_mut().zip(row.as_chunks::<3>().0) {
                *to = [p[0] as f32, p[1] as f32, p[2] as f32, 0.0];
            }
            across(wide, h_taps, anti_ring, out);
        },
    );
}

wide! {
    fn across(row: &[[f32; 4]], taps: &TapTable, anti_ring: bool, out: &mut [f32]) {
        for (x, out) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (n, from) = (taps.counts[x], taps.starts[x]);
            let mut acc = [0f32; 4];
            for (p, &w) in row[from..from + n].iter().zip(&taps.weights[taps.offsets[x]..][..n]) {
                for c in 0..4 {
                    acc[c] += p[c] * w;
                }
            }
            if anti_ring {
                let (mut lo, mut hi) = ([f32::MAX; 4], [f32::MIN; 4]);
                for p in &row[taps.clamp_starts[x]..][..taps.clamp_counts[x]] {
                    for c in 0..4 {
                        lo[c] = if p[c] < lo[c] { p[c] } else { lo[c] };
                        hi[c] = if p[c] > hi[c] { p[c] } else { hi[c] };
                    }
                }
                for c in 0..4 {
                    acc[c] = acc[c].max(lo[c]).min(hi[c]);
                }
            }
            for c in 0..3 {
                out[c] = acc[c].max(0.0).min(65535.0);
            }
        }
    }
}

/// Makes the rows of the result from `base` on, of rows `dw` pixels wide of which the first is
/// row `first` of the source.
fn vertical_resample_rows(rows: &[f32], first: usize, dw: usize, taps: &TapTable, anti_ring: bool, base: usize, out: &mut [u16]) {
    out.par_chunks_mut(dw * 3).enumerate().for_each(|(dy, out)| {
        let y = base + dy;
        let from = |row: usize| &rows[(row - first) * dw * 3..];
        let clamp = if anti_ring { taps.clamp_counts[y] } else { 0 };
        down(from(taps.starts[y]), &taps.weights[taps.offsets[y]..][..taps.counts[y]], from(taps.clamp_starts[y]), clamp, out);
    });
}

wide! {
    /// Sums rows by `weights`, held within the lowest and highest of `clamp` rows of `near`
    /// unless that is 0. A few columns at a time, so the sums stay in registers.
    fn down(rows: &[f32], weights: &[f32], near: &[f32], clamp: usize, out: &mut [u16]) {
        const AT_ONCE: usize = 32;
        let w = out.len();
        let mut x = 0;
        while x + AT_ONCE <= w {
            let mut acc = [0f32; AT_ONCE];
            for (k, &weight) in weights.iter().enumerate() {
                let row: &[f32; AT_ONCE] = rows[k * w + x..][..AT_ONCE].try_into().unwrap();
                for i in 0..AT_ONCE {
                    acc[i] += row[i] * weight;
                }
            }
            if clamp > 0 {
                let (mut lo, mut hi) = ([f32::MAX; AT_ONCE], [f32::MIN; AT_ONCE]);
                for k in 0..clamp {
                    let row: &[f32; AT_ONCE] = near[k * w + x..][..AT_ONCE].try_into().unwrap();
                    for i in 0..AT_ONCE {
                        lo[i] = if row[i] < lo[i] { row[i] } else { lo[i] };
                        hi[i] = if row[i] > hi[i] { row[i] } else { hi[i] };
                    }
                }
                for i in 0..AT_ONCE {
                    acc[i] = acc[i].max(lo[i]).min(hi[i]);
                }
            }
            for (o, v) in out[x..x + AT_ONCE].iter_mut().zip(acc) {
                *o = to_u16(v);
            }
            x += AT_ONCE;
        }
        for x in x..w {
            let mut acc = 0f32;
            for (k, &weight) in weights.iter().enumerate() {
                acc += rows[k * w + x] * weight;
            }
            if clamp > 0 {
                let (mut lo, mut hi) = (f32::MAX, f32::MIN);
                for k in 0..clamp {
                    (lo, hi) = (lo.min(near[k * w + x]), hi.max(near[k * w + x]));
                }
                acc = acc.max(lo).min(hi);
            }
            out[x] = to_u16(acc);
        }
    }
}

fn compute_redaction_rects(
    dst_w: u32,
    dst_h: u32,
    crop: Option<CropRect>,
    redactions: &[CropRect],
) -> Vec<[usize; 4]> {
    if redactions.is_empty() || dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    let [cl, ct, cr, cb] = crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let cw = (cr - cl).max(1e-6);
    let ch = (cb - ct).max(1e-6);
    let w = dst_w as usize;
    let h = dst_h as usize;
    let mut rects = Vec::new();
    for &[rl, rt, rr, rb] in redactions {
        let il = rl.max(cl);
        let it = rt.max(ct);
        let ir = rr.min(cr);
        let ib = rb.min(cb);
        if ir <= il || ib <= it {
            continue;
        }
        let u0 = ((il - cl) / cw).clamp(0.0, 1.0);
        let v0 = ((it - ct) / ch).clamp(0.0, 1.0);
        let u1 = ((ir - cl) / cw).clamp(0.0, 1.0);
        let v1 = ((ib - ct) / ch).clamp(0.0, 1.0);
        let x0 = (u0 * dst_w as f32).floor().max(0.0) as usize;
        let y0 = (v0 * dst_h as f32).floor().max(0.0) as usize;
        let x1 = ((u1 * dst_w as f32).ceil() as usize).min(w);
        let y1 = ((v1 * dst_h as f32).ceil() as usize).min(h);
        if x1 > x0 && y1 > y0 {
            rects.push([x0, y0, x1, y1]);
        }
    }
    rects
}

fn apply_redaction_rects_band(
    band_rgb16: &mut [u16],
    dst_w: usize,
    y0: usize,
    y1: usize,
    rects: &[[usize; 4]],
) {
    for &[x0, ry0, x1, ry1] in rects {
        let by0 = ry0.max(y0);
        let by1 = ry1.min(y1);
        for y in by0..by1 {
            let start = ((y - y0) * dst_w + x0) * 3;
            let end = ((y - y0) * dst_w + x1) * 3;
            band_rgb16[start..end].fill(0);
        }
    }
}

/// Re-applies cropped, scaled redaction boxes onto the final developed/resampled RGB16 raster
/// with **outward rounding** (`floor` for top/left, `ceil` for bottom/right) so resampling taps
/// or tone curves can never lighten a redaction edge or leak pixels from underneath.
pub fn reapply_redactions_rgb16(
    rgb16: &mut [u16],
    dst_w: u32,
    dst_h: u32,
    crop: Option<CropRect>,
    redactions: &[CropRect],
) {
    if redactions.is_empty() || dst_w == 0 || dst_h == 0 {
        return;
    }
    let [cl, ct, cr, cb] = crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let cw = (cr - cl).max(1e-6);
    let ch = (cb - ct).max(1e-6);
    let w = dst_w as usize;
    let h = dst_h as usize;

    for &[rl, rt, rr, rb] in redactions {
        // Intersect with hand crop and map to [0..1] in output space.
        let il = rl.max(cl);
        let it = rt.max(ct);
        let ir = rr.min(cr);
        let ib = rb.min(cb);
        if ir <= il || ib <= it {
            continue;
        }
        let u0 = ((il - cl) / cw).clamp(0.0, 1.0);
        let v0 = ((it - ct) / ch).clamp(0.0, 1.0);
        let u1 = ((ir - cl) / cw).clamp(0.0, 1.0);
        let v1 = ((ib - ct) / ch).clamp(0.0, 1.0);
        // Outward rounding: never shrink a redaction box by even a subpixel.
        let x0 = (u0 * dst_w as f32).floor().max(0.0) as usize;
        let y0 = (v0 * dst_h as f32).floor().max(0.0) as usize;
        let x1 = ((u1 * dst_w as f32).ceil() as usize).min(w);
        let y1 = ((v1 * dst_h as f32).ceil() as usize).min(h);
        for y in y0..y1 {
            let start = (y * w + x0) * 3;
            let end = (y * w + x1) * 3;
            rgb16[start..end].fill(0);
        }
    }
}

/// Converts interleaved RGB16 to neutral grayscale in place using Rec.709 widened integer math
/// (`(54·R + 183·G + 19·B + 128) / 256`).
pub fn rgb16_to_gray_in_place(rgb16: &mut [u16]) {
    rgb16.par_chunks_mut(3 << 14).for_each(gray);
}

wide! {
    fn gray(rgb: &mut [u16]) {
        for p in rgb.as_chunks_mut::<3>().0 {
            *p = [((54 * p[0] as u32 + 183 * p[1] as u32 + 19 * p[2] as u32 + 128) / 256) as u16; 3];
        }
    }
}

wide! {
    /// One bit per pixel, set where it is at least `thresh` as bright as the paper.
    fn pack_white(light: &[f32], paper: &[f32], thresh: f32, out: &mut [u8]) {
        for ((bits, l), p) in out.iter_mut().zip(light.chunks(8)).zip(paper.chunks(8)) {
            *bits = l.iter().zip(p).enumerate().fold(0, |b, (i, (l, p))| b | ((l / p >= thresh) as u8) << (7 - i));
        }
    }
}

/// Converts developed RGB16 at `out_dpi` into 1-bit packed black-and-white rows (MSB first,
/// 0 = black ink, 1 = white paper, padded to byte boundary per row).
///
/// Uses Sauvola adaptive local thresholding (rolling O(W) sliding window) when a page exhibits
/// uneven illumination/shadowing, and seamlessly matches smooth local-paper thresholding on
/// uniform documents while preserving faint thin lines.
pub fn threshold_to_bw1_packed(rgb16: &[u16], width: u32, height: u32, out_dpi: f32, threshold: f32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    // Tiny synthetic/icon strips (< 24 px) use LocalPaper directly for crisp edge behavior.
    if w < 24 || h < 24 {
        return threshold_to_bw1_local_paper(rgb16, width, height, out_dpi, threshold);
    }
    // Check whether paper illumination varies noticeably across the page (shaded receipt, book
    // gutter, camera shadow). On strongly uneven pages Sauvola excels; on clean uniform sheets
    // LocalPaper preserves ultra-faint strokes without any local variance noise.
    let paper = LocalPaper::new(w, h, out_dpi, |y, out| weigh::<3>(&rgb16[y * w * 3..][..w * 3], out));
    let mut row_p = vec![0.0f32; w];
    let (mut p_min, mut p_max) = (1.0f32, 0.0f32);
    let step_y = (h / 16).max(1);
    let step_x = (w / 16).max(1);
    let mut y = 0;
    while y < h {
        paper.row(y, &mut row_p);
        let mut x = 0;
        while x < w {
            let v = row_p[x];
            if v > 0.05 {
                p_min = p_min.min(v);
                p_max = p_max.max(v);
            }
            x += step_x;
        }
        y += step_y;
    }
    if p_max - p_min > 0.14 {
        threshold_to_bw1_sauvola(rgb16, width, height, out_dpi, threshold)
    } else {
        let row_bytes = w.div_ceil(8);
        let thresh = threshold.clamp(0.25, 0.90);
        let mut packed = vec![0u8; h * row_bytes];
        packed.par_chunks_mut(row_bytes).enumerate().for_each_init(
            || (vec![0f32; w], vec![0f32; w]),
            |(light, level), (y, out)| {
                weigh::<3>(&rgb16[y * w * 3..][..w * 3], light);
                paper.row(y, level);
                pack_white(light, level, thresh, out);
            },
        );
        packed
    }
}

fn threshold_to_bw1_local_paper(rgb16: &[u16], width: u32, height: u32, out_dpi: f32, threshold: f32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let row_bytes = w.div_ceil(8);
    let thresh = threshold.clamp(0.25, 0.90);
    let paper = LocalPaper::new(w, h, out_dpi, |y, out| weigh::<3>(&rgb16[y * w * 3..][..w * 3], out));
    let mut packed = vec![0u8; h * row_bytes];
    packed.par_chunks_mut(row_bytes).enumerate().for_each_init(
        || (vec![0f32; w], vec![0f32; w]),
        |(light, level), (y, out)| {
            weigh::<3>(&rgb16[y * w * 3..][..w * 3], light);
            paper.row(y, level);
            pack_white(light, level, thresh, out);
        },
    );
    packed
}

/// Rolling sliding-window Sauvola adaptive binarization (`O(W)` working memory — never allocates
/// full-page integral arrays, safe on 1200 dpi A4 scans).
///
/// For each pixel in a ~4 mm local window (`mean m`, `std s`):
/// `T(x, y) = m * (1 + k * (s / R - 1))` with `R = 0.5`, guarded against amplifying noise on
/// uniform white paper (`s < 0.015 && m > 0.50 => white`).
pub fn threshold_to_bw1_sauvola(rgb16: &[u16], width: u32, height: u32, out_dpi: f32, threshold: f32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let row_bytes = w.div_ceil(8);
    let thresh = threshold.clamp(0.25, 0.90);
    // Map ShinScan's darkness slider [0.40..0.85] (default 0.64) to Sauvola sensitivity k:
    // higher `threshold` (keep faint print) => smaller k (higher threshold, more dark pixels kept);
    // lower `threshold` (drop smudges) => larger k (lower threshold, cleaner background).
    let k = (0.42 - (thresh - 0.40) * 0.65).clamp(0.08, 0.45);
    let r_scale = 0.5f32;
    // Window half-radius ~2 mm at `out_dpi`, clamped to [7, 32] px.
    let rad = ((out_dpi.max(72.0) * 2.0 / 25.4).round() as usize).clamp(7, 32).min(w.max(h) / 2).max(1);

    let mut packed = vec![0u8; h * row_bytes];
    // Horizontal sliding sums for each row computed in a rolling vertical ring of `2*rad + 1` rows.
    let band_rows = 2 * rad + 1;
    let mut ring_s1 = vec![0.0f64; band_rows * w];
    let mut ring_s2 = vec![0.0f64; band_rows * w];
    let mut ring_cnt = vec![0u32; band_rows * w];
    let mut col_s1 = vec![0.0f64; w];
    let mut col_s2 = vec![0.0f64; w];
    let mut col_cnt = vec![0u32; w];
    let mut row_lum = vec![0.0f32; w];
    let mut pref1 = vec![0.0f64; w + 1];
    let mut pref2 = vec![0.0f64; w + 1];

    let fill_horiz_row = |y: usize,
                          slot: usize,
                          rgb16: &[u16],
                          row_lum: &mut [f32],
                          pref1: &mut [f64],
                          pref2: &mut [f64],
                          ring_s1: &mut [f64],
                          ring_s2: &mut [f64],
                          ring_cnt: &mut [u32]| {
        weigh::<3>(&rgb16[y * w * 3..][..w * 3], row_lum);
        pref1[0] = 0.0;
        pref2[0] = 0.0;
        for x in 0..w {
            let v = row_lum[x] as f64;
            pref1[x + 1] = pref1[x] + v;
            pref2[x + 1] = pref2[x] + v * v;
        }
        let base = slot * w;
        for x in 0..w {
            let x0 = x.saturating_sub(rad);
            let x1 = (x + rad + 1).min(w);
            ring_s1[base + x] = pref1[x1] - pref1[x0];
            ring_s2[base + x] = pref2[x1] - pref2[x0];
            ring_cnt[base + x] = (x1 - x0) as u32;
        }
    };

    // Prime initial rows [0 ..= rad.min(h - 1)].
    let init_end = (rad + 1).min(h);
    for y in 0..init_end {
        let slot = y % band_rows;
        fill_horiz_row(y, slot, rgb16, &mut row_lum, &mut pref1, &mut pref2, &mut ring_s1, &mut ring_s2, &mut ring_cnt);
        let base = slot * w;
        for x in 0..w {
            col_s1[x] += ring_s1[base + x];
            col_s2[x] += ring_s2[base + x];
            col_cnt[x] += ring_cnt[base + x];
        }
    }

    for y in 0..h {
        weigh::<3>(&rgb16[y * w * 3..][..w * 3], &mut row_lum);
        let out = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        for (byte_idx, byte_out) in out.iter_mut().enumerate() {
            let x_start = byte_idx * 8;
            let x_end = (x_start + 8).min(w);
            let mut bits = 0u8;
            for x in x_start..x_end {
                let n = col_cnt[x].max(1) as f64;
                let mean = (col_s1[x] / n) as f32;
                let var = ((col_s2[x] / n) - (mean as f64) * (mean as f64)).max(0.0);
                let std = var.sqrt() as f32;
                let l = row_lum[x];
                let is_white = if std < 0.015 && mean > 0.45 {
                    // Uniform bright paper: keep pure white without amplifying sensor noise.
                    true
                } else if std < 0.015 && mean <= 0.25 {
                    // Solid dark fill (e.g. redaction box or thick black bar): keep pure black!
                    false
                } else {
                    let t = mean * (1.0 + k * (std / r_scale - 1.0));
                    l >= t
                };
                if is_white {
                    bits |= 1 << (7 - (x - x_start));
                }
            }
            *byte_out = bits;
        }

        // Slide vertical window forward by 1 row.
        if y >= rad {
            let old_slot = (y - rad) % band_rows;
            let base = old_slot * w;
            for x in 0..w {
                col_s1[x] -= ring_s1[base + x];
                col_s2[x] -= ring_s2[base + x];
                col_cnt[x] -= ring_cnt[base + x];
            }
        }
        let add_y = y + rad + 1;
        if add_y < h {
            let new_slot = add_y % band_rows;
            fill_horiz_row(add_y, new_slot, rgb16, &mut row_lum, &mut pref1, &mut pref2, &mut ring_s1, &mut ring_s2, &mut ring_cnt);
            let base = new_slot * w;
            for x in 0..w {
                col_s1[x] += ring_s1[base + x];
                col_s2[x] += ring_s2[base + x];
                col_cnt[x] += ring_cnt[base + x];
            }
        }
    }

    packed
}

#[cfg(test)]
mod tests {
    #[test]
    fn band_edges_match_one_full_pass_for_both_filters() {
        let data: Vec<u16> = (0..31 * 527 * 3).map(|i| (i * 3719) as u16).collect();
        for method in [super::ResampleMethod::Area, super::ResampleMethod::Lanczos3AntiRing] {
            for dest in [(13, 253), (9, 17), (31, 527), (37, 633)] {
                let run = |band| super::resample_bands(&data, (31, 527), dest, method, band);
                assert_eq!(run(7), run(dest.1));
            }
        }
    }

    use super::*;

    #[test]
    fn a4_600_to_300_rounds_to_exact_2480_by_3508_and_never_upscales() {
        // Blended A4 at 600 dpi is 4961 × 7016; capping at 300 must produce exact 2480 × 3508.
        let ((w, h), mm, dpi) = ExportDpi::Max(300).target_geometry(4961, 7016, 600.0, 600.0, Some((210.0, 297.0)));
        assert_eq!((w, h), (2480, 3508));
        assert_eq!(mm, (210.0, 297.0));
        assert_eq!(dpi, (300.0, 300.0));

        // Never upscales a 150 dpi page when cap is 300 dpi.
        let ((w2, h2), _, dpi2) = ExportDpi::Max(300).target_geometry(1240, 1754, 150.0, 150.0, Some((210.0, 297.0)));
        assert_eq!((w2, h2), (1240, 1754));
        assert_eq!(dpi2, (150.0, 150.0));

        // Non-integer ratio: 400 dpi -> 300 dpi (1000 × 800 -> 750 × 600).
        let ((w3, h3), _, dpi3) = ExportDpi::Max(300).target_geometry(1000, 800, 400.0, 400.0, None);
        assert_eq!((w3, h3), (750, 600));
        assert_eq!(dpi3, (300.0, 300.0));
    }

    #[test]
    fn lanczos3_anti_ring_has_zero_overshoot_and_preserves_faint_line() {
        // Paired quality test: sharp step (no overshoot) AND 1-px faint line (preserved).
        let (sw, sh) = (256u32, 32u32);
        let mut rgb = vec![60_000u16; (sw * sh * 3) as usize];
        for y in 0..sh as usize {
            for x in 0..sw as usize {
                let v = if x < 128 { 12_000u16 } else { 52_000u16 };
                rgb[(y * sw as usize + x) * 3..][..3].fill(v);
            }
        }
        let down = resample_rgb16(sw, sh, &rgb, 128, 16, ResampleMethod::Lanczos3AntiRing);
        for &v in &down {
            assert!((12_000..=52_000).contains(&v), "overshoot detected: {v}");
        }
        assert_eq!(down[0], 12_000);
        assert_eq!(down[(8 * 128 + 120) * 3], 52_000);

        // Faint 1-px line at x=64 (58,000 on 60,000 paper) must remain clearly below 60,000.
        let mut faint = vec![60_000u16; (sw * sh * 3) as usize];
        for y in 0..sh as usize {
            faint[(y * sw as usize + 64) * 3..][..3].fill(58_000);
        }
        let down_faint = resample_rgb16(sw, sh, &faint, 128, 16, ResampleMethod::Lanczos3AntiRing);
        let min_line = (0..128).map(|x| down_faint[(8 * 128 + x) * 3]).min().unwrap();
        assert!(min_line < 59_400, "faint 1-px line lost after 600->300 reduction: min={min_line}");
    }

    #[test]
    fn two_pages_differing_only_under_redaction_export_identically_after_resampling() {
        let (sw, sh) = (120u32, 120u32);
        let mut a = vec![60_000u16; (sw * sh * 3) as usize];
        let mut b = vec![60_000u16; (sw * sh * 3) as usize];
        // Put completely different secret data inside [0.25..0.75, 0.25..0.75].
        for y in 30..90 {
            for x in 30..90 {
                a[(y * sw as usize + x) * 3..][..3].copy_from_slice(&[5_000, 10_000, 50_000]);
                b[(y * sw as usize + x) * 3..][..3].copy_from_slice(&[65_000, 0, 1_000]);
            }
        }
        let redaction = [0.25, 0.25, 0.75, 0.75];
        // Burn before resampling (like Page::marked) + resample + re-apply outward-rounded redaction.
        reapply_redactions_rgb16(&mut a, sw, sh, None, &[redaction]);
        reapply_redactions_rgb16(&mut b, sw, sh, None, &[redaction]);
        let mut da = resample_rgb16(sw, sh, &a, 60, 60, ResampleMethod::Lanczos3AntiRing);
        let mut db = resample_rgb16(sw, sh, &b, 60, 60, ResampleMethod::Lanczos3AntiRing);
        reapply_redactions_rgb16(&mut da, 60, 60, None, &[redaction]);
        reapply_redactions_rgb16(&mut db, 60, 60, None, &[redaction]);
        assert_eq!(da, db, "pages differing only underneath a redaction must export bit-identically");
    }

    #[test]
    fn bw1_packing_handles_odd_widths_and_polarity() {
        for w in [1u32, 7, 8, 9, 13] {
            let h = 4u32;
            let mut rgb = vec![65_535u16; (w * h * 3) as usize];
            // First pixel of every row is pure black ink, rest white paper.
            for y in 0..h as usize {
                rgb[(y * w as usize) * 3..][..3].fill(0);
            }
            let packed = threshold_to_bw1_packed(&rgb, w, h, 300.0, 0.64);
            let stride = (w as usize).div_ceil(8);
            assert_eq!(packed.len(), h as usize * stride);
            for y in 0..h as usize {
                // MSB (bit 7) must be 0 (black), remaining valid pixels 1 (white).
                assert_eq!(packed[y * stride] & 0x80, 0, "width {w} row {y} col 0 must be black");
                for x in 1..w as usize {
                    let bit = (packed[y * stride + x / 8] >> (7 - (x % 8))) & 1;
                    assert_eq!(bit, 1, "width {w} row {y} col {x} must be white");
                }
            }
        }
    }

    #[test]
    fn streaming_export_pipeline_matches_full_materialized_reference_bit_for_bit() {
        use std::sync::atomic::AtomicBool;
        let (w, h) = (173u32, 239u32);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.push(((x * 389 + y * 97) % 65536) as u16);
                data.push(((x * 131 + y * 521) % 65536) as u16);
                data.push(((x * 733 ^ y * 211) % 65536) as u16);
                data.push(u16::MAX);
            }
        }
        let img = crate::Image16 { width: w, height: h, data, srgb: true };
        let tone = crate::Tone { exposure: 0.25, black: 0.02, white: 0.96, gamma: 1.1, ..Default::default() };
        let crop = Some([0.07, 0.11, 0.91, 0.89]);
        let redactions = vec![[0.2, 0.25, 0.55, 0.6]];

        for force_gray in [false, true] {
            for (dw, dh) in [(91u32, 123u32), (145u32, 187u32)] {
                let cropped = crate::crop_fraction(&img, crop.unwrap());
                let developed = crate::develop_rgb16(&cropped, &tone);
                let mut ref_out = if (dw, dh) != (cropped.width, cropped.height) {
                    resample_rgb16(cropped.width, cropped.height, &developed, dw, dh, ResampleMethod::Lanczos3AntiRing)
                } else {
                    developed
                };
                reapply_redactions_rgb16(&mut ref_out, dw, dh, crop, &redactions);
                if force_gray {
                    rgb16_to_gray_in_place(&mut ref_out);
                }

                let mut streamed = Vec::new();
                stream_export_rgb16_bands(
                    &img,
                    crop,
                    &tone,
                    dw,
                    dh,
                    ResampleMethod::Lanczos3AntiRing,
                    &redactions,
                    force_gray,
                    &AtomicBool::new(false),
                    |_y0, _y1, band| {
                        streamed.extend_from_slice(band);
                        Ok(())
                    },
                )
                .unwrap();
                assert_eq!(streamed, ref_out, "streaming export diverged for {dw}×{dh} gray={force_gray}");
            }
        }

        // Mid-page cancellation stops immediately with an error.
        let cancel = AtomicBool::new(true);
        let err = stream_export_rgb16_bands(
            &img,
            crop,
            &tone,
            91,
            123,
            ResampleMethod::Lanczos3AntiRing,
            &redactions,
            false,
            &cancel,
            |_y0, _y1, _band| Ok(()),
        )
        .unwrap_err();
        assert!(err.contains("cancelled"));
    }

    #[test]
    fn sauvola_recovers_dark_shadow_text_and_preserves_faint_lines_without_speckle() {
        // Positive test: receipt/page with deep shadow gradient on right half (paper drops from 0.92 to 0.34).
        let (w, h) = (200u32, 120u32);
        let mut shaded = vec![0u16; (w * h * 3) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let paper = 0.92 - 0.58 * (x as f32 / w as f32);
                let is_text = (y >= 40 && y < 72) && (y % 8 < 3) && (x >= 14 && x < 186) && (x % 10 < 3);
                let lum = if is_text { paper * 0.25 } else { paper };
                let u = (lum.clamp(0.0, 1.0) * 65535.0) as u16;
                shaded[(y * w as usize + x) * 3..][..3].fill(u);
            }
        }
        let packed = threshold_to_bw1_packed(&shaded, w, h, 200.0, 0.64);
        let stride = (w as usize).div_ceil(8);
        let bit_at = |x: usize, y: usize| (packed[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1;
        // Paper in deep shadow corner (x=185, y=10) must stay WHITE (1).
        assert_eq!(bit_at(185, 10), 1, "deep-shadow background paper must stay white");
        // Ink strokes inside deep shadow (x=171, y=41) must turn BLACK (0).
        assert_eq!(bit_at(171, 41), 0, "text inside deep shadow must remain black ink");
        // Ink strokes on bright side (x=21, y=41) must also be BLACK (0).
        assert_eq!(bit_at(21, 41), 0, "text on bright side must remain black ink");

        // Do-no-harm test: clean bright page with faint 1-px line stays speckle-free and preserves line.
        let mut clean = vec![64_000u16; (w * h * 3) as usize];
        for x in 20..180 {
            clean[(60 * w as usize + x) * 3..][..3].fill(32_000);
        }
        let packed_clean = threshold_to_bw1_sauvola(&clean, w, h, 200.0, 0.64);
        let clean_bit = |x: usize, y: usize| (packed_clean[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1;
        assert_eq!(clean_bit(10, 10), 1, "clean bright paper must remain white");
        assert_eq!(clean_bit(100, 60), 0, "faint thin horizontal line must remain black");
    }
}
