//! ShinScan image engine: the 16-bit scan buffer, tone and view parameters, the WGSL shaders
//! that develop the image and build its histogram on the GPU, and the CPU mirror of the same
//! maths for saving full-resolution output. No UI or wgpu dependency.

mod cards;
mod curve;
mod develop;
pub mod document;
mod filters;
mod items;
mod profile;
pub use profile::{ItemProfile, deepen_receipt, fit_profile, fit_scan};
mod marks;
mod io;
pub mod meta;
pub mod native;
pub mod orient;
pub mod page;
pub mod resample;
pub mod sampler;

pub use sampler::auto as auto_levels;
pub use develop::{
    DevelopedCropAnalysis, analyze_developed_crop_8bit, develop_crop_rows_rgb16, develop_pre_levels,
    develop_px, develop_rgb16, histogram, is_developed_crop_gray8, is_developed_crop_gray16,
    sample_developed_crop_u8_rows,
};
pub use io::{
    JPEG_QUALITY, MasterFormat, PdfColorSpace, PdfPage, PdfSheet, PdfStreamWriter, crc32_bytes,
    crc32_file, inspect_master_native, inspect_master_rgba16, load_master_native, save_jpeg,
    save_jpeg_mode, save_original_native, save_original_rgba16, save_pdf, save_pdf_pages,
    save_pdf_pages_with_info, save_png1_bw_dpi, save_png8, save_png8_axes_dpi, save_png8_dpi,
    save_png8_streamed, save_png8_streamed_with_sample, save_png16_axes_dpi, save_png16_dpi,
    save_png16_streamed, save_tiff16, save_tiff16_axes_dpi, save_tiff16_dpi,
    save_tiff8_from_rgb16, save_tiff8_gray_dpi, save_tiff8_rgb_dpi, save_tiff_streamed,
    verify_master, verify_master_native, write_atomic, zlib_compress_fast, zlib_decompress,
};
pub use meta::{DEFAULT_ASSUMED_DPI, DepthProvenance, DpiProvenance, SourceColorModel, SourceFacts};
pub use native::{
    NativeImage, NativePixelLayout, checked_byte_len, checked_pixel_count, checked_rgba16_bytes,
};
pub use resample::{
    ExportDpi, ExportEncoding, ExportFormat, ExportOptions, ResampleMethod,
    reapply_redactions_rgb16, resample_rgb16, rgb16_to_gray_in_place, stream_export_rgb16_bands,
    stream_export_rgb16_bands_exact_px, threshold_to_bw1_packed,
};
pub use document::{Cleanup, Ink, ItemEdges, Placement, Strength, center_content, clean_borders, clean_document, clean_document_at, clean_document_with, remove_specks_at, remove_staple_marks, place_on_paper_fed, place_on_paper_axes, place_on_sheet_axes, place_on_sheet_aligned, content_bounds, find_item, place_on_paper, ink, keep_printing, remove_specks, remove_stains};
pub use cards::{CARD_MM, CARD_RADIUS_MM, Card, card_at, card_marks, cut_card, find_cards, lone_card, only_cards, synthetic_cards};
pub use curve::{CURVE_MAX, Curve};
pub use filters::{Filters, apply_filters};
pub use items::{Item, cut_item, find_items, item_corners, suggest_area};
pub use marks::{Mark, apply_marks, burn_boxes};
pub use orient::{Upright, upright};
pub use page::{OutputColor, PageFit, PageOptions, SheetAlign, SheetMode, SheetOrientation, find_page, find_page_with, resolve_sheet_mm, sheet_offset_mm, straighten, to_black_and_white};

use rayon::prelude::*;
use std::path::Path;

/// A 16-bit RGBA image (alpha is reserved for the infrared channel later).
#[derive(Clone)]
pub struct Image16 {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA, 4 × u16 per pixel.
    pub data: Vec<u16>,
    /// Samples are sRGB-encoded (what scanners and image files deliver); `false` means linear
    /// light (the synthetic scans, raw film data).
    pub srgb: bool,
}

