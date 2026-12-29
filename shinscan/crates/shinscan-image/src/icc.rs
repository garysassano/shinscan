//! Pure-Rust ICC color profile generation, parsing, extraction, and validation.
//!
//! Provides compact, spec-compliant IEC 61966-2.1 sRGB and Grayscale sRGB v2.1.0 ICC profiles
//! for PDF/A-2b `/OutputIntents`, PNG `iCCP`, JPEG `APP2 ICC_PROFILE`, and TIFF tag `34675`,
//! plus zero-dependency extractors for embedded profiles in PNG, JPEG, and TIFF files.

use std::sync::OnceLock;

/// Maximum embedded ICC profile size accepted from untrusted files (16 MiB).
pub const MAX_ICC_BYTES: usize = 16 * 1024 * 1024;

/// Returns a compact, spec-compliant IEC 61966-2.1 sRGB v2.1.0 display ICC profile
/// (Bradford-adapted D65→D50 primaries, exact 256-entry sRGB TRC, valid `'acsp'` header).
pub fn srgb_icc_profile() -> &'static [u8] {
    static SRGB: OnceLock<Vec<u8>> = OnceLock::new();
    SRGB.get_or_init(build_srgb_icc_v2)
}

/// Returns a compact, spec-compliant Grayscale sRGB v2.1.0 ICC profile (`'GRAY'` color space,
/// D50 media white point, exact 256-entry sRGB `kTRC`).
pub fn gray_srgb_icc_profile() -> &'static [u8] {
    static GRAY: OnceLock<Vec<u8>> = OnceLock::new();
    GRAY.get_or_init(build_gray_srgb_icc_v2)
}

/// Validates basic ICC header integrity (length, `'acsp'` signature, RGB or GRAY data space).
pub fn is_valid_icc(icc: &[u8]) -> bool {
    if icc.len() < 128 || icc.len() > MAX_ICC_BYTES {
        return false;
    }
    if &icc[36..40] != b"acsp" {
        return false;
    }
    let declared = u32::from_be_bytes([icc[0], icc[1], icc[2], icc[3]]) as usize;
    if declared < 128 || declared > icc.len() + 4 {
        return false;
    }
    matches!(&icc[16..20], b"RGB " | b"GRAY")
}

/// Returns `true` when `icc` is a valid RGB ICC profile.
pub fn icc_is_rgb(icc: &[u8]) -> bool {
    is_valid_icc(icc) && &icc[16..20] == b"RGB "
}

/// Returns `true` when `icc` is a valid Grayscale ICC profile.
pub fn icc_is_gray(icc: &[u8]) -> bool {
    is_valid_icc(icc) && &icc[16..20] == b"GRAY"
}

/// Selects the best ICC profile bytes to embed for an output image with `gray` channels,
/// keeping `source` when valid and matching the output channel class (`GRAY` vs `RGB `),
/// or falling back to ShinScan's built-in sRGB / Gray sRGB profile.
pub fn output_icc_for<'a>(source: Option<&'a [u8]>, gray: bool) -> &'a [u8] {
    if let Some(src) = source {
        if (gray && icc_is_gray(src)) || (!gray && icc_is_rgb(src)) {
            return src;
        }
    }
    if gray { gray_srgb_icc_profile() } else { srgb_icc_profile() }
}

