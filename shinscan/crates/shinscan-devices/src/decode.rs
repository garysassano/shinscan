//! Page images from devices: PNG, JPEG and BMP (WIA's default) to RGBA16.

use std::io::Cursor;

use shinscan_image::{Image16, Samples};

use crate::{Error, ErrorKind};

/// Decodes a PNG, JPEG or BMP page to RGBA16, keeping 16-bit samples.
pub fn decode(bytes: &[u8]) -> Result<Image16, Error> {
    let bad = |e: String| Error::new(ErrorKind::Protocol, format!("page image: {e}"));
    if bytes.starts_with(b"\x89PNG") {
        let mut dec = png::Decoder::new(Cursor::new(bytes));
        dec.set_transformations(png::Transformations::EXPAND);
        let mut reader = dec.read_info().map_err(|e| bad(e.to_string()))?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or_else(|| bad("too large".into()))?];
        let info = reader.next_frame(&mut buf).map_err(|e| bad(e.to_string()))?;
        let channels = info.color_type.samples();
        let (w, h) = (info.width, info.height);
        let buf = &buf[..info.buffer_size()];
        if info.bit_depth == png::BitDepth::Sixteen {
            let s: Vec<u16> = buf.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
            Image16::from_samples(w, h, channels, Samples::U16(&s)).map_err(bad)
        } else {
            Image16::from_samples(w, h, channels, Samples::U8(buf)).map_err(bad)
        }
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        let px = dec.decode().map_err(|e| bad(e.to_string()))?;
        let info = dec.info().ok_or_else(|| bad("no JPEG info".into()))?;
        let (w, h) = (info.width as u32, info.height as u32);
        match info.pixel_format {
            jpeg_decoder::PixelFormat::L8 => Image16::from_samples(w, h, 1, Samples::U8(&px)),
            jpeg_decoder::PixelFormat::RGB24 => Image16::from_samples(w, h, 3, Samples::U8(&px)),
            jpeg_decoder::PixelFormat::L16 => {
                let s: Vec<u16> = px.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
                Image16::from_samples(w, h, 1, Samples::U16(&s))
            }
            jpeg_decoder::PixelFormat::CMYK32 => {
                let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| { let k = 255 - p[3] as u32; [p[0], p[1], p[2]].map(|c| ((255 - c as u32) * k / 255) as u8) }).collect();
                Image16::from_samples(w, h, 3, Samples::U8(&rgb))
            }
        }
        .map_err(bad)
    } else if bytes.starts_with(b"BM") {
        bmp(bytes).map_err(bad)
    } else {
        Err(bad(format!("unknown format (starts {:02x?})", &bytes[..bytes.len().min(4)])))
    }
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
        if w <= 0 || h_raw == 0 || !matches!(compression, 0 | 3) || !matches!(bpp, 1 | 8 | 24 | 32 | 48) {
            return Err(format!("unsupported BMP ({w}x{h_raw}, {bpp} bits, compression {compression})"));
        }
        let (w, h, top_down) = (w as usize, h_raw.unsigned_abs() as usize, h_raw < 0);
        let colors = match u32le(46) as usize {
            0 if bpp <= 8 => 1 << bpp,
            n => n,
        };
        let palette: Vec<[u8; 3]> = if bpp <= 8 {
            need(14 + header + colors * 4)?;
            (0..colors).map(|i| { let o = 14 + header + i * 4; [b[o + 2], b[o + 1], b[o]] }).collect()
        } else {
            Vec::new()
        };
        Ok(BmpLayout { w, h, top_down, bpp, stride: (w * bpp).div_ceil(32) * 4, offset, palette })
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

    /// Decodes stored rows `first..first + n` (their bytes in `data`) into an image of those
    /// rows in top-to-bottom order, and returns it with its top image row.
    pub(crate) fn rows(&self, data: &[u8], first: usize, n: usize) -> Result<(usize, Image16), String> {
        if data.len() < n * self.stride {
            return Err("BMP rows truncated".into());
        }
        let mut rgb = vec![0u16; self.w * n * 3];
        for i in 0..n {
            // Bottom-up files store the image upside down: reverse within the strip.
            let dst = if self.top_down { i } else { n - 1 - i };
            self.row(&data[i * self.stride..], &mut rgb[dst * self.w * 3..][..self.w * 3]);
        }
        let top = if self.top_down { first } else { self.image_row(first + n - 1) };
        Ok((top, Image16::from_samples(self.w as u32, n as u32, 3, Samples::U16(&rgb))?))
    }
}

fn bmp(b: &[u8]) -> Result<Image16, String> {
    let l = BmpLayout::parse(b)?;
    let end = l.offset + l.stride * l.h;
    if b.len() < end {
        return Err(format!("BMP truncated at {end}"));
    }
    Ok(l.rows(&b[l.offset..end], 0, l.h)?.1)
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
}
