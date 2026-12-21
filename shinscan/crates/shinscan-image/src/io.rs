//! Writing output files: atomic staging, row-streamed PNG/TIFF, and page-at-a-time streaming PDF.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::Image16;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Computes the IEEE CRC-32 checksum of a file on disk using streaming 64 KiB reads.
pub fn crc32_file(path: &Path) -> Result<u32, String> {
    use std::io::Read;
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut crc = flate2::Crc::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        crc.update(&buf[..n]);
    }
    Ok(crc.sum())
}

/// Creates a unique staging file beside `dest`, invokes `f` to write it, syncs it to disk,
/// and atomically renames it into place. On any error, removes the staging file and leaves
/// any previous file at `dest` untouched.
pub fn write_atomic(dest: &Path, f: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = staging_path(dest);
    File::create_new(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let res = f(&tmp);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match std::fs::OpenOptions::new().write(true).open(&tmp) {
        Ok(file) => {
            if let Err(e) = file.sync_all() {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("{}: sync failed: {e}", dest.display()));
            }
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: sync open failed: {e}", dest.display()));
        }
    }
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", dest.display()));
    }
    Ok(())
}

fn staging_path(dest: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("out");
    let tmp_name = format!(".{name}.shinscan-tmp-{}-{seq}", std::process::id());
    dest.with_file_name(tmp_name)
}

/// 16-bit RGB TIFF (display-encoded or raw, as given), LZW-free for speed and compatibility.
pub fn save_tiff16(path: &Path, width: u32, height: u32, rgb: &[u16]) -> Result<(), String> {
    save_tiff16_dpi(path, width, height, rgb, None)
}

/// [`save_tiff16`] that also records the resolution, so the page prints at its true size.
pub fn save_tiff16_dpi(path: &Path, width: u32, height: u32, rgb: &[u16], dpi: Option<f32>) -> Result<(), String> {
    save_tiff16_axes_dpi(path, width, height, rgb, dpi.map(|d| (d, d)), false, false)
}

/// 16-bit RGB or Grayscale TIFF with optional lossless Deflate compression, per-axis DPI,
/// strip-based streaming (64 rows per strip) and atomic staging.
pub fn save_tiff16_axes_dpi(
    path: &Path,
    width: u32,
    height: u32,
    rgb: &[u16],
    dpi: Option<(f32, f32)>,
    deflate: bool,
    gray: bool,
) -> Result<(), String> {
    write_atomic(path, |tmp| {
        write_tiff::<3, false>(tmp, (width, height), rgb, dpi, deflate, gray).map_err(|e| e.to_string())
    })
}

/// Quantize a developed page one strip at a time into a lossless 8-bit TIFF.
pub fn save_tiff8_from_rgb16(
    path: &Path, width: u32, height: u32, rgb: &[u16], dpi: Option<(f32, f32)>, gray: bool,
) -> Result<(), String> {
    write_atomic(path, |tmp| {
        write_tiff::<3, true>(tmp, (width, height), rgb, dpi, true, gray).map_err(|e| e.to_string())
    })
}

// In tiff 0.10, ImageEncoder::write_strip bypasses the encoder's compression
// setup. Write independent zlib streams and a classic TIFF strip directory.
// TiffEncoder and the u16 byte cast both use native byte order.
fn write_tiff<const INPUT: usize, const EIGHT: bool>(
    path: &Path,
    (w, h): (u32, u32),
    pixels: &[u16],
    dpi: Option<(f32, f32)>,
    deflate: bool,
    gray: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use tiff::encoder::{Rational, TiffEncoder};
    use tiff::tags::Tag;
    if w == 0 || h == 0 || (w as u64 * h as u64).checked_mul(INPUT as u64) != Some(pixels.len() as u64) {
        return Err("invalid TIFF dimensions or sample count".into());
    }
    let channels = if gray { 1 } else { 3 };
    let rows = (4 * 1024 * 1024 / (w as usize * channels * 2)).clamp(1, 64).min(h as usize);
    let mut file = BufWriter::new(File::create(path)?);
    let mut enc = TiffEncoder::new(&mut file)?;
    let mut dir = enc.image_directory()?;
    dir.write_tag(Tag::ImageWidth, w)?;
    dir.write_tag(Tag::ImageLength, h)?;
    let depth = if EIGHT { 8u16 } else { 16u16 };
    dir.write_tag(Tag::BitsPerSample, &[depth; 3][..channels])?;
    dir.write_tag(Tag::SamplesPerPixel, channels as u16)?;
    dir.write_tag(Tag::PhotometricInterpretation, if gray { 1u16 } else { 2u16 })?;
    dir.write_tag(Tag::Compression, if deflate { 8u16 } else { 1u16 })?;
    dir.write_tag(Tag::RowsPerStrip, rows as u32)?;
    if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
        dir.write_tag(Tag::ResolutionUnit, 2u16)?;
        dir.write_tag(Tag::XResolution, Rational { n: (dx * 100.0).round() as u32, d: 100 })?;
        dir.write_tag(Tag::YResolution, Rational { n: (dy * 100.0).round() as u32, d: 100 })?;
    }
    let mut offsets = Vec::new();
    let mut sizes = Vec::new();
    let mut samples = Vec::new();
    let mut compressed = Vec::new();
    for strip in pixels.chunks(w as usize * rows * INPUT) {
        let raw: &[u8] = if !EIGHT && INPUT == channels {
            bytemuck::cast_slice(strip)
        } else {
            samples.clear();
            for px in strip.chunks_exact(INPUT) {
                if EIGHT {
                    samples.extend(px[..channels].iter().map(|&v| ((v as u32 + 128) / 257) as u8));
                } else {
                    samples.extend_from_slice(bytemuck::cast_slice(&px[..channels]));
                }
            }
            &samples
        };
        let bytes = if deflate {
            compressed.clear();
            let mut z = flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
            z.write_all(raw)?;
            z.finish()?;
            compressed.as_slice()
        } else {
            raw
        };
        offsets.push(u32::try_from(dir.write_data(bytes)?)?);
        sizes.push(u32::try_from(bytes.len())?);
    }
    dir.write_tag(Tag::StripOffsets, offsets.as_slice())?;
    dir.write_tag(Tag::StripByteCounts, sizes.as_slice())?;
    dir.finish()?;
    file.flush()?;
    Ok(())
}

