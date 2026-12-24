//! How much text can be read on a picture, by the text recognition built into Windows. It runs
//! on this computer only, and what it reads is counted and dropped, never kept or shown.

use shinscan_image::Image16;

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

/// The letters and digits in readable words, or `None` without text recognition. Words that can
/// only be read the right way up count extra.
#[cfg(windows)]
pub(crate) fn readable(img: &Image16, dpi: f32) -> Option<f32> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    // About 300 dpi suits the engine: small print is then some 20 pixels tall.
    let k = ((dpi / 300.0).round() as usize).max(1);
    let (fw, w, h) = (img.width as usize, img.width as usize / k, img.height as usize / k);
    let mut gray = vec![0u8; w * h];
    for (y, row) in gray.chunks_exact_mut(w).enumerate() {
        for (x, o) in row.iter_mut().enumerate() {
            let mut sum = 0u32;
            for yy in y * k..(y + 1) * k {
                for p in img.data[(yy * fw + x * k) * 4..(yy * fw + (x + 1) * k) * 4].chunks_exact(4) {
                    sum += (54 * (p[0] >> 8) as u32 + 183 * (p[1] >> 8) as u32 + 19 * (p[2] >> 8) as u32) >> 8;
                }
            }
            *o = (sum / (k * k) as u32) as u8;
        }
    }
    let read = || -> windows::core::Result<f32> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
        let writer = DataWriter::new()?;
        writer.WriteBytes(&gray)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Gray8, w as i32, h as i32)?;
        let mut sum = 0.0;
        for line in engine.RecognizeAsync(&bitmap)?.join()?.Lines()? {
            for word in line.Words()? {
                let word = word.Text()?.to_string();
                let good = word.chars().filter(|c| c.is_alphanumeric()).count();
                // Print read upside down comes out as short scraps and stray signs.
                if good >= 3 && good * 5 >= word.chars().count() * 4 {
                    sum += good as f32;
                }
                if telling(&word) {
                    sum += TELLING;
                }
            }
        }
        Ok(sum)
    };
    read().ok()
}

#[cfg(not(windows))]
pub(crate) fn readable(_: &Image16, _: f32) -> Option<f32> {
    None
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
}
