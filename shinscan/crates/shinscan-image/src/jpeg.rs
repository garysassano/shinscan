//! A baseline JPEG encoder that works on all cores and writes, byte for byte, the file that the
//! `jpeg-encoder` crate (0.6.1, by Volker Ströbel, MIT or Apache-2.0) writes with full color
//! resolution and optimized Huffman tables. The transform follows the Independent JPEG Group's
//! `jfdctint.c`, as that crate's does; the tables follow annex K of the standard.
//!
//! Strips of eight rows are turned into tokens side by side. Only the tokens are kept, not the
//! pixels or coefficients, until the whole page has been counted and the codes are known. Then
//! every strip knows at which bit it starts, and the strips are written side by side as well.

use std::io::{self, Write};

use rayon::prelude::*;

use crate::wide::wide;

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55,
    62, 63,
];
const LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87,
    80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92,
    95, 98, 112, 100, 103, 99,
];
const CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99,
];
/// Strips written at a time.
const BATCH: usize = 64;

/// Divides coefficients by the steps of a quality, rounding to nearest, without dividing.
struct Steps {
    step: [u16; 64],
    reciprocal: [i32; 64],
    correction: [i32; 64],
}

impl Steps {
    const SHIFT: u32 = 15;

    fn new(base: &[u16; 64], quality: u8) -> Self {
        let q = quality.clamp(1, 100) as u32;
        let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
        let step = base.map(|v| ((v as u32 * scale + 50) / 100).clamp(1, 255) as u16);
        let (mut reciprocal, mut correction) = ([0; 64], [0; 64]);
        for i in 0..64 {
            // The transform leaves everything eight times too large.
            let by = step[i] as u32 * 8;
            let (whole, rest) = ((1 << Self::SHIFT) / by, (1 << Self::SHIFT) % by);
            let up = rest > by / 2;
            reciprocal[i] = (whole + up as u32) as i32;
            correction[i] = (by / 2 + (rest != 0 && !up) as u32) as i32;
        }
        Self { step, reciprocal, correction }
    }
}

type Lanes = [i32; 8];

/// One pass of the forward transform over eight vectors at once. `up` scales the first pass by
/// four for precision; the second one takes that back.
#[inline(always)]
fn pass(d: &mut [Lanes; 8], up: bool) {
    #[inline(always)]
    fn each(f: impl Fn(usize) -> i32) -> Lanes {
        std::array::from_fn(f)
    }
    let shift = if up { 11 } else { 15 };
    let scale = |v: i32| (v + (1 << (shift - 1))) >> shift;
    let s = *d;
    let t0 = each(|i| s[0][i] + s[7][i]);
    let t7 = each(|i| s[0][i] - s[7][i]);
    let t1 = each(|i| s[1][i] + s[6][i]);
    let t6 = each(|i| s[1][i] - s[6][i]);
    let t2 = each(|i| s[2][i] + s[5][i]);
    let t5 = each(|i| s[2][i] - s[5][i]);
    let t3 = each(|i| s[3][i] + s[4][i]);
    let t4 = each(|i| s[3][i] - s[4][i]);

    let t10 = each(|i| t0[i] + t3[i]);
    let t13 = each(|i| t0[i] - t3[i]);
    let t11 = each(|i| t1[i] + t2[i]);
    let t12 = each(|i| t1[i] - t2[i]);
    let flat = |v: i32| if up { v << 2 } else { (v + 2) >> 2 };
    d[0] = each(|i| flat(t10[i] + t11[i]));
    d[4] = each(|i| flat(t10[i] - t11[i]));
    d[2] = each(|i| scale((t12[i] + t13[i]) * 4433 + t13[i] * 6270));
    d[6] = each(|i| scale((t12[i] + t13[i]) * 4433 - t12[i] * 15137));

    let z5 = each(|i| (t4[i] + t6[i] + t5[i] + t7[i]) * 9633);
    let z1 = each(|i| (t4[i] + t7[i]) * -7373);
    let z2 = each(|i| (t5[i] + t6[i]) * -20995);
    let z3 = each(|i| (t4[i] + t6[i]) * -16069 + z5[i]);
    let z4 = each(|i| (t5[i] + t7[i]) * -3196 + z5[i]);
    d[7] = each(|i| scale(t4[i] * 2446 + z1[i] + z3[i]));
    d[5] = each(|i| scale(t5[i] * 16819 + z2[i] + z4[i]));
    d[3] = each(|i| scale(t6[i] * 25172 + z2[i] + z3[i]));
    d[1] = each(|i| scale(t7[i] * 12299 + z1[i] + z4[i]));
}