/// 8-bit Grayscale TIFF with optional lossless Deflate compression, per-axis DPI and atomic staging.
pub fn save_tiff8_gray_dpi(path: &Path, width: u32, height: u32, gray8: &[u8], dpi: Option<(f32, f32)>, deflate: bool) -> Result<(), String> {
    use tiff::encoder::Compression;
    use tiff::encoder::compression::DeflateLevel;
    use tiff::encoder::{Rational, TiffEncoder, colortype};
    use tiff::tags::ResolutionUnit;
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = TiffEncoder::new(file).map_err(|e| e.to_string())?;
        if deflate {
            enc = enc.with_compression(Compression::Deflate(DeflateLevel::Balanced));
        }
        let mut image = enc.new_image::<colortype::Gray8>(width, height).map_err(|e| e.to_string())?;
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            image.resolution_unit(ResolutionUnit::Inch);
            image.x_resolution(Rational { n: (dx * 100.0).round() as u32, d: 100 });
            image.y_resolution(Rational { n: (dy * 100.0).round() as u32, d: 100 });
        }
        image.write_data(gray8).map_err(|e| e.to_string())
    })
}

/// 8-bit RGB TIFF with optional lossless Deflate compression, per-axis DPI and atomic staging.
pub fn save_tiff8_rgb_dpi(path: &Path, width: u32, height: u32, rgb8: &[u8], dpi: Option<(f32, f32)>, deflate: bool) -> Result<(), String> {
    use tiff::encoder::Compression;
    use tiff::encoder::compression::DeflateLevel;
    use tiff::encoder::{Rational, TiffEncoder, colortype};
    use tiff::tags::ResolutionUnit;
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = TiffEncoder::new(file).map_err(|e| e.to_string())?;
        if deflate {
            enc = enc.with_compression(Compression::Deflate(DeflateLevel::Balanced));
        }
        let mut image = enc.new_image::<colortype::RGB8>(width, height).map_err(|e| e.to_string())?;
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            image.resolution_unit(ResolutionUnit::Inch);
            image.x_resolution(Rational { n: (dx * 100.0).round() as u32, d: 100 });
            image.y_resolution(Rational { n: (dy * 100.0).round() as u32, d: 100 });
        }
        image.write_data(rgb8).map_err(|e| e.to_string())
    })
}

/// Format chosen by [`save_original_rgba16`] when writing an immutable lossless master.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterFormat {
    Png8Gray,
    Png8Rgb,
    Png16Gray,
    Png16Rgb,
    Tiff16Gray,
    Tiff16Rgb,
}

impl MasterFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png8Gray | Self::Png8Rgb | Self::Png16Gray | Self::Png16Rgb => "png",
            Self::Tiff16Gray | Self::Tiff16Rgb => "tif",
        }
    }
}

/// Inspects an RGBA16 scan buffer in one allocation-free pass to determine whether it can be
/// stored losslessly as 8-bit PNG (`bits <= 8` and every RGB sample is an exact multiple of 257)
/// and whether all pixels are exact gray (`R == G == B`).
pub fn inspect_master_rgba16(img: &Image16, bits: u8, native_gray: bool) -> (bool, bool) {
    let mut eight_exact = bits <= 8;
    let mut all_gray = true;
    for px in img.data.chunks_exact(4) {
        if eight_exact && (px[0] % 257 != 0 || px[1] % 257 != 0 || px[2] % 257 != 0) {
            eight_exact = false;
        }
        if all_gray && (px[0] != px[1] || px[1] != px[2]) {
            all_gray = false;
        }
        if !eight_exact && !all_gray {
            break;
        }
    }
    let single_channel = all_gray && (native_gray || eight_exact);
    (eight_exact, single_channel)
}

