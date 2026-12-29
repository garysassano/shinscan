//! Offline text recognition: upright page orientation, live selectable/accessible canvas text
//! overlays (`rune::PositionedText`), cross-page search (`Ctrl+F`), and opt-in Searchable PDF.
//!
//! Runs strictly on this computer (never sends anything to the network). Every canvas OCR pass and
//! Searchable PDF OCR pass runs strictly on the **post-redacted** raster so text covered by a
//! redaction box can never be recognized, searched, or embedded.

use shinscan_image::{CropRect, Image16, NativeImage, OcrLine, OcrPage, OcrWord, Tone};

/// An installed offline OCR recognition language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OcrLanguage {
    pub tag: String,
    pub display_name: String,
}

/// Cross-platform offline OCR backend interface.
pub(crate) trait OcrBackend: Send + Sync {
    fn available(&self) -> bool;
    fn languages(&self) -> Vec<OcrLanguage>;
    fn recognize_gray8(&self, gray: &[u8], width: u32, height: u32, language: Option<&str>) -> Option<OcrPage>;
}

/// Whether offline OCR is available on this platform/machine.
pub(crate) fn available() -> bool {
    default_backend().available()
}

/// Installed offline OCR language packs (empty when unavailable).
#[allow(dead_code)]
pub(crate) fn available_languages() -> Vec<OcrLanguage> {
    default_backend().languages()
}

fn default_backend() -> &'static dyn OcrBackend {
    #[cfg(windows)]
    {
        static BACKEND: WindowsOcr = WindowsOcr;
        &BACKEND
    }
    #[cfg(target_os = "macos")]
    {
        static BACKEND: VisionOcr = VisionOcr;
        &BACKEND
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        static BACKEND: TesseractCliOcr = TesseractCliOcr;
        &BACKEND
    }
}

/// Maximum longest side passed to the OCR engine (~300 dpi for A4/Letter is ~2480×3508;
/// capping at 2400 px keeps recognition fast (~60–150 ms) while preserving fine print).
const OCR_MAX_DIM: u32 = 2400;

/// Downsamples a 16-bit RGBA image to Gray8 suitable for OCR and scales returned word rectangles
/// back to the full `(img.width, img.height)` coordinate space.
fn rgb16_to_ocr_gray8(
    rgb16: &[u16],
    stride_channels: usize,
    width: u32,
    height: u32,
    dpi: (f32, f32),
) -> (Vec<u8>, u32, u32) {
    let eff_dpi = dpi.0.max(dpi.1).max(72.0);
    let dpi_k = (eff_dpi / 300.0).round().max(1.0) as u32;
    let dim_k = width.max(height).div_ceil(OCR_MAX_DIM).max(1);
    let k = dpi_k.max(dim_k).max(1) as usize;
    let fw = width as usize;
    let w = (fw / k).max(1);
    let h = (height as usize / k).max(1);
    let mut gray = vec![0u8; w * h];
    let denom = (k * k) as u32;
    for (y, row) in gray.chunks_exact_mut(w).enumerate() {
        for (x, o) in row.iter_mut().enumerate() {
            let mut sum = 0u32;
            for yy in y * k..(y + 1) * k {
                let row_base = yy * fw * stride_channels;
                for xx in x * k..(x + 1) * k {
                    let off = row_base + xx * stride_channels;
                    let r = (rgb16[off] >> 8) as u32;
                    let g = (rgb16[off + 1] >> 8) as u32;
                    let b = (rgb16[off + 2] >> 8) as u32;
                    sum += (54 * r + 183 * g + 19 * b) >> 8;
                }
            }
            *o = (sum / denom) as u8;
        }
    }
    (gray, w as u32, h as u32)
}

