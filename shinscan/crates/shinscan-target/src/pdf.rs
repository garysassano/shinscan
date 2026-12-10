//! A one-page, uncompressed PDF with exact A4 geometry (vector shapes, Helvetica text).

use crate::{Layout, PAGE_MM, Shape};

const PT: f32 = 72.0 / 25.4;

/// How a page's drawing is turned on the portrait A4 sheet (feeder tests).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turn {
    Upright,
    /// Printed upside down.
    Half,
    /// A landscape layout (297 × 210 mm) printed sideways, its top along the sheet's right edge.
    Quarter,
}

/// A one-page PDF of the layout.
pub fn pdf(l: &Layout) -> Vec<u8> {
    pdf_pages(&[(l, Turn::Upright)])
}

/// The drawing operators of one page.
fn content(l: &Layout, turn: Turn) -> String {
    let page_h = if turn == Turn::Quarter { PAGE_MM.0 } else { PAGE_MM.1 };
    let x = |mm: f32| mm * PT;
    let y = |mm: f32| (page_h - mm) * PT;
    let (w, h) = (PAGE_MM.0 * PT, PAGE_MM.1 * PT);
    let mut c = match turn {
        Turn::Upright => String::new(),
        Turn::Half => format!("-1 0 0 -1 {w:.3} {h:.3} cm\n"),
        Turn::Quarter => format!("0 -1 1 0 0 {h:.3} cm\n"),
    };
    for m in &l.marks {
        c += &format!("{:.4} {:.4} {:.4} rg\n", m.rgb[0], m.rgb[1], m.rgb[2]);
        match &m.shape {
            Shape::Rect(r) => c += &format!("{:.3} {:.3} {:.3} {:.3} re f\n", x(r.x), y(r.y + r.h), r.w * PT, r.h * PT),
            Shape::Circle { cx, cy, r } => {
                // Four Bézier quarter arcs.
                let (cx, cy, r, k) = (x(*cx), y(*cy), r * PT, r * PT * 0.552_284_8);
                c += &format!("{:.3} {:.3} m\n", cx + r, cy);
                c += &format!("{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c\n", cx + r, cy + k, cx + k, cy + r, cx, cy + r);
                c += &format!("{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c\n", cx - k, cy + r, cx - r, cy + k, cx - r, cy);
                c += &format!("{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c\n", cx - r, cy - k, cx - k, cy - r, cx, cy - r);
                c += &format!("{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c f\n", cx + k, cy - r, cx + r, cy - k, cx + r, cy);
            }
            Shape::Poly(p) => {
                for (i, (px, py)) in p.iter().enumerate() {
                    c += &format!("{:.3} {:.3} {}\n", x(*px), y(*py), if i == 0 { "m" } else { "l" });
                }
                c += "h f\n";
            }
        }
    }
    c += "0 0 0 rg\n";
    for t in &l.texts {
        let s: String = t.s.chars().map(|ch| if ch.is_ascii() && !"()\\".contains(ch) { ch.to_string() } else if "()\\".contains(ch) { format!("\\{ch}") } else { "?".into() }).collect();
        c += &format!("BT /F1 {:.2} Tf {:.3} {:.3} Td ({s}) Tj ET\n", t.pt, x(t.x), y(t.y));
    }
    c
}

/// A multi-page A4 PDF (Helvetica text, vector shapes).
pub fn pdf_pages(pages: &[(&Layout, Turn)]) -> Vec<u8> {
    let n = pages.len();
    // 1 catalog, 2 pages, 3 font, then a page and its contents per page.
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
    ];
    for (i, (l, turn)) in pages.iter().enumerate() {
        let c = content(l, *turn);
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.3} {:.3}] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", PAGE_MM.0 * PT, PAGE_MM.1 * PT, 5 + 2 * i));
        objs.push(format!("<< /Length {} >>\nstream\n{c}endstream", c.len()));
    }
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).bytes());
    out
}