/// Streams an immutable lossless master directly from `Image16` (RGBA16) to disk without
/// allocating a full RGB16 or RGB8 copy. Writes to a staged temp file and atomically renames.
/// Returns the [`MasterFormat`] and file size in bytes.
pub fn save_original_rgba16(
    path: &Path,
    img: &Image16,
    bits: u8,
    dpi: Option<(f32, f32)>,
    native_gray: bool,
) -> Result<(MasterFormat, u64), String> {
    let (eight_exact, single_channel) = inspect_master_rgba16(img, bits, native_gray);
    let want_tiff = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));

    let format = if want_tiff {
        if single_channel { MasterFormat::Tiff16Gray } else { MasterFormat::Tiff16Rgb }
    } else if eight_exact {
        if single_channel { MasterFormat::Png8Gray } else { MasterFormat::Png8Rgb }
    } else if single_channel {
        MasterFormat::Png16Gray
    } else {
        MasterFormat::Png16Rgb
    };

    let (w, h) = (img.width, img.height);
    let row_px = w as usize;

    write_atomic(path, |tmp| match format {
        MasterFormat::Png8Gray | MasterFormat::Png8Rgb => {
            let gray = format == MasterFormat::Png8Gray;
            let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
            let mut enc = png::Encoder::new(file, w, h);
            enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
            enc.set_depth(png::BitDepth::Eight);
            if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
                enc.set_pixel_dims(Some(png::PixelDimensions {
                    xppu: (dx / 0.0254).round() as u32,
                    yppu: (dy / 0.0254).round() as u32,
                    unit: png::Unit::Meter,
                }));
            }
            let mut writer = enc.write_header().map_err(|e| e.to_string())?;
            let mut sw = writer.stream_writer().map_err(|e| e.to_string())?;
            let mut row_buf = vec![0u8; if gray { row_px } else { row_px * 3 }];
            for y in 0..h as usize {
                let src = &img.data[y * row_px * 4..(y + 1) * row_px * 4];
                if gray {
                    for (x, px) in src.chunks_exact(4).enumerate() {
                        row_buf[x] = (px[0] / 257) as u8;
                    }
                } else {
                    for (x, px) in src.chunks_exact(4).enumerate() {
                        row_buf[x * 3] = (px[0] / 257) as u8;
                        row_buf[x * 3 + 1] = (px[1] / 257) as u8;
                        row_buf[x * 3 + 2] = (px[2] / 257) as u8;
                    }
                }
                sw.write_all(&row_buf).map_err(|e| e.to_string())?;
            }
            sw.finish().map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())
        }
        MasterFormat::Png16Gray | MasterFormat::Png16Rgb => {
            let gray = format == MasterFormat::Png16Gray;
            let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
            let mut enc = png::Encoder::new(file, w, h);
            enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
            enc.set_depth(png::BitDepth::Sixteen);
            if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
                enc.set_pixel_dims(Some(png::PixelDimensions {
                    xppu: (dx / 0.0254).round() as u32,
                    yppu: (dy / 0.0254).round() as u32,
                    unit: png::Unit::Meter,
                }));
            }
            let mut writer = enc.write_header().map_err(|e| e.to_string())?;
            let mut sw = writer.stream_writer().map_err(|e| e.to_string())?;
            let mut row_buf = vec![0u8; if gray { row_px * 2 } else { row_px * 6 }];
            for y in 0..h as usize {
                let src = &img.data[y * row_px * 4..(y + 1) * row_px * 4];
                if gray {
                    for (x, px) in src.chunks_exact(4).enumerate() {
                        row_buf[x * 2..x * 2 + 2].copy_from_slice(&px[0].to_be_bytes());
                    }
                } else {
                    for (x, px) in src.chunks_exact(4).enumerate() {
                        row_buf[x * 6..x * 6 + 2].copy_from_slice(&px[0].to_be_bytes());
                        row_buf[x * 6 + 2..x * 6 + 4].copy_from_slice(&px[1].to_be_bytes());
                        row_buf[x * 6 + 4..x * 6 + 6].copy_from_slice(&px[2].to_be_bytes());
                    }
                }
                sw.write_all(&row_buf).map_err(|e| e.to_string())?;
            }
            sw.finish().map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())
        }
        MasterFormat::Tiff16Gray | MasterFormat::Tiff16Rgb => {
            write_tiff::<4, false>(tmp, (w, h), &img.data, dpi, true, format == MasterFormat::Tiff16Gray)
                .map_err(|e| e.to_string())
        }
    })?;

    let bytes = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    Ok((format, bytes))
}