#[inline(always)]
fn turned(d: &[Lanes; 8]) -> [Lanes; 8] {
    std::array::from_fn(|y| std::array::from_fn(|x| d[x][y]))
}

/// Bits after a Huffman code that say which value of its size is meant.
#[inline(always)]
fn sized(v: i32) -> (u32, u32) {
    let size = 32 - v.unsigned_abs().leading_zeros();
    (size, (v - (v < 0) as i32) as u32 & ((1 << size) - 1))
}

#[inline(always)]
fn difference(v: i32) -> Token {
    let (size, bits) = sized(v);
    DC | size << 16 | bits
}

/// A Huffman symbol in the high half, the bits that follow its code in the low half. The low
/// four bits of a symbol say how many bits those are.
type Token = u32;
/// Marks the first token of a block, its average, as from the other code table.
const DC: Token = 1 << 24;

wide! {
    /// Turns a plane of 8 rows into tokens: `blocks` blocks from samples `stride` apart. Returns
    /// the averages of the first and last block. The first token is left open: what is written is
    /// the difference to the block before, which belongs to the strip above.
    fn tokens(plane: &[u8], stride: usize, blocks: usize, steps: &Steps, out: &mut Vec<Token>) -> (i32, i32) {
        let mut first = 0;
        let mut last = 0;
        for b in 0..blocks {
            let mut d: [Lanes; 8] = std::array::from_fn(|y| {
                let row: &[u8; 8] = plane[y * stride + b * 8..][..8].try_into().unwrap();
                row.map(|v| v as i32 - 128)
            });
            d = turned(&d);
            pass(&mut d, true);
            d = turned(&d);
            pass(&mut d, false);
            // Zigzag happens after dividing, so that the dividing runs over whole vectors.
            let flat: &[i32; 64] = d.as_flattened().try_into().unwrap();
            let mut q = [0i32; 64];
            for i in 0..64 {
                let v = flat[i];
                let sign = v >> 31;
                let a = (((v ^ sign) - sign) + steps.correction[i]) * steps.reciprocal[i] >> Steps::SHIFT;
                q[i] = (a ^ sign) - sign;
            }
            let mut z = [0i32; 64];
            let mut used = 0u64;
            for i in 0..64 {
                z[i] = q[ZIGZAG[i] as usize & 63];
                used |= ((z[i] != 0) as u64) << i;
            }
            let average = z[0];
            if b == 0 {
                first = average;
            }
            out.push(difference(average - last));
            last = average;
            let mut at = 0;
            used &= !1;
            while used != 0 {
                let i = used.trailing_zeros();
                used &= used - 1;
                let mut zeros = i - at - 1;
                while zeros > 15 {
                    out.push(0xF0 << 16);
                    zeros -= 16;
                }
                let (size, bits) = sized(z[i as usize]);
                out.push((zeros << 4 | size) << 16 | bits);
                at = i;
            }
            if at < 63 {
                out.push(0);
            }
        }
        (first, last)
    }
}

/// Codes for the symbols of one kind.
struct Codes {
    /// Code and its length for each symbol.
    code: [(u16, u8); 256],
    /// How many codes there are of each length, and the symbols in order, as the file lists them.
    per_length: [u8; 16],
    symbols: Vec<u8>,
}

