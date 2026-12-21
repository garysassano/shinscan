//! How much text can be read on a picture, by the text recognition built into Windows. It runs
//! on this computer only, and what it reads is counted and dropped, never kept or shown.

use shinscan_image::Image16;

/// Worth of a word that can only be read the right way up, in letters.
const TELLING: f32 = 40.0;

/// Words found on bank, identity, health and driving cards, without accents. Print that is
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
    "CUSTOMER", "SERVICE", "SERVIZIO", "PROPERTY", "ISSUED",
];

/// A known card word (one wrong letter allowed in long ones), a date, or the `<<` of a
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
        WORDS.iter().any(|w| {
            let wrong = w.len().abs_diff(t.chars().count()) == 0 && w.chars().zip(t.chars()).filter(|(a, b)| a != b).count() <= usize::from(w.len() >= 7);
            *w == t || wrong
        })
    };
    if up.contains("<<") || up.split(|c: char| !c.is_alphabetic()).any(|t| t.len() >= 4 && known(t)) {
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
/// tells. Text decides first, together with the chip or stripe; a card already upright is only
/// turned on clear evidence.
pub(crate) fn card_turns(img: &Image16, dpi: f32) -> Option<u8> {
    use std::sync::Mutex;
    // Every edit renders the page again: remember the last few cards.
    static SEEN: Mutex<Vec<(u32, Option<u8>)>> = Mutex::new(Vec::new());
    let key = shinscan_image::crc32_bytes(img.bytes()) ^ img.width;
    if let Some(&(_, t)) = SEEN.lock().ok()?.iter().find(|(k, _)| *k == key) {
        return t;
    }
    let marks = shinscan_image::card_marks(img, dpi);
    let text: [f32; 4] = std::array::from_fn(|q| readable(&shinscan_image::rotate_quarters(img, q as u8), dpi).unwrap_or(0.0));
    let turns = decide(text, marks);
    let mut seen = SEEN.lock().ok()?;
    if seen.len() >= 16 {
        seen.remove(0);
    }
    seen.push((key, turns));
    turns
}

fn decide(text: [f32; 4], marks: [f32; 4]) -> Option<u8> {
    let total: [f32; 4] = std::array::from_fn(|q| {
        // A mark counts by how much clearer it is than in the opposite place.
        let mark = if marks[q] > 0.3 { (marks[q] - marks[(q + 2) % 4]).max(0.0) } else { 0.0 };
        text[q] + 2.0 * TELLING * mark
    });
    let best = (0..4).max_by(|&a, &b| total[a].total_cmp(&total[b]))?;
    let second = (0..4).filter(|&q| q != best).map(|q| total[q]).fold(0.0, f32::max);
    (total[best] >= 25.0 && total[best] >= second * 1.3 + 10.0).then_some(best as u8)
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
        for w in ["Name", "CARD", "TESSERA", "SANITARlA", "identità", "01/02/2030", "12/29", "P<<ROSSI"] {
            assert!(telling(w), "{w}");
        }
        for w in ["", "VW", "ƎWVN", "GYVO", "99/99/2030", "1/2", "ABCDEFG", "1234", "TH", "00/31"] {
            assert!(!telling(w), "{w}");
        }
    }

    #[test]
    fn a_card_is_turned_only_on_clear_evidence() {
        assert_eq!(decide([998.0, 10.0, 147.0, 3.0], [0.5, 0.0, 0.42, 0.0]), Some(0));
        assert_eq!(decide([147.0, 3.0, 998.0, 10.0], [0.0; 4]), Some(2));
        assert_eq!(decide([0.0; 4], [0.0, 0.0, 0.0, 1.0]), Some(3), "the stripe alone");
        assert_eq!(decide([60.0, 5.0, 58.0, 0.0], [0.0; 4]), None, "too close");
        assert_eq!(decide([12.0, 0.0, 0.0, 0.0], [0.0; 4]), None, "too little text");
        assert_eq!(decide([0.0; 4], [0.0; 4]), None);
    }
}