impl Image16 {
    pub fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.data)
    }

    /// Average raw RGB (0..1) in a (2r+1)² box around (x, y), for picking the film base.
    pub fn sample(&self, x: i64, y: i64, r: i64) -> [f32; 3] {
        let mut acc = [0f64; 3];
        let mut n = 0f64;
        for yy in (y - r)..=(y + r) {
            for xx in (x - r)..=(x + r) {
                if xx < 0 || yy < 0 || xx >= self.width as i64 || yy >= self.height as i64 {
                    continue;
                }
                let i = ((yy as usize) * self.width as usize + xx as usize) * 4;
                for c in 0..3 {
                    acc[c] += self.data[i + c] as f64 / 65535.0;
                }
                n += 1.0;
            }
        }
        if n == 0.0 {
            return [1.0; 3];
        }
        [(acc[0] / n) as f32, (acc[1] / n) as f32, (acc[2] / n) as f32]
    }
}

/// A hand crop: left, top, right, bottom as fractions (0–1) of the page it was drawn on.
pub type CropRect = [f32; 4];

/// The pixel rectangle a crop covers on a `w`×`h` image: at least one pixel, inside the image.
pub fn crop_pixels(f: CropRect, w: u32, h: u32) -> [u32; 4] {
    let px = |v: f32, n: u32| (v.clamp(0.0, 1.0) * n as f32).round() as u32;
    let (x0, y0) = (px(f[0], w).min(w - 1), px(f[1], h).min(h - 1));
    let (x1, y1) = (px(f[2], w).clamp(x0 + 1, w), px(f[3], h).clamp(y0 + 1, h));
    [x0, y0, x1, y1]
}

/// The part of `img` a crop keeps (pixels copied, never resampled).
pub fn crop_fraction(img: &Image16, f: CropRect) -> Image16 {
    let [x0, y0, x1, y1] = crop_pixels(f, img.width, img.height);
    let (w, sw) = ((x1 - x0) as usize, img.width as usize);
    let mut data = Vec::with_capacity(w * (y1 - y0) as usize * 4);
    for y in y0 as usize..y1 as usize {
        data.extend_from_slice(&img.data[(y * sw + x0 as usize) * 4..(y * sw + x1 as usize) * 4]);
    }
    Image16 { width: w as u32, height: y1 - y0, data, srgb: img.srgb }
}

/// The same crop after the page turns `quarters` × 90° clockwise (as [`rotate_quarters`]).
pub fn turn_crop(f: CropRect, quarters: i32) -> CropRect {
    let [l, t, r, b] = f;
    match quarters.rem_euclid(4) {
        1 => [1.0 - b, l, 1.0 - t, r],
        2 => [1.0 - r, 1.0 - b, 1.0 - l, 1.0 - t],
        3 => [t, 1.0 - r, b, 1.0 - l],
        _ => f,
    }
}