fn scale_ocr_page(mut page: OcrPage, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> OcrPage {
    let sx = dst_w as f32 / src_w.max(1) as f32;
    let sy = dst_h as f32 / src_h.max(1) as f32;
    for line in &mut page.lines {
        for word in &mut line.words {
            word.rect[0] *= sx;
            word.rect[1] *= sy;
            word.rect[2] *= sx;
            word.rect[3] *= sy;
        }
    }
    page.width = dst_w;
    page.height = dst_h;
    page
}

/// Runs offline OCR directly on a final post-redacted RGB16 image (`width × height × 3` channels).
/// Used by Searchable PDF export so OCR inspects the exact developed & redacted pixels written
/// to the PDF image stream.
pub(crate) fn recognize_rgb16(
    rgb16: &[u16],
    width: u32,
    height: u32,
    dpi: (f32, f32),
    language: Option<&str>,
) -> Option<OcrPage> {
    if width == 0 || height == 0 || rgb16.len() < width as usize * height as usize * 3 {
        return None;
    }
    let (gray, gw, gh) = rgb16_to_ocr_gray8(rgb16, 3, width, height, dpi);
    let raw = default_backend().recognize_gray8(&gray, gw, gh, language)?;
    Some(scale_ocr_page(raw, gw, gh, width, height))
}

/// Runs offline OCR on a `NativeImage` developed through the exact crop + tone + outward-rounded
/// redaction pipeline, returning word coordinates in the cropped output pixel space `(cw, ch)`.
/// Never inspects unredacted pixels and strips any word touching a redaction rect as defense in depth.
pub(crate) fn recognize_native_post_redacted(
    base: &NativeImage,
    crop: Option<CropRect>,
    tone: &Tone,
    redactions: &[CropRect],
    dpi: (f32, f32),
    language: Option<&str>,
) -> Option<OcrPage> {
    if !available() || base.width == 0 || base.height == 0 {
        return None;
    }
    let crop_px = crop.map_or([0, 0, base.width, base.height], |c| {
        shinscan_image::crop_pixels(c, base.width, base.height)
    });
    let (cw, ch) = (crop_px[2] - crop_px[0], crop_px[3] - crop_px[1]);
    if cw == 0 || ch == 0 {
        return None;
    }
    let eff_dpi = dpi.0.max(dpi.1).max(72.0);
    let max_by_dpi = ((cw.max(ch) as f32) * (300.0 / eff_dpi).min(1.0)).round() as u32;
    let target_max = max_by_dpi.clamp(1, OCR_MAX_DIM);
    let scale = (target_max as f32 / cw.max(ch) as f32).min(1.0);
    let dst_w = ((cw as f32 * scale).round() as u32).max(1);
    let dst_h = ((ch as f32 * scale).round() as u32).max(1);

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut gray = Vec::with_capacity(dst_w as usize * dst_h as usize);
    let ok = shinscan_image::stream_export_rgb16_bands(
        base,
        crop,
        tone,
        dst_w,
        dst_h,
        shinscan_image::ResampleMethod::Area,
        redactions,
        true,
        &cancel,
        |_y0, _y1, band| {
            for px in band.chunks_exact(3) {
                gray.push((px[0] >> 8) as u8);
            }
            Ok(())
        },
    );
    if ok.is_err() || gray.len() != dst_w as usize * dst_h as usize {
        return None;
    }
    let raw = default_backend().recognize_gray8(&gray, dst_w, dst_h, language)?;
    let mut scaled = scale_ocr_page(raw, dst_w, dst_h, cw, ch);
    // Defense in depth: remap redactions into cropped normalized space and reject any overlapping word.
    if !redactions.is_empty() {
        let [cl, ct, cr, cb] = crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let (rcw, rch) = ((cr - cl).max(1e-6), (cb - ct).max(1e-6));
        let mapped: Vec<CropRect> = redactions
            .iter()
            .filter_map(|&[l, t, r, b]| {
                let nl = ((l - cl) / rcw).clamp(0.0, 1.0);
                let nt = ((t - ct) / rch).clamp(0.0, 1.0);
                let nr = ((r - cl) / rcw).clamp(0.0, 1.0);
                let nb = ((b - ct) / rch).clamp(0.0, 1.0);
                (nr > nl && nb > nt).then_some([nl, nt, nr, nb])
            })
            .collect();
        scaled.strip_redacted(&mapped);
    }
    Some(scaled)
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF
    )
}

/// Converts recognized words and bounding boxes into a resolution-independent
/// [`rune::PositionedText`] scaled via `view_box(page.width, page.height)`.
pub(crate) fn to_positioned_text(page: &OcrPage) -> Option<rune::PositionedText> {
    if page.is_empty() || page.width == 0 || page.height == 0 {
        return None;
    }
    let mut text = String::new();
    let mut rects: Vec<[f32; 4]> = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        let words: Vec<&OcrWord> = line
            .words
            .iter()
            .filter(|w| !w.text.is_empty() && w.rect[2] > 0.0 && w.rect[3] > 0.0)
            .collect();
        if words.is_empty() {
            continue;
        }
        if !text.is_empty() && li > 0 {
            text.push('\n');
            rects.push([0.0; 4]);
        }
        for (wi, w) in words.iter().enumerate() {
            if wi > 0 {
                let prev = words[wi - 1];
                let prev_cjk = prev.text.chars().last().is_some_and(is_cjk);
                let next_cjk = w.text.chars().next().is_some_and(is_cjk);
                if !(prev_cjk && next_cjk) {
                    let prev_r = prev.rect[0] + prev.rect[2];
                    let gap_w = (w.rect[0] - prev_r).max(1.0);
                    let gap_y = prev.rect[1].min(w.rect[1]);
                    let gap_h = prev.rect[3].max(w.rect[3]);
                    text.push(' ');
                    rects.push([prev_r.min(w.rect[0]), gap_y, gap_w, gap_h]);
                }
            }
            let n_chars = w.text.chars().count().max(1);
            let step = w.rect[2] / n_chars as f32;
            for (ci, ch) in w.text.chars().enumerate() {
                text.push(ch);
                let x = w.rect[0] + ci as f32 * step;
                let cw = if ci + 1 == n_chars {
                    (w.rect[0] + w.rect[2] - x).max(0.5)
                } else {
                    step.max(0.5)
                };
                rects.push([x, w.rect[1], cw, w.rect[3]]);
            }
        }
    }
    if text.is_empty() {
        return None;
    }
    Some(rune::PositionedText::new(text, rects).view_box(page.width as f32, page.height as f32))
}

