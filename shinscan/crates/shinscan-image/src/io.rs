//! Writing output files: atomic staging, row-streamed PNG/TIFF, and page-at-a-time streaming PDF.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;

use crate::jpeg::Jpeg;
use crate::pack::{Packer, PngBlocks, Shape};
use crate::{Image16, NativeImage, NativePixelLayout};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Computes the IEEE CRC-32 checksum of a byte slice.
pub fn crc32_bytes(data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    crc.sum()
}

/// Fast zlib compression (`Compression::fast()`, level 1) for bounded scratch/tile caches.
pub fn zlib_compress_fast(data: &[u8]) -> Result<Vec<u8>, String> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(data).map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())
}

/// Decompresses a zlib stream into a newly allocated byte vector.
pub fn zlib_decompress(data: &[u8], capacity_hint: usize) -> Result<Vec<u8>, String> {
    use flate2::read::ZlibDecoder;
    use std::io::Read;
    let mut dec = ZlibDecoder::new(data);
    let mut out = Vec::with_capacity(capacity_hint);
    dec.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Applies TIFF horizontal differencing (`Tag::Predictor = 2`) in native endianness to a strip
/// of 8-bit or 16-bit samples (`row_px * ch` samples per row).
fn tiff_horiz_diff(raw: &[u8], row_px: usize, ch: usize, sixteen_bit: bool, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(raw.len());
    if sixteen_bit {
        let row_bytes = row_px * ch * 2;
        for row in raw.chunks_exact(row_bytes) {
            let mut prev = [0u16; 4];
            for px in row.chunks_exact(ch * 2) {
                for c in 0..ch {
                    let v = u16::from_ne_bytes([px[c * 2], px[c * 2 + 1]]);
                    let d = v.wrapping_sub(prev[c]);
                    prev[c] = v;
                    out.extend_from_slice(&d.to_ne_bytes());
                }
            }
        }
    } else {
        let row_bytes = row_px * ch;
        for row in raw.chunks_exact(row_bytes) {
            let mut prev = [0u8; 4];
            for px in row.chunks_exact(ch) {
                for c in 0..ch {
                    let v = px[c];
                    out.push(v.wrapping_sub(prev[c]));
                    prev[c] = v;
                }
            }
        }
    }
}

/// Raw bytes of TIFF strips held back to be packed side by side.
const STRIP_BATCH: usize = 48 << 20;

/// Packs one TIFF strip. `diff` is scratch space.
fn deflate_strip(raw: &[u8], row_px: usize, ch: usize, sixteen_bit: bool, predictor2: bool, diff: &mut Vec<u8>) -> std::io::Result<Vec<u8>> {
    let payload = if predictor2 {
        tiff_horiz_diff(raw, row_px, ch, sixteen_bit, diff);
        diff.as_slice()
    } else {
        raw
    };
    let mut z = flate2::write::ZlibEncoder::new(Vec::with_capacity(raw.len() / 2), flate2::Compression::default());
    z.write_all(payload)?;
    z.finish()
}

/// Samples a single strip to decide whether TIFF `Tag::Predictor = 2` (horizontal differencing)
/// beats `Predictor = 1` (none) by at least 3% under Deflate. Defaults to `false` (Predictor 1)
/// on inconclusive or noisy/sparse inputs so documents never expand.
fn should_use_tiff_predictor2(raw: &[u8], row_px: usize, ch: usize, sixteen_bit: bool) -> bool {
    if raw.len() < 1024 || row_px < 16 {
        return false;
    }
    let mut diff_buf = Vec::new();
    tiff_horiz_diff(raw, row_px, ch, sixteen_bit, &mut diff_buf);
    let mut z1 = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    if z1.write_all(raw).is_err() {
        return false;
    }
    let Ok(c1) = z1.finish() else { return false };
    let mut z2 = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    if z2.write_all(&diff_buf).is_err() {
        return false;
    }
    let Ok(c2) = z2.finish() else { return false };
    c2.len() * 100 < c1.len() * 97
}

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

/// Inspects a [`crate::NativeImage`] without allocating to determine whether it can be stored
/// losslessly as 8-bit PNG and whether a single gray channel is exact.
pub fn inspect_master_native(native: &crate::NativeImage, bits: u8, native_gray: bool) -> (bool, bool) {
    use crate::NativePixelLayout::*;
    let size = native.layout.bytes_per_pixel();
    let every = |ok: fn(&[u8]) -> bool| native.bytes.par_chunks(size << 14).all(|part| part.chunks_exact(size).all(ok));
    fn at(px: &[u8], c: usize) -> u16 {
        u16::from_ne_bytes([px[c * 2], px[c * 2 + 1]])
    }
    let eight_exact = bits <= 8
        && match native.layout {
            Gray8 | Rgb8 => true,
            Gray16 => every(|p| at(p, 0) % 257 == 0),
            Rgb16 | Rgba16 => every(|p| at(p, 0) % 257 == 0 && at(p, 1) % 257 == 0 && at(p, 2) % 257 == 0),
        };
    let single_channel = match native.layout {
        Gray8 | Gray16 => true,
        _ if !native_gray && !eight_exact => false,
        Rgb8 => every(|p| p[0] == p[1] && p[1] == p[2]),
        Rgb16 | Rgba16 => every(|p| at(p, 0) == at(p, 1) && at(p, 1) == at(p, 2)),
    };
    (eight_exact, single_channel)
}

/// Streams an immutable lossless master directly from [`crate::NativeImage`] without expanding
/// to RGBA16. Uses atomic staging and returns `(MasterFormat, file_bytes)`.
pub fn save_original_native(
    path: &Path,
    native: &crate::NativeImage,
    bits: u8,
    dpi: Option<(f32, f32)>,
    native_gray: bool,
) -> Result<(MasterFormat, u64), String> {
    let format = master_format(path, native, bits, native_gray);
    write_atomic(path, |tmp| write_master(tmp, native, format, dpi))?;
    let bytes = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    Ok((format, bytes))
}

/// Writes a master to `path`, a staging file that the caller publishes or removes, and reads it
/// back to compare every sample, size, depth and resolution with `native`. The file is also on
/// disk when this returns, not just in the write cache. Returns its format, size and CRC-32.
pub fn save_original_verified(
    path: &Path,
    native: &NativeImage,
    bits: u8,
    dpi: (f32, f32),
    native_gray: bool,
) -> Result<(MasterFormat, u64, u32), String> {
    let format = master_format(path, native, bits, native_gray);
    write_master(path, native, format, Some(dpi))?;
    let file = std::fs::OpenOptions::new().write(true).open(path).map_err(|e| format!("sync open failed: {e}"))?;
    // The drive is the slow part of either, so they run side by side; both must succeed.
    let (synced, checked) = rayon::join(|| file.sync_all(), || check_master(path, native, format, dpi));
    synced.map_err(|e| format!("sync failed: {e}"))?;
    let bytes = file.metadata().map_err(|e| e.to_string())?.len();
    Ok((format, bytes, checked?))
}

fn master_format(path: &Path, native: &NativeImage, bits: u8, native_gray: bool) -> MasterFormat {
    let (eight_exact, single_channel) = inspect_master_native(native, bits, native_gray);
    let want_tiff = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    match (want_tiff, eight_exact, single_channel) {
        (true, _, true) => MasterFormat::Tiff16Gray,
        (true, _, false) => MasterFormat::Tiff16Rgb,
        (false, true, true) => MasterFormat::Png8Gray,
        (false, true, false) => MasterFormat::Png8Rgb,
        (false, false, true) => MasterFormat::Png16Gray,
        (false, false, false) => MasterFormat::Png16Rgb,
    }
}

fn write_master(path: &Path, native: &NativeImage, format: MasterFormat, dpi: Option<(f32, f32)>) -> Result<(), String> {
    use MasterFormat::*;
    let (gray, bits) = match format {
        Png8Gray => (true, 8),
        Png8Rgb => (false, 8),
        Png16Gray => (true, 16),
        Png16Rgb => (false, 16),
        Tiff16Gray | Tiff16Rgb => {
            return write_tiff_native(path, native, dpi, true, format == Tiff16Gray).map_err(|e| e.to_string());
        }
    };
    let write = || -> std::io::Result<()> {
        let mut png = Packer::png(File::create(path)?, native.size(), bits, gray, dpi, true)?;
        if native.layout == eight_bit_layout(gray) && bits == 8 {
            png.rows(&native.bytes)?;
        } else {
            png.rows_with(native.height as usize, |y, row| native_png_row(native, y, bits, gray, row))?;
        }
        png.finish()?;
        Ok(())
    };
    write().map_err(|e| format!("{}: {e}", path.display()))
}

fn eight_bit_layout(gray: bool) -> NativePixelLayout {
    if gray { NativePixelLayout::Gray8 } else { NativePixelLayout::Rgb8 }
}

/// Row `y` as a PNG stores it: one or three samples a pixel, 16-bit ones big-endian.
fn native_png_row(native: &NativeImage, y: usize, bits: u8, gray: bool, row: &mut [u8]) {
    let channels = if gray { 1 } else { 3 };
    if bits == 8 {
        for (x, px) in row.chunks_exact_mut(channels).enumerate() {
            let p = native.pixel_rgba16(x, y);
            for (d, v) in px.iter_mut().zip(p) {
                *d = (v / 257) as u8;
            }
        }
    } else {
        for (x, px) in row.chunks_exact_mut(channels * 2).enumerate() {
            let p = native.pixel_rgba16(x, y);
            for (d, v) in px.chunks_exact_mut(2).zip(p) {
                d.copy_from_slice(&v.to_be_bytes());
            }
        }
    }
}

/// Whether PNG `rows`, from row `y0` on, hold exactly the colors of `native`.
fn png_rows_match(native: &NativeImage, y0: usize, bits: u8, gray: bool, rows: &[u8]) -> bool {
    let w = native.width as usize;
    let sample = bits as usize / 8;
    let stride = w * sample * if gray { 1 } else { 3 };
    if bits == 8 && native.layout == eight_bit_layout(gray) {
        return native.bytes.get(y0 * stride..y0 * stride + rows.len()) == Some(rows);
    }
    rows.chunks_exact(stride).enumerate().all(|(dy, row)| {
        row.chunks_exact(stride / w).enumerate().all(|(x, saved)| {
            let px = native.pixel_rgba16(x, y0 + dy);
            (0..3).all(|c| {
                let k = if gray { 0 } else { c };
                px[c] == if bits == 8 { saved[k] as u16 * 257 } else { u16::from_be_bytes([saved[k * 2], saved[k * 2 + 1]]) }
            })
        })
    })
}

fn write_tiff_native(
    path: &Path,
    native: &crate::NativeImage,
    dpi: Option<(f32, f32)>,
    deflate: bool,
    gray: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use tiff::encoder::{Rational, TiffEncoder};
    use tiff::tags::Tag;
    let (w, h) = (native.width, native.height);
    if w == 0 || h == 0 {
        return Err("invalid TIFF dimensions".into());
    }
    let channels = if gray { 1 } else { 3 };
    let rows = (4 * 1024 * 1024 / (w as usize * channels * 2)).clamp(1, 64).min(h as usize);
    let mut file = BufWriter::new(File::create(path)?);
    let mut enc = TiffEncoder::new(&mut file)?;
    let mut dir = enc.image_directory()?;
    dir.write_tag(Tag::ImageWidth, w)?;
    dir.write_tag(Tag::ImageLength, h)?;
    dir.write_tag(Tag::BitsPerSample, &[16u16; 3][..channels])?;
    dir.write_tag(Tag::SamplesPerPixel, channels as u16)?;
    dir.write_tag(Tag::PhotometricInterpretation, if gray { 1u16 } else { 2u16 })?;
    dir.write_tag(Tag::Compression, if deflate { 8u16 } else { 1u16 })?;
    // Sample a representative middle strip to decide Predictor 1 (None) vs 2 (Horizontal diff).
    let use_pred2 = if deflate {
        let mid_y0 = ((h as usize) / 2).min((h as usize).saturating_sub(rows));
        let mid_y1 = (mid_y0 + rows).min(h as usize);
        let mut mid_buf = Vec::new();
        let mid_raw: &[u8] = if gray && native.layout == crate::NativePixelLayout::Gray16 {
            &native.bytes[mid_y0 * w as usize * 2..mid_y1 * w as usize * 2]
        } else if !gray && native.layout == crate::NativePixelLayout::Rgb16 {
            &native.bytes[mid_y0 * w as usize * 6..mid_y1 * w as usize * 6]
        } else {
            mid_buf.reserve((mid_y1 - mid_y0) * w as usize * channels * 2);
            for y in mid_y0..mid_y1 {
                for x in 0..w as usize {
                    let p = native.pixel_rgba16(x, y);
                    for c in 0..channels {
                        mid_buf.extend_from_slice(&p[c].to_ne_bytes());
                    }
                }
            }
            &mid_buf
        };
        should_use_tiff_predictor2(mid_raw, w as usize, channels, true)
    } else {
        false
    };
    if use_pred2 {
        dir.write_tag(Tag::Predictor, 2u16)?;
    }
    dir.write_tag(Tag::RowsPerStrip, rows as u32)?;
    if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
        dir.write_tag(Tag::ResolutionUnit, 2u16)?;
        dir.write_tag(Tag::XResolution, Rational { n: (dx * 100.0).round() as u32, d: 100 })?;
        dir.write_tag(Tag::YResolution, Rational { n: (dy * 100.0).round() as u32, d: 100 })?;
    }
    let mut offsets = Vec::new();
    let mut sizes = Vec::new();
    let row_px = w as usize;
    let same_layout = native.layout == if gray { NativePixelLayout::Gray16 } else { NativePixelLayout::Rgb16 };
    let starts: Vec<usize> = (0..h as usize).step_by(rows).collect();
    let batch = (STRIP_BATCH / (rows * row_px * channels * 2)).clamp(1, rayon::current_num_threads() * 2);
    for part in starts.chunks(batch) {
        let packed = part
            .par_iter()
            .map_init(
                || (Vec::new(), Vec::new()),
                |(samples, diff), &y0| {
                    let y1 = (y0 + rows).min(h as usize);
                    let raw: &[u8] = if same_layout {
                        &native.bytes[y0 * row_px * channels * 2..y1 * row_px * channels * 2]
                    } else {
                        samples.clear();
                        for y in y0..y1 {
                            for x in 0..row_px {
                                let p = native.pixel_rgba16(x, y);
                                samples.extend_from_slice(bytemuck::cast_slice(&p[..channels]));
                            }
                        }
                        samples
                    };
                    if deflate { deflate_strip(raw, row_px, channels, true, use_pred2, diff) } else { Ok(raw.to_vec()) }
                },
            )
            .collect::<std::io::Result<Vec<_>>>()?;
        for bytes in packed {
            offsets.push(u32::try_from(dir.write_data(bytes.as_slice())?)?);
            sizes.push(u32::try_from(bytes.len())?);
        }
    }
    dir.write_tag(Tag::StripOffsets, offsets.as_slice())?;
    dir.write_tag(Tag::StripByteCounts, sizes.as_slice())?;
    dir.finish()?;
    file.flush()?;
    Ok(())
}