/// Turns the image by `quarters` × 90° clockwise. Lossless: pixels are moved, never resampled.
pub fn rotate_quarters(img: &Image16, quarters: u8) -> Image16 {
    let q = quarters % 4;
    if q == 0 {
        return img.clone();
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let (nw, nh) = if q == 2 { (w, h) } else { (h, w) };
    let mut data = vec![0u16; w * h * 4];
    data.par_chunks_mut(nw * 4).enumerate().for_each(|(ny, row)| {
        for nx in 0..nw {
            // Source pixel that lands at (nx, ny).
            let (x, y) = match q {
                1 => (ny, h - 1 - nx),
                2 => (w - 1 - nx, h - 1 - ny),
                _ => (w - 1 - ny, nx),
            };
            row[nx * 4..][..4].copy_from_slice(&img.data[(y * w + x) * 4..][..4]);
        }
    });
    Image16 { width: nw as u32, height: nh as u32, data, srgb: img.srgb }
}

/// A box-filtered copy whose longer side is at most `max` pixels (thumbnails).
pub fn reduce(img: &Image16, max: u32) -> Image16 {
    let f = img.width.max(img.height).div_ceil(max.max(1)).max(1) as usize;
    if f == 1 {
        return img.clone();
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let (rw, rh) = (w.div_ceil(f), h.div_ceil(f));
    let mut data = vec![0u16; rw * rh * 4];
    data.par_chunks_mut(rw * 4).enumerate().for_each(|(ry, row)| {
        for rx in 0..rw {
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for y in ry * f..((ry + 1) * f).min(h) {
                for x in rx * f..((rx + 1) * f).min(w) {
                    let p = &img.data[(y * w + x) * 4..][..4];
                    for c in 0..4 {
                        acc[c] += p[c] as u64;
                    }
                    n += 1;
                }
            }
            for c in 0..4 {
                row[rx * 4 + c] = (acc[c] / n) as u16;
            }
        }
    });
    Image16 { width: rw as u32, height: rh as u32, data, srgb: img.srgb }
}

/// Orange film mask of the synthetic negative (raw transmittance of unexposed film).
pub const SYNTH_BASE: [f32; 3] = [0.86, 0.55, 0.31];
/// Density range of the synthetic negative in stops: inversion with this `dmax` round-trips.
pub const SYNTH_DMAX: f32 = 5.0;

pub fn load_tiff(path: &Path) -> Result<Image16, String> {
    load_tiff_with_meta(path).map(|(img, _)| img)
}

/// Loads a TIFF image together with its header resolution, bit depth, and color model.
pub fn load_tiff_with_meta(path: &Path) -> Result<(Image16, SourceFacts), String> {
    let mut data = Vec::new();
    let mut size = (0, 0);
    let meta = visit_tiff(path, |(w, h), x, y, channels, samples| {
        if data.is_empty() {
            size = (w, h);
            let len = w as usize * h as usize * 4;
            data.try_reserve_exact(len).map_err(|e| e.to_string())?;
            data.resize(len, u16::MAX);
        }
        let start = (y as usize * w as usize + x as usize) * 4;
        for (px, src) in data[start..].chunks_exact_mut(4).zip(samples.chunks_exact(channels)) {
            if channels == 1 {
                px[..3].fill(src[0]);
            } else {
                px[..3].copy_from_slice(&src[..3]);
            }
        }
        Ok(())
    })?;
    Ok((Image16 { width: size.0, height: size.1, data, srgb: true }, meta))
}

/// Visit one row of a strip or tile at a time. Keep the decoder's allocation
/// limit per chunk, even for masters larger than the whole-image limit.
fn visit_tiff(
    path: &Path,
    mut row: impl FnMut((u32, u32), u32, u32, usize, &[u16]) -> Result<(), String>,
) -> Result<SourceFacts, String> {
    use tiff::decoder::{Decoder, DecodingResult};
    use tiff::tags::Tag;

    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut dec = Decoder::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let (w, h) = dec.dimensions().map_err(|e| e.to_string())?;
    if w == 0 || h == 0 {
        return Err("TIFF has zero dimensions".into());
    }
    let pixels = (w as u64).checked_mul(h as u64).ok_or_else(|| "TIFF dimensions overflow".to_string())?;
    if pixels > 250_000_000 {
        return Err(format!("TIFF is too large ({w}×{h} px)"));
    }

    let ct = dec.colortype().map_err(|e| e.to_string())?;
    let (channels, bits, color_model) = match ct {
        tiff::ColorType::RGB(b) => (3, b, SourceColorModel::Rgb),
        tiff::ColorType::RGBA(b) => (4, b, SourceColorModel::Rgb),
        tiff::ColorType::Gray(1) => (1, 1, SourceColorModel::BlackWhite),
        tiff::ColorType::Gray(b) => (1, b, SourceColorModel::Gray),
        other => return Err(format!("unsupported colour type {other:?}")),
    };

    let tag_f32 = |dec: &mut Decoder<_>, tag: Tag| -> Option<f32> {
        match dec.get_tag(tag).ok()? {
            tiff::decoder::ifd::Value::Rational(n, d) if d > 0 => Some(n as f32 / d as f32),
            tiff::decoder::ifd::Value::SRational(n, d) if d != 0 => Some(n as f32 / d as f32),
            tiff::decoder::ifd::Value::Unsigned(v) => Some(v as f32),
            tiff::decoder::ifd::Value::Short(v) => Some(v as f32),
            tiff::decoder::ifd::Value::Float(v) => Some(v),
            tiff::decoder::ifd::Value::Double(v) => Some(v as f32),
            _ => None,
        }
    };
    let unit = dec.get_tag_u32(Tag::ResolutionUnit).ok().unwrap_or(2);
    let scale = match unit {
        2 => Some(1.0f32),  // Inch
        3 => Some(2.54f32), // Centimeter -> DPI
        _ => None,          // 1 = No absolute unit
    };
    let xres = tag_f32(&mut dec, Tag::XResolution);
    let yres = tag_f32(&mut dec, Tag::YResolution);

    let (dpi_x, dpi_y, dpi_provenance, mut source_note) = match (scale, xres, yres) {
        (Some(s), Some(x), Some(y)) => match (SourceFacts::valid_dpi(x * s), SourceFacts::valid_dpi(y * s)) {
            (Some(dx), Some(dy)) => (dx, dy, DpiProvenance::Header, None),
            _ => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid TIFF resolution tag".into())),
        },
        (Some(s), Some(x), None) => match SourceFacts::valid_dpi(x * s) {
            Some(dx) => (dx, dx, DpiProvenance::Header, None),
            None => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid TIFF XResolution tag".into())),
        },
        (Some(s), None, Some(y)) => match SourceFacts::valid_dpi(y * s) {
            Some(dy) => (dy, dy, DpiProvenance::Header, None),
            None => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid TIFF YResolution tag".into())),
        },
        _ => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, None),
    };
    if (dpi_x - dpi_y).abs() > 0.5 && source_note.is_none() {
        source_note = Some(format!("unequal axes ({dpi_x:.0}×{dpi_y:.0} dpi)"));
    }

    if dec.get_tag_u32(Tag::PlanarConfiguration).unwrap_or(1) != 1 {
        return Err("unsupported planar TIFF".into());
    }
    if !matches!(bits, 8 | 16) && !(channels == 1 && matches!(bits, 1 | 2 | 4)) {
        return Err(format!("unsupported {bits}-bit TIFF"));
    }
    if bits < 8 && dec.get_tag_u32(Tag::FillOrder).unwrap_or(1) != 1 {
        return Err("unsupported TIFF bit order".into());
    }
    let (cw, ch) = dec.chunk_dimensions();
    if cw == 0 || ch == 0 {
        return Err("empty TIFF chunk".into());
    }
    let across = w.div_ceil(cw);
    let count = match dec.get_chunk_type() {
        // RowsPerStrip can legally be u32::MAX. Avoid addition overflow in strip_count.
        tiff::decoder::ChunkType::Strip => Ok(h.div_ceil(ch)),
        tiff::decoder::ChunkType::Tile => dec.tile_count(),
    }.map_err(|e| e.to_string())?;
    if count != across * h.div_ceil(ch) {
        return Err("inconsistent TIFF chunk count".into());
    }
    let mut expanded = Vec::new();
    for i in 0..count {
        let x = i % across * cw;
        let y = i / across * ch;
        let samples = cw.min(w - x) as usize * channels;
        let rows = ch.min(h - y) as usize;
        let stride = (samples * bits as usize).div_ceil(8);
        match dec.read_chunk(i).map_err(|e| e.to_string())? {
            DecodingResult::U16(v) if bits == 16 && v.len() == samples * rows => {
                for (dy, src) in v.chunks_exact(samples).enumerate() {
                    row((w, h), x, y + dy as u32, channels, src)?;
                }
            }
            DecodingResult::U8(v) if bits <= 8 && v.len() == stride * rows => {
                expanded.resize(samples, 0);
                let mask = (1u16 << bits) - 1;
                for (dy, src) in v.chunks_exact(stride).enumerate() {
                    // Packed grayscale starts at the high bit of each padded row.
                    for (n, dst) in expanded.iter_mut().enumerate() {
                        let bit = n * bits as usize;
                        let value = src[bit / 8] >> (8 - bits as usize - bit % 8);
                        *dst = (value as u16 & mask) * (u16::MAX / mask);
                    }
                    row((w, h), x, y + dy as u32, channels, &expanded)?;
                }
            }
            _ => return Err("unsupported or incomplete TIFF samples".into()),
        }
    }
    let meta = SourceFacts {
        dpi_x,
        dpi_y,
        dpi_provenance,
        requested_dpi: None,
        bits_per_sample: bits,
        depth_provenance: DepthProvenance::Header,
        requested_bits: None,
        color_model,
        route: Some("TIFF".into()),
        lossy_transport: false,
        source_note,
        pdf_page_mm: None,
    };
    Ok(meta)
}

fn hash(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263);
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    h ^= h >> 16;
    (h & 0xffff) as f32 / 65535.0
}