/// Finds non-overlapping UTF-8 byte ranges matching `query` inside `haystack`.
/// Works safely with multi-byte Unicode (case-insensitive via char lowercasing when `!case_sensitive`).
pub(crate) fn find_matches(haystack: &str, query: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    if query.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        let mut out = Vec::new();
        let mut at = 0usize;
        while let Some(pos) = haystack[at..].find(query) {
            let start = at + pos;
            let end = start + query.len();
            out.push((start, end));
            at = end;
        }
        return out;
    }
    let needle: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    // Map each lowered char back to its original UTF-8 byte span in `haystack`.
    let mut folded: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (b, ch) in haystack.char_indices() {
        let b_end = b + ch.len_utf8();
        for lc in ch.to_lowercase() {
            folded.push((lc, b, b_end));
        }
    }
    let mut out = Vec::new();
    let n = needle.len();
    let mut i = 0usize;
    while i + n <= folded.len() {
        if (0..n).all(|k| folded[i + k].0 == needle[k]) {
            let start = folded[i].1;
            let end = folded[i + n - 1].2;
            out.push((start, end));
            i += n;
        } else {
            i += 1;
        }
    }
    out
}

/// Suggests a clean, offline filename stem derived from the detected document kind and recognized
/// date / heading text on the first exported page (e.g. `"2026-12-29-invoice-acme"`).
pub(crate) fn suggest_stem(kind: crate::identify::Kind, page: &OcrPage) -> Option<String> {
    if page.is_empty() {
        return None;
    }
    let mut date: Option<String> = None;
    let mut heading_words: Vec<String> = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        for word in &line.words {
            if date.is_none() {
                date = extract_iso_date(&word.text);
            }
            if li < 4 && heading_words.len() < 3 {
                let clean: String = word
                    .text
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                if clean.len() >= 3 && clean.chars().any(|c| c.is_ascii_alphabetic()) && !heading_words.contains(&clean) {
                    heading_words.push(clean);
                }
            }
        }
    }
    if date.is_none() && heading_words.is_empty() {
        return None;
    }
    let kind_slug = match kind {
        crate::identify::Kind::Receipt => Some("receipt"),
        crate::identify::Kind::Invoice(_, _) => Some("invoice"),
        crate::identify::Kind::Document => Some("document"),
        crate::identify::Kind::Text => Some("text"),
        crate::identify::Kind::Id | crate::identify::Kind::Business => Some("card"),
        crate::identify::Kind::Passport => Some("passport"),
        crate::identify::Kind::Photo => Some("photo"),
        _ => None,
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(d) = date {
        parts.push(d);
    }
    if let Some(k) = kind_slug {
        if !heading_words.iter().any(|w| w == k) {
            parts.push(k.to_owned());
        }
    }
    for w in heading_words {
        parts.push(w);
    }
    let mut stem = parts.join("-");
    if stem.len() > 48 {
        stem.truncate(48);
        while stem.ends_with('-') {
            stem.pop();
        }
    }
    (stem.len() >= 4).then_some(stem)
}

fn extract_iso_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| !c.is_ascii_digit());
    let parts: Vec<&str> = trimmed.split(['/', '.', '-']).collect();
    if parts.len() != 3 {
        return None;
    }
    let (a, b, c) = (parts[0], parts[1], parts[2]);
    let (an, bn, cn) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?, c.parse::<u32>().ok()?);
    if a.len() == 4 && (1990..=2099).contains(&an) && (1..=12).contains(&bn) && (1..=31).contains(&cn) {
        return Some(format!("{an:04}-{bn:02}-{cn:02}"));
    }
    if c.len() == 4 && (1990..=2099).contains(&cn) && (1..=12).contains(&bn) && (1..=31).contains(&an) {
        return Some(format!("{cn:04}-{bn:02}-{an:02}"));
    }
    None
}

/// Worth of a word that can only be read the right way up, in letters.
const TELLING: f32 = 40.0;