/// Extracts the human-readable profile description (`desc` tag, v2 `'desc'` or v4 `'mluc'`)
/// from an ICC profile.
pub fn parse_icc_description(icc: &[u8]) -> Option<String> {
    if !is_valid_icc(icc) || icc.len() < 132 {
        return None;
    }
    let count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
    let table_end = 132usize.checked_add(count.checked_mul(12)?)?;
    if table_end > icc.len() {
        return None;
    }
    for i in 0..count.min(256) {
        let entry = 132 + i * 12;
        if &icc[entry..entry + 4] != b"desc" {
            continue;
        }
        let off = u32::from_be_bytes([icc[entry + 4], icc[entry + 5], icc[entry + 6], icc[entry + 7]]) as usize;
        let len = u32::from_be_bytes([icc[entry + 8], icc[entry + 9], icc[entry + 10], icc[entry + 11]]) as usize;
        let tag = icc.get(off..off.checked_add(len)?)?;
        if tag.len() >= 12 && &tag[0..4] == b"desc" {
            let ascii_len = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
            let s = tag.get(12..12usize.checked_add(ascii_len)?)?;
            let trimmed = s.split(|&b| b == 0).next().unwrap_or(s);
            let text = std::str::from_utf8(trimmed).ok()?.trim();
            if !text.is_empty() {
                return Some(text.to_owned());
            }
        } else if tag.len() >= 28 && &tag[0..4] == b"mluc" {
            let records = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
            if records > 0 {
                let rec_len = u32::from_be_bytes([tag[20], tag[21], tag[22], tag[23]]) as usize;
                let rec_off = u32::from_be_bytes([tag[24], tag[25], tag[26], tag[27]]) as usize;
                let raw = tag.get(rec_off..rec_off.checked_add(rec_len)?)?;
                let units: Vec<u16> = raw.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
                let text = String::from_utf16_lossy(&units);
                let text = text.trim_matches('\0').trim();
                if !text.is_empty() {
                    return Some(text.to_owned());
                }
            }
        }
    }
    None
}

/// Returns `true` if `icc`'s description indicates standard sRGB (so UI metadata doesn't clutter
/// the status line on everyday sRGB files).
pub fn is_srgb_named(icc: &[u8]) -> bool {
    parse_icc_description(icc).is_some_and(|name| {
        let lower = name.to_ascii_lowercase();
        lower.contains("srgb") || lower.contains("iec61966") || lower.contains("iec 61966")
    })
}

/// Extracts an embedded ICC profile from a PNG byte stream (`iCCP` chunk before `IDAT`).
pub fn extract_png_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_end = (pos + 8).checked_add(len)?;
        let next = data_end.checked_add(4)?;
        if next > bytes.len() {
            return None;
        }
        if kind == b"iCCP" {
            let payload = &bytes[pos + 8..data_end];
            let nul = payload.iter().position(|&b| b == 0)?;
            // Compression method byte immediately follows NUL; only 0 (zlib/deflate) is defined.
            if payload.get(nul + 1).copied()? != 0 {
                return None;
            }
            let compressed = payload.get(nul + 2..)?;
            let raw = crate::zlib_decompress(compressed, 4096).ok()?;
            return is_valid_icc(&raw).then_some(raw);
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        pos = next;
    }
    None
}

/// Extracts and reassembles an embedded ICC profile from JPEG `APP2` (`ICC_PROFILE\0`) segments.
pub fn extract_jpeg_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut chunks: Vec<(u8, &[u8])> = Vec::new();
    let mut expected_total: Option<u8> = None;
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[i + 2..i + seg_len];
        if marker == 0xE2 && payload.len() > 14 && &payload[..12] == b"ICC_PROFILE\0" {
            let seq = payload[12];
            let total = payload[13];
            if seq >= 1 && total >= seq {
                expected_total = Some(total);
                chunks.push((seq, &payload[14..]));
            }
        }
        i += seg_len;
    }
    let total = expected_total? as usize;
    if chunks.len() < total {
        return None;
    }
    chunks.sort_by_key(|&(seq, _)| seq);
    chunks.dedup_by_key(|(seq, _)| *seq);
    if chunks.len() != total {
        return None;
    }
    let total_bytes: usize = chunks.iter().map(|(_, d)| d.len()).sum();
    if total_bytes > MAX_ICC_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(total_bytes);
    for (idx, (seq, data)) in chunks.into_iter().enumerate() {
        if seq as usize != idx + 1 {
            return None;
        }
        out.extend_from_slice(data);
    }
    is_valid_icc(&out).then_some(out)
}