/// 24 patches, roughly the classic colour checker in display-encoded sRGB.
const PATCHES: [[f32; 3]; 24] = [
    [0.45, 0.32, 0.26], [0.76, 0.58, 0.50], [0.36, 0.48, 0.61], [0.35, 0.42, 0.26],
    [0.51, 0.50, 0.69], [0.39, 0.74, 0.67], [0.85, 0.47, 0.17], [0.29, 0.36, 0.65],
    [0.76, 0.33, 0.38], [0.36, 0.24, 0.42], [0.62, 0.74, 0.25], [0.89, 0.63, 0.18],
    [0.17, 0.24, 0.59], [0.27, 0.58, 0.29], [0.69, 0.19, 0.23], [0.93, 0.78, 0.13],
    [0.73, 0.33, 0.58], [0.0, 0.52, 0.65], [0.95, 0.95, 0.95], [0.78, 0.78, 0.78],
    [0.63, 0.63, 0.63], [0.48, 0.48, 0.48], [0.33, 0.33, 0.33], [0.2, 0.2, 0.2],
];

/// The positive scene, display-encoded 0..1, at normalised (u, v).
fn scene(u: f32, v: f32, w: f32, h: f32) -> [f32; 3] {
    // Background: a soft colour gradient.
    let mut c = [0.25 + 0.5 * u, 0.3 + 0.4 * v, 0.7 - 0.4 * u * v];
    // Colour checker, left half.
    let (px, py, pw, ph) = (0.05, 0.12, 0.42, 0.42);
    if u > px && u < px + pw && v > py && v < py + ph {
        let fx = (u - px) / pw * 6.0;
        let fy = (v - py) / ph * 4.0;
        let (ix, iy) = (fx as usize, fy as usize);
        let inset = fx.fract() > 0.08 && fx.fract() < 0.92 && fy.fract() > 0.08 && fy.fract() < 0.92;
        c = if inset { PATCHES[(iy.min(3)) * 6 + ix.min(5)] } else { [0.05; 3] };
    }
    // Zone plate, right: shows aliasing when zoomed out.
    let (cx, cy, r) = (0.74, 0.36, 0.22);
    let dx = (u - cx) * w / h;
    let dy = v - cy;
    let d2 = dx * dx + dy * dy;
    if d2 < r * r {
        let g = 0.5 + 0.5 * (d2 * 9000.0).cos();
        c = [g, g, g];
    }
    // Fine lines, top-right: one image pixel wide every 4 pixels.
    if u > 0.55 && v < 0.08 {
        let x = (u * w) as u32;
        let on = x % 4 == 0;
        c = if on { [0.95; 3] } else { [0.1; 3] };
    }
    // 21-step grey ramp along the bottom.
    if v > 0.82 && v < 0.94 && u > 0.05 && u < 0.95 {
        let s = (((u - 0.05) / 0.9) * 21.0).floor().min(20.0) / 20.0;
        c = [s, s, s];
    }
    c
}

