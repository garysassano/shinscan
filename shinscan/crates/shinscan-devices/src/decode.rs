//! Page images from devices: PNG, JPEG and BMP (WIA's default).

use std::io::Cursor;

use shinscan_image::{
    DEFAULT_ASSUMED_DPI, DepthProvenance, DpiProvenance, Image16, NativeImage, NativePixelLayout, Packer,
    SourceColorModel, SourceFacts,
};

use crate::{Error, ErrorKind};

/// Decodes a PNG, JPEG or BMP page to RGBA16, keeping 16-bit samples.
pub fn decode(bytes: &[u8]) -> Result<Image16, Error> {
    decode_with_meta(bytes).map(|(img, _)| img)
}

/// Maximum decoded image dimensions & pixel count accepted from device or file inputs.
const MAX_DECODE_DIM: u32 = 65_535;
const MAX_DECODE_PIXELS: u64 = 250_000_000;

fn check_decode_dims(w: u32, h: u32, what: &str) -> Result<usize, Error> {
    let bad = |m: String| Error::new(ErrorKind::Protocol, format!("page image: {m}"));
    if w == 0 || h == 0 || w > MAX_DECODE_DIM || h > MAX_DECODE_DIM {
        return Err(bad(format!("unsupported {what} dimensions {w}×{h}")));
    }
    let pixels = (w as u64).checked_mul(h as u64).ok_or_else(|| bad("dimensions overflow".into()))?;
    if pixels > MAX_DECODE_PIXELS {
        return Err(bad(format!("unsupported {what} dimensions {w}×{h} ({pixels} px exceeds limit)")));
    }
    usize::try_from(pixels).map_err(|_| bad("dimensions exceed addressable memory".into()))
}

fn expand_row_into_rgba16(
    src: &[u8],
    dst_row: &mut [u16],
    channels: usize,
    is_16bit: bool,
) {
    if is_16bit {
        let stride = channels * 2;
        for (o, px) in dst_row.chunks_exact_mut(4).zip(src.chunks_exact(stride)) {
            let s = |k: usize| u16::from_be_bytes([px[k * 2], px[k * 2 + 1]]);
            match channels {
                1 => {
                    let g = s(0);
                    o.copy_from_slice(&[g, g, g, u16::MAX]);
                }
                2 => {
                    let g = s(0);
                    o.copy_from_slice(&[g, g, g, s(1)]);
                }
                3 => o.copy_from_slice(&[s(0), s(1), s(2), u16::MAX]),
                _ => o.copy_from_slice(&[s(0), s(1), s(2), s(3)]),
            }
        }
    } else {
        for (o, px) in dst_row.chunks_exact_mut(4).zip(src.chunks_exact(channels)) {
            match channels {
                1 => {
                    let g = px[0] as u16 * 257;
                    o.copy_from_slice(&[g, g, g, u16::MAX]);
                }
                2 => {
                    let g = px[0] as u16 * 257;
                    o.copy_from_slice(&[g, g, g, px[1] as u16 * 257]);
                }
                3 => o.copy_from_slice(&[px[0] as u16 * 257, px[1] as u16 * 257, px[2] as u16 * 257, u16::MAX]),
                _ => o.copy_from_slice(&[px[0] as u16 * 257, px[1] as u16 * 257, px[2] as u16 * 257, px[3] as u16 * 257]),
            }
        }
    }
}

/// [`decode_native`] as RGBA16.
pub fn decode_with_meta(bytes: &[u8]) -> Result<(Image16, SourceFacts), Error> {
    let (img, meta) = decode_native(bytes)?;
    Ok((img.to_rgba16().map_err(bad)?, meta))
}

fn bad(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::Protocol, format!("page image: {e}"))
}

