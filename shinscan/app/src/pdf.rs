//! Opening PDF pages (DESIGN §7b: "Open adds images or PDF pages"), with `hayro`, a pure-Rust
//! PDF renderer (no native library to ship).
//!
//! Each page becomes a page of the document, rendered on a worker thread and added as it is
//! ready. Resolution: a **scanned** PDF (a page that is one picture) is rendered at the picture's
//! own resolution, so its pixels come back about 1:1 rather than resampled to a guess; any other
//! page (born-digital text, drawings) at 300 dpi. Both are kept between 72 and 600 dpi and under
//! 65,535 px a side.
//!
//! **Hidden data** (DESIGN §11). Pages come in as pictures, so nothing but their look reaches
//! an export: no text layer (text under a redaction box), comments, form fields, attachments,
//! scripts, metadata or earlier versions. [`inspect`] says what a PDF held, so the export can
//! tell the user what is left out and let them keep the harmless parts (title, author, subject,
//! keywords) on purpose.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::content::ops::TypedInstruction;
use hayro::hayro_syntax::object::{Array, Dict, Name, Number};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use shinscan_image::{DepthProvenance, DpiProvenance, NativeImage, SourceColorModel, SourceFacts};

/// Born-digital pages, and the fallback.
pub const DEFAULT_DPI: f32 = 300.0;
const MIN_DPI: f32 = 72.0;
const MAX_DPI: f32 = 600.0;

/// The length of the longer side, in points, at which the page itself draws the picture `name`.
fn drawn_long(page: &Page<'_>, name: &[u8]) -> Option<f64> {
    let (mut now, mut kept) = (Affine::IDENTITY, Vec::new());
    let mut long: Option<f64> = None;
    let mut ops = page.typed_operations();
    while let Some(op) = ops.next() {
        match op {
            TypedInstruction::SaveState(_) => kept.push(now),
            TypedInstruction::RestoreState(_) => now = kept.pop().unwrap_or(now),
            TypedInstruction::Transform(t) => now *= Affine::new([t.0, t.1, t.2, t.3, t.4, t.5].map(|v| v.as_f64())),
            TypedInstruction::XObject(x) if x.0.as_ref() == name => {
                let [a, b, c, d, ..] = now.as_coeffs();
                let side = a.hypot(b).max(c.hypot(d));
                long = Some(long.map_or(side, |l| l.max(side)));
            }
            _ => {}
        }
    }
    long
}

/// The resolution of a page that is one picture: the largest image whose shape matches the
/// page's (either way round, within 3%), its pixels over the page's size in inches.
fn picture_dpi(page: &Page<'_>) -> Option<f32> {
    let (pw, ph) = page.render_dimensions(); // points, after the page's rotation
    if pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let res = page.resources();
    let mut best: Option<f32> = None;
    for name in res.x_objects.keys() {
        let Some(stream) = res.get_x_object(&name) else { continue };
        let d = stream.dict();
        if d.get::<Name>(b"Subtype").is_none_or(|n| n.as_ref() != b"Image") {
            continue;
        }
        let (Some(iw), Some(ih)) = (d.get::<Number>(b"Width"), d.get::<Number>(b"Height")) else { continue };
        let (iw, ih) = (iw.as_f32(), ih.as_f32());
        if iw <= 0.0 || ih <= 0.0 {
            continue;
        }
        // The picture may be stored turned against the page.
        let (long_i, short_i) = (iw.max(ih), iw.min(ih));
        let (long_p, short_p) = (pw.max(ph), pw.min(ph));
        if ((long_i / short_i) / (long_p / short_p) - 1.0).abs() > 0.03 {
            continue;
        }
        // An item on a larger sheet can have the sheet's shape too.
        if drawn_long(page, name.as_ref()).is_some_and(|l| l < long_p as f64 * 0.9) {
            continue;
        }
        let dpi = long_i / (long_p / 72.0);
        best = Some(best.map_or(dpi, |b: f32| b.max(dpi)));
    }
    best
}