/// A synthetic colour negative: `raw = base · 2^(-scene · dmax)` plus grain, so inverting with
/// `SYNTH_BASE` and `SYNTH_DMAX` recovers the scene.
pub fn synthetic_negative(width: u32, height: u32) -> Image16 {
    let (w, h) = (width as f32, height as f32);
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        let v = y as f32 / h;
        for x in 0..width as usize {
            let u = x as f32 / w;
            let p = scene(u, v, w, h);
            for c in 0..3 {
                let grain = (hash(x as u32 * 3 + c as u32, y as u32) - 0.5) * 0.06;
                let d = (p[c] * SYNTH_DMAX + grain).max(0.0);
                let t = SYNTH_BASE[c] * (-d).exp2();
                row[x * 4 + c] = (t.clamp(0.0, 1.0) * 65535.0) as u16;
            }
            row[x * 4 + 3] = 65535;
        }
    });
    Image16 { width, height, data, srgb: false }
}

/// Tone controls the user changes.
#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize)]
pub struct Tone {
    pub invert: bool,
    pub base: [f32; 3],
    pub dmax: f32,
    pub black: f32,
    pub white: f32,
    pub gamma: f32,
    pub exposure: f32,
    /// The image is sRGB-encoded: show it as is (and linearise it before inverting film).
    /// Taken from [`Image16::srgb`] by whoever develops the image.
    pub srgb_input: bool,
    /// Per-channel levels, set by the white/grey/black samplers (applied before the sliders).
    pub levels: Levels,
    /// Red, green and blue curves, each on its own channel, before [`Self::curve`] (as
    /// Photoshop's channel curves come before its RGB curve).
    pub channel_curves: [Curve; 3],
    /// The tone curve, applied last to all three channels.
    pub curve: Curve,
}