impl Codes {
    /// Annex K.2 of the standard. The choice between equal counts matters for the result.
    fn new(count: &[u32; 256]) -> Self {
        let mut freq = [1u32; 257];
        freq[..256].copy_from_slice(count);
        let mut other = [usize::MAX; 257];
        let mut size = [0usize; 257];
        loop {
            let least = |freq: &[u32; 257], but: usize| (0..257).filter(|&i| freq[i] > 0 && i != but).min_by_key(|&i| (freq[i], 256 - i));
            let Some(mut a) = least(&freq, usize::MAX) else { break };
            let Some(mut b) = least(&freq, a) else { break };
            freq[a] += freq[b];
            freq[b] = 0;
            size[a] += 1;
            while other[a] != usize::MAX {
                a = other[a];
                size[a] += 1;
            }
            other[a] = b;
            size[b] += 1;
            while other[b] != usize::MAX {
                b = other[b];
                size[b] += 1;
            }
        }
        // No code is longer than 16 bits: move pairs of longer ones up.
        let mut bits = [0i32; 258];
        size.iter().filter(|&&s| s > 0).for_each(|&s| bits[s] += 1);
        for i in (17..258).rev() {
            while bits[i] > 0 {
                let j = (1..i - 1).rev().find(|&j| bits[j] > 0).unwrap_or(1);
                bits[i] -= 2;
                bits[i - 1] += 1;
                bits[j + 1] += 2;
                bits[j] -= 1;
            }
        }
        // The code of all ones stays unused; it belongs to the symbol added above.
        if let Some(longest) = (1..17).rev().find(|&i| bits[i] > 0) {
            bits[longest] -= 1;
        }
        let mut symbols: Vec<u8> = (0..=255).filter(|&s| size[s as usize] > 0).collect();
        symbols.sort_by_key(|&s| size[s as usize]);

        let mut code = [(0u16, 0u8); 256];
        let (mut next, mut k) = (0u32, 0);
        for len in 1..=16 {
            for _ in 0..bits[len] {
                code[symbols[k] as usize] = (next as u16, len as u8);
                next += 1;
                k += 1;
            }
            next <<= 1;
        }
        Self { code, per_length: std::array::from_fn(|i| bits[i + 1] as u8), symbols }
    }

    fn segment(&self, id: u8) -> Vec<u8> {
        [&[id][..], &self.per_length, &self.symbols].concat()
    }
}

/// Codes for averages and for the rest, as `code << 8 | length`.
type Pair = [[u32; 256]; 2];

/// One component of one strip.
struct Strip {
    tokens: Vec<Token>,
    first: i32,
    last: i32,
}

impl Strip {
    fn new(plane: &[u8], stride: usize, steps: &Steps) -> Self {
        let mut tokens = Vec::with_capacity(stride);
        let (first, last) = self::tokens(plane, stride, stride / 8, steps, &mut tokens);
        tokens.shrink_to_fit();
        Self { tokens, first, last }
    }

    fn count(&self) -> [[u32; 256]; 2] {
        let mut n = [[0; 256]; 2];
        for &t in &self.tokens {
            n[(t & DC == 0) as usize][(t >> 16) as usize & 0xFF] += 1;
        }
        n
    }
}

/// Appends a token's code and value to the low end of `held`, and returns how many bits that was.
#[inline(always)]
fn append(held: &mut u64, t: Token, codes: &Pair) -> u32 {
    let c = codes[(t & DC == 0) as usize][(t >> 16) as usize & 0xFF];
    let more = t >> 16 & 15;
    *held = *held << ((c & 0xFF) + more) | ((c >> 8) << more | t & 0xFFFF) as u64;
    (c & 0xFF) + more
}

/// A byte of all ones is followed by a zero, or it would start a marker.
#[inline(always)]
fn push(out: &mut Vec<u8>, b: u8) {
    out.push(b);
    if b == 0xFF {
        out.push(0);
    }
}

wide! {
    /// Writes the whole bytes of a strip. Its first `n` bits, below eight, come from the strip
    /// before and are the low end of `held`; the bits after the last whole byte are left out.
    fn write_strip(tokens: &[Token], codes: &Pair, held: u64, n: u32) -> Vec<u8> {
        let (mut held, mut n) = (held, n);
        let mut out = Vec::with_capacity(tokens.len() + 64);
        for &t in tokens {
            n += append(&mut held, t, codes);
            if n >= 32 {
                n -= 32;
                let word = (held >> n) as u32;
                if word & 0x8080_8080 & !word.wrapping_add(0x0101_0101) == 0 {
                    out.extend_from_slice(&word.to_be_bytes());
                } else {
                    word.to_be_bytes().into_iter().for_each(|b| push(&mut out, b));
                }
            }
        }
        while n >= 8 {
            n -= 8;
            push(&mut out, (held >> n) as u8);
        }
        out
    }
}

wide! {
    fn to_planes(rgb16: &[u16], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
        for (((p, y), cb), cr) in rgb16.as_chunks::<3>().0.iter().zip(y).zip(cb).zip(cr) {
            let [r, g, b] = p.map(|v| ((v as u32 + 128) / 257) as i32);
            *y = ((19595 * r + 38470 * g + 7471 * b + 0x7FFF) >> 16) as u8;
            *cb = ((-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 0x7FFF) >> 16) as u8;
            *cr = ((32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7FFF) >> 16) as u8;
        }
    }
}