/// Compare every stored sample against the capture without materializing another page.
/// The scan buffer's fourth channel is padding and is never part of a master.
pub fn verify_master(path: &Path, img: &Image16, format: MasterFormat, dpi: (f32, f32)) -> Result<(), String> {
    use MasterFormat::*;
    let gray = matches!(format, Tiff16Gray | Png8Gray | Png16Gray);
    let channels = if gray { 1 } else { 3 };
    let mismatch = "original samples differ from capture";
    if img.width == 0 || img.height == 0 || img.data.len() != img.width as usize * img.height as usize * 4 {
        return Err("invalid capture dimensions".into());
    }
    if matches!(format, Tiff16Gray | Tiff16Rgb) {
        let facts = crate::visit_tiff(path, |size, x, y, count, samples| {
            if size != img.size() || channels != count {
                return Err("original TIFF dimensions or channel count differ".into());
            }
            let start = (y as usize * img.width as usize + x as usize) * 4;
            for (px, saved) in img.data[start..].chunks_exact(4).zip(samples.chunks_exact(count)) {
                if (gray && px[..3] != [saved[0]; 3]) || (!gray && px[..3] != *saved) {
                    return Err(mismatch.into());
                }
            }
            Ok(())
        })?;
        if facts.bits_per_sample != 16 || facts.dpi_provenance != crate::DpiProvenance::Header
            || (facts.dpi_x - dpi.0).abs() > 0.01 || (facts.dpi_y - dpi.1).abs() > 0.01 {
            return Err("original TIFF depth or resolution differs".into());
        }
    } else {
        let eight = matches!(format, Png8Gray | Png8Rgb);
        let file = std::io::BufReader::new(File::open(path).map_err(|e| e.to_string())?);
        let mut reader = png::Decoder::new(file).read_info().map_err(|e| e.to_string())?;
        let info = reader.info();
        let depth = if eight { png::BitDepth::Eight } else { png::BitDepth::Sixteen };
        let color = if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb };
        if (info.width, info.height) != img.size() || info.interlaced || info.bit_depth != depth
            || info.color_type != color || !info.pixel_dims.is_some_and(|p| p.unit == png::Unit::Meter
                && p.xppu == (dpi.0 / 0.0254).round() as u32 && p.yppu == (dpi.1 / 0.0254).round() as u32) {
            return Err("original PNG layout or resolution differs".into());
        }
        let stride = channels * if eight { 1 } else { 2 };
        for src in img.data.chunks_exact(img.width as usize * 4) {
            let row = reader.next_row().map_err(|e| e.to_string())?.ok_or("missing PNG row")?;
            if row.data().len() != img.width as usize * stride {
                return Err("invalid PNG row length".into());
            }
            for (px, saved) in src.chunks_exact(4).zip(row.data().chunks_exact(stride)) {
                for (i, &v) in px[..3].iter().enumerate() {
                    let k = if gray { 0 } else { i };
                    let actual = if eight { saved[k] as u16 * 257 } else {
                        u16::from_be_bytes([saved[k * 2], saved[k * 2 + 1]])
                    };
                    if actual != v {
                        return Err(mismatch.into());
                    }
                }
            }
        }
        reader.finish().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 8-bit RGB or grayscale PNG from display-encoded 16-bit RGB.
pub fn save_png8(path: &Path, width: u32, height: u32, rgb16: &[u16]) -> Result<(), String> {
    save_png8_dpi(path, width, height, rgb16, None)
}

/// [`save_png8`] that also records the resolution (pHYs, in pixels per metre), streamed row-by-row.
pub fn save_png8_dpi(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>) -> Result<(), String> {
    save_png8_axes_dpi(path, width, height, rgb16, dpi.map(|d| (d, d)), None)
}

/// Streamed 8-bit PNG writer. `force_gray = Some(true)` writes single-channel Gray8,
/// `Some(false)` writes RGB8, and `None` uses exact lossless channel compaction (`compact8`).
pub fn save_png8_axes_dpi(
    path: &Path,
    width: u32,
    height: u32,
    rgb16: &[u16],
    dpi: Option<(f32, f32)>,
    force_gray: Option<bool>,
) -> Result<(), String> {
    let gray = match force_gray {
        Some(g) => g,
        None => is_gray8_exact(rgb16),
    };
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        enc.set_depth(png::BitDepth::Eight);
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            enc.set_pixel_dims(Some(png::PixelDimensions {
                xppu: (dx / 0.0254).round() as u32,
                yppu: (dy / 0.0254).round() as u32,
                unit: png::Unit::Meter,
            }));
        }
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        let mut sw = w.stream_writer().map_err(|e| e.to_string())?;
        let row_px = width as usize;
        let mut row_buf = vec![0u8; if gray { row_px } else { row_px * 3 }];
        for y in 0..height as usize {
            let src = &rgb16[y * row_px * 3..(y + 1) * row_px * 3];
            if gray {
                for (x, p) in src.chunks_exact(3).enumerate() {
                    row_buf[x] = ((p[0] as u32 + 128) / 257) as u8;
                }
            } else {
                for (x, &v) in src.iter().enumerate() {
                    row_buf[x] = ((v as u32 + 128) / 257) as u8;
                }
            }
            sw.write_all(&row_buf).map_err(|e| e.to_string())?;
        }
        sw.finish().map_err(|e| e.to_string())?;
        w.finish().map_err(|e| e.to_string())
    })
}

/// 16-bit RGB or grayscale PNG from 16-bit RGB samples, recording resolution (pHYs) when given.
/// Uses exact channel compaction (only writes Gray16 when every pixel has R == G == B).
pub fn save_png16_dpi(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>) -> Result<(), String> {
    save_png16_axes_dpi(path, width, height, rgb16, dpi.map(|d| (d, d)), None)
}