/// The dpi a page is rendered at, whether it came from a single full-page image, and its original
/// page size in millimetres.
fn page_geometry(page: &Page<'_>) -> (f32, bool, (f32, f32)) {
    let (pw, ph) = page.render_dimensions();
    let pic = picture_dpi(page);
    let dpi = pic.unwrap_or(DEFAULT_DPI).round().clamp(MIN_DPI, MAX_DPI);
    let longest_in = pw.max(ph) / 72.0;
    let clamped = dpi.min(65_000.0 / longest_in.max(0.01)).floor();
    let page_mm = (pw / 72.0 * 25.4, ph / 72.0 * 25.4);
    (clamped, pic.is_some(), page_mm)
}

/// `hayro::render` with the canvas size **rounded** rather than truncated: a 75 dpi A4 scan is
/// 876.999… rows by the page's points, and truncating lost its last row.
fn render_page<'a>(page: &'a Page<'a>, cache: &RenderCache<'a>, interp: &InterpreterSettings, settings: &RenderSettings, scale: f32) -> Pixmap {
    let (pw, ph) = page.render_dimensions();
    let (w, h) = ((pw * scale).round().clamp(1.0, 65_535.0) as u16, (ph * scale).round().clamp(1.0, 65_535.0) as u16);
    let mut ctx = RenderContext::new(w, h);
    let transform = Affine::scale(scale as f64) * hayro::hayro_interpret::util::TransformExt::to_kurbo(&page.initial_transform(true));
    render_into(page, cache, interp, settings, &mut ctx, transform);
    ctx.flush();
    let mut px = Pixmap::new(w, h);
    ctx.render_with(&mut px, &mut Resources::default(), RasterizerSettings { target_init: TargetInit::Clear(WHITE), ..Default::default() });
    px
}

/// Reads `bytes` and renders every page, calling `each(index, count, result)` as each is ready.
/// A file that isn't a PDF, or is password-protected, fails as a whole (`Err`).
/// What a PDF holds besides how its pages look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hidden {
    /// Document info that may be kept on purpose: ("Title" | "Author" | "Subject" | "Keywords", value).
    pub info: Vec<(&'static str, String)>,
    /// Other document info: the apps that made it, dates.
    pub other_info: Vec<&'static str>,
    /// Pages with text in them (a text layer: selectable, searchable, possibly under a box).
    pub text_pages: usize,
    pub annotations: usize,
    pub form: bool,
    pub attachments: bool,
    pub scripts: bool,
    /// An XMP metadata stream.
    pub xmp: bool,
    /// Earlier versions kept inside the file (incremental saves).
    pub revisions: usize,
}

/// The info fields a user may choose to keep.
pub const KEEPABLE: [&str; 4] = ["Title", "Author", "Subject", "Keywords"];

impl Hidden {
    pub fn any(&self) -> bool {
        !self.found().is_empty()
    }

    /// In plain words, for the export dialog.
    pub fn found(&self) -> Vec<String> {
        let mut v = Vec::new();
        let n = |c: usize, one: &str, many: &str| if c == 1 { one.to_string() } else { format!("{c} {many}") };
        if self.text_pages > 0 {
            v.push(format!("text layer ({})", n(self.text_pages, "1 page", "pages")));
        }
        if self.annotations > 0 {
            v.push(n(self.annotations, "a comment or link", "comments and links"));
        }
        if self.form {
            v.push("form fields".into());
        }
        if self.attachments {
            v.push("attached files".into());
        }
        if self.scripts {
            v.push("scripts".into());
        }
        v.extend(self.info.iter().map(|(k, _)| k.to_lowercase()));
        v.extend(self.other_info.iter().map(|k| k.to_string()));
        if self.xmp {
            v.push("XMP metadata".into());
        }
        if self.revisions > 0 {
            v.push(n(self.revisions, "an earlier version", "earlier versions"));
        }
        v
    }
}