/// Verifies every stored sample of a staged master against a [`crate::NativeImage`] without
/// expanding the image to RGBA16.
pub fn verify_master_native(
    path: &Path,
    native: &crate::NativeImage,
    format: MasterFormat,
    dpi: (f32, f32),
) -> Result<(), String> {
    check_master(path, native, format, dpi).map(|_| ())
}

/// [`verify_master_native`] that also returns the CRC-32 of the file it read.
fn check_master(path: &Path, native: &NativeImage, format: MasterFormat, dpi: (f32, f32)) -> Result<u32, String> {
    use MasterFormat::*;
    let gray = matches!(format, Tiff16Gray | Png8Gray | Png16Gray);
    let channels = if gray { 1 } else { 3 };
    let mismatch = "original samples differ from capture";
    if native.width == 0 || native.height == 0 {
        return Err("invalid capture dimensions".into());
    }
    if matches!(format, Tiff16Gray | Tiff16Rgb) {
        let same_layout = native.layout == if gray { NativePixelLayout::Gray16 } else { NativePixelLayout::Rgb16 };
        let accept = |size, count| {
            if size != native.size() || channels != count {
                return Err("original TIFF dimensions or channel count differ".into());
            }
            Ok(())
        };
        let compare = |x: u32, y: u32, samples: &[u16]| {
            let at = y as usize * native.width as usize + x as usize;
            let same = if same_layout {
                let saved: &[u8] = bytemuck::cast_slice(samples);
                native.bytes.get(at * channels * 2..at * channels * 2 + saved.len()) == Some(saved)
            } else {
                samples.chunks_exact(channels).enumerate().all(|(dx, saved)| {
                    let px = native.pixel_rgba16(x as usize + dx, y as usize);
                    if gray { px[..3] == [saved[0]; 3] } else { px[..3] == *saved }
                })
            };
            if same { Ok(()) } else { Err(mismatch.to_string()) }
        };
        let (facts, crc) = rayon::join(|| crate::tiff_rows::visit(path, accept, compare), || crc32_file(path));
        let facts = facts?;
        if facts.bits_per_sample != 16
            || facts.dpi_provenance != crate::DpiProvenance::Header
            || (facts.dpi_x - dpi.0).abs() > 0.01
            || (facts.dpi_y - dpi.1).abs() > 0.01
        {
            return Err("original TIFF depth or resolution differs".into());
        }
        return crc;
    } else {
        let eight = matches!(format, Png8Gray | Png8Rgb);
        let file = std::io::BufReader::new(File::open(path).map_err(|e| e.to_string())?);
        let mut reader = png::Decoder::new(file).read_info().map_err(|e| e.to_string())?;
        let info = reader.info();
        let depth = if eight { png::BitDepth::Eight } else { png::BitDepth::Sixteen };
        let color = if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb };
        if (info.width, info.height) != native.size()
            || info.interlaced
            || info.bit_depth != depth
            || info.color_type != color
            || !info.pixel_dims.is_some_and(|p| {
                p.unit == png::Unit::Meter
                    && p.xppu == (dpi.0 / 0.0254).round() as u32
                    && p.yppu == (dpi.1 / 0.0254).round() as u32
            })
        {
            return Err("original PNG layout or resolution differs".into());
        }
        let bits = if eight { 8 } else { 16 };
        let stride = native.width as usize * channels * if eight { 1 } else { 2 };
        if let Some(blocks) = PngBlocks::find(path).map_err(|e| e.to_string())? {
            let height = native.height as usize;
            let shape = Shape::new(native.width, channels, bits);
            return blocks.read(path, height, shape, vec![(); height.div_ceil(blocks.rows)], |(), i, rows| {
                if png_rows_match(native, i * blocks.rows, bits, gray, rows) { Ok(()) } else { Err(mismatch.into()) }
            });
        }
        for y in 0..native.height as usize {
            let row = reader.next_row().map_err(|e| e.to_string())?.ok_or("missing PNG row")?;
            if row.data().len() != stride {
                return Err("invalid PNG row length".into());
            }
            if !png_rows_match(native, y, bits, gray, row.data()) {
                return Err(mismatch.into());
            }
        }
        reader.finish().map_err(|e| e.to_string())?;
    }
    crc32_file(path)
}

/// Reloads a verified PNG or TIFF backing file directly into a compact [`crate::NativeImage`]
/// without allocating a full RGBA16 intermediate. Checks file presence, optional CRC32, and
/// exact dimensions.
pub fn load_master_native(
    path: &Path,
    expected_size: (u32, u32),
    expected_crc32: Option<u32>,
    srgb: bool,
) -> Result<(crate::NativeImage, crate::SourceFacts), String> {
    if !path.is_file() {
        return Err(format!("Backing file missing or moved: {}", path.display()));
    }
    // A file packed by ShinScan is checked and unpacked in one go. Anything wrong with it is left
    // for the checks below to name.
    if let Some(done) = load_blocks(path, Some(expected_size), expected_crc32, srgb) {
        return Ok(done);
    }
    if let Some(want_crc) = expected_crc32 {
        let actual = crc32_file(path)?;
        if actual != want_crc {
            return Err(format!(
                "Backing file integrity check failed for {} (CRC32 {:08x} != {:08x})",
                path.display(),
                actual,
                want_crc
            ));
        }
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "tif" || ext == "tiff" {
        tiff_native(path, srgb, |(w, h)| {
            if (w, h) != expected_size {
                return Err(format!(
                    "Backing TIFF dimensions {w}×{h} differ from expected {}×{}",
                    expected_size.0, expected_size.1
                ));
            }
            Ok(())
        })
    } else if ext == "png" {
        let file = std::io::BufReader::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut dec = png::Decoder::new(file);
        dec.set_transformations(png::Transformations::EXPAND);
        let mut reader = dec.read_info().map_err(|e| format!("{}: {e}", path.display()))?;
        let info = reader.info();
        let (w, h) = (info.width, info.height);
        if (w, h) != expected_size {
            return Err(format!(
                "Backing PNG dimensions {w}×{h} differ from expected {}×{}",
                expected_size.0, expected_size.1
            ));
        }
        let dims = info.pixel_dims;
        let (out_color, out_depth) = reader.output_color_type();
        let (layout, src_bits, color_model) = match (out_color, out_depth) {
            (png::ColorType::Grayscale, png::BitDepth::Eight) => (crate::NativePixelLayout::Gray8, 8, crate::SourceColorModel::Gray),
            (png::ColorType::Grayscale, png::BitDepth::Sixteen) => (crate::NativePixelLayout::Gray16, 16, crate::SourceColorModel::Gray),
            (png::ColorType::Rgb, png::BitDepth::Eight) => (crate::NativePixelLayout::Rgb8, 8, crate::SourceColorModel::Rgb),
            (png::ColorType::Rgb, png::BitDepth::Sixteen) => (crate::NativePixelLayout::Rgb16, 16, crate::SourceColorModel::Rgb),
            (png::ColorType::Rgba | png::ColorType::GrayscaleAlpha, _) => {
                // Fallback for alpha-bearing PNGs via checked frame decode into Rgb8/Rgba16.
                let mut frame = vec![0u8; reader.output_buffer_size().ok_or("PNG too large")?];
                let finfo = reader.next_frame(&mut frame).map_err(|e| e.to_string())?;
                let ch = finfo.color_type.samples();
                let img = if finfo.bit_depth == png::BitDepth::Sixteen {
                    let s: Vec<u16> = frame[..finfo.buffer_size()].chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
                    Image16::from_samples(w, h, ch, crate::Samples::U16(&s))?
                } else {
                    Image16::from_samples(w, h, ch, crate::Samples::U8(&frame[..finfo.buffer_size()]))?
                };
                let bits = if finfo.bit_depth == png::BitDepth::Sixteen { 16 } else { 8 };
                let facts = png_facts(dims, bits, if ch <= 2 { crate::SourceColorModel::Gray } else { crate::SourceColorModel::Rgb });
                return Ok((crate::NativeImage::from_rgba16_with_facts(&img, &facts), facts));
            }
            _ => return Err(format!("Unsupported backing PNG color/depth: {out_color:?} {out_depth:?}")),
        };
        let total = crate::checked_byte_len(w, h, layout)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(total).map_err(|e| e.to_string())?;
        if info.interlaced {
            let mut frame = vec![0u8; reader.output_buffer_size().ok_or("PNG too large")?];
            let finfo = reader.next_frame(&mut frame).map_err(|e| e.to_string())?;
            bytes.extend_from_slice(&frame[..finfo.buffer_size()]);
            if src_bits == 16 {
                for pair in bytes.chunks_exact_mut(2) {
                    let v = u16::from_be_bytes([pair[0], pair[1]]);
                    pair.copy_from_slice(&v.to_ne_bytes());
                }
            }
        } else {
            let stride = w as usize * layout.bytes_per_pixel();
            for _ in 0..h {
                let row = reader.next_row().map_err(|e| e.to_string())?.ok_or("truncated PNG row")?;
                let data = row.data();
                if data.len() != stride {
                    return Err("unexpected PNG row stride".into());
                }
                if src_bits == 16 {
                    for pair in data.chunks_exact(2) {
                        let v = u16::from_be_bytes([pair[0], pair[1]]);
                        bytes.extend_from_slice(&v.to_ne_bytes());
                    }
                } else {
                    bytes.extend_from_slice(data);
                }
            }
            reader.finish().map_err(|e| e.to_string())?;
        }
        Ok((crate::NativeImage::from_raw(w, h, layout, srgb, bytes)?, png_facts(dims, src_bits, color_model)))
    } else {
        Err(format!("Unsupported master reload format for {}", path.display()))
    }
}

/// Loads a PNG packed in blocks on all cores. `None` if it isn't one, or anything about it is off.
fn load_blocks(path: &Path, expected: Option<(u32, u32)>, crc32: Option<u32>, srgb: bool) -> Option<(NativeImage, crate::SourceFacts)> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return None;
    }
    let blocks = PngBlocks::find(path).ok()??;
    let reader = png::Decoder::new(std::io::BufReader::new(File::open(path).ok()?)).read_info().ok()?;
    let info = reader.info();
    let layout = match (info.color_type, info.bit_depth) {
        (png::ColorType::Grayscale, png::BitDepth::Eight) => NativePixelLayout::Gray8,
        (png::ColorType::Grayscale, png::BitDepth::Sixteen) => NativePixelLayout::Gray16,
        (png::ColorType::Rgb, png::BitDepth::Eight) => NativePixelLayout::Rgb8,
        (png::ColorType::Rgb, png::BitDepth::Sixteen) => NativePixelLayout::Rgb16,
        _ => return None,
    };
    let size = (info.width, info.height);
    if expected.is_some_and(|e| e != size) || info.interlaced || info.trns.is_some() {
        return None;
    }
    let facts = png_facts(info.pixel_dims, layout.bits_per_sample(), layout.color_model());
    let shape = Shape::new(size.0, layout.channels(), layout.bits_per_sample());
    let mut bytes = Vec::new();
    let len = crate::checked_byte_len(size.0, size.1, layout).ok()?;
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    let sinks: Vec<&mut [u8]> = bytes.chunks_mut(blocks.rows * shape.stride).collect();
    let crc = blocks
        .read(path, size.1 as usize, shape, sinks, |dst, _, rows| {
            if layout.bits_per_sample() == 16 {
                for (d, s) in dst.chunks_exact_mut(2).zip(rows.chunks_exact(2)) {
                    d.copy_from_slice(&u16::from_be_bytes([s[0], s[1]]).to_ne_bytes());
                }
            } else {
                dst.copy_from_slice(rows);
            }
            Ok(())
        })
        .ok()?;
    if crc32.is_some_and(|want| want != crc) {
        return None;
    }
    Some((NativeImage::from_raw(size.0, size.1, layout, srgb, bytes).ok()?, facts))
}