/// Decodes a PNG, JPEG or BMP page together with header resolution, sample depth, and native
/// color model metadata, a few rows at a time and straight into the layout it is kept in.
/// Dimensions are checked before anything is allocated.
pub fn decode_native(bytes: &[u8]) -> Result<(NativeImage, SourceFacts), Error> {
    if bytes.starts_with(b"\x89PNG") {
        png_native(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        jpeg_native(bytes)
    } else if bytes.starts_with(b"BM") {
        bmp_native(bytes).map_err(bad)
    } else {
        Err(bad(format!("unknown format (starts {:02x?})", &bytes[..bytes.len().min(4)])))
    }
}

/// Rows of `w` pixels decoded before they are packed.
fn rows_at_once(w: u32) -> usize {
    ((1 << 16) / w as usize).max(1)
}

fn png_native(bytes: &[u8]) -> Result<(NativeImage, SourceFacts), Error> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(bad)?;
    let ihdr = reader.info();
    let (w, h, interlaced) = (ihdr.width, ihdr.height, ihdr.interlaced);
    let src_bits = match ihdr.bit_depth {
        png::BitDepth::One => 1,
        png::BitDepth::Two => 2,
        png::BitDepth::Four => 4,
        png::BitDepth::Eight => 8,
        png::BitDepth::Sixteen => 16,
    };
    let color_model = match (ihdr.color_type, src_bits) {
        (png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha, 1) => SourceColorModel::BlackWhite,
        (png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha, _) => SourceColorModel::Gray,
        _ => SourceColorModel::Rgb,
    };
    let mut meta = shinscan_image::png_facts(ihdr.pixel_dims, src_bits, color_model);
    meta.icc_profile = shinscan_image::icc::extract_png_icc(bytes).map(std::sync::Arc::<[u8]>::from);
    check_decode_dims(w, h, "PNG")?;
    let (out_color, out_depth) = reader.output_color_type();
    let (channels, is_16) = (out_color.samples(), out_depth == png::BitDepth::Sixteen);
    // Only an interlaced picture has to be unpacked whole first.
    let mut frame = Vec::new();
    if interlaced {
        let len = reader.output_buffer_size().ok_or_else(|| bad("PNG too large"))?;
        frame.try_reserve_exact(len).map_err(|_| bad(format!("cannot allocate interlaced PNG frame ({len} B)")))?;
        frame.resize(len, 0);
        reader.next_frame(&mut frame).map_err(bad)?;
    }
    let stride = w as usize * channels * if is_16 { 2 } else { 1 };
    let mut out = Packer::new(w, h, true, &meta);
    let mut room = vec![0u16; rows_at_once(w) * w as usize * 4];
    for y in (0..h as usize).step_by(rows_at_once(w)) {
        let n = rows_at_once(w).min(h as usize - y);
        let room = &mut room[..n * w as usize * 4];
        for (i, to) in room.chunks_exact_mut(w as usize * 4).enumerate() {
            if interlaced {
                expand_row_into_rgba16(&frame[(y + i) * stride..][..stride], to, channels, is_16);
                continue;
            }
            let row = reader.next_row().map_err(bad)?.ok_or_else(|| bad("truncated PNG row"))?;
            if row.data().len() != stride {
                return Err(bad("unexpected PNG row stride"));
            }
            expand_row_into_rgba16(row.data(), to, channels, is_16);
        }
        out.push(room).map_err(bad)?;
    }
    if !interlaced {
        reader.finish().map_err(bad)?;
    }
    Ok((out.finish().map_err(bad)?, meta))
}