/// Per-channel black point, white point and gamma, on display-encoded values (like
/// Photoshop's Curves/Levels per channel). See [`sampler`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize)]
pub struct Levels {
    pub black: [f32; 3],
    pub white: [f32; 3],
    pub gamma: [f32; 3],
}

impl Default for Levels {
    fn default() -> Self {
        Levels { black: [0.0; 3], white: [1.0; 3], gamma: [1.0; 3] }
    }
}

impl Levels {
    pub fn is_identity(&self) -> bool {
        *self == Levels::default()
    }
}

impl Default for Tone {
    fn default() -> Self {
        Tone {
            invert: true,
            base: SYNTH_BASE,
            dmax: SYNTH_DMAX,
            black: 0.0,
            white: 1.0,
            gamma: 1.0,
            exposure: 0.0,
            srgb_input: false,
            levels: Levels::default(),
            channel_curves: [Curve::default(); 3],
            curve: Curve::default(),
        }
    }
}

/// Pan/zoom: `center` in image pixels, `zoom` in target pixels per image pixel (0 = fit pending).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub center: [f32; 2],
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        View { center: [0.0, 0.0], zoom: 0.0 }
    }
}

impl View {
    pub fn fit(img: (u32, u32), rect: (f32, f32)) -> View {
        let zoom = (rect.0 / img.0 as f32).min(rect.1 / img.1 as f32);
        View { center: [img.0 as f32 / 2.0, img.1 as f32 / 2.0], zoom }
    }
    /// Image pixel under a point at `p` (target pixels, relative to the rect's top-left).
    pub fn to_image(&self, p: [f32; 2], rect: (f32, f32)) -> [f32; 2] {
        [self.center[0] + (p[0] - rect.0 / 2.0) / self.zoom, self.center[1] + (p[1] - rect.1 / 2.0) / self.zoom]
    }
    /// Zoom by `factor` keeping the image pixel under `p` fixed.
    pub fn zoom_at(&mut self, p: [f32; 2], rect: (f32, f32), factor: f32) {
        let before = self.to_image(p, rect);
        self.zoom = (self.zoom * factor).clamp(0.01, 64.0);
        let after = self.to_image(p, rect);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }
    pub fn pan(&mut self, dx_px: f32, dy_px: f32) {
        self.center[0] -= dx_px / self.zoom;
        self.center[1] -= dy_px / self.zoom;
    }
}

/// Uniform block shared by every shader: nine vec4s and the 16-point curve, 400 bytes; keep in
/// sync with `COMMON`.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Params {
    /// Where to draw in the pass's target, in pixels: x, y, w, h.
    pub rect: [f32; 4],
    /// Target width/height, image width/height.
    pub sizes: [f32; 4],
    /// Centre x/y in image pixels, zoom, 1 when the target wants sRGB-encoded output.
    pub view: [f32; 4],
    /// Film base rgb, invert flag.
    pub base: [f32; 4],
    /// Black, white, gamma, exposure.
    pub tone: [f32; 4],
    /// dmax, histogram stride, sRGB-input flag, backdrop grey (display-encoded, around the image).
    pub misc: [f32; 4],
    /// Per-channel levels: black rgb, white rgb, gamma rgb (w unused).
    pub lv_black: [f32; 4],
    pub lv_white: [f32; 4],
    /// Gamma rgb, and the number of tone-curve points in w.
    pub lv_gamma: [f32; 4],
    /// Tone-curve points: x, y, tangent, unused ([`Curve::packed`]).
    pub curve: [[f32; 4]; CURVE_MAX],
    /// Point counts of the red, green and blue curves (w unused).
    pub curve_n: [f32; 4],
    /// The red, green and blue curves' points, `CURVE_MAX` each, packed as `curve`.
    pub curve_rgb: [[f32; 4]; CURVE_MAX * 3],
}

