//! Writing output files: atomic staging, row-streamed PNG/TIFF, and page-at-a-time streaming PDF.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::Image16;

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

/// Samples a small set of representative 8-bit rows (`sample_h` rows of `w * (1|3)` bytes) to
/// choose between `png::Filter::Adaptive` (default), `NoFilter`, and `Sub`. Defaults to
/// `Adaptive` when the sample is empty, tiny, or inconclusive (< 2% improvement).
fn choose_png_filter_from_sample(w: u32, gray: bool, sample: &[u8], sample_h: u32) -> png::Filter {
    let ch = if gray { 1usize } else { 3usize };
    let expected = w as usize * sample_h as usize * ch;
    if w < 16 || sample_h < 4 || sample.len() != expected {
        return png::Filter::Adaptive;
    }
    let measure = |filt: png::Filter| -> Option<usize> {
        let mut buf = Vec::new();
        let mut enc = png::Encoder::new(&mut buf, w, sample_h);
        enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(filt);
        let mut wr = enc.write_header().ok()?;
        wr.write_image_data(sample).ok()?;
        wr.finish().ok()?;
        Some(buf.len())
    };
    let (Some(sz_ad), Some(sz_no), Some(sz_sub)) = (
        measure(png::Filter::Adaptive),
        measure(png::Filter::NoFilter),
        measure(png::Filter::Sub),
    ) else {
        return png::Filter::Adaptive;
    };
    if sz_no * 100 < sz_ad * 98 && sz_no <= sz_sub {
        png::Filter::NoFilter
    } else if sz_sub * 100 < sz_ad * 98 {
        png::Filter::Sub
    } else {
        png::Filter::Adaptive
    }
}

/// Samples up to 3 × 8-row 8-bit strips at 20%, 50%, 80% height from an `&[u16]` RGB16 buffer.
fn sample_rgb16_u8_rows(w: u32, h: u32, rgb16: &[u16], gray: bool) -> (Vec<u8>, u32) {
    let (wu, hu) = (w as usize, h as usize);
    if wu == 0 || hu == 0 {
        return (Vec::new(), 0);
    }
    let strip_h = 8usize.min(hu);
    let starts: Vec<usize> = if hu <= strip_h * 3 {
        vec![0]
    } else {
        vec![(hu * 20 / 100).min(hu - strip_h), (hu * 50 / 100).min(hu - strip_h), (hu * 80 / 100).min(hu - strip_h)]
    };
    let rows_total = if hu <= strip_h * 3 { hu } else { strip_h * starts.len() };
    let mut out = Vec::with_capacity(rows_total * wu * if gray { 1 } else { 3 });
    let mut push_row = |y: usize| {
        let src = &rgb16[y * wu * 3..(y + 1) * wu * 3];
        if gray {
            for p in src.chunks_exact(3) {
                out.push(((p[0] as u32 + 128) / 257) as u8);
            }
        } else {
            for &v in src {
                out.push(((v as u32 + 128) / 257) as u8);
            }
        }
    };
    if hu <= strip_h * 3 {
        for y in 0..hu {
            push_row(y);
        }
    } else {
        for s in starts {
            for y in s..s + strip_h {
                push_row(y);
            }
        }
    }
    (out, rows_total as u32)
}