wide! {
    fn to_gray(rgb16: &[u16], y: &mut [u8]) {
        for (p, y) in rgb16.as_chunks::<3>().0.iter().zip(y) {
            *y = ((p[0] as u32 + 128) / 257) as u8;
        }
    }
}

/// Takes the rows of a page from top to bottom and writes the file in the end.
pub struct Jpeg {
    width: usize,
    height: usize,
    rows: usize,
    gray: bool,
    dpi: Option<(u16, u16)>,
    icc: Option<Vec<u8>>,
    steps: [Steps; 2],
    /// Rows that do not fill a strip yet, as 16-bit RGB.
    rest: Vec<u16>,
    planes: [Vec<Strip>; 3],
}

impl Jpeg {
    pub fn new(width: u16, height: u16, gray: bool, dpi: Option<(u16, u16)>, quality: u8) -> Self {
        Self {
            width: width as usize,
            height: height as usize,
            rows: 0,
            gray,
            dpi,
            icc: None,
            steps: [Steps::new(&LUMA, quality), Steps::new(&CHROMA, quality)],
            rest: Vec::new(),
            planes: Default::default(),
        }
    }

    /// Attaches an ICC color profile to be written as JPEG `APP2` (`ICC_PROFILE\0`) segment(s).
    pub fn with_icc(mut self, icc: Option<&[u8]>) -> Self {
        self.icc = icc.filter(|p| crate::icc::is_valid_icc(p)).map(|p| p.to_vec());
        self
    }

    pub fn rows(&mut self, mut rgb16: &[u16]) -> Result<(), String> {
        let row = self.width * 3;
        self.rows += rgb16.len() / row;
        if self.rows > self.height || !rgb16.len().is_multiple_of(row) {
            return Err("the rows do not fit the JPEG".into());
        }
        if !self.rest.is_empty() {
            let take = (row * 8 - self.rest.len()).min(rgb16.len());
            self.rest.extend_from_slice(&rgb16[..take]);
            rgb16 = &rgb16[take..];
            if self.rest.len() < row * 8 {
                return Ok(());
            }
            let full = std::mem::take(&mut self.rest);
            self.strips(&full);
        }
        let whole = rgb16.len() / (row * 8) * (row * 8);
        self.strips(&rgb16[..whole]);
        self.rest.extend_from_slice(&rgb16[whole..]);
        Ok(())
    }

    fn strips(&mut self, rgb16: &[u16]) {
        let (row, stride) = (self.width * 3, self.width.next_multiple_of(8));
        let made: Vec<_> = rgb16
            .par_chunks(row * 8)
            .map(|strip| {
                let mut planes = vec![0u8; stride * 8 * if self.gray { 1 } else { 3 }];
                let (y, color) = planes.split_at_mut(stride * 8);
                let (cb, cr) = color.split_at_mut(color.len() / 2);
                for (i, src) in strip.chunks_exact(row).enumerate() {
                    let at = i * stride..i * stride + self.width;
                    if self.gray {
                        to_gray(src, &mut y[at]);
                    } else {
                        to_planes(src, &mut y[at.clone()], &mut cb[at.clone()], &mut cr[at]);
                    }
                }
                planes.chunks_exact_mut(stride).for_each(|r| {
                    let last = r[self.width - 1];
                    r[self.width..].fill(last);
                });
                let mut each = planes.chunks_exact(stride * 8).zip([0, 1, 1]);
                std::array::from_fn::<_, 3, _>(|_| each.next().map(|(p, s)| Strip::new(p, stride, &self.steps[s])))
            })
            .collect();
        for strip in made {
            for (plane, strip) in self.planes.iter_mut().zip(strip) {
                if let Some(mut strip) = strip {
                    let before = plane.last().map_or(0, |s| s.last);
                    strip.tokens[0] = difference(strip.first - before);
                    plane.push(strip);
                }
            }
        }
    }

