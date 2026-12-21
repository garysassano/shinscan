//! Deflate blocks that only code each byte by how common it is, without looking for repeats.
//! That is all scanner noise allows, and done alone it takes a fraction of the time zlib needs.

use crate::wide::wide;

/// Bytes that share one set of codes. Each set costs about 100 bytes.
const SPAN: usize = 32 << 10;
/// Longest code. Four of them and what is left of a byte fit 64 bits.
const LONGEST: usize = 12;
/// Codes for the 256 byte values and the end of the block.
const CODES: usize = 257;

/// How often each byte value occurs.
pub(crate) fn count(data: &[u8]) -> [u32; 256] {
    // Four counters each: runs of one value would otherwise wait for their own last count.
    let mut n = [[0u32; 256]; 4];
    let mut eight = data.chunks_exact(8);
    for q in &mut eight {
        let q = u64::from_le_bytes(q.try_into().unwrap());
        for k in 0..8 {
            n[k & 3][(q >> (k * 8)) as u8 as usize] += 1;
        }
    }
    for &v in eight.remainder() {
        n[0][v as usize] += 1;
    }
    std::array::from_fn(|v| n[0][v] + n[1][v] + n[2][v] + n[3][v])
}

/// Bits, first bit lowest, gathered into bytes.
struct Bits<'a> {
    out: &'a mut Vec<u8>,
    held: u64,
    n: u32,
}

impl Bits<'_> {
    fn put(&mut self, value: u32, bits: u32) {
        self.held |= (value as u64) << self.n;
        self.n += bits;
        while self.n >= 8 {
            self.out.push(self.held as u8);
            self.held >>= 8;
            self.n -= 8;
        }
    }
    /// Fills the last byte up.
    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
    /// Bytes as they are, behind a block header. `data` is shorter than 64 KiB.
    fn stored(&mut self, data: &[u8]) {
        self.put(0, 3);
        self.align();
        let len = data.len() as u16;
        self.out.extend_from_slice(&len.to_le_bytes());
        self.out.extend_from_slice(&(!len).to_le_bytes());
        self.out.extend_from_slice(data);
    }
}

/// Code lengths of at most `longest` bits that suit how often each symbol occurs.
fn lengths<const N: usize>(freq: &[u32; N], longest: usize) -> [u8; N] {
    let mut len = [0u8; N];
    let mut used: Vec<(u32, u16)> = (0..N).filter(|&s| freq[s] > 0).map(|s| (freq[s], s as u16)).collect();
    if used.len() < 2 {
        // A code needs two sides, also where only one symbol occurs.
        let only = used.first().map_or(0, |u| u.1 as usize);
        len[only] = 1;
        len[(only + 1) % N] = 1;
        return len;
    }
    used.sort_unstable();
    // Join the two rarest again and again; new nodes come out in order of weight by themselves.
    let n = used.len();
    let mut weight: Vec<u32> = used.iter().map(|u| u.0).collect();
    let mut parent = vec![0usize; 2 * n - 1];
    let (mut leaf, mut node) = (0, n);
    for new in n..2 * n - 1 {
        let mut sum = 0;
        for _ in 0..2 {
            let from_leaf = leaf < n && (node >= new || weight[leaf] <= weight[node]);
            let pick = if from_leaf { &mut leaf } else { &mut node };
            sum += weight[*pick];
            parent[*pick] = new;
            *pick += 1;
        }
        weight.push(sum);
    }
    let mut depth = vec![0usize; 2 * n - 1];
    let mut per_len = [0u32; 64];
    for i in (0..2 * n - 2).rev() {
        depth[i] = depth[parent[i]] + 1;
        if i < n {
            per_len[depth[i].min(longest)] += 1;
        }
    }
    // Codes cut to the longest length no longer fit; make shorter ones longer until they do.
    let mut total: u32 = (1..=longest).map(|l| per_len[l] << (longest - l)).sum();
    while total > 1 << longest {
        per_len[longest] -= 1;
        let l = (1..longest).rev().find(|&l| per_len[l] > 0).unwrap_or(1);
        per_len[l] -= 1;
        per_len[l + 1] += 2;
        total -= 1;
    }
    let mut rarest = used.iter();
    for l in (1..=longest).rev() {
        for u in rarest.by_ref().take(per_len[l] as usize) {
            len[u.1 as usize] = l as u8;
        }
    }
    len
}