/// Words found on bank, identity, health and driving cards and on passports, without accents. Print that is
/// upside down is often read as *some* letters, but not as these.
const WORDS: &[&str] = &[
    "TESSERA", "SANITARIA", "EUROPEA", "EUROPEAN", "HEALTH", "INSURANCE", "ASSICURAZIONE", "MALATTIA", "CARTA", "CARTE", "CARD",
    "KARTE", "TARJETA", "IDENTITA", "IDENTITY", "IDENTITE", "IDENTIDAD", "NATIONAL", "NAZIONALE", "NATIONALE", "SERVIZI",
    "REPUBBLICA", "ITALIANA", "REPUBLIC", "REPUBLIQUE", "REPUBLICA", "BUNDESREPUBLIK", "DEUTSCHLAND", "PERSONALAUSWEIS",
    "FUHRERSCHEIN", "PATENTE", "GUIDA", "DRIVING", "LICENCE", "LICENSE", "DRIVER", "PERMIS", "CONDUIRE", "PERMISO", "CODICE",
    "FISCALE", "COGNOME", "NOME", "SURNAME", "NAME", "NAMES", "GIVEN", "VORNAMEN", "PRENOM", "APELLIDOS", "NOMBRE", "SESSO", "LUOGO",
    "NASCITA", "PROVINCIA", "BIRTH", "DATE", "DATA", "SCADENZA", "EXPIRY", "EXPIRES", "MINISTERO", "INTERNO", "COMUNE", "SIGNATURE",
    "AUTHORIZED", "AUTHORISED", "FIRMA", "VALID", "THRU", "MONTH", "YEAR", "MEMBER", "SINCE", "BANK", "BANCA", "BANCO", "BANQUE",
    "DEBIT", "CREDIT", "DEBITO", "CREDITO", "VISA", "MASTERCARD", "MAESTRO", "ELECTRONIC", "BUSINESS", "PREPAID", "POSTEPAY",
    "CUSTOMER", "SERVICE", "SERVIZIO", "PROPERTY", "ISSUED", "PASSPORT", "PASSAPORTO", "PASSEPORT", "PASAPORTE", "REISEPASS",
];

/// Words found on receipts and invoices, without accents.
const SHOP_WORDS: &[&str] = &[
    "TOTAL", "TOTALE", "SUBTOTAL", "SUBTOTALE", "SUMME", "GESAMT", "INVOICE", "FATTURA", "FACTURE", "FACTURA", "RECHNUNG", "RECEIPT",
    "RICEVUTA", "SCONTRINO", "DOCUMENTO", "COMMERCIALE", "QUITTUNG", "TICKET", "AMOUNT", "IMPORTO", "MONTANT", "IMPORTE", "BETRAG",
    "CASH", "CONTANTE", "CONTANTI", "RESTO", "CHANGE", "PAID", "PAGATO", "PAGAMENTO", "PAYMENT", "PRICE", "PREZZO", "QUANTITY",
    "EURO", "THANK", "GRAZIE", "MERCI", "DANKE", "GRACIAS",
];

/// A known word (one wrong letter allowed in long ones), a date, or the `<<` of a
/// passport-style machine line.
fn telling(word: &str) -> bool {
    let up: String = word
        .to_uppercase()
        .chars()
        .map(|c| match c {
            'À' | 'Á' | 'Â' | 'Ä' => 'A',
            'È' | 'É' | 'Ê' | 'Ë' => 'E',
            'Ì' | 'Í' => 'I',
            'Ò' | 'Ó' | 'Ö' => 'O',
            'Ù' | 'Ú' | 'Ü' => 'U',
            c => c,
        })
        .collect();
    let known = |t: &str| {
        WORDS.iter().chain(SHOP_WORDS).any(|w| {
            let wrong = w.len().abs_diff(t.chars().count()) == 0 && w.chars().zip(t.chars()).filter(|(a, b)| a != b).count() <= usize::from(w.len() >= 7);
            *w == t || wrong
        })
    };
    if up.contains("<<") || up.split(|c: char| !c.is_alphabetic()).any(|t| t.len() >= 4 && known(t)) {
        return true;
    }
    // An address on the internet.
    if up.starts_with("WWW.") || up.split_once('@').is_some_and(|(name, host)| name.len() >= 2 && host.split('.').filter(|p| p.len() >= 2).count() >= 2) {
        return true;
    }
    let parts: Vec<&str> = up.trim_matches(|c: char| !c.is_ascii_digit()).split(['/', '.', '-']).collect();
    let number = |t: &str| t.parse::<u32>().ok().filter(|_| t.len() == 2 || t.len() == 4);
    match parts.as_slice() {
        [d, m, y] => match (number(d), number(m), number(y)) {
            (Some(d), Some(m), Some(y)) => (1..=31).contains(&d) && (1..=12).contains(&m) && (y < 100 || (1900..2100).contains(&y)),
            _ => false,
        },
        [m, y] if m.len() == 2 && y.len() == 2 => number(m).is_some_and(|m| (1..=12).contains(&m)) && number(y).is_some_and(|y| (15..50).contains(&y)),
        _ => false,
    }
}

/// Quarter turns clockwise that put a cut card the right way up, or `None` when nothing on it
/// tells. Text decides first, together with the chip or stripe. A card lies on its long side
/// unless its text clearly stands on the short one.
pub(crate) fn card_turns(img: &Image16, dpi: f32) -> Option<u8> {
    static SEEN: Seen = Seen::new(Vec::new());
    remembered(&SEEN, img, || decide(texts(img, dpi), shinscan_image::card_marks(img, dpi), img.height > img.width))
}

/// Quarter turns clockwise that put a passport the right way up, or `None` when too little of it
/// can be read, as on its cover. It lies on either side: open it stands, closed it can do both.
pub(crate) fn passport_turns(img: &Image16, dpi: f32) -> Option<u8> {
    static SEEN: Seen = Seen::new(Vec::new());
    remembered(&SEEN, img, || clear_best(texts(img, dpi), &[0, 1, 2, 3]))
}

