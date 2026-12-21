//! Writing output files.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// 16-bit RGB TIFF (display-encoded or raw, as given), LZW-free for speed and compatibility.
pub fn save_tiff16(path: &Path, width: u32, height: u32, rgb: &[u16]) -> Result<(), String> {
    save_tiff16_dpi(path, width, height, rgb, None)
}

/// [`save_tiff16`] that also records the resolution, so the page prints at its true size.
pub fn save_tiff16_dpi(path: &Path, width: u32, height: u32, rgb: &[u16], dpi: Option<f32>) -> Result<(), String> {
    use tiff::encoder::{Rational, TiffEncoder, colortype};
    use tiff::tags::ResolutionUnit;
    let file = BufWriter::new(File::create(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut enc = TiffEncoder::new(file).map_err(|e| e.to_string())?;
    let mut image = enc.new_image::<colortype::RGB16>(width, height).map_err(|e| e.to_string())?;
    if let Some(dpi) = dpi.filter(|d| d.is_finite() && *d > 0.0) {
        image.resolution(ResolutionUnit::Inch, Rational { n: (dpi * 100.0).round() as u32, d: 100 });
    }
    image.write_data(rgb).map_err(|e| e.to_string())
}

/// 8-bit RGB or grayscale PNG from display-encoded 16-bit RGB.
pub fn save_png8(path: &Path, width: u32, height: u32, rgb16: &[u16]) -> Result<(), String> {
    save_png8_dpi(path, width, height, rgb16, None)
}

/// [`save_png8`] that also records the resolution (pHYs, in pixels per metre).
pub fn save_png8_dpi(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>) -> Result<(), String> {
    let file = BufWriter::new(File::create(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut enc = png::Encoder::new(file, width, height);
    let (gray, samples) = compact8(rgb16);
    enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Eight);
    if let Some(dpi) = dpi.filter(|d| d.is_finite() && *d > 0.0) {
        let ppm = (dpi / 0.0254).round() as u32;
        enc.set_pixel_dims(Some(png::PixelDimensions { xppu: ppm, yppu: ppm, unit: png::Unit::Meter }));
    }
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&samples).map_err(|e| e.to_string())
}

/// 16-bit RGB or grayscale PNG from 16-bit RGB samples, recording resolution (pHYs) when given.
/// Uses exact channel compaction (only writes Gray16 when every pixel has R == G == B).
pub fn save_png16_dpi(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>) -> Result<(), String> {
    let file = BufWriter::new(File::create(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut enc = png::Encoder::new(file, width, height);
    let gray = rgb16.chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]);
    enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Sixteen);
    if let Some(dpi) = dpi.filter(|d| d.is_finite() && *d > 0.0) {
        let ppm = (dpi / 0.0254).round() as u32;
        enc.set_pixel_dims(Some(png::PixelDimensions { xppu: ppm, yppu: ppm, unit: png::Unit::Meter }));
    }
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    let mut sw = w.stream_writer().map_err(|e| e.to_string())?;
    use std::io::Write;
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
    sw.finish().map_err(|e| e.to_string())
}

/// JPEG quality for exports: high enough that text edges and paper stay clean.
pub const JPEG_QUALITY: u8 = 92;

/// 8-bit RGB JPEG from display-encoded 16-bit RGB, full colour resolution (4:4:4, no chroma
/// subsampling, so coloured text and stamps keep sharp edges), with the resolution recorded.
/// JPEG's limit is 65,535 px a side.
pub fn save_jpeg(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: Option<f32>, quality: u8) -> Result<(), String> {
    use jpeg_encoder::{ColorType, Density, Encoder, SamplingFactor};
    let (w, h) = (u16::try_from(width), u16::try_from(height));
    let (Ok(w), Ok(h)) = (w, h) else { return Err(format!("{width} × {height} px is too large for JPEG (65,535 px a side)")) };
    let mut enc = Encoder::new_file(path, quality.clamp(1, 100)).map_err(|e| format!("{}: {e}", path.display()))?;
    enc.set_sampling_factor(SamplingFactor::R_4_4_4);
    if let Some(dpi) = dpi.filter(|d| d.is_finite() && *d > 0.0) {
        let d = dpi.round().clamp(1.0, 65535.0) as u16;
        enc.set_density(Density::Inch { x: d, y: d });
    }
    enc.encode(&to8(rgb16), w, h, ColorType::Rgb).map_err(|e| format!("{}: {e}", path.display()))
}

fn to8(rgb16: &[u16]) -> Vec<u8> {
    rgb16.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect()
}

/// Only remove identical channels. A single coloured annotation or stamp
/// keeps that page RGB, even in a mostly grayscale multi-page document.
fn compact8(rgb16: &[u16]) -> (bool, Vec<u8>) {
    let mut samples = to8(rgb16);
    let gray = samples.chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]);
    if gray {
        for i in 0..samples.len() / 3 {
            samples[i] = samples[3 * i];
        }
        samples.truncate(samples.len() / 3);
    }
    (gray, samples)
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
    use std::io::Write;
    if pages.is_empty() {
        return Err("no pages".into());
    }
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    let mut obj = |out: &mut Vec<u8>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    // 1 catalog, 2 page tree, then per page: page, image, contents.
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + 3 * i)).collect();
    obj(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>");
    obj(&mut out, format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()).as_bytes());
    for (i, p) in pages.iter().enumerate() {
        let (img_id, content_id) = (4 + 3 * i, 5 + 3 * i);
        let (gray, bytes) = compact8(p.rgb16);
        let space = if gray { "DeviceGray" } else { "DeviceRGB" };
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&bytes).map_err(|e| e.to_string())?;
        let data = z.finish().map_err(|e| e.to_string())?;
        let (iw, ih) = (p.width as f32 / p.dpi * 72.0, p.height as f32 / p.dpi * 72.0);
        let (mw, mh, dx, dy) = match p.sheet {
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
        obj(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {mw:.3} {mh:.3}] /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>").as_bytes());
        let mut img = format!("<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{space} /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n", p.width, p.height, data.len()).into_bytes();
        img.extend_from_slice(&data);
        img.extend_from_slice(b"\nendstream");
        obj(&mut out, &img);
        obj(&mut out, format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes());
    }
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
        obj(&mut out, format!("<< {} >>", fields.join(" ")).as_bytes());
        format!(" /Info {} 0 R", offsets.len())
    };
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for o in &offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R{info_ref} >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1).as_bytes());
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
}