/// Extracts an embedded ICC profile from TIFF tag `34675` (`ICCProfile`) in the current IFD.
pub(crate) fn extract_tiff_icc<R: std::io::Read + std::io::Seek>(
    dec: &mut tiff::decoder::Decoder<R>,
) -> Option<Vec<u8>> {
    use tiff::decoder::ifd::Value;
    use tiff::tags::Tag;
    let val = dec.get_tag(Tag::Unknown(34675)).ok()?;
    let bytes: Vec<u8> = match val {
        Value::List(list) => list
            .into_iter()
            .filter_map(|v| match v {
                Value::Byte(b) => Some(b),
                Value::Short(s) if s <= 255 => Some(s as u8),
                Value::Unsigned(u) if u <= 255 => Some(u as u8),
                _ => None,
            })
            .collect(),
        _ => return None,
    };
    is_valid_icc(&bytes).then_some(bytes)
}

// ---------------------------------------------------------------------------------------------
// Minimal spec-compliant ICC v2.1.0 builder (IEC 61966-2.1 sRGB & Grayscale sRGB)

fn s15fixed16(v: f64) -> [u8; 4] {
    ((v * 65536.0).round() as i32).to_be_bytes()
}

fn tag_xyz(x: f64, y: f64, z: f64) -> Vec<u8> {
    let mut b = Vec::with_capacity(20);
    b.extend_from_slice(b"XYZ ");
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&s15fixed16(x));
    b.extend_from_slice(&s15fixed16(y));
    b.extend_from_slice(&s15fixed16(z));
    b
}

fn tag_desc(name: &str) -> Vec<u8> {
    let ascii = name.as_bytes();
    let count = (ascii.len() + 1) as u32;
    let mut b = Vec::with_capacity(90 + ascii.len());
    b.extend_from_slice(b"desc");
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&count.to_be_bytes());
    b.extend_from_slice(ascii);
    b.push(0); // NUL terminator
    // Unicode language code (4) + count (4) = 0
    b.extend_from_slice(&[0; 8]);
    // ScriptCode code (2) + count (1) + 67-byte Mac string
    b.extend_from_slice(&[0; 70]);
    b
}

fn tag_text(text: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(8 + text.len() + 1);
    b.extend_from_slice(b"text");
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(text.as_bytes());
    b.push(0);
    b
}

/// 256-entry exact IEC 61966-2.1 sRGB transfer curve (`curv` tag).
fn tag_srgb_trc() -> Vec<u8> {
    const N: usize = 256;
    let mut b = Vec::with_capacity(12 + N * 2);
    b.extend_from_slice(b"curv");
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&(N as u32).to_be_bytes());
    for i in 0..N {
        let s = i as f64 / (N - 1) as f64;
        let lin = if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) };
        let u = (lin.clamp(0.0, 1.0) * 65535.0).round() as u16;
        b.extend_from_slice(&u.to_be_bytes());
    }
    b
}

fn assemble_icc(color_space: &[u8; 4], tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut header = vec![0u8; 128];
    // Version 2.1.0.0
    header[8] = 2;
    header[9] = 0x10;
    // Device class: display ('mntr')
    header[12..16].copy_from_slice(b"mntr");
    // Data color space ('RGB ' or 'GRAY')
    header[16..20].copy_from_slice(color_space);
    // Profile Connection Space: 'XYZ '
    header[20..24].copy_from_slice(b"XYZ ");
    // Creation date: 2026-01-01 00:00:00 UTC
    header[24..26].copy_from_slice(&2026u16.to_be_bytes());
    header[26..28].copy_from_slice(&1u16.to_be_bytes());
    header[28..30].copy_from_slice(&1u16.to_be_bytes());
    // File signature: 'acsp'
    header[36..40].copy_from_slice(b"acsp");
    // Rendering intent: 0 (Perceptual)
    // PCS illuminant D50 (0.9642, 1.0000, 0.8249)
    header[68..72].copy_from_slice(&s15fixed16(0.9642));
    header[72..76].copy_from_slice(&s15fixed16(1.0000));
    header[76..80].copy_from_slice(&s15fixed16(0.8249));

    let tag_count = tags.len();
    let mut data_off = 128 + 4 + tag_count * 12;
    let mut table = Vec::with_capacity(4 + tag_count * 12);
    table.extend_from_slice(&(tag_count as u32).to_be_bytes());
    let mut body = Vec::new();

    // Deduplicate identical tag payloads (e.g. rTRC/gTRC/bTRC share one 524-byte curve).
    let mut placed: Vec<(&[u8], usize, usize)> = Vec::new();
    for (sig, payload) in tags {
        let (off, len) = if let Some(&(_, prev_off, prev_len)) = placed.iter().find(|&&(p, _, _)| p == payload.as_slice()) {
            (prev_off, prev_len)
        } else {
            let off = data_off;
            let len = payload.len();
            body.extend_from_slice(payload);
            while body.len() % 4 != 0 {
                body.push(0);
            }
            data_off = 128 + 4 + tag_count * 12 + body.len();
            placed.push((payload.as_slice(), off, len));
            (off, len)
        };
        table.extend_from_slice(*sig);
        table.extend_from_slice(&(off as u32).to_be_bytes());
        table.extend_from_slice(&(len as u32).to_be_bytes());
    }

    let total = (128 + table.len() + body.len()) as u32;
    header[0..4].copy_from_slice(&total.to_be_bytes());

    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&header);
    out.extend_from_slice(&table);
    out.extend_from_slice(&body);
    out
}