/// PDF text strings: UTF-16BE with a byte-order mark, else PDFDocEncoding (Latin-1 close enough).
fn text(b: &[u8]) -> String {
    if b.starts_with(&[0xfe, 0xff]) {
        let u: Vec<u16> = b[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else if b.starts_with(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8_lossy(&b[3..]).into_owned()
    } else {
        b.iter().map(|&c| c as char).collect()
    }
    .trim()
    .to_string()
}

/// Reads what `pdf` (its file `bytes`) holds besides the look of its pages.
pub fn inspect(pdf: &Pdf, bytes: &[u8]) -> Hidden {
    let mut h = Hidden::default();
    let m = pdf.metadata();
    for (label, v) in [("Title", &m.title), ("Author", &m.author), ("Subject", &m.subject), ("Keywords", &m.keywords)] {
        if let Some(t) = v.as_deref().map(text).filter(|t| !t.is_empty()) {
            h.info.push((label, t));
        }
    }
    if m.creator.is_some() || m.producer.is_some() {
        h.other_info.push("the apps that made it");
    }
    if m.creation_date.is_some() || m.modification_date.is_some() {
        h.other_info.push("dates");
    }
    for page in pdf.pages().iter() {
        if page.resources().fonts.len() > 0 {
            h.text_pages += 1;
        }
        if let Some(a) = page.raw().get::<Array>(b"Annots") {
            h.annotations += a.raw_iter().count();
        }
    }
    if let Some(cat) = pdf.xref().get::<Dict>(pdf.xref().root_id()) {
        h.form = cat.get::<Dict>(b"AcroForm").is_some_and(|f| f.get::<Array>(b"Fields").is_some_and(|a| a.raw_iter().count() > 0));
        h.xmp = cat.contains_key(b"Metadata");
        let names = cat.get::<Dict>(b"Names");
        h.attachments = names.as_ref().is_some_and(|n| n.contains_key(b"EmbeddedFiles"));
        h.scripts = names.as_ref().is_some_and(|n| n.contains_key(b"JavaScript")) || cat.contains_key(b"AA") || cat.get::<Dict>(b"OpenAction").is_some_and(|a| a.contains_key(b"JS"));
    }
    // Every save adds an end-of-file mark; a linearized ("fast web view") file has two from the
    // start.
    let eofs = bytes.windows(5).filter(|w| *w == b"%%EOF").count();
    let linearized = bytes[..bytes.len().min(1024)].windows(11).any(|w| w == b"/Linearized");
    h.revisions = eofs.saturating_sub(if linearized { 2 } else { 1 });
    h
}

pub fn render_pages(bytes: Vec<u8>, hidden: impl FnOnce(Hidden), mut each: impl FnMut(usize, usize, Result<(NativeImage, SourceFacts), String>)) -> Result<(), String> {
    let pdf = Pdf::new(bytes).map_err(|e| match e {
        hayro::hayro_syntax::LoadPdfError::Decryption(_) => "it is password-protected".to_string(),
        other => format!("it isn't a PDF ShinScan can read ({other})"),
    })?;
    hidden(inspect(&pdf, pdf.data().as_ref()));
    let pages = pdf.pages();
    let count = pages.len();
    if count == 0 {
        return Err("it has no pages".into());
    }
    let cache = RenderCache::new();
    let interp = InterpreterSettings::default();
    let settings = RenderSettings::default();
    for (i, page) in pages.iter().enumerate() {
        let (dpi, from_picture, page_mm) = page_geometry(page);
        let scale = dpi / 72.0;
        let px = render_page(page, &cache, &interp, &settings, scale);
        let (w, h) = (px.width() as u32, px.height() as u32);
        let result = if w == 0 || h == 0 {
            Err(format!("page {} is empty", i + 1))
        } else {
            let bytes = px.data().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            let meta = SourceFacts {
                dpi_x: dpi,
                dpi_y: dpi,
                dpi_provenance: if from_picture { DpiProvenance::Confirmed } else { DpiProvenance::Assumed },
                requested_dpi: None,
                bits_per_sample: 8,
                depth_provenance: DepthProvenance::Confirmed,
                requested_bits: None,
                color_model: SourceColorModel::Rgb,
                route: Some("PDF".into()),
                lossy_transport: false,
                source_note: (!from_picture).then(|| "rendered born-digital PDF page".into()),
                pdf_page_mm: Some(page_mm),
                icc_profile: None,
            };
            NativeImage::from_raw(w, h, shinscan_image::NativePixelLayout::Rgb8, true, bytes).map(|img| (img, meta))
        };
        each(i, count, result);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scanned page exported by ShinScan comes back at its own resolution with its pixels.
    #[test]
    fn a_scanned_pdf_opens_at_its_own_resolution() {
        let (w, h) = (620u32, 877u32); // A4 at 75 dpi
        let rgb16: Vec<u16> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let v: [u8; 3] = if (100..140).contains(&y) && x > 60 && x < 560 { [30, 30, 30] } else if (300..400).contains(&y) && (200..300).contains(&x) { [210, 40, 50] } else { [250, 250, 250] };
                v.map(|c| c as u16 * 257)
            })
            .collect();
        let path = std::env::temp_dir().join(format!("shinscan-pdf-in-{}.pdf", std::process::id()));
        shinscan_image::save_pdf_pages(&path, &[shinscan_image::PdfPage { width: w, height: h, rgb16: &rgb16, dpi: 75.0, sheet: None }]).unwrap();
        let mut got = Vec::new();
        let mut hidden = None;
        render_pages(std::fs::read(&path).unwrap(), |h| hidden = Some(h), |i, n, r| got.push((i, n, r))).unwrap();
        // ShinScan's own PDFs hold nothing hidden.
        assert_eq!(hidden, Some(Hidden::default()));
        std::fs::remove_file(&path).ok();
        assert_eq!(got.len(), 1);
        let (img, meta) = got.remove(0).2.unwrap();
        assert_eq!(meta.dpi(), 75.0);
        assert_eq!(meta.dpi_provenance, DpiProvenance::Confirmed);
        assert!(meta.pdf_page_mm.is_some());
        assert_eq!((img.width, img.height), (w, h));
        let px = |x: u32, y: u32| { let [r, g, b, _] = img.pixel_rgba16(x as usize, y as usize); [r / 257, g / 257, b / 257] };
        let near = |a: [u16; 3], b: [u16; 3]| a.iter().zip(b).all(|(p, q)| (*p as i32 - q as i32).abs() <= 3);
        assert!(near(px(300, 120), [30, 30, 30]), "bar {:?}", px(300, 120));
        assert!(near(px(250, 350), [210, 40, 50]), "stamp {:?}", px(250, 350));
        assert!(near(px(10, 10), [250, 250, 250]), "paper {:?}", px(10, 10));
    }

    /// A PDF with objects `bodies` (numbered from 1; 1 is the catalog), a trailer `extra`, and
    /// optionally an incremental update replacing object `update.0`.
    fn handmade(bodies: &[&str], extra: &str, update: Option<(usize, &str)>) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, b) in bodies.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{b}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).as_bytes());
        for o in &offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R{extra} >>\nstartxref\n{xref}\n%%EOF\n", bodies.len() + 1).as_bytes());
        if let Some((n, body)) = update {
            let at = out.len();
            out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
            let x2 = out.len();
            out.extend_from_slice(format!("xref\n{n} 1\n{at:010} 00000 n \ntrailer\n<< /Size {} /Root 1 0 R{extra} /Prev {xref} >>\nstartxref\n{x2}\n%%EOF\n", bodies.len() + 1).as_bytes());
        }
        out
    }

    #[test]
    fn hidden_data_is_found_and_named() {
        let text = "BT /F1 24 Tf 72 700 Td (Account 1234) Tj ET";
        let bodies = [
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> /Names << /EmbeddedFiles << /Names [] >> /JavaScript << /Names [] >> >> /Metadata 8 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R 9 0 R] >>",
            &format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len() + 1),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [72 600 300 620] >>",
            "<< /Title <FEFF004C0065007400740065007200200074006F002000620061006E006B> /Author (A. Person) /Producer (Some App) /CreationDate (D:20240101000000Z) >>",
            "<< /Type /Metadata /Subtype /XML /Length 0 >>\nstream\n\nendstream",
            "<< /Type /Annot /Subtype /Text /Rect [10 10 20 20] /Contents (note) >>",
        ];
        let bytes = handmade(&bodies, " /Info 7 0 R", Some((9, "<< /Type /Annot /Subtype /Text /Rect [10 10 20 20] /Contents (edited) >>")));
        let mut hidden = None;
        let mut pages = 0;
        render_pages(bytes, |h| hidden = Some(h), |_, _, r| pages += r.is_ok() as usize).unwrap();
        let h = hidden.unwrap();
        assert_eq!(pages, 1);
        assert_eq!(h.info.iter().map(|(k, _)| *k).collect::<Vec<_>>(), ["Title", "Author"]);
        assert_eq!(h.info[1].1, "A. Person");
        assert_eq!(h.info[0].1, "Letter to bank");
        assert_eq!(h.other_info, ["the apps that made it", "dates"]);
        assert_eq!((h.text_pages, h.annotations, h.form, h.attachments, h.scripts, h.xmp, h.revisions), (1, 2, true, true, true, true, 1));
        let words = h.found().join(", ");
        assert_eq!(words, "text layer (1 page), 2 comments and links, form fields, attached files, scripts, title, author, the apps that made it, dates, XMP metadata, an earlier version");
    }

    /// Only the fields chosen reach the export, and they read back.
    #[test]
    fn kept_info_is_written_and_nothing_else() {
        let rgb16 = vec![65535u16; 3 * 20 * 20];
        let page = [shinscan_image::PdfPage { width: 20, height: 20, rgb16: &rgb16, dpi: 72.0, sheet: None }];
        let path = std::env::temp_dir().join(format!("shinscan-pdf-info-{}.pdf", std::process::id()));
        shinscan_image::save_pdf_pages_with_info(&path, &page, &[("Title", "Città – 2024"), ("Producer", "never written")]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();
        let pdf = Pdf::new(bytes.clone()).unwrap();
        let h = inspect(&pdf, &bytes);
        assert_eq!(h.info, vec![("Title", "Città – 2024".to_string())]);
        assert!(h.other_info.is_empty(), "no app name or dates: {:?}", h.other_info);
        assert_eq!(h.found(), ["title"]);
    }

    #[test]
    fn an_item_shaped_like_its_sheet_is_not_taken_for_the_whole_page() {
        let open = |width: u32, height: u32, sheet: Option<shinscan_image::PdfSheet>| {
            let rgb16 = vec![20_000u16; (width * height * 3) as usize];
            let path = std::env::temp_dir().join(format!("shinscan-pdf-item-{}-{width}-{}.pdf", std::process::id(), sheet.is_some()));
            shinscan_image::save_pdf_pages(&path, &[shinscan_image::PdfPage { width, height, rgb16: &rgb16, dpi: 100.0, sheet }]).unwrap();
            let mut got = None;
            render_pages(std::fs::read(&path).unwrap(), |_| {}, |_, _, r| got = Some(r.unwrap().1)).unwrap();
            std::fs::remove_file(&path).ok();
            got.unwrap()
        };
        // An A6 card at 100 dpi in the middle of an A4 sheet, then as a page of its own.
        let sheet = shinscan_image::PdfSheet { size_mm: (210.0, 297.0), offset_mm: (52.5, 74.5) };
        assert_eq!((open(413, 583, Some(sheet)).dpi(), open(413, 583, Some(sheet)).dpi_provenance), (DEFAULT_DPI, DpiProvenance::Assumed));
        assert_eq!((open(413, 583, None).dpi(), open(413, 583, None).dpi_provenance), (100.0, DpiProvenance::Confirmed));
    }

    #[test]
    fn something_else_is_refused_with_a_reason() {
        let e = render_pages(b"not a pdf at all".to_vec(), |_| {}, |_, _, _| {}).unwrap_err();
        assert!(e.contains("isn't a PDF"), "{e}");
    }

    #[test]
    fn lossless_generic_jbig2_bw1_pdf_round_trips_bit_exact_through_hayro() {
        let make_varied_text = |w: u32, h: u32| {
            let stride = (w as usize).div_ceil(8);
            let mut packed = vec![0xFFu8; h as usize * stride];
            let mut seed = 0x1234_5678u32;
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                seed
            };
            // Non-periodic varied glyph-like stems, loops, and strokes across lines (like real scanned text).
            let mut line_y = 6usize;
            while line_y + 12 < h as usize {
                let mut cx = 4usize;
                while cx + 8 < w as usize {
                    let g = (next() >> 20) % 7;
                    for dy in 0..10usize {
                        for dx in 0..6usize {
                            let ink = match g {
                                0 => dx == 0 || dx == 5 || dy == 0 || dy == 9, // O
                                1 => dx == 2 || dy == 0 || dy == 9,            // I
                                2 => dx == 0 || dy == 4 || dx == 5,            // H
                                3 => dx == 0 || dy == 0 || dy == 4 || dy == 9, // E
                                4 => dx == 0 || dy == 9,                       // L
                                5 => dy == 0 || dx == 2 || (dy == 9 && dx < 3),// J
                                _ => dx == dy / 2 || dx == 5 - dy / 2,         // X/V
                            };
                            if ink {
                                let x = cx + dx;
                                let y = line_y + dy;
                                packed[y * stride + (x >> 3)] &= !(1 << (7 - (x & 7)));
                            }
                        }
                    }
                    cx += 8 + ((next() >> 24) as usize % 3);
                }
                line_y += 16;
            }
            packed
        };

        // 1. Direct `/JBIG2Decode` PDF verification via Hayro (`hayro-jbig2`) on standard AND odd widths.
        for (w, h) in [(301u32, 240u32), (127, 96), (13, 19)] {
            let stride = (w as usize).div_ceil(8);
            let packed = make_varied_text(w, h);
            let jbig2 = shinscan_image::jbig2::encode_lossless_pdf_stream(w, h, &packed).unwrap();
            let content = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q\n");
            let mut img_obj = format!(
                "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode /Length {} >>\nstream\n",
                jbig2.len()
            )
            .into_bytes();
            img_obj.extend_from_slice(&jbig2);
            img_obj.extend_from_slice(b"\nendstream");
            let page_obj = format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>"
            );
            let cont_obj = format!("<< /Length {} >>\nstream\n{content}endstream", content.len());
            let bodies: Vec<&[u8]> = vec![
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
                page_obj.as_bytes(),
                &img_obj,
                cont_obj.as_bytes(),
            ];
            let mut pdf_bytes = b"%PDF-1.4\n".to_vec();
            let mut offs = Vec::with_capacity(bodies.len());
            for (i, body) in bodies.iter().enumerate() {
                offs.push(pdf_bytes.len());
                pdf_bytes.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
                pdf_bytes.extend_from_slice(body);
                pdf_bytes.extend_from_slice(b"\nendobj\n");
            }
            let xref = pdf_bytes.len();
            pdf_bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes());
            for o in &offs {
                pdf_bytes.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
            }
            pdf_bytes.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offs.len() + 1).as_bytes());
            let mut decoded = None;
            render_pages(pdf_bytes, |_| {}, |_, _, r| decoded = Some(r.unwrap().0)).unwrap();
            let img = decoded.expect("hayro must decode JBIG2 PDF cleanly").to_rgba16().unwrap();
            assert_eq!(img.size(), (w, h));
            let mut mismatches = 0usize;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let expected_white = ((packed[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1) == 1;
                    let got_white = img.data[(y * w as usize + x) * 4] > 32_768;
                    if got_white != expected_white {
                        mismatches += 1;
                    }
                }
            }
            assert_eq!(mismatches, 0, "direct JBIG2 lossless round-trip had {mismatches} mismatched pixels for {w}×{h}");
        }

        // 2. Full PdfStreamWriter tournament on a 480×360 varied text page: JBIG2 must beat G4 & Flate
        //    and round-trip bit-exact through Hayro!
        let (w, h) = (480u32, 360u32);
        let stride = (w as usize).div_ceil(8);
        let packed = make_varied_text(w, h);
        let path = std::env::temp_dir().join(format!("shinscan-jbig2-tourney-{}.pdf", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut writer = shinscan_image::PdfStreamWriter::new(&path).unwrap();
        let phys_mm = (w as f32 * 25.4 / 72.0, h as f32 * 25.4 / 72.0);
        writer.write_page_bw1(w, h, &packed, phys_mm, None).unwrap();
        writer.finish(&[]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(
            String::from_utf8_lossy(&bytes).contains("/JBIG2Decode"),
            "expected lossless generic JBIG2 to beat CCITT G4 and Flate on 480×360 varied text page"
        );
        let mut decoded = None;
        render_pages(bytes, |_| {}, |_, _, r| decoded = Some(r.unwrap().0)).unwrap();
        let img = decoded.expect("hayro must decode tournament JBIG2 PDF").to_rgba16().unwrap();
        assert_eq!(img.size(), (w, h));
        for y in 0..h as usize {
            for x in 0..w as usize {
                let expected_white = ((packed[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1) == 1;
                let got_white = img.data[(y * w as usize + x) * 4] > 32_768;
                assert_eq!(got_white, expected_white, "tournament pixel mismatch at ({x}, {y})");
            }
        }
    }

    #[test]
    fn mrc_and_pdfa2b_round_trip_cleanly_through_hayro() {
        let (w, h) = (360u32, 240u32);
        let mut rgb16 = vec![60_000u16; (w * h * 3) as usize];
        // Colored gradient background + crisp dark blue text strokes.
        for y in 0..h as usize {
            for x in 0..w as usize {
                let bg = [58_000 - (y as u16 * 15), 59_000, 61_000 - (x as u16 * 10)];
                let is_text = (y >= 40 && y < 200) && (y % 20 < 8) && (x >= 30 && x < 330) && (x % 12 < 3);
                let px = if is_text { [4_000, 6_000, 28_000] } else { bg };
                rgb16[(y * w as usize + x) * 3..][..3].copy_from_slice(&px);
            }
        }
        let mrc = shinscan_image::decompose_mrc(&rgb16, w, h, 200.0, 0.64).expect("MRC should decompose");
        let phys_mm = (w as f32 * 25.4 / 72.0, h as f32 * 25.4 / 72.0);
        let mrc_path = std::env::temp_dir().join(format!("shinscan-mrc-rt-{}.pdf", std::process::id()));
        let mut pw = shinscan_image::PdfStreamWriter::new_with_pdf_a(&mrc_path, true).unwrap();
        pw.write_page_mrc(&mrc, phys_mm, None, 85).unwrap();
        pw.finish(&[("Title", "MRC Archive")]).unwrap();
        let bytes = std::fs::read(&mrc_path).unwrap();
        let _ = std::fs::remove_file(&mrc_path);

        let mut decoded = None;
        render_pages(bytes, |_| {}, |_, _, r| decoded = Some(r.unwrap().0)).unwrap();
        let rendered = decoded.expect("hayro must decode MRC PDF/A-2b cleanly").to_rgba16().unwrap();
        assert_eq!(rendered.size(), (w, h));
        // Text stroke pixel (37, 42) (`37 % 12 == 1 < 3`) must stay dark blue;
        // adjacent background gap (31, 42) (`31 % 12 == 7`) and corner (10, 10) must stay light paper.
        let text_px = &rendered.data[(42 * w as usize + 37) * 4..][..3];
        let gap_px = &rendered.data[(42 * w as usize + 31) * 4..][..3];
        let bg_px = &rendered.data[(10 * w as usize + 10) * 4..][..3];
        assert!(text_px[0] < 20_000 && text_px[2] > text_px[0], "MRC text color lost: {text_px:?}");
        assert!(gap_px[0] > 48_000 && gap_px[1] > 48_000, "MRC gap paper lost: {gap_px:?}");
        assert!(bg_px[0] > 48_000 && bg_px[1] > 48_000, "MRC background paper lost: {bg_px:?}");
    }

    #[test]
    fn webp_lossless_import_round_trips_exact_pixels() {
        let (w, h) = (32u32, 24u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[((x * 7) % 256) as u8, ((y * 11) % 256) as u8, ((x + y) * 5) as u8, 255]);
            }
        }
        let webp = rune::image::encode_webp_lossless(w, h, &rgba).expect("encode lossless WebP");
        let path = std::env::temp_dir().join(format!("shinscan-webp-rt-{}.webp", std::process::id()));
        std::fs::write(&path, &webp).unwrap();
        let (native, meta) = crate::jobs::load_image(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(native.size(), (w, h));
        assert_eq!(meta.route.as_deref(), Some("WebP"));
        let back = native.to_rgba16().unwrap();
        for (i, orig) in rgba.chunks_exact(4).enumerate() {
            let p = &back.data[i * 4..i * 4 + 3];
            assert_eq!([(p[0] / 257) as u8, (p[1] / 257) as u8, (p[2] / 257) as u8], [orig[0], orig[1], orig[2]]);
        }
    }
}