/// Samples up to 3 × 8-row 8-bit strips at 20%, 50%, 80% height from a [`crate::NativeImage`].
fn sample_native_u8_rows(native: &crate::NativeImage, gray: bool) -> (Vec<u8>, u32) {
    let (wu, hu) = (native.width as usize, native.height as usize);
    if wu == 0 || hu == 0 {
        return (Vec::new(), 0);
    }
    let strip_h = 8usize.min(hu);
    let starts: Vec<usize> = if hu <= strip_h * 3 {
        vec![0]
    } else {
        vec![(hu * 20 / 100).min(hu - strip_h), (hu * 50 / 100).min(hu - strip_h), (hu * 80 / 100).min(hu - strip_h)]
    };
    let rows_total = if hu <= strip_h * 3 { hu } else { strip_h * starts.len() };
    let mut out = Vec::with_capacity(rows_total * wu * if gray { 1 } else { 3 });
    let mut push_row = |y: usize| {
        if gray && native.layout == crate::NativePixelLayout::Gray8 {
            out.extend_from_slice(&native.bytes[y * wu..(y + 1) * wu]);
        } else if !gray && native.layout == crate::NativePixelLayout::Rgb8 {
            out.extend_from_slice(&native.bytes[y * wu * 3..(y + 1) * wu * 3]);
        } else if gray {
            for x in 0..wu {
                out.push((native.pixel_rgba16(x, y)[0] / 257) as u8);
            }
        } else {
            for x in 0..wu {
                let p = native.pixel_rgba16(x, y);
                out.push((p[0] / 257) as u8);
                out.push((p[1] / 257) as u8);
                out.push((p[2] / 257) as u8);
            }
        }
    };
    if hu <= strip_h * 3 {
        for y in 0..hu {
            push_row(y);
        }
    } else {
        for s in starts {
            for y in s..s + strip_h {
                push_row(y);
            }
        }
    }
    (out, rows_total as u32)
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

/// Samples representative 8-bit rows to decide whether PDF Flate with PNG Up predictor
/// (`/DecodeParms << /Predictor 12 /Colors C /BitsPerComponent 8 /Columns W >>`) beats plain
/// Flate by at least 3%. Defaults to `false` on inconclusive or noisy inputs.
fn should_use_pdf_up_predictor(w: u32, gray: bool, sample: &[u8]) -> bool {
    let ch = if gray { 1usize } else { 3usize };
    let stride = w as usize * ch;
    if w < 16 || stride == 0 || sample.len() < stride * 4 || sample.len() % stride != 0 {
        return false;
    }
    let mut z_raw = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    if z_raw.write_all(sample).is_err() {
        return false;
    }
    let Ok(c_raw) = z_raw.finish() else { return false };

    let mut z_up = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let mut prev = vec![0u8; stride];
    let mut filt = vec![0u8; stride + 1];
    filt[0] = 2; // PNG Up filter
    for row in sample.chunks_exact(stride) {
        for i in 0..stride {
            filt[i + 1] = row[i].wrapping_sub(prev[i]);
        }
        if z_up.write_all(&filt).is_err() {
            return false;
        }
        prev.copy_from_slice(row);
    }
    let Ok(c_up) = z_up.finish() else { return false };
    c_up.len() * 100 < c_raw.len() * 97
}

/// Streaming row-buffered writer applying PNG Up filter (`0x02` + `row[i] - prev[i]`) for PDF
/// `/Predictor 12` Flate streams with only `2 * stride` bytes of scratch memory.
struct PngUpWriter<W: Write> {
    inner: W,
    stride: usize,
    prev: Vec<u8>,
    cur: Vec<u8>,
    out: Vec<u8>,
}

impl<W: Write> PngUpWriter<W> {
    fn new(inner: W, stride: usize) -> Self {
        let mut out = vec![0u8; stride + 1];
        out[0] = 2;
        Self { inner, stride, prev: vec![0u8; stride], cur: Vec::with_capacity(stride), out }
    }

    fn emit_row(&mut self, row: &[u8]) -> std::io::Result<()> {
        for i in 0..self.stride {
            self.out[i + 1] = row[i].wrapping_sub(self.prev[i]);
        }
        self.prev.copy_from_slice(row);
        self.inner.write_all(&self.out)
    }

    fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for PngUpWriter<W> {
    fn write(&mut self, mut buf: &[u8]) -> std::io::Result<usize> {
        let total = buf.len();
        while !buf.is_empty() {
            if self.cur.is_empty() && buf.len() >= self.stride {
                self.emit_row(&buf[..self.stride])?;
                buf = &buf[self.stride..];
            } else {
                let need = self.stride - self.cur.len();
                let take = need.min(buf.len());
                self.cur.extend_from_slice(&buf[..take]);
                buf = &buf[take..];
                if self.cur.len() == self.stride {
                    let row = std::mem::take(&mut self.cur);
                    self.emit_row(&row)?;
                    self.cur = row;
                    self.cur.clear();
                }
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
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

/// Inspects a [`crate::NativeImage`] in one allocation-free pass to determine whether it can be
/// stored losslessly as 8-bit PNG and whether a single gray channel is exact.
pub fn inspect_master_native(native: &crate::NativeImage, bits: u8, native_gray: bool) -> (bool, bool) {
    use crate::NativePixelLayout::*;
    match native.layout {
        Gray8 => (bits <= 8, true),
        Rgb8 => {
            let eight_exact = bits <= 8;
            let all_gray = native.bytes.chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]);
            (eight_exact, all_gray && (native_gray || eight_exact))
        }
        Gray16 => {
            let eight_exact = bits <= 8
                && native
                    .bytes
                    .chunks_exact(2)
                    .all(|b| u16::from_ne_bytes([b[0], b[1]]) % 257 == 0);
            (eight_exact, true)
        }
        Rgb16 => {
            let mut eight_exact = bits <= 8;
            let mut all_gray = true;
            for px in native.bytes.chunks_exact(6) {
                let r = u16::from_ne_bytes([px[0], px[1]]);
                let g = u16::from_ne_bytes([px[2], px[3]]);
                let b = u16::from_ne_bytes([px[4], px[5]]);
                if eight_exact && (r % 257 != 0 || g % 257 != 0 || b % 257 != 0) {
                    eight_exact = false;
                }
                if all_gray && (r != g || g != b) {
                    all_gray = false;
                }
                if !eight_exact && !all_gray {
                    break;
                }
            }
            (eight_exact, all_gray && (native_gray || eight_exact))
        }
        Rgba16 => {
            let mut eight_exact = bits <= 8;
            let mut all_gray = true;
            for px in native.bytes.chunks_exact(8) {
                let r = u16::from_ne_bytes([px[0], px[1]]);
                let g = u16::from_ne_bytes([px[2], px[3]]);
                let b = u16::from_ne_bytes([px[4], px[5]]);
                if eight_exact && (r % 257 != 0 || g % 257 != 0 || b % 257 != 0) {
                    eight_exact = false;
                }
                if all_gray && (r != g || g != b) {
                    all_gray = false;
                }
                if !eight_exact && !all_gray {
                    break;
                }
            }
            (eight_exact, all_gray && (native_gray || eight_exact))
        }
    }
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
    let (eight_exact, single_channel) = inspect_master_native(native, bits, native_gray);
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

    let (w, h) = (native.width, native.height);
    let row_px = w as usize;
    write_atomic(path, |tmp| match format {
        MasterFormat::Png8Gray | MasterFormat::Png8Rgb => {
            let gray = format == MasterFormat::Png8Gray;
            let (sample, sample_h) = sample_native_u8_rows(native, gray);
            let filter = choose_png_filter_from_sample(w, gray, &sample, sample_h);
            let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
            let mut enc = png::Encoder::new(file, w, h);
            enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
            enc.set_depth(png::BitDepth::Eight);
            enc.set_filter(filter);
            if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
                enc.set_pixel_dims(Some(png::PixelDimensions {
                    xppu: (dx / 0.0254).round() as u32,
                    yppu: (dy / 0.0254).round() as u32,
                    unit: png::Unit::Meter,
                }));
            }
            let mut writer = enc.write_header().map_err(|e| e.to_string())?;
            let mut sw = writer.stream_writer().map_err(|e| e.to_string())?;
            if gray && native.layout == crate::NativePixelLayout::Gray8 {
                for row in native.bytes.chunks_exact(row_px) {
                    sw.write_all(row).map_err(|e| e.to_string())?;
                }
            } else if !gray && native.layout == crate::NativePixelLayout::Rgb8 {
                for row in native.bytes.chunks_exact(row_px * 3) {
                    sw.write_all(row).map_err(|e| e.to_string())?;
                }
            } else {
                let mut row_buf = vec![0u8; if gray { row_px } else { row_px * 3 }];
                for y in 0..h as usize {
                    if gray {
                        for x in 0..row_px {
                            row_buf[x] = (native.pixel_rgba16(x, y)[0] / 257) as u8;
                        }
                    } else {
                        for x in 0..row_px {
                            let p = native.pixel_rgba16(x, y);
                            row_buf[x * 3] = (p[0] / 257) as u8;
                            row_buf[x * 3 + 1] = (p[1] / 257) as u8;
                            row_buf[x * 3 + 2] = (p[2] / 257) as u8;
                        }
                    }
                    sw.write_all(&row_buf).map_err(|e| e.to_string())?;
                }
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
                if gray {
                    for x in 0..row_px {
                        let v = native.pixel_rgba16(x, y)[0];
                        row_buf[x * 2..x * 2 + 2].copy_from_slice(&v.to_be_bytes());
                    }
                } else {
                    for x in 0..row_px {
                        let p = native.pixel_rgba16(x, y);
                        row_buf[x * 6..x * 6 + 2].copy_from_slice(&p[0].to_be_bytes());
                        row_buf[x * 6 + 2..x * 6 + 4].copy_from_slice(&p[1].to_be_bytes());
                        row_buf[x * 6 + 4..x * 6 + 6].copy_from_slice(&p[2].to_be_bytes());
                    }
                }
                sw.write_all(&row_buf).map_err(|e| e.to_string())?;
            }
            sw.finish().map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())
        }
        MasterFormat::Tiff16Gray | MasterFormat::Tiff16Rgb => {
            let gray = format == MasterFormat::Tiff16Gray;
            write_tiff_native(tmp, native, dpi, true, gray).map_err(|e| e.to_string())
        }
    })?;
    let bytes = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    Ok((format, bytes))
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
    let mut samples = Vec::new();
    let mut diff_buf = Vec::new();
    let mut compressed = Vec::new();
    let mut y0 = 0usize;
    while y0 < h as usize {
        let y1 = (y0 + rows).min(h as usize);
        let raw: &[u8] = if gray && native.layout == crate::NativePixelLayout::Gray16 {
            &native.bytes[y0 * w as usize * 2..y1 * w as usize * 2]
        } else if !gray && native.layout == crate::NativePixelLayout::Rgb16 {
            &native.bytes[y0 * w as usize * 6..y1 * w as usize * 6]
        } else {
            samples.clear();
            samples.reserve((y1 - y0) * w as usize * channels * 2);
            for y in y0..y1 {
                for x in 0..w as usize {
                    let p = native.pixel_rgba16(x, y);
                    for c in 0..channels {
                        samples.extend_from_slice(&p[c].to_ne_bytes());
                    }
                }
            }
            &samples
        };
        let payload = if use_pred2 {
            tiff_horiz_diff(raw, w as usize, channels, true, &mut diff_buf);
            diff_buf.as_slice()
        } else {
            raw
        };
        let bytes = if deflate {
            compressed.clear();
            let mut z = flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
            z.write_all(payload)?;
            z.finish()?;
            compressed.as_slice()
        } else {
            payload
        };
        offsets.push(u32::try_from(dir.write_data(bytes)?)?);
        sizes.push(u32::try_from(bytes.len())?);
        y0 = y1;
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
    use MasterFormat::*;
    let gray = matches!(format, Tiff16Gray | Png8Gray | Png16Gray);
    let channels = if gray { 1 } else { 3 };
    let mismatch = "original samples differ from capture";
    if native.width == 0 || native.height == 0 {
        return Err("invalid capture dimensions".into());
    }
    if matches!(format, Tiff16Gray | Tiff16Rgb) {
        let facts = crate::visit_tiff(path, |size, x, y, count, samples| {
            if size != native.size() || channels != count {
                return Err("original TIFF dimensions or channel count differ".into());
            }
            for (dx, saved) in samples.chunks_exact(count).enumerate() {
                let px = native.pixel_rgba16(x as usize + dx, y as usize);
                if (gray && px[..3] != [saved[0]; 3]) || (!gray && px[..3] != *saved) {
                    return Err(mismatch.into());
                }
            }
            Ok(())
        })?;
        if facts.bits_per_sample != 16
            || facts.dpi_provenance != crate::DpiProvenance::Header
            || (facts.dpi_x - dpi.0).abs() > 0.01
            || (facts.dpi_y - dpi.1).abs() > 0.01
        {
            return Err("original TIFF depth or resolution differs".into());
        }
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
        let stride = channels * if eight { 1 } else { 2 };
        for y in 0..native.height as usize {
            let row = reader.next_row().map_err(|e| e.to_string())?.ok_or("missing PNG row")?;
            if row.data().len() != native.width as usize * stride {
                return Err("invalid PNG row length".into());
            }
            for (x, saved) in row.data().chunks_exact(stride).enumerate() {
                let px = native.pixel_rgba16(x, y);
                for (i, &v) in px[..3].iter().enumerate() {
                    let k = if gray { 0 } else { i };
                    let actual = if eight {
                        saved[k] as u16 * 257
                    } else {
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
        let mut bytes = Vec::new();
        let mut layout = crate::NativePixelLayout::Rgb16;
        let mut size = (0u32, 0u32);
        let facts = crate::visit_tiff(path, |(w, h), x, y, channels, samples| {
            if bytes.is_empty() {
                if (w, h) != expected_size {
                    return Err(format!(
                        "Backing TIFF dimensions {w}×{h} differ from expected {}×{}",
                        expected_size.0, expected_size.1
                    ));
                }
                size = (w, h);
                layout = if channels == 1 {
                    crate::NativePixelLayout::Gray16
                } else {
                    crate::NativePixelLayout::Rgb16
                };
                let len = crate::checked_byte_len(w, h, layout)?;
                bytes.try_reserve_exact(len).map_err(|e| e.to_string())?;
                bytes.resize(len, 0);
            }
            let bpp = layout.bytes_per_pixel();
            let row_start = (y as usize * size.0 as usize + x as usize) * bpp;
            for (dx, px) in samples.chunks_exact(channels).enumerate() {
                let dst = &mut bytes[row_start + dx * bpp..row_start + (dx + 1) * bpp];
                if channels == 1 {
                    dst.copy_from_slice(&px[0].to_ne_bytes());
                } else {
                    dst[0..2].copy_from_slice(&px[0].to_ne_bytes());
                    dst[2..4].copy_from_slice(&px[1].to_ne_bytes());
                    dst[4..6].copy_from_slice(&px[2].to_ne_bytes());
                }
            }
            Ok(())
        })?;
        let native = crate::NativeImage::from_raw(size.0, size.1, layout, srgb, bytes)?;
        Ok((native, facts))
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
        let (dpi_x, dpi_y, dpi_prov) = match info.pixel_dims {
            Some(pd) if pd.unit == png::Unit::Meter && pd.xppu > 0 && pd.yppu > 0 => {
                let dx = pd.xppu as f32 * 0.0254;
                let dy = pd.yppu as f32 * 0.0254;
                match (crate::SourceFacts::valid_dpi(dx), crate::SourceFacts::valid_dpi(dy)) {
                    (Some(x), Some(y)) => (x, y, crate::DpiProvenance::Header),
                    _ => (crate::DEFAULT_ASSUMED_DPI, crate::DEFAULT_ASSUMED_DPI, crate::DpiProvenance::Assumed),
                }
            }
            _ => (crate::DEFAULT_ASSUMED_DPI, crate::DEFAULT_ASSUMED_DPI, crate::DpiProvenance::Assumed),
        };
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
                let facts = crate::SourceFacts {
                    dpi_x,
                    dpi_y,
                    dpi_provenance: dpi_prov,
                    requested_dpi: None,
                    bits_per_sample: if finfo.bit_depth == png::BitDepth::Sixteen { 16 } else { 8 },
                    depth_provenance: crate::DepthProvenance::Header,
                    requested_bits: None,
                    color_model: if ch <= 2 { crate::SourceColorModel::Gray } else { crate::SourceColorModel::Rgb },
                    route: Some("PNG".into()),
                    lossy_transport: false,
                    source_note: None,
                    pdf_page_mm: None,
                };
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
        let facts = crate::SourceFacts {
            dpi_x,
            dpi_y,
            dpi_provenance: dpi_prov,
            requested_dpi: None,
            bits_per_sample: src_bits,
            depth_provenance: crate::DepthProvenance::Header,
            requested_bits: None,
            color_model,
            route: Some("PNG".into()),
            lossy_transport: false,
            source_note: None,
            pdf_page_mm: None,
        };
        Ok((crate::NativeImage::from_raw(w, h, layout, srgb, bytes)?, facts))
    } else {
        Err(format!("Unsupported master reload format for {}", path.display()))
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
            enc.set_filter(png::Filter::Adaptive);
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
    let (sample, sample_h) = sample_rgb16_u8_rows(width, height, rgb16, gray);
    let filter = choose_png_filter_from_sample(width, gray, &sample, sample_h);
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(filter);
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

/// Streams bands from `produce` into an 8-bit PNG using a single reusable 1-row buffer.
pub fn save_png8_streamed(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    save_png8_streamed_with_sample(path, width, height, dpi, gray, None, produce)
}

/// Streams bands from `produce` into an 8-bit PNG with optional pre-sampled 8-bit rows for
/// strip-sampled PNG filter selection (`Adaptive` vs `NoFilter` vs `Sub`).
pub fn save_png8_streamed_with_sample(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    sample: Option<(&[u8], u32)>,
    mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    let filter = match sample {
        Some((rows, sh)) => choose_png_filter_from_sample(width, gray, rows, sh),
        None => png::Filter::Adaptive,
    };
    write_atomic(path, |tmp| {
        let file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(filter);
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
        produce(&mut |_y0, _y1, band_rgb16| {
            for src in band_rgb16.chunks_exact(row_px * 3) {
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
            Ok(())
        })?;
        sw.finish().map_err(|e| e.to_string())?;
        w.finish().map_err(|e| e.to_string())
    })
}

/// Streams bands from `produce` into a 16-bit PNG using a single reusable 1-row buffer.
pub fn save_png16_streamed(
    path: &Path,
    width: u32,
    height: u32,
    dpi: Option<(f32, f32)>,
    gray: bool,
    mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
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
        let mut row_buf = vec![0u8; if gray { row_px * 2 } else { row_px * 6 }];
        produce(&mut |_y0, _y1, band_rgb16| {
            for src in band_rgb16.chunks_exact(row_px * 3) {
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
            Ok(())
        })?;
        sw.finish().map_err(|e| e.to_string())?;
        w.finish().map_err(|e| e.to_string())
    })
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
    mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    use tiff::encoder::{Rational, TiffEncoder};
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

    write_atomic(path, |tmp| {
        let mut file = BufWriter::new(File::create(tmp).map_err(|e| format!("{}: {e}", path.display()))?);
        let mut enc = TiffEncoder::new(&mut file).map_err(|e| e.to_string())?;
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
        let mut offsets: Vec<u32> = Vec::new();
        let mut sizes: Vec<u32> = Vec::new();
        let mut raw_strip: Vec<u8> = Vec::with_capacity(rows_per_strip * row_px * channels * bps);
        let mut diff_strip: Vec<u8> = Vec::new();
        let mut compressed: Vec<u8> = Vec::new();
        let mut acc_rows = 0usize;
        let mut predictor_decided: Option<bool> = None;

        let flush_strip = |raw: &mut Vec<u8>,
                           diff: &mut Vec<u8>,
                           comp: &mut Vec<u8>,
                           pred: &mut Option<bool>,
                           dir: &mut tiff::encoder::DirectoryEncoder<'_, &mut BufWriter<File>, tiff::encoder::TiffKindStandard>,
                           offsets: &mut Vec<u32>,
                           sizes: &mut Vec<u32>|
         -> Result<(), String> {
            if raw.is_empty() {
                return Ok(());
            }
            let use_pred2 = match *pred {
                Some(v) => v,
                None => {
                    let chosen = should_use_tiff_predictor2(raw, row_px, channels, sixteen_bit);
                    if chosen {
                        dir.write_tag(Tag::Predictor, 2u16).map_err(|e| e.to_string())?;
                    }
                    *pred = Some(chosen);
                    chosen
                }
            };
            let payload = if use_pred2 {
                tiff_horiz_diff(raw, row_px, channels, sixteen_bit, diff);
                diff.as_slice()
            } else {
                raw.as_slice()
            };
            comp.clear();
            let mut z = flate2::write::ZlibEncoder::new(&mut *comp, flate2::Compression::default());
            z.write_all(payload).map_err(|e| e.to_string())?;
            z.finish().map_err(|e| e.to_string())?;
            let off = dir.write_data(comp.as_slice()).map_err(|e| e.to_string())?;
            offsets.push(u32::try_from(off).map_err(|_| "TIFF file exceeds 4 GiB standard TIFF limit".to_string())?);
            sizes.push(u32::try_from(comp.len()).map_err(|_| "TIFF strip exceeds 4 GiB".to_string())?);
            raw.clear();
            Ok(())
        };

        produce(&mut |_y0, _y1, band_rgb16| {
            for row in band_rgb16.chunks_exact(row_px * 3) {
                match (sixteen_bit, gray) {
                    (true, true) => {
                        for p in row.chunks_exact(3) {
                            raw_strip.extend_from_slice(&p[0].to_ne_bytes());
                        }
                    }
                    (true, false) => {
                        raw_strip.extend_from_slice(bytemuck::cast_slice(row));
                    }
                    (false, true) => {
                        for p in row.chunks_exact(3) {
                            raw_strip.push(((p[0] as u32 + 128) / 257) as u8);
                        }
                    }
                    (false, false) => {
                        for &v in row {
                            raw_strip.push(((v as u32 + 128) / 257) as u8);
                        }
                    }
                }
                acc_rows += 1;
                if acc_rows == rows_per_strip {
                    flush_strip(&mut raw_strip, &mut diff_strip, &mut compressed, &mut predictor_decided, &mut dir, &mut offsets, &mut sizes)?;
                    acc_rows = 0;
                }
            }
            Ok(())
        })?;
        flush_strip(&mut raw_strip, &mut diff_strip, &mut compressed, &mut predictor_decided, &mut dir, &mut offsets, &mut sizes)?;
        dir.write_tag(Tag::StripOffsets, offsets.as_slice()).map_err(|e| e.to_string())?;
        dir.write_tag(Tag::StripByteCounts, sizes.as_slice()).map_err(|e| e.to_string())?;
        dir.finish().map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())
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

/// Direct streaming JPEG row adapter over `&[u16]` RGB16 samples (eliminates full-page 8-bit copy).
struct Rgb16JpegRows<'a> {
    rgb16: &'a [u16],
    width: u16,
    height: u16,
    gray: bool,
}

impl jpeg_encoder::ImageBuffer for Rgb16JpegRows<'_> {
    fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
        if self.gray {
            jpeg_encoder::JpegColorType::Luma
        } else {
            jpeg_encoder::JpegColorType::Ycbcr
        }
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let w = self.width as usize;
        let row = &self.rgb16[y as usize * w * 3..(y as usize + 1) * w * 3];
        if self.gray {
            let y_buf = &mut buffers[0];
            for p in row.chunks_exact(3) {
                y_buf.push(((p[0] as u32 + 128) / 257) as u8);
            }
        } else {
            let [y_buf, cb_buf, cr_buf, _] = buffers;
            for p in row.chunks_exact(3) {
                let r = ((p[0] as u32 + 128) / 257) as u8;
                let g = ((p[1] as u32 + 128) / 257) as u8;
                let b = ((p[2] as u32 + 128) / 257) as u8;
                let (yv, cb, cr) = jpeg_encoder::rgb_to_ycbcr(r, g, b);
                y_buf.push(yv);
                cb_buf.push(cb);
                cr_buf.push(cr);
            }
        }
    }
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
    use jpeg_encoder::{Density, Encoder, SamplingFactor};
    let (w, h) = (u16::try_from(width), u16::try_from(height));
    let (Ok(w), Ok(h)) = (w, h) else { return Err(format!("{width} × {height} px is too large for JPEG (65,535 px a side)")) };
    write_atomic(path, |tmp| {
        let mut enc = Encoder::new_file(tmp, quality.clamp(1, 100)).map_err(|e| format!("{}: {e}", path.display()))?;
        enc.set_sampling_factor(SamplingFactor::R_4_4_4);
        enc.set_optimized_huffman_tables(true);
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            let xd = dx.round().clamp(1.0, 65535.0) as u16;
            let yd = dy.round().clamp(1.0, 65535.0) as u16;
            enc.set_density(Density::Inch { x: xd, y: yd });
        }
        enc.encode_image(Rgb16JpegRows { rgb16, width: w, height: h, gray })
            .map_err(|e| format!("{}: {e}", path.display()))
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

    /// Writes an exact-white blank PDF page with the exact physical `/MediaBox`, no image XObject,
    /// and an explicit white background fill so every PDF viewer renders pure white.
    pub fn write_page_blank(&mut self, phys_mm: (f32, f32), sheet: Option<PdfSheet>) -> Result<(), String> {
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
    /// `force_gray` overrides it, plus strip-sampled PNG Up predictor when beneficial.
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
        let (sample, _) = sample_rgb16_u8_rows(width, height, rgb16, gray);
        let use_up = should_use_pdf_up_predictor(width, gray, &sample);
        let row_px = width as usize;
        let mut row_buf = vec![0u8; if gray { row_px } else { row_px * 3 }];
        let cs = if gray { PdfColorSpace::DeviceGray8 } else { PdfColorSpace::DeviceRgb8 };
        self.write_page_flate_predicted(width, height, cs, phys_mm, sheet, use_up, |z| {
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

    /// Streams bands directly from a producer closure into a Flate-compressed PDF image XObject
    /// without allocating a full-page RGB16 or RGB8 buffer.
    pub fn write_page_rgb16_streamed(
        &mut self,
        width: u32,
        height: u32,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        gray: bool,
        produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.write_page_rgb16_streamed_with_sample(width, height, phys_mm, sheet, gray, None, produce)
    }

    /// Streams bands directly into a Flate-compressed PDF image XObject, optionally using
    /// pre-sampled 8-bit rows to enable `/Predictor 12` (PNG Up) when it improves compression.
    pub fn write_page_rgb16_streamed_with_sample(
        &mut self,
        width: u32,
        height: u32,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        gray: bool,
        sample: Option<&[u8]>,
        mut produce: impl FnMut(&mut dyn FnMut(usize, usize, &[u16]) -> Result<(), String>) -> Result<(), String>,
    ) -> Result<(), String> {
        let use_up = sample.is_some_and(|s| should_use_pdf_up_predictor(width, gray, s));
        let row_px = width as usize;
        let mut row_buf = vec![0u8; if gray { row_px } else { row_px * 3 }];
        let cs = if gray { PdfColorSpace::DeviceGray8 } else { PdfColorSpace::DeviceRgb8 };
        let mut err: Option<String> = None;
        let res = self.write_page_flate_predicted(width, height, cs, phys_mm, sheet, use_up, |z| {
            if let Err(e) = produce(&mut |_y0, _y1, band_rgb16| {
                for src in band_rgb16.chunks_exact(row_px * 3) {
                    if gray {
                        for (x, p) in src.chunks_exact(3).enumerate() {
                            row_buf[x] = ((p[0] as u32 + 128) / 257) as u8;
                        }
                    } else {
                        for (x, &v) in src.iter().enumerate() {
                            row_buf[x] = ((v as u32 + 128) / 257) as u8;
                        }
                    }
                    z.write_all(&row_buf).map_err(|e| e.to_string())?;
                }
                Ok(())
            }) {
                err = Some(e);
                return Err(std::io::Error::other("stream aborted"));
            }
            Ok(())
        });
        if let Some(e) = err {
            return Err(e);
        }
        res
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
        if width == 0 || height == 0 {
            return self.write_page_blank(phys_mm, sheet);
        }
        let stride = (width as usize).div_ceil(8);
        let tail_bits = (width as usize) & 7;
        let tail_mask = if tail_bits == 0 { 0xFFu8 } else { !((1u8 << (8 - tail_bits)) - 1) };
        let all_white = packed_rows.chunks_exact(stride).take(height as usize).all(|row| {
            let full = if tail_bits == 0 { stride } else { stride - 1 };
            row[..full].iter().all(|&b| b == 0xFF) && (tail_bits == 0 || (row[full] & tail_mask) == tail_mask)
        });
        if all_white {
            return self.write_page_blank(phys_mm, sheet);
        }

        // Encode packed Flate candidate (always valid fallback).
        let mut flate_buf = Vec::new();
        {
            let mut z = flate2::write::ZlibEncoder::new(&mut flate_buf, flate2::Compression::default());
            z.write_all(packed_rows).map_err(|e| e.to_string())?;
            z.finish().map_err(|e| e.to_string())?;
        }

        // Trial CCITT Group 4 via `fax` when width fits u16; adopt only if strictly smaller.
        let g4_candidate: Option<Vec<u8>> = if let Ok(w16) = u16::try_from(width) {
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
                enc.finish().ok().map(|w| w.finish()).filter(|b| b.len() < flate_buf.len())
            } else {
                None
            }
        } else {
            None
        };

        let page_id = self.alloc_obj();
        let img_id = self.alloc_obj();
        let content_id = self.alloc_obj();
        self.page_ids.push(page_id);

        let (iw, ih) = (phys_mm.0 / 25.4 * 72.0, phys_mm.1 / 25.4 * 72.0);
        let (mw, mh, dx, dy) = match sheet {
            Some(s) => {
                let mw = s.size_mm.0 / 25.4 * 72.0;
                let mh = s.size_mm.1 / 25.4 * 72.0;
                let dx = s.offset_mm.0 / 25.4 * 72.0;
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

        let out = self.out.as_mut().ok_or("PDF writer already closed")?;
        self.offsets[img_id - 1] = out.pos;
        if let Some(g4) = g4_candidate {
            out.write_bytes(
                format!(
                    "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {width} /Rows {height} /BlackIs1 false >> /Length {} >>\nstream\n",
                    g4.len()
                )
                .as_bytes(),
            )?;
            out.write_bytes(&g4)?;
        } else {
            out.write_bytes(
                format!(
                    "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode /Length {} >>\nstream\n",
                    flate_buf.len()
                )
                .as_bytes(),
            )?;
            out.write_bytes(&flate_buf)?;
        }
        out.write_bytes(b"\nendstream\nendobj\n")?;
        self.write_obj(
            content_id,
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes(),
        )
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
        self.write_page_flate_predicted(width, height, cs, phys_mm, sheet, false, |z| z.write_all(raw_samples))
    }

    /// The indirect length object lets us compress directly to the file, with
    /// no page-sized compressed buffer or seeking back to patch the dictionary.
    fn write_page_flate_predicted(
        &mut self,
        width: u32,
        height: u32,
        cs: PdfColorSpace,
        phys_mm: (f32, f32),
        sheet: Option<PdfSheet>,
        use_up_predictor: bool,
        samples: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<(), String> {
        let page_id = self.alloc_obj();
        let img_id = self.alloc_obj();
        let content_id = self.alloc_obj();
        self.page_ids.push(page_id);

        let (space, bpc, colors) = match cs {
            PdfColorSpace::DeviceRgb8 => ("DeviceRGB", 8, 3usize),
            PdfColorSpace::DeviceGray8 => ("DeviceGray", 8, 1usize),
            PdfColorSpace::DeviceGray1 => ("DeviceGray", 1, 1usize),
        };
        let use_up = use_up_predictor && bpc == 8;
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
        let decode_parms = if use_up {
            format!(" /DecodeParms << /Predictor 12 /Colors {colors} /BitsPerComponent 8 /Columns {width} >>")
        } else {
            String::new()
        };
        out.write_bytes(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{space} /BitsPerComponent {bpc} /Filter /FlateDecode{decode_parms} /Length {length_id} 0 R >>\nstream\n"
            ).as_bytes(),
        )?;
        let start = out.pos;
        if use_up {
            let z = flate2::write::ZlibEncoder::new(&mut *out, flate2::Compression::default());
            let mut up = PngUpWriter::new(z, width as usize * colors);
            samples(&mut up).map_err(|e| e.to_string())?;
            up.into_inner().finish().map_err(|e| e.to_string())?;
        } else {
            let mut z = flate2::write::ZlibEncoder::new(&mut *out, flate2::Compression::default());
            samples(&mut z).map_err(|e| e.to_string())?;
            z.finish().map_err(|e| e.to_string())?;
        }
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

        // Missing file must fail explicitly.
        assert!(load_master_native(&dir.join("missing.png"), (10, 10), None, true).unwrap_err().contains("missing"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