/// Opens an original that ShinScan packed itself, on all cores. `None` for any other file.
pub fn load_packed(path: &Path) -> Option<(NativeImage, crate::SourceFacts)> {
    load_blocks(path, None, None, true)
}

/// Returns the number of pages (IFDs) inside a single- or multi-page TIFF file.
pub fn tiff_page_count(path: &Path) -> Result<usize, String> {
    crate::tiff_rows::page_count(path)
}

/// Opens the first IFD of a TIFF without ever holding it as RGBA16.
pub fn load_tiff_native(path: &Path) -> Result<(NativeImage, crate::SourceFacts), String> {
    load_tiff_native_page(path, 0)
}

/// Opens IFD `ifd_index` (0-based) of a single- or multi-page TIFF without holding it as RGBA16.
pub fn load_tiff_native_page(path: &Path, ifd_index: usize) -> Result<(NativeImage, crate::SourceFacts), String> {
    let (native, facts) = tiff_native_ifd(path, ifd_index, true, |_| Ok(()))?;
    Ok((native.fitting(&facts), facts))
}

/// Opens every page (IFD) of a single- or multi-page TIFF in order.
pub fn load_tiff_native_pages(path: &Path) -> Result<Vec<(NativeImage, crate::SourceFacts)>, String> {
    let n = tiff_page_count(path)?;
    let mut pages = Vec::with_capacity(n);
    for i in 0..n {
        pages.push(load_tiff_native_page(path, i)?);
    }
    Ok(pages)
}

/// A TIFF's samples as 16-bit gray or RGB. `accept` may turn its size down.
fn tiff_native(path: &Path, srgb: bool, accept: impl FnOnce((u32, u32)) -> Result<(), String>) -> Result<(NativeImage, crate::SourceFacts), String> {
    tiff_native_ifd(path, 0, srgb, accept)
}

fn tiff_native_ifd(path: &Path, ifd_index: usize, srgb: bool, accept: impl FnOnce((u32, u32)) -> Result<(), String>) -> Result<(NativeImage, crate::SourceFacts), String> {
    let mut layout = NativePixelLayout::Rgb16;
    let accept = |(w, h), channels| {
        accept((w, h))?;
        if channels == 1 {
            layout = NativePixelLayout::Gray16;
        }
        crate::checked_byte_len(w, h, layout)?;
        Ok(layout.bytes_per_pixel())
    };
    let (size, bytes, facts) = crate::tiff_rows::read_ifd(path, ifd_index, accept, 0u8, |channels, samples, dst| {
        if channels == 4 {
            for (d, px) in dst.chunks_exact_mut(6).zip(samples.chunks_exact(4)) {
                d.copy_from_slice(bytemuck::cast_slice(&px[..3]));
            }
        } else {
            dst.copy_from_slice(bytemuck::cast_slice(samples));
        }
    })?;
    Ok((NativeImage::from_raw(size.0, size.1, layout, srgb, bytes)?, facts))
}

/// What a PNG's header says about its scan.
pub fn png_facts(dims: Option<png::PixelDimensions>, bits: u8, color_model: crate::SourceColorModel) -> crate::SourceFacts {
    let axis = |per_metre: u32| crate::SourceFacts::valid_dpi(per_metre as f32 * 0.0254);
    let dims = dims.filter(|d| d.unit == png::Unit::Meter && d.xppu > 0 && d.yppu > 0);
    let dpi = dims.and_then(|d| Some((axis(d.xppu)?, axis(d.yppu)?)));
    let source_note = match dpi {
        None => dims.map(|_| "invalid PNG pHYs density".into()),
        Some((x, y)) => ((x - y).abs() > 0.5).then(|| format!("unequal axes ({x:.0}×{y:.0} dpi)")),
    };
    let (dpi_x, dpi_y) = dpi.unwrap_or((crate::DEFAULT_ASSUMED_DPI, crate::DEFAULT_ASSUMED_DPI));
    crate::SourceFacts {
        dpi_x,
        dpi_y,
        dpi_provenance: if dpi.is_some() { crate::DpiProvenance::Header } else { crate::DpiProvenance::Assumed },
        requested_dpi: None,
        bits_per_sample: bits,
        depth_provenance: crate::DepthProvenance::Header,
        requested_bits: None,
        color_model,
        route: Some("PNG".into()),
        lossy_transport: false,
        source_note,
        pdf_page_mm: None,
        icc_profile: None,
    }
}

/// [`inspect_master_native`] for an RGBA16 scan buffer.
pub fn inspect_master_rgba16(img: &Image16, bits: u8, native_gray: bool) -> (bool, bool) {
    inspect_master_native(&as_native(img), bits, native_gray)
}

/// [`save_original_native`] for an RGBA16 scan buffer.
pub fn save_original_rgba16(
    path: &Path,
    img: &Image16,
    bits: u8,
    dpi: Option<(f32, f32)>,
    native_gray: bool,
) -> Result<(MasterFormat, u64), String> {
    save_original_native(path, &as_native(img), bits, dpi, native_gray)
}

/// [`verify_master_native`] for an RGBA16 scan buffer.
pub fn verify_master(path: &Path, img: &Image16, format: MasterFormat, dpi: (f32, f32)) -> Result<(), String> {
    verify_master_native(path, &as_native(img), format, dpi)
}

fn as_native(img: &Image16) -> NativeImage {
    NativeImage { width: img.width, height: img.height, layout: NativePixelLayout::Rgba16, srgb: img.srgb, bytes: img.bytes().to_vec() }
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
    save_png8_streamed(path, width, height, dpi, gray, |sink| sink(0, height as usize, rgb16))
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
    save_png16_streamed(path, width, height, dpi, gray, |sink| sink(0, height as usize, rgb16))
}

/// Turns a finished RGB row into the samples a file stores: rounded to 8 bits, or 16-bit ones
/// in the byte order `bytes` gives; for gray only the first of each three.
fn export_row(rgb16: &[u16], gray: bool, sixteen_bit: bool, bytes: fn(u16) -> [u8; 2], out: &mut [u8]) {
    let eight = |v: u16| ((v as u32 + 128) / 257) as u8;
    match (sixteen_bit, gray) {
        (true, true) => out.chunks_exact_mut(2).zip(rgb16.chunks_exact(3)).for_each(|(d, p)| d.copy_from_slice(&bytes(p[0]))),
        (true, false) => out.chunks_exact_mut(2).zip(rgb16).for_each(|(d, &v)| d.copy_from_slice(&bytes(v))),
        (false, true) => out.iter_mut().zip(rgb16.chunks_exact(3)).for_each(|(d, p)| *d = eight(p[0])),
        (false, false) => out.iter_mut().zip(rgb16).for_each(|(d, &v)| *d = eight(v)),
    }
}

/// Streams bands from `produce` into an 8-bit PNG.
pub fn save_png8_streamed(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_png_streamed(path, (width, height), dpi, false, gray, None, produce)
}

/// Streams bands from `produce` into an 8-bit PNG with an embedded `iCCP` profile.
pub fn save_png8_streamed_icc(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    icc: Option<&[u8]>,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_png_streamed(path, (width, height), dpi, false, gray, icc, produce)
}

/// Streams bands from `produce` into a 16-bit PNG.
pub fn save_png16_streamed(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_png_streamed(path, (width, height), dpi, true, gray, None, produce)
}

/// Streams bands from `produce` into a 16-bit PNG with an embedded `iCCP` profile.
pub fn save_png16_streamed_icc(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    icc: Option<&[u8]>,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_png_streamed(path, (width, height), dpi, true, gray, icc, produce)
}

fn save_png_streamed(
    path: &Path,
    size: (u32, u32),
    dpi: Option<(f32, f32)>,
    sixteen_bit: bool,
    gray: bool,
    icc: Option<&[u8]>,
    mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    if size.0 == 0 || size.1 == 0 {
        return Err("invalid PNG dimensions".into());
    }
    write_atomic(path, |tmp| {
        let file = File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?;
        let bits = if sixteen_bit { 16 } else { 8 };
        let mut png = Packer::png_with_icc(file, size, bits, gray, dpi, false, icc).map_err(|e| e.to_string())?;
        let row = size.0 as usize * 3;
        let mut left = size.1 as usize;
        produce(&mut |_y0, _y1, band| {
            let n = band.len() / row;
            left = left.checked_sub(n).ok_or("too many PNG rows")?;
            png.rows_with(n, |i, out| export_row(&band[i * row..][..row], gray, sixteen_bit, u16::to_be_bytes, out)).map_err(|e| e.to_string())
        })?;
        if left > 0 {
            return Err("too few PNG rows".into());
        }
        png.finish().map(|_| ()).map_err(|e| e.to_string())
    })
}

/// Streaming single- or multi-page Deflate TIFF writer over a staged temp file.
///
/// Writes one TIFF IFD per page (`write_page_streamed`), supports mixed dimensions, bit depths,
/// color modes, per-axis DPI, adaptive horizontal differencing (`Predictor = 2`), and optional
/// embedded ICC profiles (TIFF tag `34675`), then syncs and atomically renames on [`finish`].
/// Dropping without `finish` removes the staging file and leaves `dest` untouched.
pub struct TiffStreamWriter {
    dest: PathBuf,
    tmp: PathBuf,
    enc: Option<tiff::encoder::TiffEncoder<BufWriter<File>>>,
    pages: usize,
    finished: bool,
}

impl TiffStreamWriter {
    pub fn new(dest: &Path) -> Result<Self, String> {
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = staging_path(dest);
        let file = BufWriter::new(File::create_new(&tmp).map_err(|e| format!("{}: {e}", dest.display()))?);
        let enc = tiff::encoder::TiffEncoder::new(file).map_err(|e| e.to_string())?;
        Ok(Self { dest: dest.to_path_buf(), tmp, enc: Some(enc), pages: 0, finished: false })
    }