/// Quarter turns clockwise that put a page or a receipt the right way up, or `None` when too little
/// can be read or it reads as well another way.
pub(crate) fn page_turns(img: &Image16, dpi: f32) -> Option<u8> {
    static SEEN: Seen = Seen::new(Vec::new());
    let read = |q: u8| readable(&shinscan_image::rotate_quarters(img, q), dpi).unwrap_or(0.0);
    let both = |a: u8, b: u8| std::thread::scope(|s| {
        let other = s.spawn(|| read(b));
        (read(a), other.join().unwrap_or(0.0))
    });
    remembered(&SEEN, img, || {
        // Hardly anything can be read across the lines, so much of it means they lie level.
        let (up, down) = both(0, 2);
        let (right, left) = if up.max(down) >= 4.0 * ENOUGH { (0.0, 0.0) } else { both(1, 3) };
        clear_best([up, right, down, left], &[0, 1, 2, 3])
    })
}

/// Whether clearly more of a page can be read after `turns` quarter turns than as it lies.
pub(crate) fn reads_better(img: &Image16, dpi: f32, turns: u8) -> bool {
    let read = |q| readable(&shinscan_image::rotate_quarters(img, q), dpi).unwrap_or(0.0);
    let there = read(turns);
    there >= 2.0 * ENOUGH && there >= 1.5 * read(0) + 10.0
}

/// What can be read at each quarter turn.
fn texts(img: &Image16, dpi: f32) -> [f32; 4] {
    std::array::from_fn(|q| readable(&shinscan_image::rotate_quarters(img, q as u8), dpi).unwrap_or(0.0))
}

type Seen = std::sync::Mutex<Vec<(u32, Option<u8>)>>;

/// Every edit renders the page again: the answers for the last few pictures are kept.
fn remembered(seen: &Seen, img: &Image16, find: impl FnOnce() -> Option<u8>) -> Option<u8> {
    let key = shinscan_image::crc32_bytes(img.bytes()) ^ img.width;
    if let Some(&(_, t)) = seen.lock().ok()?.iter().find(|(k, _)| *k == key) {
        return t;
    }
    let turns = find();
    let mut seen = seen.lock().ok()?;
    if seen.len() >= 16 {
        seen.remove(0);
    }
    seen.push((key, turns));
    turns
}

/// Least worth of the text or marks that say how a card lies, in letters.
const ENOUGH: f32 = 25.0;

/// The turn with clearly the most, among some of them.
fn clear_best(total: [f32; 4], among: &[usize]) -> Option<u8> {
    let best = *among.iter().max_by(|&&a, &&b| total[a].total_cmp(&total[b]))?;
    let second = among.iter().filter(|&&q| q != best).map(|&q| total[q]).fold(0.0, f32::max);
    (total[best] >= ENOUGH && total[best] >= second * 1.3 + 10.0).then_some(best as u8)
}

fn decide(text: [f32; 4], marks: [f32; 4], tall: bool) -> Option<u8> {
    let total: [f32; 4] = std::array::from_fn(|q| {
        // A mark counts by how much clearer it is than in the opposite place.
        let mark = if marks[q] > 0.3 { (marks[q] - marks[(q + 2) % 4]).max(0.0) } else { 0.0 };
        text[q] + 2.0 * TELLING * mark
    });
    let clear = |among: &[usize]| clear_best(total, among);
    let (long, short) = if tall { ([1, 3], [0, 2]) } else { ([0, 2], [1, 3]) };
    let most = |of: [usize; 2]| text[of[0]].max(text[of[1]]);
    // A driving licence has its legend along the short side, with more words than the rest of
    // the back. Across the lines almost nothing can be read, so real text along the long side
    // means the card lies on it, whatever stands beside. A single word there is a brand's name.
    if most(long) >= ENOUGH && most(long) >= 0.2 * most(short) {
        if let Some(turns) = clear(&long) {
            return Some(turns);
        }
    } else if let Some(turns) = clear(&[0, 1, 2, 3]) {
        return Some(turns);
    }
    // Nothing tells which way is up, but a card still belongs on its long side.
    (tall && most(short) <= most(long)).then_some(if total[3] > total[1] { 3 } else { 1 })
}

#[cfg(windows)]
struct WindowsOcr;

#[cfg(windows)]
impl OcrBackend for WindowsOcr {
    fn available(&self) -> bool {
        use windows::Media::Ocr::OcrEngine;
        OcrEngine::TryCreateFromUserProfileLanguages().is_ok()
    }

    fn languages(&self) -> Vec<OcrLanguage> {
        use windows::Media::Ocr::OcrEngine;
        let Ok(list) = OcrEngine::AvailableRecognizerLanguages() else { return Vec::new() };
        list.into_iter()
            .filter_map(|lang| {
                Some(OcrLanguage {
                    tag: lang.LanguageTag().ok()?.to_string(),
                    display_name: lang.DisplayName().ok()?.to_string(),
                })
            })
            .collect()
    }