/// Streamed 16-bit PNG writer with explicit gray override and per-axis DPI.
pub fn save_png16_axes_dpi(
    path: &Path,
    width: u32,
    height: u32,
    rgb16: &[u16],
    dpi: Option<(f32, f32)>,
    force_gray: Option<bool>,
) -> Result<(), String> {
    let gray = match force_gray {
        Some(g) => g,
        None => rgb16.chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]),
    };
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        enc.set_depth(png::BitDepth::Sixteen);
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            enc.set_pixel_dims(Some(png::PixelDimensions {
                xppu: (dx / 0.0254).round() as u32,
                yppu: (dy / 0.0254).round() as u32,
                unit: png::Unit::Meter,
            }));
        }
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        let mut sw = w.stream_writer().map_err(|e| e.to_string())?;
        let row_px = width as usize;
        let row_bytes = if gray { row_px * 2 } else { row_px * 6 };
        let mut row_buf = vec![0u8; row_bytes];
        for y in 0..height as usize {
            let src = &rgb16[y * row_px * 3..(y + 1) * row_px * 3];
            if gray {
                for (x, p) in src.chunks_exact(3).enumerate() {
                    row_buf[x * 2..x * 2 + 2].copy_from_slice(&p[0].to_be_bytes());
                }
            } else {
                for (x, &v) in src.iter().enumerate() {
                    row_buf[x * 2..x * 2 + 2].copy_from_slice(&v.to_be_bytes());
                }
            }
            sw.write_all(&row_buf).map_err(|e| e.to_string())?;
        }
        sw.finish().map_err(|e| e.to_string())?;
        w.finish().map_err(|e| e.to_string())
    })
}

/// 1-bit packed black-and-white PNG (color type 0 Grayscale, bit depth 1, MSB first, 0 = black, 1 = white).
pub fn save_png1_bw_dpi(path: &Path, width: u32, height: u32, packed_rows: &[u8], dpi: Option<(f32, f32)>) -> Result<(), String> {
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::One);
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            enc.set_pixel_dims(Some(png::PixelDimensions {
                xppu: (dx / 0.0254).round() as u32,
                yppu: (dy / 0.0254).round() as u32,
                unit: png::Unit::Meter,
            }));
        }
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        w.write_image_data(packed_rows).map_err(|e| e.to_string())?;
        w.finish().map_err(|e| e.to_string())
    })
}

/// JPEG quality for exports: high enough that text edges and paper stay clean.
pub const JPEG_QUALITY: u8 = 92;

/// 8-bit RGB JPEG from display-encoded 16-bit RGB, full colour resolution (4:4:4, no chroma
/// subsampling, so coloured text and stamps keep sharp edges), with the resolution recorded.
/// JPEG's limit is 65,535 px a side.
pub fn save_jpeg(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>, quality: u8) -> Result<(), String> {
    save_jpeg_mode(path, width, height, rgb16, dpi.map(|d| (d, d)), quality, false)
}

/// 8-bit RGB (4:4:4) or single-channel Luma JPEG with per-axis DPI and atomic staging.
pub fn save_jpeg_mode(
    path: &Path,
    width: u32,
    height: u32,
    rgb16: &[u16],
    dpi: Option<(f32, f32)>,
    quality: u8,
    gray: bool,
) -> Result<(), String> {
    use jpeg_encoder::{ColorType, Density, Encoder, SamplingFactor};
    let (w, h) = (u16::try_from(width), u16::try_from(height));
    let (Ok(w), Ok(h)) = (w, h) else { return Err(format!("{width} × {height} px is too large for JPEG (65,535 px a side)")) };
    write_atomic(path, |tmp| {
        let mut enc = Encoder::new_file(tmp, quality.clamp(1, 100)).map_err(|e| format!("{}: {e}", path.display()))?;
        enc.set_sampling_factor(SamplingFactor::R_4_4_4);
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            let xd = dx.round().clamp(1.0, 65535.0) as u16;
            let yd = dy.round().clamp(1.0, 65535.0) as u16;
            enc.set_density(Density::Inch { x: xd, y: yd });
        }
        if gray {
            let luma: Vec<u8> = rgb16.chunks_exact(3).map(|p| ((p[0] as u32 + 128) / 257) as u8).collect();
            enc.encode(&luma, w, h, ColorType::Luma).map_err(|e| format!("{}: {e}", path.display()))
        } else {
            enc.encode(&to8(rgb16), w, h, ColorType::Rgb).map_err(|e| format!("{}: {e}", path.display()))
        }
    })
}

fn to8(rgb16: &[u16]) -> Vec<u8> {
    rgb16.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect()
}

/// Checks in one allocation-free pass whether every RGB16 pixel rounds to identical 8-bit channels.
fn is_gray8_exact(rgb16: &[u16]) -> bool {
    rgb16.chunks_exact(3).all(|p| {
        let r = (p[0] as u32 + 128) / 257;
        let g = (p[1] as u32 + 128) / 257;
        let b = (p[2] as u32 + 128) / 257;
        r == g && g == b
    })
}

/// Writes one page as a PDF: the image, 8-bit RGB or gray, losslessly (Flate) compressed, filling a
/// page of its physical size at `dpi` (so an A4 image at any dpi is an A4 page).
pub fn save_pdf(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: f32) -> Result<(), String> {
    save_pdf_pages(path, &[PdfPage { width, height, rgb16, dpi, sheet: None }])
}

/// Optional sheet container for a PDF page: the page `/MediaBox` is `size_mm`, while the embedded
/// raster image `/Im0` keeps the item's own cropped pixel bounds placed at `offset_mm` from top-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfSheet {
    pub size_mm: (f32, f32),
    pub offset_mm: (f32, f32),
}

/// One page of [`save_pdf_pages`]: developed RGB16, its resolution, and optional PDF sheet frame.
pub struct PdfPage<'a> {
    pub width: u32,
    pub height: u32,
    pub rgb16: &'a [u16],
    pub dpi: f32,
    pub sheet: Option<PdfSheet>,
}