fn jpeg_native(bytes: &[u8]) -> Result<(NativeImage, SourceFacts), Error> {
    let (parsed_dpi, mut source_note) = shinscan_image::meta::parse_jpeg_dpi(bytes);
    let (dpi_x, dpi_y, dpi_provenance) = match parsed_dpi {
        Some((x, y)) => (x, y, DpiProvenance::Header),
        None => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed),
    };
    if (dpi_x - dpi_y).abs() > 0.5 && source_note.is_none() {
        source_note = Some(format!("unequal axes ({dpi_x:.0}×{dpi_y:.0} dpi)"));
    }
    let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    // Validate dimensions from SOF header BEFORE allocating decode buffers.
    dec.read_info().map_err(bad)?;
    let pre_info = dec.info().ok_or_else(|| bad("no JPEG info"))?;
    let (w, h) = (pre_info.width as u32, pre_info.height as u32);
    let pixels = check_decode_dims(w, h, "JPEG")?;
    let mut px = dec.decode().map_err(bad)?;
    let format = dec.info().ok_or_else(|| bad("no JPEG info"))?.pixel_format;
    let (bits_per_sample, color_model) = match format {
        jpeg_decoder::PixelFormat::L8 => (8, SourceColorModel::Gray),
        jpeg_decoder::PixelFormat::L16 => (16, SourceColorModel::Gray),
        jpeg_decoder::PixelFormat::RGB24 | jpeg_decoder::PixelFormat::CMYK32 => (8, SourceColorModel::Rgb),
    };
    let meta = SourceFacts {
        dpi_x,
        dpi_y,
        dpi_provenance,
        requested_dpi: None,
        bits_per_sample,
        depth_provenance: DepthProvenance::Header,
        requested_bits: None,
        color_model,
        route: Some("JPEG".into()),
        lossy_transport: true,
        source_note,
        pdf_page_mm: None,
        icc_profile: shinscan_image::icc::extract_jpeg_icc(bytes).map(std::sync::Arc::<[u8]>::from),
    };
    let img = match format {
        // These come as they are kept.
        jpeg_decoder::PixelFormat::L8 => {
            px.truncate(pixels);
            NativeImage::from_raw(w, h, NativePixelLayout::Gray8, true, px)
        }
        jpeg_decoder::PixelFormat::RGB24 => {
            px.truncate(pixels * 3);
            NativeImage::from_raw(w, h, NativePixelLayout::Rgb8, true, px)
        }
        jpeg_decoder::PixelFormat::L16 => pack(w, h, &meta, &px, |&[a, b]: &[u8; 2]| [u16::from_be_bytes([a, b]); 3]),
        jpeg_decoder::PixelFormat::CMYK32 => pack(w, h, &meta, &px, |&[c, m, y, k]: &[u8; 4]| {
            [c, m, y].map(|v| ((255 - v as u32) * (255 - k as u32) / 255) as u16 * 257)
        }),
    };
    Ok((img.map_err(bad)?, meta))
}

/// Packs pixels of `N` bytes that `rgb` turns into 16-bit ones.
fn pack<const N: usize>(w: u32, h: u32, meta: &SourceFacts, px: &[u8], rgb: impl Fn(&[u8; N]) -> [u16; 3]) -> Result<NativeImage, String> {
    let mut out = Packer::new(w, h, true, meta);
    let mut room = Vec::new();
    for part in px.as_chunks::<N>().0.chunks(1 << 16) {
        room.clear();
        room.extend(part.iter().map(&rgb).flat_map(|[r, g, b]| [r, g, b, u16::MAX]));
        out.push(&room)?;
    }
    out.finish()
}

/// Layout of an uncompressed BMP (1/8-bit palette, 24/32-bit BGR(A), 48-bit BGR16; bottom-up or
/// top-down): enough to decode rows as they arrive, before the whole file is in.
pub(crate) struct BmpLayout {
    pub w: usize,
    pub h: usize,
    pub top_down: bool,
    bpp: usize,
    pub stride: usize,
    /// Byte offset of the first stored row.
    pub offset: usize,
    palette: Vec<[u8; 3]>,
    pub x_ppm: i32,
    pub y_ppm: i32,
}

impl BmpLayout {
    /// Parses the headers and palette from the start of the file (`b` may be just its beginning).
    pub(crate) fn parse(b: &[u8]) -> Result<BmpLayout, String> {
        let need = |n: usize| if b.len() < n { Err(format!("BMP truncated at {n}")) } else { Ok(()) };
        need(54)?;
        let u16le = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32le = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let (offset, header) = (u32le(10) as usize, u32le(14) as usize);
        let (w, h_raw) = (u32le(18) as i32, u32le(22) as i32);
        let (bpp, compression) = (u16le(28) as usize, u32le(30));
        let (x_ppm, y_ppm) = if header >= 40 {
            (u32le(38) as i32, u32le(42) as i32)
        } else {
            (0, 0)
        };
        if bpp == 16 {
            return Err("16-bit BMP (e.g. WIA 16-bit grayscale BMP) is not supported by the BMP decoder".into());
        }
        if w <= 0 || h_raw == 0 || !matches!(compression, 0 | 3) || !matches!(bpp, 1 | 8 | 24 | 32 | 48) {
            return Err(format!("unsupported BMP ({w}x{h_raw}, {bpp} bits, compression {compression})"));
        }
        let (w, h, top_down) = (w as usize, h_raw.unsigned_abs() as usize, h_raw < 0);
        if w > MAX_DECODE_DIM as usize || h > MAX_DECODE_DIM as usize || (w as u64).saturating_mul(h as u64) > MAX_DECODE_PIXELS {
            return Err(format!("unsupported BMP dimensions {w}×{h}"));
        }
        let stride = w.checked_mul(bpp).ok_or("BMP stride overflow")?.div_ceil(32).checked_mul(4).ok_or("BMP stride overflow")?;
        let colors = match u32le(46) as usize {
            0 if bpp <= 8 => 1 << bpp,
            n => n,
        };
        if bpp <= 8 && colors > 256 {
            return Err(format!("invalid BMP palette size {colors}"));
        }
        let palette: Vec<[u8; 3]> = if bpp <= 8 {
            need(14 + header + colors * 4)?;
            (0..colors).map(|i| { let o = 14 + header + i * 4; [b[o + 2], b[o + 1], b[o]] }).collect()
        } else {
            Vec::new()
        };
        Ok(BmpLayout { w, h, top_down, bpp, stride, offset, palette, x_ppm, y_ppm })
    }