    /// Streams one page (IFD) from `produce` into this TIFF file.
    #[allow(clippy::too_many_arguments)]
    pub fn write_page_streamed(
        &mut self,
        width: u32,
        height: u32,
        dpi: Option<(f32, f32)>,
        sixteen_bit: bool,
        gray: bool,
        icc: Option<&[u8]>,
        mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
    ) -> Result<(), String> {
        use tiff::encoder::Rational;
        use tiff::tags::Tag;
        if width == 0 || height == 0 {
            return Err("invalid TIFF dimensions".into());
        }
        let channels = if gray { 1usize } else { 3usize };
        let depth = if sixteen_bit { 16u16 } else { 8u16 };
        let bps = if sixteen_bit { 2usize } else { 1usize };
        let rows_per_strip = (4 * 1024 * 1024 / (width as usize * channels * bps))
            .clamp(1, 64)
            .min(height as usize);
        let row_px = width as usize;

        let enc = self.enc.as_mut().ok_or("TIFF writer already closed")?;
        let mut dir = enc.image_directory().map_err(|e| e.to_string())?;
        dir.write_tag(Tag::ImageWidth, width).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::ImageLength, height).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::BitsPerSample, &[depth; 3][..channels]).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::SamplesPerPixel, channels as u16).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::PhotometricInterpretation, if gray { 1u16 } else { 2u16 }).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::Compression, 8u16).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::RowsPerStrip, rows_per_strip as u32).map_err(|e| e.to_string())?;
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            dir.write_tag(Tag::ResolutionUnit, 2u16).map_err(|e| e.to_string())?;
            dir.write_tag(Tag::XResolution, Rational { n: (dx * 100.0).round() as u32, d: 100 }).map_err(|e| e.to_string())?;
            dir.write_tag(Tag::YResolution, Rational { n: (dy * 100.0).round() as u32, d: 100 }).map_err(|e| e.to_string())?;
        }
        if let Some(profile) = icc.filter(|p| crate::icc::is_valid_icc(p)) {
            dir.write_tag(Tag::Unknown(34675), profile).map_err(|e| e.to_string())?;
        }

        let mut offsets: Vec<u32> = Vec::new();
        let mut sizes: Vec<u32> = Vec::new();
        let stride = row_px * channels * bps;
        let strip = rows_per_strip * stride;
        let batch = (STRIP_BATCH / strip).clamp(1, rayon::current_num_threads()) * strip;
        let mut raw: Vec<u8> = Vec::new();
        let mut predictor2: Option<bool> = None;
        let mut flush = |raw: &mut Vec<u8>| -> Result<(), String> {
            let Some(first) = raw.chunks(strip).next() else { return Ok(()) };
            let predictor2 = match predictor2 {
                Some(v) => v,
                None => {
                    let chosen = should_use_tiff_predictor2(first, row_px, channels, sixteen_bit);
                    if chosen {
                        dir.write_tag(Tag::Predictor, 2u16).map_err(|e| e.to_string())?;
                    }
                    *predictor2.insert(chosen)
                }
            };
            let packed = raw
                .par_chunks(strip)
                .map_init(Vec::new, |diff, raw| deflate_strip(raw, row_px, channels, sixteen_bit, predictor2, diff))
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| e.to_string())?;
            for bytes in packed {
                let off = dir.write_data(bytes.as_slice()).map_err(|e| e.to_string())?;
                offsets.push(u32::try_from(off).map_err(|_| "TIFF file exceeds 4 GiB standard TIFF limit".to_string())?);
                sizes.push(u32::try_from(bytes.len()).map_err(|_| "TIFF strip exceeds 4 GiB".to_string())?);
            }
            raw.clear();
            Ok(())
        };

        produce(&mut |_y0, _y1, mut band| {
            while !band.is_empty() {
                let have = raw.len();
                let (now, later) = band.split_at(band.len().min((batch - have) / stride * row_px * 3));
                raw.resize(have + now.len() / (row_px * 3) * stride, 0);
                raw[have..].par_chunks_exact_mut(stride).with_min_len(8).zip(now.par_chunks_exact(row_px * 3)).for_each(|(dst, row)| {
                    export_row(row, gray, sixteen_bit, u16::to_ne_bytes, dst);
                });
                if raw.len() == batch {
                    flush(&mut raw)?;
                }
                band = later;
            }
            Ok(())
        })?;
        flush(&mut raw)?;
        dir.write_tag(Tag::StripOffsets, offsets.as_slice()).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::StripByteCounts, sizes.as_slice()).map_err(|e| e.to_string())?;
        dir.finish().map_err(|e| e.to_string())?;
        self.pages += 1;
        Ok(())
    }

    /// Syncs the staged multi-page TIFF to disk and atomically publishes it at `dest`.
    pub fn finish(mut self) -> Result<(), String> {
        if self.pages == 0 {
            return Err("no pages".into());
        }
        // Dropping `TiffEncoder` flushes its buffered file writer cleanly.
        drop(self.enc.take());
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&self.tmp)
            .map_err(|e| format!("{}: sync open failed: {e}", self.dest.display()))?;
        file.sync_all().map_err(|e| format!("{}: sync failed: {e}", self.dest.display()))?;
        drop(file);
        std::fs::rename(&self.tmp, &self.dest).map_err(|e| format!("{}: {e}", self.dest.display()))?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for TiffStreamWriter {
    fn drop(&mut self) {
        if !self.finished {
            drop(self.enc.take());
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// Streams bands from `produce` into a lossless Deflate TIFF strip-by-strip (8-bit or 16-bit,
/// RGB or Grayscale) with zero full-page buffer allocation.
pub fn save_tiff_streamed(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    sixteen_bit: bool,
    gray: bool,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_tiff_streamed_icc(path, width, height, dpi, sixteen_bit, gray, None, produce)
}

/// [`save_tiff_streamed`] with an optional embedded ICC color profile (TIFF tag `34675`).
#[allow(clippy::too_many_arguments)]
pub fn save_tiff_streamed_icc(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    sixteen_bit: bool,
    gray: bool,
    icc: Option<&[u8]>,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    let mut writer = TiffStreamWriter::new(path)?;
    writer.write_page_streamed(width, height, dpi, sixteen_bit, gray, icc, produce)?;
    writer.finish()
}

/// 1-bit packed black-and-white PNG (color type 0 Grayscale, bit depth 1, MSB first, 0 = black, 1 = white).
pub fn save_png1_bw_dpi(path: &Path, width: u32, height: u32, packed_rows: &[u8], dpi: Option<(f32, f32)>) -> Result<(), String> {
    write_atomic(path, |tmp| {
        let write = || {
            let mut png = Packer::png(File::create(tmp)?, (width, height), 1, true, dpi, false)?;
            png.rows(packed_rows)?;
            png.finish()
        };
        write().map(|_| ()).map_err(|e| format!("{}: {e}", path.display()))
    })
}

/// JPEG quality for exports: high enough that text edges and paper stay clean.
pub const JPEG_QUALITY: u8 = 92;

/// JPEG quality of the smaller PDFs: about a quarter of the lossless size, fine print still clean.
pub const PDF_JPEG_QUALITY: u8 = 90;

/// 8-bit RGB JPEG from display-encoded 16-bit RGB, full colour resolution (4:4:4, no chroma
/// subsampling, so coloured text and stamps keep sharp edges), with the resolution recorded.
/// JPEG's limit is 65,535 px a side.
pub fn save_jpeg(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>, quality: u8) -> Result<(), String> {
    save_jpeg_mode(path, width, height, rgb16, dpi.map(|d| (d, d)), quality, false)
}

/// 8-bit RGB (4:4:4) or single-channel Luma JPEG with direct row input, optimized Huffman
/// tables (identical decoded pixels to default tables), per-axis DPI and atomic staging.
pub fn save_jpeg_mode(
    path: &Path,
    width: u32,
    height: u32,
    rgb16: &[u16],
    dpi: Option<(f32, f32)>,
    quality: u8,
    gray: bool,
) -> Result<(), String> {
    save_jpeg_streamed(path, width, height, dpi, quality, gray, |sink| sink(0, height as usize, rgb16))
}

/// Streams bands from `produce` into a JPEG.
pub fn save_jpeg_streamed(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    quality: u8,
    gray: bool,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_jpeg_streamed_icc(path, width, height, dpi, quality, gray, None, produce)
}

/// [`save_jpeg_streamed`] with an optional embedded ICC color profile (`APP2 ICC_PROFILE`).
#[allow(clippy::too_many_arguments)]
pub fn save_jpeg_streamed_icc(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    quality: u8,
    gray: bool,
    icc: Option<&[u8]>,
    mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(format!("{width} × {height} px is too large for JPEG (65,535 px a side)"));
    };
    if w == 0 || h == 0 {
        return Err("invalid JPEG dimensions".into());
    }
    let dpi = dpi
        .filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0)
        .map(|(x, y)| (x.round().clamp(1.0, 65535.0) as u16, y.round().clamp(1.0, 65535.0) as u16));
    write_atomic(path, |tmp| {
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        let mut jpeg = Jpeg::new(w, h, gray, dpi, quality).with_icc(icc);
        produce(&mut |_y0, _y1, band| jpeg.rows(band))?;
        let mut file = File::create(tmp).map_err(fail)?;
        jpeg.finish(&mut file).map_err(fail)
    })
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

/// One of the pictures on a PDF page: its pixels, its real size, and its place from the top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfPicture {
    pub width: u32,
    pub height: u32,
    pub size_mm: (f32, f32),
    pub offset_mm: (f32, f32),
}

impl PdfPicture {
    /// A page's only picture, and the size of the page.
    fn alone(width: u32, height: u32, size_mm: (f32, f32), sheet: Option<PdfSheet>) -> (Self, (f32, f32)) {
        let sheet = sheet.unwrap_or(PdfSheet { size_mm, offset_mm: (0.0, 0.0) });
        (Self { width, height, size_mm, offset_mm: sheet.offset_mm }, sheet.size_mm)
    }
}

/// Lossless 1-bit PDF stream encoding chosen by [`PdfStreamWriter::pack_bw1`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bw1Codec {
    Flate,
    CcittG4,
    Jbig2,
}

/// Packed 1-bit rows as they go into the file.
struct Bw1Stream {
    codec: Bw1Codec,
    data: Vec<u8>,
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

/// One recognized word in pixel coordinates of the source raster (`0..width`, `0..height`, top-left origin).
#[derive(Clone, Debug, PartialEq)]
pub struct OcrWord {
    pub text: String,
    /// Bounding box `[x, y, w, h]` in source raster pixels.
    pub rect: [f32; 4],
}

/// One recognized line of words in reading order.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    pub words: Vec<OcrWord>,
}

/// Recognized text for one post-redacted raster image (`width × height` pixels).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OcrPage {
    pub width: u32,
    pub height: u32,
    pub lines: Vec<OcrLine>,
}

impl OcrPage {
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.words.is_empty())
    }

    /// Plain text joined with spaces within lines and `'\n'` between lines.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (li, line) in self.lines.iter().enumerate() {
            if li > 0 {
                out.push('\n');
            }
            for (wi, w) in line.words.iter().enumerate() {
                if wi > 0 {
                    out.push(' ');
                }
                out.push_str(&w.text);
            }
        }
        out
    }

    /// Drops any word whose bounding box overlaps a normalized `[l, t, r, b]` redaction rect.
    /// Defense-in-depth companion to running OCR strictly on the post-redacted raster.
    pub fn strip_redacted(&mut self, redactions: &[crate::CropRect]) {
        if redactions.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        let (fw, fh) = (self.width as f32, self.height as f32);
        for line in &mut self.lines {
            line.words.retain(|w| {
                let [x, y, ww, hh] = w.rect;
                let (wl, wt, wr, wb) = (x / fw, y / fh, (x + ww) / fw, (y + hh) / fh);
                !redactions.iter().any(|&[rl, rt, rr, rb]| {
                    wl < rr && wr > rl && wt < rb && wb > rt
                })
            });
        }
        self.lines.retain(|l| !l.words.is_empty());
    }
}

/// Post-redacted OCR text placed in the exact coordinate frame of one PDF page image.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfTextOverlay {
    pub page: OcrPage,
    /// Target rectangle `[offset_x_mm, offset_y_mm, width_mm, height_mm]` on the PDF page
    /// (top-left origin in mm) matching the image whose pixels were OCR'd.
    pub rect_mm: [f32; 4],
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
    /// Shared Standard-14 `/Helvetica` `/WinAnsiEncoding` font object for invisible OCR text (non-PDF/A).
    text_font_id: Option<usize>,
    /// Pending invisible text overlay consumed by the next written page.
    next_page_text: Option<PdfTextOverlay>,
    /// Color and gray images are stored as JPEG of this quality where that is smaller.
    jpeg_quality: Option<u8>,
    /// Archival PDF/A-2b mode (PDF 1.7, sRGB `/OutputIntents`, XMP `pdfaid:part=2`, `/ID`, embedded fonts).
    pdf_a: bool,
    /// Embedded ICC profile stream object IDs `(rgb_cs_id, gray_cs_id)` when custom/archival ICC is active.
    icc_profile: Option<Vec<u8>>,
    icc_rgb_cs_id: Option<usize>,
    icc_gray_cs_id: Option<usize>,
    finished: bool,
}

impl PdfStreamWriter {
    pub fn new(dest: &Path) -> Result<Self, String> {
        Self::new_with_pdf_a(dest, false)
    }

    /// Creates a streaming PDF writer, optionally configured for archival **PDF/A-2b** (`%PDF-1.7`,
    /// sRGB `/OutputIntents`, XMP metadata packet, trailer `/ID`, and self-contained embedded fonts).
    pub fn new_with_pdf_a(dest: &Path, pdf_a: bool) -> Result<Self, String> {
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = staging_path(dest);
        let file = File::create_new(&tmp).map_err(|e| format!("{}: {e}", dest.display()))?;
        let mut out = CountingWriter::new(BufWriter::new(file));
        let header: &[u8] = if pdf_a {
            b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"
        } else {
            b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n"
        };
        out.write_bytes(header)?;
        // Reserve object IDs 1 (Catalog) and 2 (Pages); their bodies are written at finish().
        Ok(Self {
            dest: dest.to_path_buf(),
            tmp,
            out: Some(out),
            offsets: vec![0, 0],
            page_ids: Vec::new(),
            text_font_id: None,
            next_page_text: None,
            jpeg_quality: None,
            pdf_a,
            icc_profile: None,
            icc_rgb_cs_id: None,
            icc_gray_cs_id: None,
            finished: false,
        })
    }

    /// Sets an embedded ICC profile to attach as `/ICCBased` for matching RGB/Gray image XObjects.
    pub fn set_icc_profile(&mut self, icc: Option<&[u8]>) {
        let next = icc.filter(|p| crate::icc::is_valid_icc(p)).map(|p| p.to_vec());
        if self.icc_profile != next {
            self.icc_profile = next;
            self.icc_rgb_cs_id = None;
            self.icc_gray_cs_id = None;
        }
    }

    /// Embeds a compressed ICC profile stream and returns its indirect object ID.
    fn write_icc_stream(&mut self, n_components: u8, profile: &[u8]) -> Result<usize, String> {
        let compressed = crate::zlib_compress_fast(profile)?;
        let id = self.alloc_obj();
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[id - 1] = out.pos;
        out.write_bytes(
            format!(
                "{id} 0 obj\n<< /N {n_components} /Filter /FlateDecode /Length {} >>\nstream\n",
                compressed.len()
            )
            .as_bytes(),
        )?;
        out.write_bytes(&compressed)?;
        out.write_bytes(b"\nendstream\nendobj\n")?;
        Ok(id)
    }

    /// Returns the PDF `/ColorSpace` expression for an 8-bit image (`DeviceRGB`/`DeviceGray` or
    /// `/ICCBased` array reference when a custom non-sRGB ICC profile is attached).
    fn color_space_expr(&mut self, gray: bool) -> Result<String, String> {
        let want_custom = self.icc_profile.as_deref().filter(|p| {
            !crate::icc::is_srgb_named(p)
                && ((gray && crate::icc::icc_is_gray(p)) || (!gray && crate::icc::icc_is_rgb(p)))
        });
        if let Some(profile) = want_custom.map(|p| p.to_vec()) {
            let slot = if gray { &mut self.icc_gray_cs_id } else { &mut self.icc_rgb_cs_id };
            if let Some(cs_id) = *slot {
                return Ok(format!("{cs_id} 0 R"));
            }
            let stream_id = self.write_icc_stream(if gray { 1 } else { 3 }, &profile)?;
            let cs_id = self.alloc_obj();
            self.write_obj(cs_id, format!("[/ICCBased {stream_id} 0 R]").as_bytes())?;
            if gray {
                self.icc_gray_cs_id = Some(cs_id);
            } else {
                self.icc_rgb_cs_id = Some(cs_id);
            }
            return Ok(format!("{cs_id} 0 R"));
        }
        Ok(if gray { "/DeviceGray".to_owned() } else { "/DeviceRGB".to_owned() })
    }

    /// From here on, stores each color or gray image as JPEG of this quality if that takes less
    /// room than the lossless form. `None`, the default, keeps every image lossless.
    pub fn set_jpeg_quality(&mut self, quality: Option<u8>) {
        self.jpeg_quality = quality;
    }