/// Sample layout of one PDF image XObject stream passed to [`PdfStreamWriter::write_page_raw_samples`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfColorSpace {
    DeviceRgb8,
    DeviceGray8,
    DeviceGray1,
}

/// Position-tracking buffered writer for streaming PDF generation.
struct CountingWriter<W: Write> {
    inner: W,
    pos: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, pos: 0 }
    }
    fn write_bytes(&mut self, b: &[u8]) -> Result<(), String> {
        self.write_all(b).map_err(|e| e.to_string())
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(data)?;
        self.pos += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Page-at-a-time streaming PDF 1.4 writer over a staged temp file.
///
/// Writes each page's image XObject, content stream and Page dictionary immediately to disk and
/// releases its buffers before the next page begins. The Pages tree, Catalog, optional Info
/// dictionary and cross-reference table are written on [`finish`], followed by `sync_all` and an
/// atomic rename into place. Dropping without `finish` removes the staging file and leaves any
/// existing file at `dest` untouched.
pub struct PdfStreamWriter {
    dest: PathBuf,
    tmp: PathBuf,
    out: Option<CountingWriter<BufWriter<File>>>,
    /// Object byte offsets indexed by `(obj_id - 1)`. Object 1 = Catalog, Object 2 = Pages.
    offsets: Vec<u64>,
    page_ids: Vec<usize>,
    finished: bool,
}

impl PdfStreamWriter {
    pub fn new(dest: &Path) -> Result<Self, String> {
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = staging_path(dest);
        let file = File::create_new(&tmp).map_err(|e| format!("{}: {e}", dest.display()))?;
        let mut out = CountingWriter::new(BufWriter::new(file));
        out.write_bytes(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")?;
        // Reserve object IDs 1 (Catalog) and 2 (Pages); their bodies are written at finish().
        Ok(Self {
            dest: dest.to_path_buf(),
            tmp,
            out: Some(out),
            offsets: vec![0, 0],
            page_ids: Vec::new(),
            finished: false,
        })
    }

    fn alloc_obj(&mut self) -> usize {
        self.offsets.push(0);
        self.offsets.len()
    }

    fn write_obj(&mut self, id: usize, body: &[u8]) -> Result<(), String> {
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[id - 1] = out.pos;
        out.write_bytes(format!("{id} 0 obj\n").as_bytes())?;
        out.write_bytes(body)?;
        out.write_bytes(b"\nendobj\n")
    }

    /// Streams one developed RGB16 page at physical size `(phys_w_mm, phys_h_mm)` (or derived from
    /// `width/dpi`, `height/dpi` when `None`), using exact lossless 8-bit gray compaction unless
    /// `force_gray` overrides it.
    pub fn write_page_rgb16(
        &mut self,
        width: u32,
        height: u32,
        rgb16: &[u16],
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        force_gray: Option<bool>,
    ) -> Result<(), String> {
        let gray = match force_gray {
            Some(g) => g,
            None => is_gray8_exact(rgb16),
        };
        let row_px = width as usize;
        let mut row_buf = vec![0u8; if gray { row_px } else { row_px * 3 }];
        let cs = if gray { PdfColorSpace::DeviceGray8 } else { PdfColorSpace::DeviceRgb8 };
        self.write_page_flate(width, height, cs, phys_mm, sheet, |z| {
            for y in 0..height as usize {
                let src = &rgb16[y * row_px * 3..(y + 1) * row_px * 3];
                if gray {
                    for (x, p) in src.chunks_exact(3).enumerate() {
                        row_buf[x] = ((p[0] as u32 + 128) / 257) as u8;
                    }
                } else {
                    for (x, &v) in src.iter().enumerate() {
                        row_buf[x] = ((v as u32 + 128) / 257) as u8;
                    }
                }
                z.write_all(&row_buf)?;
            }
            Ok(())
        })
    }

    /// Streams one pre-encoded (raw uncompressed rows) image into the PDF with Flate compression.
    pub fn write_page_raw_samples(
        &mut self,
        width: u32,
        height: u32,
        raw_samples: &[u8],
        cs: PdfColorSpace,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
    ) -> Result<(), String> {
        self.write_page_flate(width, height, cs, phys_mm, sheet, |z| z.write_all(raw_samples))
    }

    /// The indirect length object lets us compress directly to the file, with
    /// no page-sized compressed buffer or seeking back to patch the dictionary.
    fn write_page_flate(
        &mut self,
        width: u32,
        height: u32,
        cs: PdfColorSpace,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        samples: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<(), String> {
        let page_id = self.alloc_obj();
        let img_id = self.alloc_obj();
        let content_id = self.alloc_obj();
        self.page_ids.push(page_id);

        let (space, bpc) = match cs {
            PdfColorSpace::DeviceRgb8 => ("DeviceRGB", 8),
            PdfColorSpace::DeviceGray8 => ("DeviceGray", 8),
            PdfColorSpace::DeviceGray1 => ("DeviceGray", 1),
        };
        let (iw, ih) = (phys_mm.0 / 25.4 * 72.0, phys_mm.1 / 25.4 * 72.0);
        let (mw, mh, dx, dy) = match sheet {
            Some(s) => {
                let mw = s.size_mm.0 / 25.4 * 72.0;
                let mh = s.size_mm.1 / 25.4 * 72.0;
                let dx = s.offset_mm.0 / 25.4 * 72.0;
                // PDF coordinates start at bottom-left.
                let dy = mh - (s.offset_mm.1 / 25.4 * 72.0) - ih;
                (mw, mh, dx, dy)
            }
            None => (iw, ih, 0.0, 0.0),
        };
        let content = format!("q {iw:.3} 0 0 {ih:.3} {dx:.3} {dy:.3} cm /Im0 Do Q\n");
        self.write_obj(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {mw:.3} {mh:.3}] /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .as_bytes(),
        )?;

        let length_id = self.alloc_obj();
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[img_id - 1] = out.pos;
        out.write_bytes(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{space} /BitsPerComponent {bpc} /Filter /FlateDecode /Length {length_id} 0 R >>\nstream\n"
            ).as_bytes(),
        )?;
        let start = out.pos;
        let mut z = flate2::write::ZlibEncoder::new(&mut *out, flate2::Compression::default());
        samples(&mut z).map_err(|e| e.to_string())?;
        z.finish().map_err(|e| e.to_string())?;
        let length = out.pos - start;
        out.write_bytes(b"\nendstream\nendobj\n")?;
        self.write_obj(length_id, length.to_string().as_bytes())?;
        self.write_obj(
            content_id,
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes(),
        )
    }

    /// Finalizes the PDF, writes Catalog, Pages, optional Info, xref and trailer, syncs to disk,
    /// and atomically publishes the completed PDF at `dest`.
    pub fn finish(mut self, info: &[(&str, &str)]) -> Result<(), String> {
        if self.page_ids.is_empty() {
            return Err("no pages".into());
        }
        let kids: Vec<String> = self.page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        self.write_obj(1, b"<< /Type /Catalog /Pages 2 0 R >>")?;
        self.write_obj(2, format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), self.page_ids.len()).as_bytes())?;

        let fields: Vec<String> = info
            .iter()
            .filter(|(k, v)| ["Title", "Author", "Subject", "Keywords"].contains(k) && !v.trim().is_empty())
            .map(|(k, v)| {
                let hex: String = [0xfeffu16].into_iter().chain(v.encode_utf16()).map(|u| format!("{u:04X}")).collect();
                format!("/{k} <{hex}>")
            })
            .collect();
        let info_ref = if fields.is_empty() {
            String::new()
        } else {
            let info_id = self.alloc_obj();
            self.write_obj(info_id, format!("<< {} >>", fields.join(" ")).as_bytes())?;
            format!(" /Info {info_id} 0 R")
        };

        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        let xref = out.pos;
        out.write_bytes(format!("xref\n0 {}\n0000000000 65535 f \n", self.offsets.len() + 1).as_bytes())?;
        for o in &self.offsets {
            out.write_bytes(format!("{o:010} 00000 n \n").as_bytes())?;
        }
        out.write_bytes(format!("trailer\n<< /Size {} /Root 1 0 R{info_ref} >>\nstartxref\n{xref}\n%%EOF\n", self.offsets.len() + 1).as_bytes())?;
        let writer = self.out.take().unwrap().inner;
        let file = writer.into_inner().map_err(|e| format!("{}: {}", self.dest.display(), e.error()))?;
        file.sync_all().map_err(|e| format!("{}: sync failed: {e}", self.dest.display()))?;
        drop(file);
        std::fs::rename(&self.tmp, &self.dest).map_err(|e| format!("{}: {e}", self.dest.display()))?;
        self.finished = true;
        Ok(())
    }

    /// Convenience helper for checking a cancellation flag between pages.
    pub fn check_cancel(&self, cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::Relaxed) {
            Err("Export cancelled.".into())
        } else {
            Ok(())
        }
    }
}