    fn recognize_gray8(&self, gray: &[u8], width: u32, height: u32, language: Option<&str>) -> Option<OcrPage> {
        use windows::Globalization::Language;
        use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
        use windows::Media::Ocr::OcrEngine;
        use windows::Storage::Streams::DataWriter;
        use windows::core::HSTRING;

        if width == 0 || height == 0 || gray.len() < width as usize * height as usize {
            return None;
        }
        let read = || -> windows::core::Result<OcrPage> {
            let engine = match language.filter(|l| !l.is_empty()) {
                Some(tag) => Language::CreateLanguage(&HSTRING::from(tag))
                    .and_then(|lang| OcrEngine::TryCreateFromLanguage(&lang))
                    .or_else(|_| OcrEngine::TryCreateFromUserProfileLanguages())?,
                None => OcrEngine::TryCreateFromUserProfileLanguages()?,
            };
            let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096).max(64);
            let (bw, bh, owned);
            let buf: &[u8] = if width > max_dim || height > max_dim {
                let k = width.max(height).div_ceil(max_dim).max(1) as usize;
                bw = (width as usize / k).max(1) as u32;
                bh = (height as usize / k).max(1) as u32;
                let mut down = vec![0u8; bw as usize * bh as usize];
                for y in 0..bh as usize {
                    for x in 0..bw as usize {
                        down[y * bw as usize + x] = gray[(y * k) * width as usize + x * k];
                    }
                }
                owned = down;
                &owned
            } else {
                bw = width;
                bh = height;
                &gray[..width as usize * height as usize]
            };
            let writer = DataWriter::new()?;
            writer.WriteBytes(buf)?;
            let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
                &writer.DetachBuffer()?,
                BitmapPixelFormat::Gray8,
                bw as i32,
                bh as i32,
            )?;
            let result = engine.RecognizeAsync(&bitmap)?.join()?;
            let mut lines = Vec::new();
            for line in result.Lines()? {
                let mut words = Vec::new();
                for word in line.Words()? {
                    let text = word.Text()?.to_string();
                    if text.is_empty() {
                        continue;
                    }
                    let r = word.BoundingRect()?;
                    words.push(OcrWord {
                        text,
                        rect: [r.X, r.Y, r.Width, r.Height],
                    });
                }
                if !words.is_empty() {
                    lines.push(OcrLine { words });
                }
            }
            let page = OcrPage { width: bw, height: bh, lines };
            Ok(if (bw, bh) != (width, height) {
                scale_ocr_page(page, bw, bh, width, height)
            } else {
                page
            })
        };
        read().ok()
    }
}

#[cfg(target_os = "macos")]
struct VisionOcr;

#[cfg(target_os = "macos")]
impl OcrBackend for VisionOcr {
    fn available(&self) -> bool { false }
    fn languages(&self) -> Vec<OcrLanguage> { Vec::new() }
    fn recognize_gray8(&self, _: &[u8], _: u32, _: u32, _: Option<&str>) -> Option<OcrPage> { None }
}

#[cfg(all(unix, not(target_os = "macos")))]
struct TesseractCliOcr;

#[cfg(all(unix, not(target_os = "macos")))]
impl OcrBackend for TesseractCliOcr {
    fn available(&self) -> bool {
        std::process::Command::new("tesseract").arg("--version").output().is_ok_and(|o| o.status.success())
    }
    fn languages(&self) -> Vec<OcrLanguage> { Vec::new() }
    fn recognize_gray8(&self, _: &[u8], _: u32, _: u32, _: Option<&str>) -> Option<OcrPage> { None }
}