/// The codes for these lengths, bits reversed as deflate stores them: `code << 8 | length`.
fn codes<const N: usize>(len: &[u8; N]) -> [u32; N] {
    let mut next = [0u32; 17];
    for l in 1..16 {
        let shorter = len.iter().filter(|&&v| v as usize == l - 1 && l > 1).count() as u32;
        next[l] = (next[l - 1] + shorter) << 1;
    }
    std::array::from_fn(|s| {
        let l = len[s] as u32;
        if l == 0 {
            return 0;
        }
        let code = next[l as usize];
        next[l as usize] += 1;
        (code.reverse_bits() >> (32 - l)) << 8 | l
    })
}

/// The code lengths as deflate writes them: `(symbol, extra bits, how many)`.
fn runs(len: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < len.len() {
        let v = len[i];
        let mut n = len[i..].iter().take_while(|&&x| x == v).count();
        i += n;
        if v == 0 {
            while n >= 3 {
                let take = n.min(138);
                out.push(if take > 10 { (18, take as u8 - 11, 7) } else { (17, take as u8 - 3, 3) });
                n -= take;
            }
        } else {
            out.push((v, 0, 0));
            n -= 1;
            while n >= 3 {
                let take = n.min(6);
                out.push((16, take as u8 - 3, 2));
                n -= take;
            }
        }
        out.extend(std::iter::repeat_n((v, 0, 0), n));
    }
    out
}

wide! {
    /// Appends the code of every byte. `out` has room for all of them and 8 bytes more.
    fn encode(data: &[u8], codes: &[u32; CODES], out: &mut [u8], held: u64, n: u32) -> (usize, u64, u32) {
        let (mut held, mut n, mut at) = (held, n, 0);
        let mut put = |bytes: &[u8]| {
            for &b in bytes {
                let c = codes[b as usize];
                held |= ((c >> 8) as u64) << n;
                n += c & 0xFF;
            }
            out[at..at + 8].copy_from_slice(&held.to_le_bytes());
            at += (n >> 3) as usize;
            held = held.unbounded_shr(n & !7);
            n &= 7;
        };
        let (fours, rest) = data.as_chunks::<4>();
        for four in fours {
            put(four);
        }
        put(rest);
        (at, held, n)
    }
}