impl Drop for PdfStreamWriter {
    fn drop(&mut self) {
        if !self.finished {
            drop(self.out.take());
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// A PDF with one image per page, each page exactly its image's physical size (pixels at its
/// dpi), 8-bit RGB or gray, losslessly compressed (Flate). Nothing else: no metadata, no dates, no app
/// name.
pub fn save_pdf_pages(path: &Path, pages: &[PdfPage<'_>]) -> Result<(), String> {
    save_pdf_pages_with_info(path, pages, &[])
}

/// [`save_pdf_pages`] with document info the user chose to keep (`("Title", "…")`, `("Author",
/// "…")`…), written as UTF-16 text strings; keys other than Title, Author, Subject and Keywords
/// are ignored.
pub fn save_pdf_pages_with_info(path: &Path, pages: &[PdfPage<'_>], info: &[(&str, &str)]) -> Result<(), String> {
    if pages.is_empty() {
        return Err("no pages".into());
    }
    let mut writer = PdfStreamWriter::new(path)?;
    for p in pages {
        let phys_mm = (p.width as f32 / p.dpi * 25.4, p.height as f32 / p.dpi * 25.4);
        writer.write_page_rgb16(p.width, p.height, p.rgb16, phys_mm, p.sheet, None)?;
    }
    writer.finish(info)
}

#[cfg(test)]
mod master_tests {
    use super::*;
    use crate::{SourceColorModel, load_tiff_with_meta};

    #[test]
    fn packed_gray_restarts_at_each_odd_width_row() {
        use tiff::{encoder::TiffEncoder, tags::Tag};
        for bits in [1u16, 2, 4] {
            let path = std::env::temp_dir().join(format!("shinscan-packed-{}-{bits}.tif", std::process::id()));
            let max = (1 << bits) - 1;
            let mut raw = Vec::new();
            let mut expected = Vec::new();
            for y in 0..3 {
                let mut row = vec![0u8; (13 * bits as usize).div_ceil(8)];
                for x in 0..13 {
                    let sample = ((x + y) as u16) & max;
                    let bit = x * bits as usize;
                    row[bit / 8] |= (sample as u8) << (8 - bits as usize - bit % 8);
                    expected.push(sample * (u16::MAX / max));
                }
                raw.extend(row);
            }
            {
                let mut enc = TiffEncoder::new(File::create(&path).unwrap()).unwrap();
                let mut dir = enc.image_directory().unwrap();
                dir.write_tag(Tag::ImageWidth, 13u32).unwrap();
                dir.write_tag(Tag::ImageLength, 3u32).unwrap();
                dir.write_tag(Tag::BitsPerSample, bits).unwrap();
                dir.write_tag(Tag::PhotometricInterpretation, 1u16).unwrap();
                dir.write_tag(Tag::RowsPerStrip, 3u32).unwrap();
                let offset = dir.write_data(raw.as_slice()).unwrap() as u32;
                dir.write_tag(Tag::StripOffsets, offset).unwrap();
                dir.write_tag(Tag::StripByteCounts, raw.len() as u32).unwrap();
                dir.finish().unwrap();
            }
            let (img, facts) = load_tiff_with_meta(&path).unwrap();
            assert_eq!(facts.bits_per_sample, bits as u8);
            assert_eq!(facts.color_model, if bits == 1 { SourceColorModel::BlackWhite } else { SourceColorModel::Gray });
            assert_eq!(img.size(), (13, 3));
            for (p, value) in img.data.chunks_exact(4).zip(expected) {
                assert_eq!(p, [value, value, value, u16::MAX]);
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn deflated_export_compacts_paper_and_preserves_a_faint_mark() {
        let path = std::env::temp_dir().join(format!("shinscan-exports-{}.tif", std::process::id()));
        let mut pixels = vec![65535u16; 127 * 129 * 3];
        let last = pixels.len() - 3;
        for gray in [false, true] {
            let mark = if gray { [65100; 3] } else { [65100, 64000, 32001] };
            pixels[last..].copy_from_slice(&mark);
            for depth in [8, 16] {
                let dpi = Some((300., 600.));
                if depth == 8 {
                    save_tiff8_from_rgb16(&path, 127, 129, &pixels, dpi, gray).unwrap();
                } else {
                    save_tiff16_axes_dpi(&path, 127, 129, &pixels, dpi, true, gray).unwrap();
                }
                assert!(path.metadata().unwrap().len() < 2048);
                let (img, facts) = load_tiff_with_meta(&path).unwrap();
                assert_eq!((facts.dpi_x, facts.dpi_y), dpi.unwrap());
                assert_eq!(facts.bits_per_sample, depth);
                assert_eq!(facts.color_model, if gray { SourceColorModel::Gray } else { SourceColorModel::Rgb });
                let expected = if depth == 8 { mark.map(|x| (((x as u32 + 128) / 257) * 257) as u16) } else { mark };
                let (paper, end) = img.data.split_last_chunk::<4>().unwrap();
                assert!(paper.iter().all(|v| *v == u16::MAX));
                assert_eq!(&end[..3], &expected);
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn verify_checks_every_strip_channel_depth_and_axis() {
        for (ext, bits) in [("png", 8), ("png", 16), ("tif", 16)] {
            for gray in [false, true] {
                let path = std::env::temp_dir().join(format!("shinscan-verify-{}.{ext}", std::process::id()));
                let mut img = Image16 { width: 23, height: 131, data: vec![65535; 23 * 131 * 4], srgb: true };
                let n = img.data.len();
                img.data[n-4..n-1].fill(if bits == 8 { 257 } else { 231 });
                if !gray { img.data[n-2] = 514; }
                let dpi = (600., 300.);
                let (fmt, _) = save_original_rgba16(&path, &img, bits, Some(dpi), gray).unwrap();
                verify_master(&path, &img, fmt, dpi).unwrap();
                assert!(verify_master(&path, &img, fmt, (600., 600.)).is_err());
                if ext == "tif" {
                    assert_eq!(load_tiff_with_meta(&path).unwrap().0.data, img.data);
                    assert!(verify_master(&path, &img, if gray { MasterFormat::Tiff16Rgb } else { MasterFormat::Tiff16Gray }, dpi).is_err());
                } else {
                    let wrong = if bits == 8 { MasterFormat::Png16Rgb } else { MasterFormat::Png8Rgb };
                    assert!(verify_master(&path, &img, wrong, dpi).is_err());
                }
                img.data[n-2] += 1;
                assert!(verify_master(&path, &img, fmt, dpi).is_err());
                std::fs::remove_file(path).unwrap();
            }
        }
    }
}
