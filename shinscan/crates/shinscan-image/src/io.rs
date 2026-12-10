//! Writing output files.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// 16-bit RGB TIFF (display-encoded or raw, as given), LZW-free for speed and compatibility.
pub fn save_tiff16(path: &Path, width: u32, height: u32, rgb: &[u16]) -> Result<(), String> {
    use tiff::encoder::{TiffEncoder, colortype};
    let file = BufWriter::new(File::create(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut enc = TiffEncoder::new(file).map_err(|e| e.to_string())?;
    enc.write_image::<colortype::RGB16>(width, height, rgb).map_err(|e| e.to_string())
}

/// 8-bit RGB PNG from display-encoded 16-bit RGB.
pub fn save_png8(path: &Path, width: u32, height: u32, rgb16: &[u16]) -> Result<(), String> {
    let file = BufWriter::new(File::create(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut enc = png::Encoder::new(file, width, height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = rgb16.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect();
    w.write_image_data(&bytes).map_err(|e| e.to_string())
}

/// Writes one page as a PDF: the image, 8-bit RGB, losslessly (Flate) compressed, filling a
/// page of its physical size at `dpi` (so an A4 image at any dpi is an A4 page).
pub fn save_pdf(path: &Path, width: u32, height: u32, rgb16: &[u16], dpi: f32) -> Result<(), String> {
    save_pdf_pages(path, &[PdfPage { width, height, rgb16, dpi }])
}

/// One page of [`save_pdf_pages`]: developed RGB16 and the resolution it was scanned at.
pub struct PdfPage<'a> {
    pub width: u32,
    pub height: u32,
    pub rgb16: &'a [u16],
    pub dpi: f32,
}

/// A PDF with one image per page, each page exactly its image's physical size (pixels at its
/// dpi), 8-bit RGB, losslessly compressed (Flate).
pub fn save_pdf_pages(path: &Path, pages: &[PdfPage<'_>]) -> Result<(), String> {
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
        let bytes: Vec<u8> = p.rgb16.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&bytes).map_err(|e| e.to_string())?;
        let data = z.finish().map_err(|e| e.to_string())?;
        let (pw, ph) = (p.width as f32 / p.dpi * 72.0, p.height as f32 / p.dpi * 72.0);
        let content = format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /Im0 Do Q\n");
        obj(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.3} {ph:.3}] /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>").as_bytes());
        let mut img = format!("<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n", p.width, p.height, data.len()).into_bytes();
        img.extend_from_slice(&data);
        img.extend_from_slice(b"\nendstream");
        obj(&mut out, &img);
        obj(&mut out, format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for o in &offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1).as_bytes());
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
}
