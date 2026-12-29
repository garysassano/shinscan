//! Strictly lossless generic-region JBIG2 encoder (ITU-T T.88 / ISO 14492) for PDF `/JBIG2Decode`.
//!
//! Safety invariant: this encoder NEVER emits symbol dictionaries (segment type 0), text regions
//! (types 4/6/7), halftone regions, or lossy refinement. Every pixel is encoded bit-for-bit
//! identically via an Immediate Lossless Generic Region (segment type 39) using Template 0 MQ
//! arithmetic coding with typical prediction (`TPGDON=1`), making character-substitution
//! corruption mathematically impossible.
#![forbid(unsafe_code)]

/// ITU-T T.88 Table E.1 MQ arithmetic coder probability estimation table.
/// Fields: `(qe, nmps, nlps, switch_mps)`.
const MQ_TABLE: [(u32, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0AC1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1C01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1C01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0AC1, 31, 28, false),
    (0x09C1, 32, 29, false),
    (0x08A1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02A1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

/// ITU-T T.88 Annex E MQ arithmetic encoder (exact byte-out + bit-stuffing state machine).
struct MqEncoder {
    a: u32,
    c: u32,
    ct: u32,
    /// Buffered byte (`None` before the first emitted byte, matching `BP = BPST - 1`).
    buf: Option<u8>,
    out: Vec<u8>,
}

impl MqEncoder {
    fn new(capacity: usize) -> Self {
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            buf: None,
            out: Vec::with_capacity(capacity),
        }
    }

    #[inline]
    fn encode(&mut self, ctx: &mut u8, bit: u8) {
        let state = (*ctx & 0x7F) as usize;
        let mps = *ctx >> 7;
        let (qe, nmps, nlps, switch) = MQ_TABLE[state];

        self.a -= qe;
        if bit == mps {
            if (self.a & 0x8000) == 0 {
                if self.a < qe {
                    self.a = qe;
                } else {
                    self.c += qe;
                }
                *ctx = (mps << 7) | nmps;
                self.renorm();
            } else {
                self.c += qe;
            }
        } else {
            if self.a < qe {
                self.c += qe;
            } else {
                self.a = qe;
            }
            let next_mps = if switch { mps ^ 1 } else { mps };
            *ctx = (next_mps << 7) | nlps;
            self.renorm();
        }
    }

    #[inline]
    fn renorm(&mut self) {
        loop {
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.ct == 0 {
                self.byte_out();
            }
            if (self.a & 0x8000) != 0 {
                break;
            }
        }
    }

    #[inline]
    fn byte_out(&mut self) {
        if let Some(b) = self.buf {
            if b == 0xFF {
                self.out.push(0xFF);
                self.buf = Some((self.c >> 20) as u8);
                self.c &= 0x000F_FFFF;
                self.ct = 7;
            } else if (self.c & 0x0800_0000) != 0 {
                let carry = b.wrapping_add(1);
                if carry == 0xFF {
                    self.out.push(0xFF);
                    self.c &= 0x07FF_FFFF;
                    self.buf = Some((self.c >> 20) as u8);
                    self.c &= 0x000F_FFFF;
                    self.ct = 7;
                } else {
                    self.out.push(carry);
                    self.buf = Some(((self.c >> 19) & 0xFF) as u8);
                    self.c &= 0x0007_FFFF;
                    self.ct = 8;
                }
            } else {
                self.out.push(b);
                self.buf = Some(((self.c >> 19) & 0xFF) as u8);
                self.c &= 0x0007_FFFF;
                self.ct = 8;
            }
        } else {
            // First byte out: discard the leading dummy buffer slot (B = -1).
            self.buf = Some(((self.c >> 19) & 0xFF) as u8);
            self.c &= 0x0007_FFFF;
            self.ct = 8;
        }
    }

    /// ITU-T T.88 Annex E.2.9 FLUSH procedure.
    fn finish(mut self) -> Vec<u8> {
        let temp_c = self.c + self.a;
        self.c |= 0xFFFF;
        if self.c >= temp_c {
            self.c -= 0x8000;
        }
        self.c <<= self.ct;
        self.byte_out();
        self.c <<= self.ct;
        self.byte_out();
        if let Some(b) = self.buf {
            if b != 0xFF {
                self.out.push(b);
            }
        }
        // Append trailing 0xFF 0xAC end-of-arithmetic-coding marker expected by compliant JBIG2 decoders.
        self.out.push(0xFF);
        self.out.push(0xAC);
        self.out
    }
}

/// Writes a JBIG2 segment header (embedded PDF stream organization: 4-byte segment number,
/// 1-byte flags, 1-byte referred-to count (0), 1-byte page association, 4-byte data length).
fn push_segment(out: &mut Vec<u8>, seg_num: u32, seg_type: u8, page: u8, payload: &[u8]) {
    out.extend_from_slice(&seg_num.to_be_bytes());
    out.push(seg_type & 0x3F); // non-deferred, short 1-byte page association
    out.push(0); // 0 referred-to segments
    out.push(page);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
}

/// Encodes a 1-bit packed B&W image (`width × height`, MSB-first, `1 = white`, `0 = black`
/// matching ShinScan's `threshold_to_bw1_packed` convention) into an embedded PDF `/JBIG2Decode`
/// lossless generic-region byte stream.
///
/// Inside JBIG2, pixel `0` represents white (page default) and pixel `1` represents black ink,
/// which PDF `/JBIG2Decode` (with `/DeviceGray`, `/BitsPerComponent 1`, default `/Decode [0 1]`)
/// decodes back to PDF `1 = white, 0 = black`.
pub fn encode_lossless_pdf_stream(width: u32, height: u32, packed_rows: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("JBIG2 requires non-zero dimensions".into());
    }
    let w = width as usize;
    let h = height as usize;
    let stride = w.div_ceil(8);
    if packed_rows.len() < h * stride {
        return Err("JBIG2 packed row buffer is too short".into());
    }

    // Convert packed rows to 1-byte-per-pixel foreground mask (1 = black ink, 0 = white paper)
    // padded with 4 leading and 3 trailing white sentinel pixels per row for branchless context lookup.
    const PAD_L: usize = 4;
    const PAD_R: usize = 3;
    let row_len = PAD_L + w + PAD_R;
    let mut rows = vec![0u8; (h + 2) * row_len];
    for y in 0..h {
        let src = &packed_rows[y * stride..(y + 1) * stride];
        let dst = &mut rows[(y + 2) * row_len + PAD_L..][..w];
        for x in 0..w {
            let white = (src[x >> 3] >> (7 - (x & 7))) & 1;
            dst[x] = white ^ 1; // JBIG2 foreground = 1 (black)
        }
    }

    // ITU-T T.88 Section 6.2.5: Template 0 (16-bit context, 65,536 states) + TPGDON=1.
    // Standard AT offsets: (3, -1), (-3, -1), (2, -2), (-2, -2).
    const SLTP_CTX_T0: usize = 0x9B25;
    let mut contexts = vec![0u8; 65_536];
    let mut mq = MqEncoder::new((w * h / 16).max(64));
    let mut ltp = false;

    for y in 0..h {
        let r2 = &rows[y * row_len..][..row_len];
        let r1 = &rows[(y + 1) * row_len..][..row_len];
        let r0 = &rows[(y + 2) * row_len..][..row_len];

        let identical = r0[PAD_L..PAD_L + w] == r1[PAD_L..PAD_L + w];
        let sltp = identical != ltp;
        mq.encode(&mut contexts[SLTP_CTX_T0], sltp as u8);
        ltp = identical;
        if ltp {
            continue;
        }

        // Incremental sliding 16-bit context across row `y`:
        //   bits 15..11: r2[x-2 .. x+2]
        //   bits 10..4 : r1[x-3 .. x+3]
        //   bits  3..0 : r0[x-4 .. x-1]
        let mut c2 = ((r2[PAD_L - 2] as usize) << 3)
            | ((r2[PAD_L - 1] as usize) << 2)
            | ((r2[PAD_L] as usize) << 1)
            | (r2[PAD_L + 1] as usize);
        let mut c1 = ((r1[PAD_L - 3] as usize) << 5)
            | ((r1[PAD_L - 2] as usize) << 4)
            | ((r1[PAD_L - 1] as usize) << 3)
            | ((r1[PAD_L] as usize) << 2)
            | ((r1[PAD_L + 1] as usize) << 1)
            | (r1[PAD_L + 2] as usize);
        let mut c0 = 0usize;

        for x in 0..w {
            let p = PAD_L + x;
            c2 = ((c2 << 1) | (r2[p + 2] as usize)) & 0x1F;
            c1 = ((c1 << 1) | (r1[p + 3] as usize)) & 0x7F;
            let ctx_idx = (c2 << 11) | (c1 << 4) | c0;
            let pix = r0[p];
            mq.encode(&mut contexts[ctx_idx], pix);
            c0 = ((c0 << 1) | (pix as usize)) & 0x0F;
        }
    }

    let arith = mq.finish();

    // Segment 0: Page Information (type 48, 19 bytes payload).
    let mut page_info = Vec::with_capacity(19);
    page_info.extend_from_slice(&width.to_be_bytes());
    page_info.extend_from_slice(&height.to_be_bytes());
    page_info.extend_from_slice(&0u32.to_be_bytes()); // x resolution unspecified (PDF MediaBox sets scale)
    page_info.extend_from_slice(&0u32.to_be_bytes()); // y resolution unspecified
    page_info.push(0x01); // flags: bit 0 = eventually lossless, default pixel = 0 (white), combop = OR
    page_info.extend_from_slice(&0u16.to_be_bytes()); // not striped

    // Segment 1: Immediate Lossless Generic Region (type 39).
    // Header: Region Segment Info (17 B) + Generic Region flags (1 B) + 4 AT pixel pairs (8 B) = 26 B.
    let mut region = Vec::with_capacity(26 + arith.len());
    region.extend_from_slice(&width.to_be_bytes());
    region.extend_from_slice(&height.to_be_bytes());
    region.extend_from_slice(&0u32.to_be_bytes()); // x = 0
    region.extend_from_slice(&0u32.to_be_bytes()); // y = 0
    region.push(0x00); // external combination operator = OR (0)
    // Generic region flags: MMR=0 (bit 0), GBTEMPLATE=0 (bits 1..2), TPGDON=1 (bit 3 => 0x08).
    region.push(0x08);
    // 4 adaptive template (AT) pixel coordinates (signed i8 pairs):
    // A1=(3, -1), A2=(-3, -1), A3=(2, -2), A4=(-2, -2).
    region.extend_from_slice(&[3i8 as u8, (-1i8) as u8, (-3i8) as u8, (-1i8) as u8, 2i8 as u8, (-2i8) as u8, (-2i8) as u8, (-2i8) as u8]);
    region.extend_from_slice(&arith);

    let mut stream = Vec::with_capacity(64 + region.len());
    push_segment(&mut stream, 0, 48, 1, &page_info);
    push_segment(&mut stream, 1, 39, 1, &region);
    push_segment(&mut stream, 2, 49, 1, &[]); // End of Page
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_only_lossless_generic_segments_never_symbol_dictionaries() {
        let (w, h) = (128u32, 64u32);
        let stride = (w as usize).div_ceil(8);
        let mut packed = vec![0xFFu8; h as usize * stride];
        for y in 10..50 {
            for x in 12..100 {
                if (x + y) % 7 == 0 {
                    packed[y * stride + (x >> 3)] &= !(1 << (7 - (x & 7)));
                }
            }
        }
        let stream = encode_lossless_pdf_stream(w, h, &packed).unwrap();
        // Walk segment headers and assert ONLY types 48 (PageInfo), 39 (ImmediateLosslessGeneric), 49 (EndOfPage).
        let mut pos = 0usize;
        let mut types = Vec::new();
        while pos < stream.len() {
            let seg_type = stream[pos + 4] & 0x3F;
            let len = u32::from_be_bytes([stream[pos + 7], stream[pos + 8], stream[pos + 9], stream[pos + 10]]) as usize;
            types.push(seg_type);
            pos += 11 + len;
        }
        assert_eq!(pos, stream.len());
        assert_eq!(types, vec![48, 39, 49], "symbol dictionaries (0) or text regions (4/6/7) must never be emitted");
    }
}