fn build_srgb_icc_v2() -> Vec<u8> {
    let trc = tag_srgb_trc();
    // Standard IEC 61966-2.1 sRGB primaries Bradford-adapted from D65 to D50 PCS.
    let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", tag_desc("sRGB IEC61966-2.1")),
        (b"cprt", tag_text("Public Domain")),
        (b"wtpt", tag_xyz(0.95045, 1.00000, 1.08905)),
        (b"bkpt", tag_xyz(0.0, 0.0, 0.0)),
        (b"rXYZ", tag_xyz(0.43607, 0.22249, 0.01392)),
        (b"gXYZ", tag_xyz(0.38515, 0.71687, 0.09708)),
        (b"bXYZ", tag_xyz(0.14307, 0.06061, 0.71410)),
        (b"rTRC", trc.clone()),
        (b"gTRC", trc.clone()),
        (b"bTRC", trc),
    ];
    assemble_icc(b"RGB ", &tags)
}

fn build_gray_srgb_icc_v2() -> Vec<u8> {
    let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", tag_desc("sRGB Gray")),
        (b"cprt", tag_text("Public Domain")),
        (b"wtpt", tag_xyz(0.95045, 1.00000, 1.08905)),
        (b"bkpt", tag_xyz(0.0, 0.0, 0.0)),
        (b"kTRC", tag_srgb_trc()),
    ];
    assemble_icc(b"GRAY", &tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_srgb_and_gray_profiles_are_valid_and_compact() {
        let rgb = srgb_icc_profile();
        assert!(is_valid_icc(rgb));
        assert!(icc_is_rgb(rgb));
        assert!(!icc_is_gray(rgb));
        assert!(rgb.len() < 2048, "compact profile expected, got {} bytes", rgb.len());
        assert_eq!(parse_icc_description(rgb).as_deref(), Some("sRGB IEC61966-2.1"));
        assert!(is_srgb_named(rgb));

        let gray = gray_srgb_icc_profile();
        assert!(is_valid_icc(gray));
        assert!(icc_is_gray(gray));
        assert!(!icc_is_rgb(gray));
        assert_eq!(parse_icc_description(gray).as_deref(), Some("sRGB Gray"));
        assert!(is_srgb_named(gray));
    }

    #[test]
    fn jpeg_multi_chunk_icc_extraction_reassembles_out_of_order_chunks() {
        let profile = srgb_icc_profile();
        let (a, b) = profile.split_at(profile.len() / 2);
        let mut jpeg = vec![0xFF, 0xD8];
        // Write chunk 2 before chunk 1 to verify sequence sorting.
        for (seq, part) in [(2u8, b), (1u8, a)] {
            let mut payload = b"ICC_PROFILE\0".to_vec();
            payload.push(seq);
            payload.push(2);
            payload.extend_from_slice(part);
            jpeg.extend_from_slice(&[0xFF, 0xE2]);
            jpeg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            jpeg.extend_from_slice(&payload);
        }
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let extracted = extract_jpeg_icc(&jpeg).expect("ICC should reassemble");
        assert_eq!(extracted, profile);
    }
}