impl Default for Params {
    fn default() -> Self {
        bytemuck::Zeroable::zeroed()
    }
}

pub const HIST_STRIDE: u32 = 4;
/// Histogram compute workgroup is 16×16 sample points.
pub const HIST_WG: u32 = 16;

impl Params {
    pub fn new(rect: [f32; 4], target: (f32, f32), img: (u32, u32), view: View, encoded: bool, tone: &Tone) -> Params {
        Params {
            rect,
            sizes: [target.0, target.1, img.0 as f32, img.1 as f32],
            view: [view.center[0], view.center[1], view.zoom, if encoded { 1.0 } else { 0.0 }],
            base: [tone.base[0], tone.base[1], tone.base[2], if tone.invert { 1.0 } else { 0.0 }],
            tone: [tone.black, tone.white, tone.gamma, tone.exposure],
            misc: [tone.dmax, HIST_STRIDE as f32, if tone.srgb_input { 1.0 } else { 0.0 }, 0.0],
            lv_black: [tone.levels.black[0], tone.levels.black[1], tone.levels.black[2], 0.0],
            lv_white: [tone.levels.white[0], tone.levels.white[1], tone.levels.white[2], 0.0],
            lv_gamma: [tone.levels.gamma[0], tone.levels.gamma[1], tone.levels.gamma[2], tone.curve.packed().1],
            curve: tone.curve.packed().0,
            curve_n: {
                let n = |c: usize| tone.channel_curves[c].packed().1;
                [n(0), n(1), n(2), 0.0]
            },
            curve_rgb: {
                let mut all = [[0.0; 4]; CURVE_MAX * 3];
                for c in 0..3 {
                    all[c * CURVE_MAX..(c + 1) * CURVE_MAX].copy_from_slice(&tone.channel_curves[c].packed().0);
                }
                all
            },
        }
    }
    /// The grey drawn around the image (display-encoded 0..1).
    pub fn backdrop(mut self, grey: f32) -> Params {
        self.misc[3] = grey;
        self
    }
    /// Workgroups for the histogram pass over an image.
    pub fn hist_groups(img: (u32, u32)) -> (u32, u32) {
        let sx = img.0.div_ceil(HIST_STRIDE);
        let sy = img.1.div_ceil(HIST_STRIDE);
        (sx.div_ceil(HIST_WG), sy.div_ceil(HIST_WG))
    }
}

pub const HIST_BINS: usize = 256;
pub const HIST_BYTES: u64 = (HIST_BINS * 3 * 4) as u64;

const COMMON: &str = include_str!("shaders/common.wgsl");
const VIEW: &str = include_str!("shaders/view.wgsl");
const HIST: &str = include_str!("shaders/hist.wgsl");
const HIST_DRAW: &str = include_str!("shaders/hist_draw.wgsl");

/// Image view: vertex `vs`, fragment `fs`. Group 0: 0 = Params, 1 = texture_2d<u32>.
pub fn view_wgsl() -> String {
    format!("{COMMON}\n{VIEW}")
}
/// Histogram: compute `accumulate`. Group 0: 0 = Params, 1 = texture_2d<u32>, 2 = bins (storage rw).
pub fn hist_wgsl() -> String {
    format!("{COMMON}\n{HIST}")
}
/// Histogram plot: vertex `vs`, fragment `fs`. Group 0: 0 = Params, 1 = bins (storage read).
pub fn hist_draw_wgsl() -> String {
    format!("{COMMON}\n{HIST_DRAW}")
}