    pub(crate) fn source_facts(&self) -> SourceFacts {
        let (bits_per_sample, color_model) = match self.bpp {
            1 => (1, SourceColorModel::BlackWhite),
            8 => {
                let gray = !self.palette.is_empty() && self.palette.iter().all(|p| p[0] == p[1] && p[1] == p[2]);
                (8, if gray { SourceColorModel::Gray } else { SourceColorModel::Rgb })
            }
            48 => (16, SourceColorModel::Rgb),
            _ => (8, SourceColorModel::Rgb),
        };
        let (dpi_x, dpi_y, dpi_provenance, mut source_note) = if self.x_ppm > 0 && self.y_ppm > 0 {
            let dx = self.x_ppm as f32 * 0.0254;
            let dy = self.y_ppm as f32 * 0.0254;
            match (SourceFacts::valid_dpi(dx), SourceFacts::valid_dpi(dy)) {
                (Some(x), Some(y)) => (x, y, DpiProvenance::Header, None),
                _ => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid BMP pixels-per-metre header".into())),
            }
        } else {
            (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, None)
        };
        if (dpi_x - dpi_y).abs() > 0.5 && source_note.is_none() {
            source_note = Some(format!("unequal axes ({dpi_x:.0}×{dpi_y:.0} dpi)"));
        }
        SourceFacts {
            dpi_x,
            dpi_y,
            dpi_provenance,
            requested_dpi: None,
            bits_per_sample,
            depth_provenance: DepthProvenance::Header,
            requested_bits: None,
            color_model,
            route: Some("BMP".into()),
            lossy_transport: false,
            source_note,
            pdf_page_mm: None,
            icc_profile: None,
        }
    }

    /// Image row (0 = top) held in stored row `r`.
    pub(crate) fn image_row(&self, r: usize) -> usize {
        if self.top_down { r } else { self.h - 1 - r }
    }

    /// Decodes one stored row into `w` RGB16 pixels.
    fn row(&self, row: &[u8], out: &mut [u16]) {
        for x in 0..self.w {
            let px: [u16; 3] = match self.bpp {
                1 | 8 => {
                    let i = if self.bpp == 1 { (row[x / 8] >> (7 - x % 8)) & 1 } else { row[x] } as usize;
                    self.palette.get(i).copied().unwrap_or([0; 3]).map(|c| c as u16 * 257)
                }
                24 | 32 => {
                    let o = x * self.bpp / 8;
                    [row[o + 2], row[o + 1], row[o]].map(|c| c as u16 * 257)
                }
                _ => {
                    let o = x * 6;
                    let c = |k: usize| u16::from_le_bytes([row[o + k], row[o + k + 1]]);
                    [c(4), c(2), c(0)]
                }
            };
            out[x * 3..][..3].copy_from_slice(&px);
        }
    }