    /// Attaches an invisible (`3 Tr`) OCR text overlay to be embedded on the very next written page.
    pub fn set_next_page_text(&mut self, overlay: Option<PdfTextOverlay>) {
        self.next_page_text = overlay.filter(|o| !o.page.is_empty() && o.page.width > 0 && o.page.height > 0);
    }

    fn ensure_text_font(&mut self) -> Result<usize, String> {
        if let Some(id) = self.text_font_id {
            return Ok(id);
        }
        let id = self.alloc_obj();
        self.write_obj(id, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")?;
        self.text_font_id = Some(id);
        Ok(id)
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

    /// Writes an exact-white blank PDF page with the exact physical `/MediaBox`, no image XObject,
    /// and an explicit white background fill so every PDF viewer renders pure white.
    pub fn write_page_blank(&mut self, phys_mm: (f32, f32), sheet: Option<PdfSheet>) -> Result<(), String> {
        self.next_page_text = None;
        let page_id = self.alloc_obj();
        let content_id = self.alloc_obj();
        self.page_ids.push(page_id);
        let (mw, mh) = match sheet {
            Some(s) => (s.size_mm.0 / 25.4 * 72.0, s.size_mm.1 / 25.4 * 72.0),
            None => (phys_mm.0 / 25.4 * 72.0, phys_mm.1 / 25.4 * 72.0),
        };
        let content = format!("q 1 g 0 0 {mw:.3} {mh:.3} re f Q\n");
        self.write_obj(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {mw:.3} {mh:.3}] /Resources << >> /Contents {content_id} 0 R >>"
            )
            .as_bytes(),
        )?;
        self.write_obj(
            content_id,
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes(),
        )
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
        self.write_page_rgb16_streamed(width, height, phys_mm, sheet, gray, |sink| sink(0, height as usize, rgb16))
    }

    /// Streams bands directly from a producer closure into a Flate-compressed PDF image XObject
    /// without allocating a full-page RGB16 or RGB8 buffer.
    pub fn write_page_rgb16_streamed(
        &mut self,
        width: u32,
        height: u32,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        gray: bool,
        mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
    ) -> Result<(), String> {
        let (picture, page_mm) = PdfPicture::alone(width, height, phys_mm, sheet);
        self.write_page_pictures(page_mm, &[(picture, gray)], |_, sink| produce(sink))
    }

    /// Streams several pictures onto one page, each an image of its own: `produce` hands over the
    /// bands of the picture with the given number. With each picture: whether it is stored as gray.
    pub fn write_page_pictures(
        &mut self,
        page_mm: (f32, f32),
        pictures: &[(PdfPicture, bool)],
        mut produce: impl FnMut(usize, &mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
    ) -> Result<(), String> {
        let places: Vec<PdfPicture> = pictures.iter().map(|p| p.0).collect();
        self.write_page(page_mm, &places, |writer, n, img_id| {
            let (picture, gray) = pictures[n];
            let row = picture.width as usize * 3;
            let cs = if gray { PdfColorSpace::DeviceGray8 } else { PdfColorSpace::DeviceRgb8 };
            // JPEG ends at 65,535 pixels a side; longer pictures stay lossless.
            let mut jpeg = match (writer.jpeg_quality, u16::try_from(picture.width), u16::try_from(picture.height)) {
                (Some(quality), Ok(w), Ok(h)) => Some(Jpeg::new(w, h, gray, None, quality)),
                _ => None,
            };
            let (length_id, lossless) = writer.write_flate_image(img_id, picture.width, picture.height, cs, |z| {
                produce(n, &mut |_y0, _y1, band| {
                    if let Some(jpeg) = &mut jpeg {
                        jpeg.rows(band)?;
                    }
                    z.rows_with(band.len() / row, |i, out| export_row(&band[i * row..][..row], gray, false, u16::to_ne_bytes, out)).map_err(|e| e.to_string())
                })
            })?;
            let mut lossy = Vec::new();
            if let Some(jpeg) = jpeg {
                jpeg.finish(&mut lossy).map_err(|e| e.to_string())?;
            }
            if lossy.is_empty() || lossy.len() as u64 >= lossless {
                return Ok(());
            }
            writer.replace_with_jpeg(img_id, length_id, picture, gray, &lossy)
        })
    }

    /// Writes a 1-bit packed B&W page (`1` = white, `0` = black, MSB-first per row).
    /// Omits the image XObject on all-white pages, otherwise compares CCITT Group 4 (`/K -1`)
    /// against packed Flate and writes whichever stream is strictly smaller (preserving Flate
    /// fallback whenever G4 expands or fails).
    pub fn write_page_bw1(
        &mut self,
        width: u32,
        height: u32,
        packed_rows: &[u8],
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
    ) -> Result<(), String> {
        let (picture, page_mm) = PdfPicture::alone(width, height, phys_mm, sheet);
        self.write_page_bw1_pictures(page_mm, &[(picture, packed_rows)])
    }

    /// [`Self::write_page_bw1`] with several pictures, each an image of its own. All-white ones
    /// are left out.
    pub fn write_page_bw1_pictures<T: AsRef<[u8]>>(&mut self, page_mm: (f32, f32), pictures: &[(PdfPicture, T)]) -> Result<(), String> {
        let mut places = Vec::new();
        let mut streams = Vec::new();
        for (p, rows) in pictures {
            if let Some(stream) = Self::pack_bw1(p.width, p.height, rows.as_ref())? {
                places.push(*p);
                streams.push(stream);
            }
        }
        if places.is_empty() {
            return self.write_page_blank(page_mm, None);
        }
        self.write_page(page_mm, &places, |writer, n, img_id| writer.write_bw1_image(img_id, places[n].width, places[n].height, &streams[n]))
    }

    /// The smaller of the two packed forms, or nothing when every pixel is white.
    fn pack_bw1(width: u32, height: u32, packed_rows: &[u8]) -> Result<Option<Bw1Stream>, String> {
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let stride = (width as usize).div_ceil(8);
        let tail_bits = (width as usize) & 7;
        let tail_mask = if tail_bits == 0 { 0xFFu8 } else { !((1u8 << (8 - tail_bits)) - 1) };
        let all_white = packed_rows.chunks_exact(stride).take(height as usize).all(|row| {
            let full = if tail_bits == 0 { stride } else { stride - 1 };
            row[..full].iter().all(|&b| b == 0xFF) && (tail_bits == 0 || (row[full] & tail_mask) == tail_mask)
        });
        if all_white {
            return Ok(None);
        }

        // Encode packed Flate candidate (always valid fallback).
        let shape = Shape { stride, bpp: 1, filter: false };
        let flate_buf = Packer::new(Vec::new(), shape)
            .and_then(|mut z| z.rows(packed_rows).and_then(|()| z.finish()))
            .map_err(|e| e.to_string())?;

        // Trial CCITT Group 4 via `fax` when width fits u16.
        let mut best_codec = Bw1Codec::Flate;
        let mut best_data = flate_buf;

        if let Ok(w16) = u16::try_from(width) {
            use fax::encoder::Encoder as FaxEncoder;
            use fax::{Color, VecWriter};
            let mut enc = FaxEncoder::new(VecWriter::new());
            let mut ok = true;
            for y in 0..height as usize {
                let row = &packed_rows[y * stride..(y + 1) * stride];
                if enc
                    .encode_line(
                        (0..width as usize).map(|x| {
                            if ((row[x >> 3] >> (7 - (x & 7))) & 1) == 1 {
                                Color::White
                            } else {
                                Color::Black
                            }
                        }),
                        w16,
                    )
                    .is_err()
                {
                    ok = false;
                    break;
                }
            }
            if ok {
                if let Some(g4) = enc.finish().ok().map(|w| w.finish()).filter(|b| b.len() < best_data.len()) {
                    best_codec = Bw1Codec::CcittG4;
                    best_data = g4;
                }
            }
        }

        // Trial strictly lossless generic-region JBIG2 (Template 0 MQ arithmetic + TPGDON, zero
        // symbol dictionaries). Adopt only when strictly smaller than both Flate and CCITT G4.
        if let Ok(jbig2) = crate::jbig2::encode_lossless_pdf_stream(width, height, packed_rows) {
            if jbig2.len() < best_data.len() {
                best_codec = Bw1Codec::Jbig2;
                best_data = jbig2;
            }
        }

        Ok(Some(Bw1Stream { codec: best_codec, data: best_data }))
    }

    fn write_bw1_image(&mut self, img_id: usize, width: u32, height: u32, stream: &Bw1Stream) -> Result<(), String> {
        let filter = match stream.codec {
            Bw1Codec::Jbig2 => "/JBIG2Decode".to_owned(),
            Bw1Codec::CcittG4 => format!("/CCITTFaxDecode /DecodeParms << /K -1 /Columns {width} /Rows {height} /BlackIs1 false >>"),
            Bw1Codec::Flate => "/FlateDecode".to_owned(),
        };
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[img_id - 1] = out.pos;
        out.write_bytes(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter {filter} /Length {} >>\nstream\n",
                stream.data.len()
            )
            .as_bytes(),
        )?;
        out.write_bytes(&stream.data)?;
        out.write_bytes(b"\nendstream\nendobj\n")
    }