/// Appends deflate blocks for `data` to `out`, ending on a byte boundary.
pub(crate) fn deflate(data: &[u8], out: &mut Vec<u8>) {
    let mut bits = Bits { out, held: 0, n: 0 };
    for span in data.chunks(SPAN) {
        let bytes = count(span);
        let freq: [u32; CODES] = std::array::from_fn(|s| if s < 256 { bytes[s] } else { 1 });
        let len = lengths(&freq, LONGEST);
        // Two distance codes that never occur keep every reader happy, as zlib does.
        let mut all = [1u8; CODES + 2];
        all[..CODES].copy_from_slice(&len);
        let runs = runs(&all);
        let mut run_freq = [0u32; 19];
        runs.iter().for_each(|r| run_freq[r.0 as usize] += 1);
        let run_len = lengths(&run_freq, 7);
        let run_codes = codes(&run_len);
        const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
        let listed = ORDER.iter().rposition(|&s| run_len[s] > 0).map_or(4, |i| (i + 1).max(4));

        let head = 17 + listed * 3 + runs.iter().map(|r| run_len[r.0 as usize] as usize + r.2 as usize).sum::<usize>();
        let body: usize = freq.iter().zip(&len).map(|(&f, &l)| f as usize * l as usize).sum();
        if head + body >= span.len() * 8 + 32 {
            bits.stored(span);
            continue;
        }
        bits.put(0b100, 3);
        bits.put(CODES as u32 - 257, 5);
        bits.put(1, 5);
        bits.put(listed as u32 - 4, 4);
        ORDER[..listed].iter().for_each(|&s| bits.put(run_len[s] as u32, 3));
        for (s, extra, n) in runs {
            let c = run_codes[s as usize];
            bits.put(c >> 8, c & 0xFF);
            bits.put(extra as u32, n as u32);
        }
        let codes = codes(&len);
        let start = bits.out.len();
        bits.out.resize(start + body / 8 + 16, 0);
        let (wrote, held, n) = encode(span, &codes, &mut bits.out[start..], bits.held, bits.n);
        bits.out.truncate(start + wrote);
        (bits.held, bits.n) = (held, n);
        let end = codes[256];
        bits.put(end >> 8, end & 0xFF);
    }
    bits.stored(&[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpack(packed: &[u8], len: usize) -> Vec<u8> {
        let mut z = flate2::Decompress::new(false);
        let mut out = vec![0; len + 1];
        z.decompress(packed, &mut out, flate2::FlushDecompress::None).unwrap();
        assert_eq!((z.total_in(), z.total_out()), (packed.len() as u64, len as u64));
        // On a byte boundary, so that another block can follow.
        assert_eq!(z.decompress(&[1, 0, 0, 0xFF, 0xFF], &mut out[len..], flate2::FlushDecompress::Finish).unwrap(), flate2::Status::StreamEnd);
        out.truncate(len);
        out
    }

    #[test]
    fn every_kind_of_data_unpacks_to_itself() {
        let mut seed = 7u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut cases: Vec<Vec<u8>> = vec![vec![], vec![9], vec![0; 100_000], vec![255; 3], (0..=255).collect()];
        for n in [31, 1000, SPAN - 1, SPAN, SPAN + 1, 3 * SPAN + 5] {
            cases.push((0..n).map(|_| random() as u8).collect());
            cases.push((0..n).map(|_| (random() % 5) as u8).collect());
            // Each value half as common as the one before: codes want to be longer than allowed.
            cases.push((0..n).map(|_| random().leading_zeros() as u8).collect());
        }
        // Fibonacci counts give the deepest code there is for so few bytes.
        let (mut a, mut b, mut deep) = (1usize, 1usize, Vec::new());
        for v in 0..20u8 {
            deep.extend(std::iter::repeat_n(v, a));
            (a, b) = (b, a + b);
        }
        cases.push(deep);
        for data in cases {
            let mut out = vec![1, 2, 3];
            deflate(&data, &mut out);
            assert!(out.len() <= 3 + data.len() + 5 * (data.len() / SPAN + 2), "{} bytes grew to {}", data.len(), out.len());
            assert_eq!(out[..3], [1, 2, 3]);
            assert!(unpack(&out[3..], data.len()) == data, "{} bytes", data.len());
        }
    }

    #[test]
    fn packs_as_tightly_as_zlib_without_repeats() {
        let data: Vec<u8> = (0..200_000u32).map(|i| ((i.wrapping_mul(2_654_435_761) >> 24) as u8).leading_zeros() as u8 * 3).collect();
        let mut ours = Vec::new();
        deflate(&data, &mut ours);
        let config = zlib_rs::DeflateConfig { strategy: zlib_rs::Strategy::HuffmanOnly, window_bits: -15, ..Default::default() };
        let mut room = vec![0; 400_000];
        let zlib = zlib_rs::compress_slice(&mut room, &data, config).0.len();
        assert!(ours.len() <= zlib + zlib / 100, "{} against {zlib}", ours.len());
    }
}