    pub fn finish(mut self, out: &mut impl Write) -> io::Result<()> {
        if self.rows != self.height || self.height == 0 {
            return Err(io::Error::other(format!("{} of {} rows for the JPEG", self.rows, self.height)));
        }
        if !self.rest.is_empty() {
            // The last row fills up the last strip.
            let mut full = std::mem::take(&mut self.rest);
            let row = self.width * 3;
            while full.len() < row * 8 {
                full.extend_from_within(full.len() - row..);
            }
            self.strips(&full);
        }
        let parts = if self.gray { 1 } else { 3 };
        let counts: Vec<Vec<_>> = self.planes[..parts].iter().map(|p| p.par_iter().map(Strip::count).collect()).collect();
        let codes: Vec<[Codes; 2]> = (0..parts.min(2))
            .map(|table| {
                std::array::from_fn(|kind| {
                    let mut sum = [0u32; 256];
                    for n in counts.iter().enumerate().filter(|(i, _)| (*i).min(1) == table).flat_map(|(_, c)| c) {
                        sum.iter_mut().zip(&n[kind]).for_each(|(s, n)| *s += n);
                    }
                    Codes::new(&sum)
                })
            })
            .collect();

        fn segment(out: &mut Vec<u8>, marker: u8, data: &[u8]) {
            out.extend([0xFF, marker]);
            out.extend((data.len() as u16 + 2).to_be_bytes());
            out.extend(data);
        }
        let mut head = vec![0xFF, 0xD8];
        let (x, y) = self.dpi.unwrap_or((1, 1));
        let density = [&b"JFIF\0\x01\x02"[..], &[self.dpi.is_some() as u8], &x.to_be_bytes(), &y.to_be_bytes(), &[0, 0]];
        segment(&mut head, 0xE0, &density.concat());
        if let Some(icc) = &self.icc {
            // Each JPEG APP2 payload holds up to 65,533 bytes; reserve 14 bytes for "ICC_PROFILE\0" + seq + total.
            const CHUNK: usize = 65_519;
            let total = icc.len().div_ceil(CHUNK);
            if total <= 255 {
                for (idx, part) in icc.chunks(CHUNK).enumerate() {
                    let mut payload = Vec::with_capacity(14 + part.len());
                    payload.extend_from_slice(b"ICC_PROFILE\0");
                    payload.push((idx + 1) as u8);
                    payload.push(total as u8);
                    payload.extend_from_slice(part);
                    segment(&mut head, 0xE2, &payload);
                }
            }
        }
        let mut frame = vec![8];
        frame.extend((self.height as u16).to_be_bytes());
        frame.extend((self.width as u16).to_be_bytes());
        frame.push(parts as u8);
        (0..parts as u8).for_each(|i| frame.extend([i, 0x11, i.min(1)]));
        segment(&mut head, 0xC0, &frame);
        for (i, steps) in self.steps.iter().enumerate() {
            let mut table = vec![i as u8];
            table.extend(ZIGZAG.map(|z| steps.step[z as usize] as u8));
            segment(&mut head, 0xDB, &table);
        }
        for (i, pair) in codes.iter().enumerate() {
            segment(&mut head, 0xC4, &pair[0].segment(i as u8));
            segment(&mut head, 0xC4, &pair[1].segment(0x10 | i as u8));
        }
        out.write_all(&head)?;

        for (i, plane) in self.planes[..parts].iter().enumerate() {
            let table = i.min(1);
            let codes: Pair = std::array::from_fn(|k| codes[table][k].code.map(|(c, n)| (c as u32) << 8 | n as u32));
            let mut scan = Vec::new();
            segment(&mut scan, 0xDA, &[1, i as u8, (table as u8) << 4 | table as u8, 0, 63, 0]);
            out.write_all(&scan)?;
            // Where each strip starts: how many bits of the byte are taken, and what they are.
            let (mut held, mut n) = (0u64, 0u32);
            let starts: Vec<_> = plane
                .iter()
                .zip(&counts[i])
                .map(|(strip, count)| {
                    let start = (held, n);
                    let bits = |k: usize| (0..256).map(|s| count[k][s] as u64 * ((codes[k][s] & 0xFF) as u64 + (s as u64 & 15))).sum::<u64>();
                    n = ((n as u64 + bits(0) + bits(1)) % 8) as u32;
                    // Every token has at least one bit, so the last seven hold all that is left.
                    for &t in &strip.tokens[strip.tokens.len().saturating_sub(7)..] {
                        append(&mut held, t, &codes);
                    }
                    held &= (1 << n) - 1;
                    start
                })
                .collect();
            for (strips, starts) in plane.chunks(BATCH).zip(starts.chunks(BATCH)) {
                let parts: Vec<_> = strips.par_iter().zip(starts).map(|(s, &(held, n))| write_strip(&s.tokens, &codes, held, n)).collect();
                parts.iter().try_for_each(|p| out.write_all(p))?;
            }
            if n > 0 {
                let mut end = Vec::new();
                push(&mut end, (held << (8 - n)) as u8 | (0xFF >> n));
                out.write_all(&end)?;
            }
        }
        out.write_all(&[0xFF, 0xD9])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rows<'a>(&'a [u16], u16, u16, bool);