    /// Writes a post-redacted 3-layer Mixed Raster Content (MRC) PDF page:
    /// downsampled smooth background `/Im0` + downsampled foreground `/Im1` explicitly masked by a
    /// full-resolution 1-bit lossless `/ImageMask true` stream (JBIG2 / CCITT G4 / Flate).
    pub fn write_page_mrc(
        &mut self,
        mrc: &crate::mrc::MrcLayers,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        quality: u8,
    ) -> Result<(), String> {
        let Some(mask_stream) = Self::pack_bw1(mrc.width, mrc.height, &mrc.mask_bw1)? else {
            return self.write_page_blank(phys_mm, sheet);
        };
        let (picture, page_mm) = PdfPicture::alone(mrc.width, mrc.height, phys_mm, sheet);
        let text_overlay = self.next_page_text.take();
        let page_id = self.alloc_obj();
        let bg_id = self.alloc_obj();
        let fg_id = self.alloc_obj();
        let mask_id = self.alloc_obj();
        let content_id = self.alloc_obj();
        self.page_ids.push(page_id);

        let pt = |mm: f32| mm / 25.4 * 72.0;
        let (mw, mh) = (pt(page_mm.0), pt(page_mm.1));
        let (iw, ih) = (pt(picture.size_mm.0), pt(picture.size_mm.1));
        let (dx, dy) = (pt(picture.offset_mm.0), mh - pt(picture.offset_mm.1) - ih);
        let mut content = format!(
            "q {iw:.3} 0 0 {ih:.3} {dx:.3} {dy:.3} cm /Im0 Do /Im1 Do Q\n"
        );

        let mut font_entries = Vec::new();
        if let Some(overlay) = text_overlay {
            let (text_ops, unicode_chars, used_winansi) = build_pdf_text_ops(&overlay, mh, self.pdf_a);
            if !text_ops.is_empty() {
                if used_winansi {
                    let f0 = self.ensure_text_font()?;
                    font_entries.push(format!("/F0 {f0} 0 R"));
                }
                for (chunk_idx, chunk) in unicode_chars.chunks(255).enumerate() {
                    let f_id = self.write_unicode_type3_font(chunk)?;
                    font_entries.push(format!("/F{} {f_id} 0 R", chunk_idx + 1));
                }
                content.push_str(&text_ops);
            }
        }
        let font_res = if font_entries.is_empty() {
            String::new()
        } else {
            format!(" /Font << {} >>", font_entries.join(" "))
        };
        self.write_obj(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {mw:.3} {mh:.3}] /Resources << /XObject << /Im0 {bg_id} 0 R /Im1 {fg_id} 0 R >>{font_res} >> /Contents {content_id} 0 R >>"
            )
            .as_bytes(),
        )?;

        // Write 1-bit explicit mask XObject (`/ImageMask true`, default `/Decode [0 1]`):
        // in `mask_bw1`, 0 = foreground ink (painted) and 1 = background (transparent).
        let mask_filter = match mask_stream.codec {
            Bw1Codec::Jbig2 => "/JBIG2Decode".to_owned(),
            Bw1Codec::CcittG4 => format!(
                "/CCITTFaxDecode /DecodeParms << /K -1 /Columns {} /Rows {} /BlackIs1 false >>",
                mrc.width, mrc.height
            ),
            Bw1Codec::Flate => "/FlateDecode".to_owned(),
        };
        {
            let out = self.out.as_mut().ok_or("PDF writer already closed")?;
            self.offsets[mask_id - 1] = out.pos;
            out.write_bytes(
                format!(
                    "{mask_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ImageMask true /BitsPerComponent 1 /Filter {mask_filter} /Length {} >>\nstream\n",
                    mrc.width,
                    mrc.height,
                    mask_stream.data.len()
                )
                .as_bytes(),
            )?;
            out.write_bytes(&mask_stream.data)?;
            out.write_bytes(b"\nendstream\nendobj\n")?;
        }

        // Write smooth background & foreground layers as compact JPEG (or Flate if dimensions > 65535).
        self.write_mrc_layer(bg_id, mrc.layer_w, mrc.layer_h, &mrc.bg_rgb16, mrc.bg_gray, quality, None)?;
        self.write_mrc_layer(fg_id, mrc.layer_w, mrc.layer_h, &mrc.fg_rgb16, mrc.fg_gray, quality, Some(mask_id))?;

        self.write_obj(
            content_id,
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_mrc_layer(
        &mut self,
        img_id: usize,
        width: u32,
        height: u32,
        rgb16: &[u16],
        gray: bool,
        quality: u8,
        mask_id: Option<usize>,
    ) -> Result<(), String> {
        let space = self.color_space_expr(gray)?;
        let mask_entry = mask_id.map_or_else(String::new, |id| format!(" /Mask {id} 0 R"));
        if let (Ok(w16), Ok(h16)) = (u16::try_from(width), u16::try_from(height)) {
            let mut jpeg = Jpeg::new(w16, h16, gray, None, quality);
            jpeg.rows(rgb16)?;
            let mut encoded = Vec::new();
            jpeg.finish(&mut encoded).map_err(|e| e.to_string())?;
            let out = self.out.as_mut().ok_or("PDF writer already closed")?;
            self.offsets[img_id - 1] = out.pos;
            out.write_bytes(
                format!(
                    "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {space} /BitsPerComponent 8 /Filter /DCTDecode{mask_entry} /Length {} >>\nstream\n",
                    encoded.len()
                )
                .as_bytes(),
            )?;
            out.write_bytes(&encoded)?;
            out.write_bytes(b"\nendstream\nendobj\n")?;
            return Ok(());
        }
        // Fallback for extreme >65535-px layers: Flate.
        let ch = if gray { 1 } else { 3 };
        let mut raw = vec![0u8; width as usize * height as usize * ch];
        export_row(rgb16, gray, false, u16::to_ne_bytes, &mut raw);
        let compressed = crate::zlib_compress_fast(&raw)?;
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[img_id - 1] = out.pos;
        out.write_bytes(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {space} /BitsPerComponent 8 /Filter /FlateDecode{mask_entry} /Length {} >>\nstream\n",
                compressed.len()
            )
            .as_bytes(),
        )?;
        out.write_bytes(&compressed)?;
        out.write_bytes(b"\nendstream\nendobj\n")
    }

    /// Writes a page that shows `pictures` as `/Im0`, `/Im1`…; `image` writes the image object of
    /// the picture with the given number under the given object number.
    fn write_page(
        &mut self,
        page_mm: (f32, f32),
        pictures: &[PdfPicture],
        mut image: impl FnMut(&mut Self, usize, usize) -> Result<(), String>,
    ) -> Result<(), String> {
        let text_overlay = self.next_page_text.take();
        let page_id = self.alloc_obj();
        let img_ids: Vec<usize> = pictures.iter().map(|_| self.alloc_obj()).collect();
        let content_id = self.alloc_obj();
        self.page_ids.push(page_id);

        let pt = |mm: f32| mm / 25.4 * 72.0;
        let (mw, mh) = (pt(page_mm.0), pt(page_mm.1));
        let mut content = String::new();
        for (n, p) in pictures.iter().enumerate() {
            let (iw, ih) = (pt(p.size_mm.0), pt(p.size_mm.1));
            // PDF coordinates start at bottom-left.
            let (dx, dy) = (pt(p.offset_mm.0), mh - pt(p.offset_mm.1) - ih);
            content += &format!("q {iw:.3} 0 0 {ih:.3} {dx:.3} {dy:.3} cm /Im{n} Do Q\n");
        }
        let mut font_entries = Vec::new();
        if let Some(overlay) = text_overlay {
            let (text_ops, unicode_chars, used_winansi) = build_pdf_text_ops(&overlay, mh, self.pdf_a);
            if !text_ops.is_empty() {
                if used_winansi {
                    let f0 = self.ensure_text_font()?;
                    font_entries.push(format!("/F0 {f0} 0 R"));
                }
                for (chunk_idx, chunk) in unicode_chars.chunks(255).enumerate() {
                    let f_id = self.write_unicode_type3_font(chunk)?;
                    font_entries.push(format!("/F{} {f_id} 0 R", chunk_idx + 1));
                }
                content.push_str(&text_ops);
            }
        }
        let names: Vec<String> = img_ids.iter().enumerate().map(|(n, id)| format!("/Im{n} {id} 0 R")).collect();
        let font_res = if font_entries.is_empty() {
            String::new()
        } else {
            format!(" /Font << {} >>", font_entries.join(" "))
        };
        self.write_obj(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {mw:.3} {mh:.3}] /Resources << /XObject << {} >>{font_res} >> /Contents {content_id} 0 R >>",
                names.join(" ")
            )
            .as_bytes(),
        )?;
        for (n, &img_id) in img_ids.iter().enumerate() {
            image(self, n, img_id)?;
        }
        self.write_obj(
            content_id,
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes(),
        )
    }

    /// Writes a minimal glyphless Type 3 font + `/ToUnicode` CMap so non-WinAnsi Unicode
    /// characters (e.g. Greek, Cyrillic, CJK, Polish) remain selectable and copyable without
    /// embedding an external font file.
    fn write_unicode_type3_font(&mut self, chars: &[char]) -> Result<usize, String> {
        let count = chars.len().min(255);
        let empty_proc_id = self.alloc_obj();
        let empty_proc = b"600 0 d0";
        self.write_obj(
            empty_proc_id,
            format!("<< /Length {} >>\nstream\n{}\nendstream", empty_proc.len(), std::str::from_utf8(empty_proc).unwrap()).as_bytes(),
        )?;

        let mut char_procs = String::new();
        let mut diffs = String::from("1");
        let mut widths = Vec::with_capacity(count);
        let mut cmap_entries = String::new();
        for (i, &ch) in chars.iter().take(count).enumerate() {
            let code = i + 1;
            char_procs.push_str(&format!("/g{code} {empty_proc_id} 0 R "));
            diffs.push_str(&format!(" /g{code}"));
            widths.push("600");
            let mut u16buf = [0u16; 2];
            let hex: String = ch.encode_utf16(&mut u16buf).iter().map(|u| format!("{u:04X}")).collect();
            cmap_entries.push_str(&format!("<{code:02X}> <{hex}>\n"));
        }

        let cmap = format!(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /ShinScanUnicode def\n/CMapType 2 def\n1 begincodespacerange\n<01> <{count:02X}>\nendcodespacerange\n{count} beginbfchar\n{cmap_entries}endbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
        );
        let cmap_id = self.alloc_obj();
        self.write_obj(
            cmap_id,
            format!("<< /Length {} >>\nstream\n{cmap}endstream", cmap.len()).as_bytes(),
        )?;

        let font_id = self.alloc_obj();
        self.write_obj(
            font_id,
            format!(
                "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << {char_procs}>> /Encoding << /Type /Encoding /Differences [{diffs}] >> /FirstChar 1 /LastChar {count} /Widths [{}] /ToUnicode {cmap_id} 0 R >>",
                widths.join(" ")
            )
            .as_bytes(),
        )?;
        Ok(font_id)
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
        let (picture, page_mm) = PdfPicture::alone(width, height, phys_mm, sheet);
        self.write_page(page_mm, &[picture], |writer, _, img_id| {
            writer.write_flate_image(img_id, width, height, cs, |z| z.rows(raw_samples).map_err(|e| e.to_string())).map(|_| ())
        })
    }

    /// The indirect length object lets us compress directly to the file, with
    /// no page-sized compressed buffer or seeking back to patch the dictionary.
    fn write_flate_image(
        &mut self,
        img_id: usize,
        width: u32,
        height: u32,
        cs: PdfColorSpace,
        samples: impl FnOnce(&mut Packer<&mut CountingWriter<BufWriter<File>>>) -> Result<(), String>,
    ) -> Result<(usize, u64), String> {
        let (space, bpc, colors) = match cs {
            PdfColorSpace::DeviceRgb8 => (self.color_space_expr(false)?, 8, 3usize),
            PdfColorSpace::DeviceGray8 => (self.color_space_expr(true)?, 8, 1usize),
            PdfColorSpace::DeviceGray1 => ("/DeviceGray".to_owned(), 1, 1usize),
        };
        let shape = Shape { filter: bpc == 8, ..Shape::new(width, colors, bpc) };
        let length_id = self.alloc_obj();
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[img_id - 1] = out.pos;
        let decode_parms = if shape.filter {
            // 15: each row names its own PNG filter.
            format!(" /DecodeParms << /Predictor 15 /Colors {colors} /BitsPerComponent 8 /Columns {width} >>")
        } else {
            String::new()
        };
        out.write_bytes(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {space} /BitsPerComponent {bpc} /Filter /FlateDecode{decode_parms} /Length {length_id} 0 R >>\nstream\n"
            ).as_bytes(),
        )?;
        let start = out.pos;
        let mut z = Packer::new(&mut *out, shape).map_err(|e| e.to_string())?;
        samples(&mut z)?;
        z.finish().map_err(|e| e.to_string())?;
        let length = out.pos - start;
        out.write_bytes(b"\nendstream\nendobj\n")?;
        self.write_obj(length_id, length.to_string().as_bytes())?;
        Ok((length_id, length))
    }

    /// Takes the image just written, the last thing in the file, out again and writes it as JPEG.
    fn replace_with_jpeg(&mut self, img_id: usize, length_id: usize, picture: PdfPicture, gray: bool, jpeg: &[u8]) -> Result<(), String> {
        let space = self.color_space_expr(gray)?;
        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        let start = self.offsets[img_id - 1];
        out.inner.seek(SeekFrom::Start(start)).and_then(|_| out.inner.get_ref().set_len(start)).map_err(|e| e.to_string())?;
        out.pos = start;
        let PdfPicture { width, height, .. } = picture;
        out.write_bytes(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {space} /BitsPerComponent 8 /Filter /DCTDecode /Length {length_id} 0 R >>\nstream\n"
            )
            .as_bytes(),
        )?;
        out.write_bytes(jpeg)?;
        out.write_bytes(b"\nendstream\nendobj\n")?;
        self.write_obj(length_id, jpeg.len().to_string().as_bytes())
    }

    /// Finalizes the PDF, writes Catalog, Pages, optional Info, xref and trailer, syncs to disk,
    /// and atomically publishes the completed PDF at `dest`.
    pub fn finish(mut self, info: &[(&str, &str)]) -> Result<(), String> {
        if self.page_ids.is_empty() {
            return Err("no pages".into());
        }
        let kids: Vec<String> = self.page_ids.iter().map(|id| format!("{id} 0 R")).collect();

        let catalog_body = if self.pdf_a {
            let srgb_id = self.write_icc_stream(3, crate::icc::srgb_icc_profile())?;
            let xmp = build_pdf_a_xmp(info);
            let meta_id = self.alloc_obj();
            {
                let out = self.out.as_mut().ok_or("PDF writer already closed")?;
                self.offsets[meta_id - 1] = out.pos;
                out.write_bytes(
                    format!(
                        "{meta_id} 0 obj\n<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n",
                        xmp.len()
                    )
                    .as_bytes(),
                )?;
                out.write_bytes(xmp.as_bytes())?;
                out.write_bytes(b"\nendstream\nendobj\n")?;
            }
            format!(
                "<< /Type /Catalog /Pages 2 0 R /Metadata {meta_id} 0 R /OutputIntents [ << /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB IEC61966-2.1) /RegistryName (http://www.color.org) /Info (sRGB IEC61966-2.1) /DestOutputProfile {srgb_id} 0 R >> ] >>"
            )
        } else {
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned()
        };
        self.write_obj(1, catalog_body.as_bytes())?;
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
        let id_entry = if self.pdf_a {
            let h1 = crc32_bytes(&xref.to_le_bytes());
            let h2 = crc32_bytes(&(self.page_ids.len() as u64).to_le_bytes());
            let h3 = crc32_bytes(&(self.offsets.len() as u64).to_le_bytes());
            let h4 = crc32_bytes(self.dest.to_string_lossy().as_bytes());
            let id_hex = format!("{h1:08X}{h2:08X}{h3:08X}{h4:08X}");
            format!(" /ID [<{id_hex}> <{id_hex}>]")
        } else {
            String::new()
        };
        out.write_bytes(format!("xref\n0 {}\n0000000000 65535 f \n", self.offsets.len() + 1).as_bytes())?;
        for o in &self.offsets {
            out.write_bytes(format!("{o:010} 00000 n \n").as_bytes())?;
        }
        out.write_bytes(format!("trailer\n<< /Size {} /Root 1 0 R{info_ref}{id_entry} >>\nstartxref\n{xref}\n%%EOF\n", self.offsets.len() + 1).as_bytes())?;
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

/// Maps a Unicode scalar value to its WinAnsiEncoding (Windows-1252) byte when representable.
fn winansi_byte(c: char) -> Option<u8> {
    let u = c as u32;
    if (0x20..=0x7E).contains(&u) || (0xA0..=0xFF).contains(&u) {
        return Some(u as u8);
    }
    match c {
        '€' => Some(0x80), '‚' => Some(0x82), 'ƒ' => Some(0x83), '„' => Some(0x84),
        '…' => Some(0x85), '†' => Some(0x86), '‡' => Some(0x87), 'ˆ' => Some(0x88),
        '‰' => Some(0x89), 'Š' => Some(0x8A), '‹' => Some(0x8B), 'Œ' => Some(0x8C),
        'Ž' => Some(0x8E), '‘' => Some(0x91), '’' => Some(0x92), '“' => Some(0x93),
        '”' => Some(0x94), '•' => Some(0x95), '–' => Some(0x96), '—' => Some(0x97),
        '˜' => Some(0x98), '™' => Some(0x99), 'š' => Some(0x9A), '›' => Some(0x9B),
        'œ' => Some(0x9C), 'ž' => Some(0x9E), 'Ÿ' => Some(0x9F),
        _ => None,
    }
}

/// Approximate Standard-14 Helvetica advance width in ems for tighter `Tz` word alignment.
fn helvetica_advance_em(c: char) -> f32 {
    match c {
        'i' | 'l' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 0.28,
        'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '-' | '/' | ' ' => 0.33,
        'I' | 'J' | 's' | 'z' => 0.45,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.84,
        'A'..='Z' => 0.68,
        _ => 0.56,
    }
}

fn push_pdf_literal_byte(out: &mut String, b: u8) {
    match b {
        b'(' | b')' | b'\\' => {
            out.push('\\');
            out.push(b as char);
        }
        0x20..=0x7E => out.push(b as char),
        _ => out.push_str(&format!("\\{b:03o}")),
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Builds a PDF/A-2b compliant uncompressed UTF-8 XMP metadata packet (`pdfaid:part=2`,
/// `pdfaid:conformance=B`) synchronized with any kept PDF Info dictionary entries.
fn build_pdf_a_xmp(info: &[(&str, &str)]) -> String {
    let find = |key: &str| {
        info.iter()
            .find(|(k, v)| *k == key && !v.trim().is_empty())
            .map(|(_, v)| xml_escape(v.trim()))
    };
    let mut dc = String::new();
    if let Some(title) = find("Title") {
        dc.push_str(&format!(
            "      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title>\n"
        ));
    }
    if let Some(author) = find("Author") {
        dc.push_str(&format!(
            "      <dc:creator><rdf:Seq><rdf:li>{author}</rdf:li></rdf:Seq></dc:creator>\n"
        ));
    }
    if let Some(subject) = find("Subject") {
        dc.push_str(&format!(
            "      <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{subject}</rdf:li></rdf:Alt></dc:description>\n"
        ));
    }
    let pdf_kw = find("Keywords").map_or_else(String::new, |kw| {
        format!("      <pdf:Keywords>{kw}</pdf:Keywords>\n")
    });
    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
        xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"\n\
        xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
        xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
        xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n\
      <pdfaid:part>2</pdfaid:part>\n\
      <pdfaid:conformance>B</pdfaid:conformance>\n\
      <xmp:CreatorTool>ShinScan</xmp:CreatorTool>\n\
{dc}{pdf_kw}    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n"
    )
}

/// Builds PDF `BT ... 3 Tr ... ET` invisible text operators mapped from pixel space into PDF
/// bottom-left user-space points, returning `(content_ops, type3_unicode_chars, used_winansi)`.
/// When `embed_all_fonts` is `true` (PDF/A-2b), every character is routed through self-contained
/// embedded glyphless Type 3 fonts (`/F1`, `/F2`, …) so zero unembedded Standard-14 fonts are referenced.
fn build_pdf_text_ops(overlay: &PdfTextOverlay, page_h_pt: f32, embed_all_fonts: bool) -> (String, Vec<char>, bool) {
    let pt = |mm: f32| mm / 25.4 * 72.0;
    let [ox_mm, oy_mm, rw_mm, rh_mm] = overlay.rect_mm;
    let (dx, iw, ih) = (pt(ox_mm), pt(rw_mm), pt(rh_mm));
    let dy = page_h_pt - pt(oy_mm) - ih;
    let (img_w, img_h) = (overlay.page.width.max(1) as f32, overlay.page.height.max(1) as f32);

    let mut unicode_chars: Vec<char> = Vec::new();
    let mut used_winansi = false;
    let mut ops = String::new();
    let mut any = false;
    let intern_t3 = |chars: &mut Vec<char>, c: char| -> (usize, usize) {
        let idx = if let Some(pos) = chars.iter().position(|&u| u == c) {
            pos
        } else {
            chars.push(c);
            chars.len() - 1
        };
        let font_idx = idx / 255 + 1;
        let code = idx % 255 + 1;
        (font_idx, code)
    };
    for line in &overlay.page.lines {
        let non_empty: Vec<&OcrWord> = line.words.iter().filter(|w| !w.text.trim().is_empty() && w.rect[2] > 0.0 && w.rect[3] > 0.0).collect();
        if non_empty.is_empty() {
            continue;
        }
        if !any {
            ops.push_str("BT\n3 Tr\n");
            any = true;
        }
        for (wi, word) in non_empty.iter().enumerate() {
            let [rx, ry, rw, rh] = word.rect;
            let wx = dx + (rx / img_w) * iw;
            let ww = (rw / img_w) * iw;
            let wh = (rh / img_h) * ih;
            if !wx.is_finite() || !ww.is_finite() || !wh.is_finite() || ww <= 0.1 || wh <= 0.1 {
                continue;
            }
            let baseline_y = dy + ih - ((ry + rh * 0.85) / img_h) * ih;
            let fs = (wh * 0.90).clamp(1.0, 400.0);
            let trail_space = wi + 1 < non_empty.len();

            let use_winansi = !embed_all_fonts && word.text.chars().all(|c| winansi_byte(c).is_some());
            if use_winansi {
                used_winansi = true;
                let adv_em: f32 = word.text.chars().map(helvetica_advance_em).sum::<f32>().max(0.2);
                let tz = ((ww / (fs * adv_em)) * 100.0).clamp(10.0, 1000.0);
                let mut lit = String::with_capacity(word.text.len() + 4);
                for c in word.text.chars() {
                    if let Some(b) = winansi_byte(c) {
                        push_pdf_literal_byte(&mut lit, b);
                    }
                }
                if trail_space {
                    lit.push(' ');
                }
                ops.push_str(&format!("/F0 {fs:.2} Tf {tz:.1} Tz 1 0 0 1 {wx:.2} {baseline_y:.2} Tm ({lit}) Tj\n"));
            } else {
                let total_chars = word.text.chars().count();
                if total_chars == 0 {
                    continue;
                }
                let adv_em = (total_chars as f32 * 0.6).max(0.2);
                let tz = ((ww / (fs * adv_em)) * 100.0).clamp(10.0, 1000.0);
                ops.push_str(&format!("1 0 0 1 {wx:.2} {baseline_y:.2} Tm {tz:.1} Tz "));
                let mut cur_font = 0usize;
                let mut hex = String::new();
                let flush_run = |ops: &mut String, font: usize, hex: &mut String| {
                    if !hex.is_empty() {
                        ops.push_str(&format!("/F{font} {fs:.2} Tf <{hex}> Tj "));
                        hex.clear();
                    }
                };
                for c in word.text.chars() {
                    let (fi, code) = intern_t3(&mut unicode_chars, c);
                    if cur_font != 0 && fi != cur_font {
                        flush_run(&mut ops, cur_font, &mut hex);
                    }
                    cur_font = fi;
                    hex.push_str(&format!("{code:02X}"));
                }
                if trail_space && embed_all_fonts {
                    let (fi, code) = intern_t3(&mut unicode_chars, ' ');
                    if cur_font != 0 && fi != cur_font {
                        flush_run(&mut ops, cur_font, &mut hex);
                    }
                    cur_font = fi;
                    hex.push_str(&format!("{code:02X}"));
                }
                flush_run(&mut ops, cur_font, &mut hex);
                ops.push('\n');
                if trail_space && !embed_all_fonts {
                    used_winansi = true;
                    let space_x = wx + ww;
                    ops.push_str(&format!("/F0 {fs:.2} Tf 100.0 Tz 1 0 0 1 {space_x:.2} {baseline_y:.2} Tm ( ) Tj\n"));
                }
            }
        }
    }
    if any {
        ops.push_str("ET\n");
    }
    (ops, unicode_chars, used_winansi)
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

    #[test]
    fn native_master_save_verify_and_reload_preserve_exact_samples_and_detect_corruption() {
        use crate::{NativeImage, NativePixelLayout, SourceColorModel, SourceFacts};
        let dir = std::env::temp_dir().join(format!("shinscan-native-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cases = [
            ("g8.png", 8u8, SourceColorModel::Gray, NativePixelLayout::Gray8),
            ("r8.png", 8, SourceColorModel::Rgb, NativePixelLayout::Rgb8),
            ("g16.tif", 16, SourceColorModel::Gray, NativePixelLayout::Gray16),
            ("r16.tif", 16, SourceColorModel::Rgb, NativePixelLayout::Rgb16),
            ("r16.png", 16, SourceColorModel::Rgb, NativePixelLayout::Rgb16),
        ];

        for (file, bits, model, want_layout) in cases {
            let (w, h) = (19u32, 23u32);
            let mut data = vec![65_535u16; (w * h * 4) as usize];
            for (i, px) in data.chunks_exact_mut(4).enumerate() {
                if bits == 8 {
                    let r = ((i * 11) % 256) as u16 * 257;
                    let g = if model == SourceColorModel::Gray { r } else { ((i * 17 + 3) % 256) as u16 * 257 };
                    let b = if model == SourceColorModel::Gray { r } else { ((i * 23 + 7) % 256) as u16 * 257 };
                    px[0] = r;
                    px[1] = g;
                    px[2] = b;
                } else {
                    let r = 500 + ((i * 41) % 60_000) as u16;
                    let g = if model == SourceColorModel::Gray { r } else { 700 + ((i * 53) % 60_000) as u16 };
                    let b = if model == SourceColorModel::Gray { r } else { 900 + ((i * 67) % 60_000) as u16 };
                    px[0] = r;
                    px[1] = g;
                    px[2] = b;
                }
            }
            let img = Image16 { width: w, height: h, data, srgb: true };
            let facts = SourceFacts::confirmed(600.0, bits, model, "test");
            let native = NativeImage::from_rgba16_with_facts(&img, &facts);
            assert_eq!(native.layout, want_layout, "layout for {file}");

            let path = dir.join(file);
            let dpi = (600.0, 300.0);
            let (fmt, bytes) = save_original_native(&path, &native, bits, Some(dpi), model != SourceColorModel::Rgb).unwrap();
            assert!(bytes > 0);
            verify_master_native(&path, &native, fmt, dpi).unwrap();
            let crc = crc32_file(&path).unwrap();

            let (reloaded, rmeta) = load_master_native(&path, (w, h), Some(crc), true).unwrap();
            assert_eq!(reloaded.layout, want_layout, "reloaded layout for {file}");
            assert_eq!(reloaded.to_rgba16().unwrap().data, img.data, "exact samples for {file}");
            assert!((rmeta.dpi_x - 600.0).abs() < 0.5 && (rmeta.dpi_y - 300.0).abs() < 0.5);

            // Corrupt CRC32 must fail explicitly.
            assert!(load_master_native(&path, (w, h), Some(crc ^ 1), true).unwrap_err().contains("integrity"));
            // Wrong dimensions must fail explicitly.
            assert!(load_master_native(&path, (w + 1, h), Some(crc), true).unwrap_err().contains("dimensions"));
        }

        // One wrong sample must fail, in any block, strip and channel, and so must a wrong size,
        // depth or resolution.
        for (layout, ext, bits) in [
            (NativePixelLayout::Rgb8, "png", 8u8),
            (NativePixelLayout::Gray8, "png", 8),
            (NativePixelLayout::Rgb16, "tif", 16),
            (NativePixelLayout::Gray16, "tif", 16),
            (NativePixelLayout::Rgba16, "png", 16),
        ] {
            let (w, h) = (601u32, 1999u32);
            let n = (w * h) as usize * layout.bytes_per_pixel();
            let mut bytes: Vec<u8> = (0..n).map(|i| (i * i / 977) as u8).collect();
            if layout == NativePixelLayout::Rgba16 {
                bytes.chunks_exact_mut(8).for_each(|p| p[6..].fill(0xFF));
            }
            let mut native = NativeImage::from_raw(w, h, layout, true, bytes).unwrap();
            let path = dir.join(format!("checked.{ext}"));
            let gray = layout.channels() == 1;
            let (format, size, crc) = save_original_verified(&path, &native, bits, (600.0, 600.0), gray).unwrap();
            assert_eq!((size, crc), (path.metadata().unwrap().len(), crc32_file(&path).unwrap()));
            assert!(verify_master_native(&path, &native, format, (600.0, 300.0)).is_err());
            for at in (0..n).step_by(n / 60 + 1).chain([0, n - layout.bytes_per_pixel()]) {
                if layout == NativePixelLayout::Rgba16 && at % 8 > 5 {
                    continue;
                }
                native.bytes[at] ^= 1;
                assert!(verify_master_native(&path, &native, format, (600.0, 600.0)).unwrap_err().contains("samples differ"), "{layout:?} byte {at}");
                native.bytes[at] ^= 1;
            }
            verify_master_native(&path, &native, format, (600.0, 600.0)).unwrap();
            native.height -= 1;
            assert!(verify_master_native(&path, &native, format, (600.0, 600.0)).is_err());
        }

        // Originals from before the blocks are read and checked as ever.
        let (w, h) = (97u32, 61u32);
        let bytes: Vec<u8> = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
        let native = NativeImage::from_raw(w, h, NativePixelLayout::Rgb8, true, bytes).unwrap();
        let old = dir.join("old.png");
        let mut enc = png::Encoder::new(File::create(&old).unwrap(), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_pixel_dims(Some(png::PixelDimensions { xppu: 11811, yppu: 11811, unit: png::Unit::Meter }));
        let mut enc = enc.write_header().unwrap();
        enc.write_image_data(&native.bytes).unwrap();
        enc.finish().unwrap();
        verify_master_native(&old, &native, MasterFormat::Png8Rgb, (300.0, 300.0)).unwrap();
        let (back, facts) = load_master_native(&old, (w, h), Some(crc32_file(&old).unwrap()), true).unwrap();
        assert!(back == native && (facts.dpi_x - 300.0).abs() < 0.01);

        // Missing file must fail explicitly.
        assert!(load_master_native(&dir.join("missing.png"), (10, 10), None, true).unwrap_err().contains("missing"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rows of a page: soft paper with grain and dark marks, or flat paper with the same marks.
    fn paper(w: usize, h: usize, gray: bool, grain: bool) -> Vec<u16> {
        let mut seed = 7u32;
        let mut out = Vec::with_capacity(w * h * 3);
        for i in 0..w * h {
            let (x, y) = (i % w, i / w);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = if y % 40 < 6 && x % 23 < 9 { 40 } else { 225 } + if grain { (seed >> 16) as u16 % 9 + (y * 12 / h) as u16 } else { 0 };
            out.extend(if gray { [v; 3] } else { [v, v - 10, v - 30] }.map(|v| v * 257));
        }
        out
    }

    /// The PDF of these pages, after checking that every object is where the table says.
    fn pdf_of(pages: &[(usize, usize, bool, Vec<u16>)], quality: Option<u8>) -> Vec<u8> {
        let path = std::env::temp_dir().join(format!("shinscan-pdfjpeg-{}-{}.pdf", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        let mut writer = PdfStreamWriter::new(&path).unwrap();
        writer.set_jpeg_quality(quality);
        for (w, h, gray, rows) in pages {
            // Bands of an odd height, as an export hands them over.
            writer
                .write_page_rgb16_streamed(*w as u32, *h as u32, (100.0, 100.0), None, *gray, |sink| {
                    rows.chunks(w * 3 * 13).enumerate().try_for_each(|(i, band)| sink(i * 13, i * 13 + band.len() / (w * 3), band))
                })
                .unwrap();
        }
        writer.finish(&[("Title", "x")]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let find = |from: usize, what: &[u8]| from + bytes[from..].windows(what.len()).position(|b| b == what).unwrap();
        let tail = String::from_utf8_lossy(&bytes[bytes.len() - 60..]).into_owned();
        let xref: usize = tail.lines().rev().nth(1).unwrap().parse().unwrap();
        let table = String::from_utf8_lossy(&bytes[xref..]).into_owned();
        assert!(table.starts_with("xref"));
        let mut end = find(0, b"1 0 obj").min(bytes.len());
        for (n, line) in table.lines().skip(3).take_while(|l| l.ends_with(" n ")).enumerate() {
            let at: usize = line[..10].parse().unwrap();
            assert!(bytes[at..].starts_with(format!("{} 0 obj\n", n + 1).as_bytes()), "object {}", n + 1);
            end = end.max(at);
        }
        assert!(end < xref);
        bytes
    }

    /// The streams of the images in a PDF, with what their dictionaries say.
    fn images_of(pdf: &[u8]) -> Vec<(String, Vec<u8>)> {
        let find = |from: usize, what: &[u8]| pdf[from..].windows(what.len()).position(|b| b == what).map(|i| from + i);
        let (mut out, mut from) = (Vec::new(), 0);
        while let Some(at) = find(from, b"/Subtype /Image") {
            let start = find(at, b"stream\n").unwrap() + 7;
            let dict = String::from_utf8_lossy(&pdf[at..start]).into_owned();
            // The length is the object right after the stream.
            let length: usize = {
                let id = dict.split("/Length ").nth(1).unwrap().split(' ').next().unwrap();
                let obj = find(start, format!("\nendobj\n{id} 0 obj\n").as_bytes()).unwrap() + 15 + id.len();
                String::from_utf8_lossy(&pdf[obj..obj + 12]).lines().next().unwrap().parse().unwrap()
            };
            assert!(pdf[start + length..].starts_with(b"\nendstream\nendobj\n"));
            out.push((dict, pdf[start..start + length].to_vec()));
            from = start + length;
        }
        out
    }

    #[test]
    fn a_smaller_pdf_holds_scans_as_jpeg_that_look_the_same() {
        let (w, h) = (301, 403);
        let pages: Vec<_> = [false, true].map(|gray| (w, h, gray, paper(w, h, gray, true))).into();
        let (plain, small) = (pdf_of(&pages, None), pdf_of(&pages, Some(PDF_JPEG_QUALITY)));
        assert!(small.len() * 2 < plain.len(), "{} and {}", small.len(), plain.len());
        let images = images_of(&small);
        assert_eq!(images.len(), 2);
        for ((dict, jpeg), (_, _, gray, rows)) in images.iter().zip(&pages) {
            assert!(dict.contains("/DCTDecode") && dict.contains(if *gray { "/DeviceGray" } else { "/DeviceRGB" }), "{dict}");
            let mut decoder = jpeg_decoder::Decoder::new(&jpeg[..]);
            let pixels = decoder.decode().unwrap();
            let info = decoder.info().unwrap();
            assert_eq!((info.width as usize, info.height as usize), (w, h));
            let step = if *gray { 3 } else { 1 };
            let off: u64 = pixels.iter().zip(rows.iter().step_by(step)).map(|(&a, &b)| a.abs_diff((b / 257) as u8) as u64).sum();
            assert!(off < pixels.len() as u64 * 4, "mean error {}", off as f32 / pixels.len() as f32);
        }
    }

    #[test]
    fn a_pdf_stays_lossless_unless_asked_and_where_jpeg_would_not_help() {
        let scan = || (301, 403, false, paper(301, 403, false, true));
        let flat = || (301, 403, true, paper(301, 403, true, false));
        // JPEG ends at 65,535 rows.
        let long = || (8, 65_600, true, paper(8, 65_600, true, true));
        assert!(images_of(&pdf_of(&[scan(), flat()], None)).iter().all(|(d, _)| d.contains("/FlateDecode")));
        // Clean marks on flat paper are smaller without loss, and then nothing at all changes.
        for page in [flat, long] {
            assert!(pdf_of(&[page()], Some(PDF_JPEG_QUALITY)) == pdf_of(&[page()], None));
        }
        // Each image decides for itself, and the ones around a JPEG are not touched.
        let (mixed, plain) = (images_of(&pdf_of(&[flat(), scan(), flat()], Some(PDF_JPEG_QUALITY))), images_of(&pdf_of(&[flat()], None)));
        assert!(mixed[1].0.contains("/DCTDecode") && mixed[0].1 == plain[0].1 && mixed[2].1 == plain[0].1);
    }

    #[test]
    fn searchable_pdf_embeds_invisible_winansi_and_unicode_text_with_embed_sheet_coords() {
        let dir = std::env::temp_dir().join(format!("shinscan-searchable-pdf-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("searchable.pdf");
        let _ = std::fs::remove_file(&path);

        let (w, h) = (300u32, 200u32);
        let rgb16 = vec![60_000u16; w as usize * h as usize * 3];
        let phys_mm = (85.6f32, 54.0f32);
        let sheet = PdfSheet { size_mm: (210.0, 297.0), offset_mm: (62.2, 121.5) };
        let overlay = PdfTextOverlay {
            page: OcrPage {
                width: w,
                height: h,
                lines: vec![
                    OcrLine {
                        words: vec![
                            OcrWord { text: "INVOICE".into(), rect: [30.0, 20.0, 120.0, 24.0] },
                            OcrWord { text: "€120.50".into(), rect: [165.0, 20.0, 100.0, 24.0] },
                        ],
                    },
                    OcrLine {
                        words: vec![OcrWord { text: "Σύνολο".into(), rect: [30.0, 80.0, 110.0, 24.0] }],
                    },
                ],
            },
            rect_mm: [sheet.offset_mm.0, sheet.offset_mm.1, phys_mm.0, phys_mm.1],
        };

        let mut writer = PdfStreamWriter::new(&path).unwrap();
        writer.set_next_page_text(Some(overlay));
        writer.write_page_rgb16(w, h, &rgb16, phys_mm, Some(sheet), Some(false)).unwrap();
        writer.finish(&[]).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("3 Tr"), "invisible text rendering mode 3 Tr missing");
        assert!(text.contains("/BaseFont /Helvetica /Encoding /WinAnsiEncoding"));
        assert!(text.contains("(INVOICE ) Tj"));
        assert!(text.contains("(\\200120.50) Tj"), "WinAnsi Euro sign (0x80 = \\200) missing");
        assert!(text.contains("/Subtype /Type3") && text.contains("/ToUnicode"), "Unicode Type3 fallback missing");
        assert!(text.contains("<03A3>"), "Greek capital Sigma U+03A3 missing in ToUnicode CMap");
        // Verify Embed offset shifted X beyond 176 pt (62.2 mm = 176.3 pt).
        assert!(text.contains("1 0 0 1 200."), "expected Embed-shifted x coordinate (~200.6 pt), got:\n{text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multipage_tiff_and_icc_profiles_round_trip_across_png_jpeg_tiff_and_pdfa2b() {
        let dir = std::env::temp_dir().join(format!("shinscan-p4-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let icc = crate::icc::srgb_icc_profile();

        // 1. Multi-page TIFF (3 pages: RGB16, Gray8, RGB8) with ICC tag 34675 on page 1.
        let mtif = dir.join("multi.tif");
        let p1: Vec<u16> = (0..24 * 16 * 3).map(|i| ((i * 257) % 65535) as u16).collect();
        let p2: Vec<u16> = vec![32_896u16; 20 * 12 * 3];
        let p3: Vec<u16> = vec![10_000, 40_000, 60_000].into_iter().cycle().take(16 * 10 * 3).collect();
        {
            let mut w = TiffStreamWriter::new(&mtif).unwrap();
            w.write_page_streamed(24, 16, Some((300.0, 300.0)), true, false, Some(icc), |s| s(0, 16, &p1)).unwrap();
            w.write_page_streamed(20, 12, Some((600.0, 600.0)), false, true, Some(crate::icc::gray_srgb_icc_profile()), |s| s(0, 12, &p2)).unwrap();
            w.write_page_streamed(16, 10, Some((200.0, 200.0)), false, false, Some(icc), |s| s(0, 10, &p3)).unwrap();
            w.finish().unwrap();
        }
        assert_eq!(tiff_page_count(&mtif).unwrap(), 3);
        let loaded = load_tiff_native_pages(&mtif).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].0.size(), (24, 16));
        assert_eq!(loaded[0].1.bits_per_sample, 16);
        assert_eq!(loaded[0].1.icc_profile.as_deref(), Some(icc));
        assert_eq!(loaded[1].0.size(), (20, 12));
        assert_eq!(loaded[1].1.color_model, SourceColorModel::Gray);
        assert_eq!(loaded[1].1.icc_profile.as_deref(), Some(crate::icc::gray_srgb_icc_profile()));
        assert_eq!(loaded[2].0.size(), (16, 10));
        assert!((loaded[2].1.dpi() - 200.0).abs() < 0.5);

        // 2. PNG iCCP and JPEG APP2 ICC embedding round-trip.
        let png_path = dir.join("icc.png");
        save_png8_streamed_icc(&png_path, 24, 16, Some((300.0, 300.0)), false, Some(icc), |s| s(0, 16, &p1)).unwrap();
        assert_eq!(crate::icc::extract_png_icc(&std::fs::read(&png_path).unwrap()).as_deref(), Some(icc));

        let jpg_path = dir.join("icc.jpg");
        save_jpeg_streamed_icc(&jpg_path, 24, 16, Some((300.0, 300.0)), 92, false, Some(icc), |s| s(0, 16, &p1)).unwrap();
        assert_eq!(crate::icc::extract_jpeg_icc(&std::fs::read(&jpg_path).unwrap()).as_deref(), Some(icc));

        // 3. Archival PDF/A-2b + Searchable PDF: PDF 1.7, OutputIntents, XMP pdfaid:part=2, /ID, zero unembedded Helvetica!
        let pdfa_path = dir.join("archive.pdf");
        let mut pw = PdfStreamWriter::new_with_pdf_a(&pdfa_path, true).unwrap();
        pw.set_next_page_text(Some(PdfTextOverlay {
            page: OcrPage {
                width: 24,
                height: 16,
                lines: vec![OcrLine {
                    words: vec![OcrWord { text: "Archive2026".into(), rect: [2.0, 2.0, 18.0, 8.0] }],
                }],
            },
            rect_mm: [0.0, 0.0, 50.0, 40.0],
        }));
        pw.write_page_rgb16(24, 16, &p1, (50.0, 40.0), None, Some(false)).unwrap();
        pw.finish(&[("Title", "Archival Scan"), ("Author", "Gary")]).unwrap();
        let pdf_bytes = std::fs::read(&pdfa_path).unwrap();
        let pdf_text = String::from_utf8_lossy(&pdf_bytes);
        assert!(pdf_text.starts_with("%PDF-1.7\n"), "PDF/A-2b must use PDF 1.7 header");
        assert!(pdf_text.contains("/S /GTS_PDFA1") && pdf_text.contains("/DestOutputProfile"));
        assert!(pdf_text.contains("<pdfaid:part>2</pdfaid:part>") && pdf_text.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
        assert!(pdf_text.contains("Archival Scan") && pdf_text.contains("Gary"));
        assert!(pdf_text.contains("/ID [<"), "PDF/A-2b requires trailer /ID");
        assert!(!pdf_text.contains("/BaseFont /Helvetica"), "PDF/A-2b searchable text must embed Type3 fonts, not unembedded Helvetica");
        assert!(pdf_text.contains("/Subtype /Type3") && pdf_text.contains("/ToUnicode"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