/// Rows per upload chunk so one staging copy stays under ~64 MB.
pub fn upload_rows(width: u32) -> u32 {
    ((64u64 << 20) / (width as u64 * 8)).max(1) as u32
}

/// Three small test prints on a white lid, turned a little as hands lay them (the test
/// scanner's "photos" scene, for multi-crop): `width`×`height` pixels at `dpi`.
pub fn synthetic_photos(width: u32, height: u32, dpi: f32) -> Image16 {
    let mm = dpi / 25.4;
    // Centre and size in mm, angle clockwise.
    let placed = [([60.0f32, 55.0f32], [90.0f32, 60.0f32], 4.0f32), ([158.0, 70.0], [50.0, 75.0], -8.0), ([100.0, 190.0], [120.0, 80.0], 0.0)];
    let prints: Vec<Image16> = placed.iter().map(|(_, s, _)| synthetic_print((s[0] * mm).max(1.0) as u32, (s[1] * mm).max(1.0) as u32)).collect();
    let lid = (0.86f32 * 65535.0) as u16; // linear, as the print
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        for x in 0..width as usize {
            let o = &mut row[x * 4..x * 4 + 4];
            o.copy_from_slice(&[lid, lid, lid, 65535]);
            for ((c, s, a), p) in placed.iter().zip(&prints) {
                let r = a.to_radians();
                let (dx, dy) = (x as f32 + 0.5 - c[0] * mm, y as f32 + 0.5 - c[1] * mm);
                let (u, v) = (dx * r.cos() + dy * r.sin() + s[0] * mm / 2.0, -dx * r.sin() + dy * r.cos() + s[1] * mm / 2.0);
                if u >= 0.0 && v >= 0.0 && (u as u32) < p.width && (v as u32) < p.height {
                    o.copy_from_slice(&p.data[(v as usize * p.width as usize + u as usize) * 4..][..4]);
                }
            }
        }
    });
    Image16 { width, height, data, srgb: false }
}

/// A synthetic reflective print (positive): the same test scene, stored as linear values the
/// way a flatbed delivers them, so the default non-inverted development shows it as is.
pub fn synthetic_print(width: u32, height: u32) -> Image16 {
    let (w, h) = (width as f32, height as f32);
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        let v = y as f32 / h;
        for x in 0..width as usize {
            let p = scene(x as f32 / w, v, w, h);
            for c in 0..3 {
                let noise = (hash(x as u32 * 3 + c as u32, y as u32) - 0.5) * 0.01;
                let lin = (p[c] + noise).clamp(0.0, 1.0).powf(2.2);
                row[x * 4 + c] = (lin * 65535.0) as u16;
            }
            row[x * 4 + 3] = 65535;
        }
    });
    Image16 { width, height, data, srgb: false }
}

impl Image16 {
    /// Interleaved RGB or gray samples, 8 or 16 bits, into RGBA16 (alpha = 65535).
    pub fn from_samples(width: u32, height: u32, channels: usize, samples: Samples<'_>) -> Result<Image16, String> {
        let n = width as usize * height as usize;
        let need = n * channels;
        let len = match samples {
            Samples::U8(s) => s.len(),
            Samples::U16(s) => s.len(),
        };
        if len < need || !(1..=4).contains(&channels) {
            return Err(format!("{len} samples for {width}x{height}x{channels}"));
        }
        let mut data = vec![65535u16; n * 4];
        data.par_chunks_mut(4).enumerate().for_each(|(i, px)| {
            let get = |c: usize| match samples {
                Samples::U8(s) => s[i * channels + c] as u16 * 257,
                Samples::U16(s) => s[i * channels + c],
            };
            if channels < 3 {
                let g = get(0);
                px[..3].fill(g);
            } else {
                for c in 0..3 {
                    px[c] = get(c);
                }
            }
        });
        Ok(Image16 { width, height, data, srgb: true })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Megapixels, for status text.
    pub fn megapixels(&self) -> f64 {
        self.width as f64 * self.height as f64 / 1e6
    }
}

/// Borrowed decoded samples.
#[derive(Clone, Copy)]
pub enum Samples<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}