    impl jpeg_encoder::ImageBuffer for Rows<'_> {
        fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
            if self.3 { jpeg_encoder::JpegColorType::Luma } else { jpeg_encoder::JpegColorType::Ycbcr }
        }
        fn width(&self) -> u16 {
            self.1
        }
        fn height(&self) -> u16 {
            self.2
        }
        fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
            let w = self.1 as usize;
            for p in self.0[y as usize * w * 3..][..w * 3].chunks_exact(3) {
                let [r, g, b] = [p[0], p[1], p[2]].map(|v| ((v as u32 + 128) / 257) as u8);
                let (y, cb, cr) = jpeg_encoder::rgb_to_ycbcr(r, g, b);
                if self.3 {
                    buffers[0].push(r);
                } else {
                    buffers.iter_mut().zip([y, cb, cr]).for_each(|(b, v)| b.push(v));
                }
            }
        }
    }

    fn page(kind: usize, w: usize, h: usize) -> Vec<u16> {
        let mut seed = 0x9E37_79B9u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        (0..w * h * 3)
            .map(|i| {
                let (x, y) = (i / 3 % w, i / 3 / w);
                match kind {
                    0 => random() as u16,
                    1 => 65_535,
                    2 => ((x * 300 + y * 170 + i % 3 * 9000) % 65_536) as u16,
                    3 => [0, 65_535][(x / 3 + y / 5) % 2],
                    // Paper with some grain and dark strokes.
                    _ => if x % 23 < 3 && y % 17 < 11 { 6000 } else { 60_000 + random() as u16 % 3000 },
                }
            })
            .collect()
    }

    #[test]
    fn files_equal_those_of_the_crate() {
        for (w, h) in [(1, 1), (7, 9), (8, 8), (17, 40), (203, 131), (640, 90)] {
            for kind in 0..5 {
                let rgb16 = page(kind, w, h);
                for (gray, quality, dpi) in [(false, 92, Some((300, 600))), (true, 92, None), (false, 100, None), (false, 30, None), (true, 1, None)] {
                    let mut old = Vec::new();
                    let mut enc = jpeg_encoder::Encoder::new(&mut old, quality);
                    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
                    enc.set_optimized_huffman_tables(true);
                    if let Some((x, y)) = dpi {
                        enc.set_density(jpeg_encoder::Density::Inch { x, y });
                    }
                    enc.encode_image(Rows(&rgb16, w as u16, h as u16, gray)).unwrap();
                    // The sizes of the bands must not matter.
                    for band in [1, 5, 8, 19, h] {
                        let mut jpeg = Jpeg::new(w as u16, h as u16, gray, dpi, quality);
                        rgb16.chunks(w * 3 * band).for_each(|b| jpeg.rows(b).unwrap());
                        let mut new = Vec::new();
                        jpeg.finish(&mut new).unwrap();
                        assert!(new == old, "{w}×{h}, kind {kind}, gray {gray}, quality {quality}, bands of {band}");
                    }
                }
            }
        }
    }

    #[test]
    fn missing_or_extra_rows_are_refused() {
        let rgb16 = page(1, 10, 10);
        let mut jpeg = Jpeg::new(10, 10, false, None, 90);
        jpeg.rows(&rgb16[..270]).unwrap();
        assert!(jpeg.finish(&mut Vec::new()).is_err());
        let mut jpeg = Jpeg::new(10, 9, false, None, 90);
        assert!(jpeg.rows(&rgb16).is_err());
    }

    #[test]
    fn rare_symbols_get_codes_of_at_most_sixteen_bits() {
        // Counts that grow like Fibonacci numbers make the longest codes.
        let mut count = [0u32; 256];
        let (mut a, mut b) = (1u32, 1u32);
        for c in count.iter_mut().take(40) {
            *c = a;
            (a, b) = (b, a + b);
        }
        let codes = Codes::new(&count);
        assert_eq!(codes.symbols.len(), 40);
        assert_eq!(codes.per_length.iter().map(|&n| n as usize).sum::<usize>(), 40);
        let used: f64 = codes.code.iter().filter(|c| c.1 > 0).map(|c| 0.5f64.powi(c.1 as i32)).sum();
        assert!(used < 1.0, "the code of all ones must stay free");
    }
}