    /// Decodes stored rows `first..first + n` (their bytes in `data`) directly into RGBA16
    /// without an intermediate full-frame RGB16 buffer, in top-to-bottom order.
    pub(crate) fn rows(&self, data: &[u8], first: usize, n: usize) -> Result<(usize, Image16), String> {
        let need_bytes = n.checked_mul(self.stride).ok_or("BMP row byte overflow")?;
        if data.len() < need_bytes {
            return Err("BMP rows truncated".into());
        }
        let len_u16 = self.w.checked_mul(n).and_then(|p| p.checked_mul(4)).ok_or("BMP RGBA16 overflow")?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(len_u16).map_err(|_| "cannot allocate BMP output buffer")?;
        rgba.resize(len_u16, u16::MAX);
        let mut tmp_row = vec![0u16; self.w * 3];
        for i in 0..n {
            // Bottom-up files store the image upside down: reverse within the strip.
            let dst = if self.top_down { i } else { n - 1 - i };
            self.row(&data[i * self.stride..], &mut tmp_row);
            let out_row = &mut rgba[dst * self.w * 4..(dst + 1) * self.w * 4];
            for (o, px) in out_row.chunks_exact_mut(4).zip(tmp_row.chunks_exact(3)) {
                o[0] = px[0];
                o[1] = px[1];
                o[2] = px[2];
            }
        }
        let top = if self.top_down { first } else { self.image_row(first + n - 1) };
        Ok((top, Image16 { width: self.w as u32, height: n as u32, data: rgba, srgb: true }))
    }
}

fn bmp_native(b: &[u8]) -> Result<(NativeImage, SourceFacts), String> {
    let l = BmpLayout::parse(b)?;
    let end = l.offset.checked_add(l.stride.checked_mul(l.h).ok_or("BMP size overflow")?).ok_or("BMP offset overflow")?;
    if b.len() < end {
        return Err(format!("BMP truncated at {end}"));
    }
    let meta = l.source_facts();
    let step = rows_at_once(l.w as u32);
    let mut out = Packer::new(l.w as u32, l.h as u32, true, &meta);
    for y in (0..l.h).step_by(step) {
        let n = step.min(l.h - y);
        let first = if l.top_down { y } else { l.h - y - n };
        out.push(&l.rows(&b[l.offset + first * l.stride..end], first, n)?.1.data)?;
    }
    Ok((out.finish()?, meta))
}

#[cfg(test)]
mod tests {
    use super::BmpLayout;

    /// A 3-wide, 5-tall 24-bit BMP whose row y has grey level 10·y (stored in `order`).
    fn ramp(top_down: bool) -> Vec<u8> {
        let (w, h) = (3usize, 5usize);
        let stride = 12;
        let mut b = vec![0u8; 54];
        b[0..2].copy_from_slice(b"BM");
        b[10..14].copy_from_slice(&54u32.to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        b[22..26].copy_from_slice(&(if top_down { -(h as i32) } else { h as i32 }).to_le_bytes());
        b[28..30].copy_from_slice(&24u16.to_le_bytes());
        for r in 0..h {
            let y = if top_down { r } else { h - 1 - r };
            let mut row = vec![(10 * y) as u8; w * 3];
            row.resize(stride, 0);
            b.extend_from_slice(&row);
        }
        b
    }

    #[test]
    fn partial_rows_decode_in_image_order() {
        for top_down in [true, false] {
            let b = ramp(top_down);
            let l = BmpLayout::parse(&b[..54]).unwrap();
            // Stored rows 1..3 only (as if the rest hadn't arrived).
            let (y, img) = l.rows(&b[54 + 12..54 + 36], 1, 2).unwrap();
            let expect_top = if top_down { 1 } else { 2 };
            assert_eq!((y, img.height), (expect_top, 2), "top_down {top_down}");
            for i in 0..2 {
                assert_eq!(img.data[i * 3 * 4], (10 * (expect_top + i)) as u16 * 257, "top_down {top_down} row {i}");
            }
        }
    }

    #[test]
    fn decodes_bottom_up_24_bit_bmp() {
        // 2×2: bottom row stored first. Top row red, green; bottom row blue, white.
        let mut b = vec![0u8; 54];
        b[0..2].copy_from_slice(b"BM");
        b[10..14].copy_from_slice(&54u32.to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&2i32.to_le_bytes());
        b[22..26].copy_from_slice(&2i32.to_le_bytes());
        b[28..30].copy_from_slice(&24u16.to_le_bytes());
        b.extend([255, 0, 0, 255, 255, 255, 0, 0]); // bottom: blue, white (BGR) + 2 pad
        b.extend([0, 0, 255, 0, 255, 0, 0, 0]); // top: red, green + 2 pad
        let img = super::decode(&b).unwrap();
        let px = |i: usize| [img.data[i * 4] / 257, img.data[i * 4 + 1] / 257, img.data[i * 4 + 2] / 257];
        assert_eq!([px(0), px(1), px(2), px(3)], [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]]);
    }