/// The letters and digits in readable words, or `None` without text recognition. Words that can
/// only be read the right way up count extra.
pub(crate) fn readable(img: &Image16, dpi: f32) -> Option<f32> {
    let (gray, w, h) = rgb16_to_ocr_gray8(&img.data, 4, img.width, img.height, (dpi, dpi));
    let page = default_backend().recognize_gray8(&gray, w, h, None)?;
    let mut sum = 0.0;
    for line in &page.lines {
        for word in &line.words {
            let good = word.text.chars().filter(|c| c.is_alphanumeric()).count();
            // Print read upside down comes out as short scraps and stray signs.
            if good >= 3 && good * 5 >= word.text.chars().count() * 4 {
                sum += good as f32;
            }
            if telling(&word.text) {
                sum += TELLING;
            }
        }
    }
    Some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_words_dates_and_machine_lines_are_told_from_scraps() {
        for w in ["Name", "CARD", "TESSERA", "SANITARlA", "identità", "01/02/2030", "12/29", "P<<ROSSI", "Total", "FATTURA", "sam@garden.example", "www.garden.example"] {
            assert!(telling(w), "{w}");
        }
        for w in ["", "VW", "ƎWVN", "GYVO", "99/99/2030", "1/2", "ABCDEFG", "1234", "TH", "00/31", "@", "a@b", "IBIOI"] {
            assert!(!telling(w), "{w}");
        }
    }

    #[test]
    fn a_card_is_turned_only_on_clear_evidence() {
        assert_eq!(decide([998.0, 10.0, 147.0, 3.0], [0.5, 0.0, 0.42, 0.0], false), Some(0));
        assert_eq!(decide([147.0, 3.0, 998.0, 10.0], [0.0; 4], false), Some(2));
        assert_eq!(decide([0.0; 4], [0.0, 0.0, 0.0, 1.0], true), Some(3), "the stripe alone");
        assert_eq!(decide([60.0, 5.0, 58.0, 0.0], [0.0; 4], false), None, "too close");
        assert_eq!(decide([12.0, 0.0, 0.0, 0.0], [0.0; 4], false), None, "too little text");
        assert_eq!(decide([0.0; 4], [0.0; 4], false), None);
    }

    /// The same card laid a number of quarter turns further clockwise.
    fn laid(values: [f32; 4], turns: usize) -> [f32; 4] {
        std::array::from_fn(|q| values[(q + turns) % 4])
    }

    #[test]
    fn a_legend_along_the_short_side_does_not_stand_a_card_up() {
        // Measured on the back of a driving licence.
        let (text, marks) = ([145.0, 491.0, 0.0, 77.0], [0.48, 0.0, 0.51, 0.0]);
        for turns in 0..4 {
            let want = (4 - turns as u8) % 4;
            assert_eq!(decide(laid(text, turns), laid(marks, turns), turns % 2 == 1), Some(want), "laid {turns} quarters round");
        }
    }

    #[test]
    fn a_card_printed_upright_keeps_standing() {
        // Its chip is where a lying card has one; its brand's name may run along the long side.
        for text in [[320.0, 4.0, 60.0, 0.0], [320.0, 44.0, 60.0, 0.0]] {
            for turns in 0..4 {
                let want = (4 - turns as u8) % 4;
                assert_eq!(decide(laid(text, turns), laid([0.0, 0.6, 0.0, 0.1], turns), turns % 2 == 0), Some(want), "laid {turns} quarters round");
            }
        }
        assert_eq!(decide([18.0, 0.0, 0.0, 0.0], [0.0; 4], true), None, "a little text the right way up");
    }

    #[test]
    fn a_card_that_says_nothing_lies_on_its_long_side() {
        assert_eq!(decide([0.0; 4], [0.0; 4], true), Some(1));
        assert_eq!(decide([0.0, 0.0, 0.0, 14.0], [0.0; 4], true), Some(3), "the likelier way up");
        assert_eq!(decide([0.0; 4], [0.0; 4], false), None, "already on it");
    }

    #[test]
    fn positioned_text_and_match_search_preserve_words_and_unicode() {
        let page = OcrPage {
            width: 1000,
            height: 1400,
            lines: vec![
                OcrLine {
                    words: vec![
                        OcrWord { text: "Fattura".into(), rect: [100.0, 80.0, 140.0, 30.0] },
                        OcrWord { text: "ACME".into(), rect: [260.0, 80.0, 100.0, 30.0] },
                    ],
                },
                OcrLine {
                    words: vec![
                        OcrWord { text: "Total".into(), rect: [100.0, 140.0, 90.0, 28.0] },
                        OcrWord { text: "€120.00".into(), rect: [210.0, 140.0, 130.0, 28.0] },
                    ],
                },
            ],
        };
        let pt = to_positioned_text(&page).expect("positioned text");
        assert_eq!(pt.text(), "Fattura ACME\nTotal €120.00");
        assert_eq!(find_matches(pt.text(), "acme", false), vec![(8, 12)]);
        assert_eq!(find_matches(pt.text(), "acme", true), Vec::<(usize, usize)>::new());
        assert_eq!(find_matches(pt.text(), "€120", false), vec![(19, 25)]);
    }

    #[test]
    fn suggest_stem_extracts_date_kind_and_heading_cleanly() {
        let page = OcrPage {
            width: 800,
            height: 1000,
            lines: vec![
                OcrLine {
                    words: vec![
                        OcrWord { text: "ACME".into(), rect: [40.0, 40.0, 100.0, 28.0] },
                        OcrWord { text: "Invoice".into(), rect: [160.0, 40.0, 120.0, 28.0] },
                    ],
                },
                OcrLine {
                    words: vec![OcrWord { text: "29/12/2026".into(), rect: [40.0, 90.0, 140.0, 24.0] }],
                },
            ],
        };
        let stem = suggest_stem(crate::identify::Kind::Document, &page).expect("suggested stem");
        assert_eq!(stem, "2026-12-29-document-acme-invoice");
    }

    #[test]
    fn strip_redacted_blocks_overlapping_words_only() {
        let mut page = OcrPage {
            width: 1000,
            height: 1000,
            lines: vec![
                OcrLine { words: vec![OcrWord { text: "PUBLIC".into(), rect: [100.0, 100.0, 200.0, 50.0] }] },
                OcrLine { words: vec![OcrWord { text: "SECRET".into(), rect: [100.0, 700.0, 200.0, 50.0] }] },
            ],
        };
        page.strip_redacted(&[[0.08, 0.68, 0.35, 0.78]]);
        assert_eq!(page.plain_text(), "PUBLIC");
    }

    #[cfg(windows)]
    fn draw_block_word(img: &mut Image16, word: &str, x0: u32, y0: u32, scale: u32) {
        let glyph = |c: char| -> [u8; 7] {
            match c {
                'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
                'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
                'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
                'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
                'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
                'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
                'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
                'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
                'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
                'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
                _ => [0; 7],
            }
        };
        for (ci, ch) in word.chars().enumerate() {
            let rows = glyph(ch);
            let gx = x0 + ci as u32 * 7 * scale;
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..5u32 {
                    if (bits >> (4 - rx)) & 1 == 1 {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let px = gx + rx * scale + dx;
                                let py = y0 + ry as u32 * scale + dy;
                                if px < img.width && py < img.height {
                                    let o = (py as usize * img.width as usize + px as usize) * 4;
                                    img.data[o] = 0;
                                    img.data[o + 1] = 0;
                                    img.data[o + 2] = 0;
                                    img.data[o + 3] = 65535;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn searchable_pdf_redaction_leak_proof() {
        use shinscan_image::{ExportEncoding, ExportFormat, ExportOptions, SourceColorModel, SourceFacts};
        if !available() {
            return;
        }
        let (w, h) = (1200u32, 800u32);
        let mut img = Image16 { width: w, height: h, data: vec![65535; w as usize * h as usize * 4], srgb: true };
        draw_block_word(&mut img, "PUBLIC", 180, 140, 8);
        draw_block_word(&mut img, "SECRET", 180, 520, 8);

        let facts = SourceFacts::confirmed(300.0, 8, SourceColorModel::Rgb, "test");
        let native = NativeImage::from_rgba16_with_facts(&img, &facts);
        let tone = Tone::default();
        let redaction = [0.05f32, 0.56, 0.95, 0.90];

        // 1. Unredacted baseline sees both words (validates that Windows OCR reads our fixture).
        let unredacted = recognize_native_post_redacted(&native, None, &tone, &[], (300.0, 300.0), None)
            .expect("Windows OCR returned result");
        let up_unredacted = unredacted.plain_text().to_ascii_uppercase();
        assert!(up_unredacted.contains("PUBLIC"), "baseline OCR missed PUBLIC: {up_unredacted:?}");
        assert!(up_unredacted.contains("SECRET"), "baseline OCR missed SECRET: {up_unredacted:?}");

        // 2. Post-redacted canvas OCR sees PUBLIC and leaks ZERO bytes of SECRET.
        let redacted = recognize_native_post_redacted(&native, None, &tone, &[redaction], (300.0, 300.0), None)
            .expect("post-redacted OCR returned result");
        let up_redacted = redacted.plain_text().to_ascii_uppercase();
        assert!(up_redacted.contains("PUBLIC"), "post-redacted OCR missed PUBLIC: {up_redacted:?}");
        assert!(!up_redacted.contains("SECRET"), "REDACTED WORD LEAKED IN CANVAS OCR: {up_redacted:?}");

        // 3. Searchable PDF export (both lossless MatchPage and 1-bit B&W) keeps PUBLIC and leaks ZERO SECRET.
        let dir = std::env::temp_dir().join(format!("shinscan-redact-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ep = crate::jobs::ExportPage {
            source: crate::jobs::ExportSource::Ready(std::sync::Arc::new(native)),
            crop: None,
            tone,
            redactions: vec![redaction],
            dpi_x: 300.0,
            dpi_y: 300.0,
            blended_sheet_mm: None,
            sheet: None,
            parts: Vec::new(),
            source_path: None,
        };
        let cancel = std::sync::atomic::AtomicBool::new(false);
        for (name, encoding) in [("lossless.pdf", ExportEncoding::MatchPage), ("bw1.pdf", ExportEncoding::Bw1)] {
            let out_path = dir.join(name);
            let opts = ExportOptions {
                format: ExportFormat::Pdf,
                encoding,
                searchable_pdf: true,
                ..Default::default()
            };
            crate::jobs::write_export_with_options(&[ep.clone()], &out_path, opts, &[], &cancel)
                .unwrap_or_else(|e| panic!("searchable export {name} failed: {e}"));
            let pdf_bytes = std::fs::read(&out_path).unwrap();
            // Confirm Hayro parses the generated searchable PDF cleanly.
            let mut decoded_pages = 0usize;
            crate::pdf::render_pages(pdf_bytes.clone(), |_| {}, |_, _, r| {
                r.expect("hayro rendered searchable PDF page");
                decoded_pages += 1;
            })
            .expect("hayro parsed searchable PDF");
            assert_eq!(decoded_pages, 1);

            let pdf_upper = String::from_utf8_lossy(&pdf_bytes).to_ascii_uppercase();
            assert!(pdf_upper.contains("3 TR"), "{name} missing invisible 3 Tr text mode");
            assert!(pdf_upper.contains("PUBLIC"), "{name} missing PUBLIC in searchable PDF text stream");
            assert!(!pdf_upper.contains("SECRET"), "REDACTED WORD LEAKED INTO SEARCHABLE PDF {name}!");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