    #[test]
    fn decode_with_meta_reads_bmp_dpi_and_rejects_16bit_bmp_cleanly() {
        let mut b = ramp(true);
        // 600 dpi ≈ 23622 px/m
        let ppm: i32 = 23622;
        b[38..42].copy_from_slice(&ppm.to_le_bytes());
        b[42..46].copy_from_slice(&ppm.to_le_bytes());
        let (_img, meta) = super::decode_with_meta(&b).unwrap();
        assert!((meta.dpi() - 600.0).abs() < 0.5, "BMP dpi {}", meta.dpi());
        assert_eq!(meta.dpi_provenance, shinscan_image::DpiProvenance::Header);
        assert_eq!(meta.bits_per_sample, 8);

        // 16-bit BMP must return an explicit protocol error rather than misinterpreting samples.
        b[28..30].copy_from_slice(&16u16.to_le_bytes());
        let err = super::decode_with_meta(&b).err().unwrap();
        assert_eq!(err.kind, crate::ErrorKind::Protocol);
        assert!(err.message.contains("16-bit BMP"));
    }

    /// An original opens the same whichever way it is read, and keeps every sample.
    #[test]
    fn originals_open_the_same_on_one_core_and_on_all() {
        use shinscan_image::{Image16, NativeImage, SourceColorModel as M, SourceFacts};
        let (w, h) = (300u32, 420u32);
        for (bits, model) in [(8, M::Rgb), (16, M::Rgb), (8, M::Gray), (16, M::Gray)] {
            let mut data = Vec::new();
            for i in 0..w * h {
                let v = |k: u32| {
                    let v = (i.wrapping_mul(2654435761).wrapping_add(k * 7919) >> 9) as u16;
                    if bits == 8 { v / 257 * 257 } else { v }
                };
                let rgb = if model == M::Rgb { [v(0), v(1), v(2)] } else { [v(0); 3] };
                data.extend([rgb[0], rgb[1], rgb[2], u16::MAX]);
            }
            let img = Image16 { width: w, height: h, data, srgb: true };
            let native = NativeImage::from_rgba16_with_facts(&img, &SourceFacts::confirmed(600.0, bits, model, ""));
            let path = std::env::temp_dir().join(format!("shinscan-open-{}-{bits}-{model:?}.png", std::process::id()));
            shinscan_image::save_original_native(&path, &native, bits, Some((600.0, 600.0)), model != M::Rgb).unwrap();
            let one = super::decode_native(&std::fs::read(&path).unwrap()).unwrap();
            let all = shinscan_image::load_packed(&path);
            std::fs::remove_file(&path).unwrap();
            assert!(one.0 == native, "{bits}-bit {model:?}");
            assert!(all.is_some_and(|all| all.0 == native && format!("{:?}", all.1) == format!("{:?}", one.1)), "{bits}-bit {model:?}");
        }
    }

    #[test]
    fn decode_with_meta_reads_png_phys_depth_and_marks_missing_as_assumed() {
        let dir = std::env::temp_dir().join(format!("shinscan-dec-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rgb = [1001u16, 2003, 3005, 4007, 5009, 6011];
        let p600 = dir.join("six.png");
        shinscan_image::save_png16_dpi(&p600, 2, 1, &rgb, Some(600.0)).unwrap();
        let (img, meta) = super::decode_with_meta(&std::fs::read(&p600).unwrap()).unwrap();
        assert_eq!(meta.bits_per_sample, 16);
        assert!((meta.dpi() - 600.0).abs() < 0.5);
        assert_eq!(meta.dpi_provenance, shinscan_image::DpiProvenance::Header);
        assert_eq!(&img.data[..3], &[1001, 2003, 3005]);

        let pnodpi = dir.join("nodpi.png");
        shinscan_image::save_png8(&pnodpi, 2, 1, &rgb).unwrap();
        let (_img2, meta2) = super::decode_with_meta(&std::fs::read(&pnodpi).unwrap()).unwrap();
        assert_eq!(meta2.dpi_provenance, shinscan_image::DpiProvenance::Assumed);
        assert_eq!(meta2.dpi(), 300.0);
        assert!(meta2.dpi_label().contains("assumed"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
