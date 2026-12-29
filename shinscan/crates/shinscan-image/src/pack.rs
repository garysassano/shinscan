//! Packs image rows into one zlib stream on all cores, and unpacks files made that way.
//!
//! The rows are cut into blocks of about [`BLOCK`] bytes. Every block is filtered and deflated
//! by itself: its first row uses no filter that looks at the row above, and its data refers to
//! nothing outside the block. Blocks end on a byte boundary (a "sync flush"), so putting them
//! one after another gives a normal zlib stream that any PNG or PDF reader opens. A PNG written
//! here has one IDAT chunk per block and says so in a small private chunk ([`INDEX`]), which
//! lets ShinScan check and load its own files on all cores too.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;

use rayon::prelude::*;
use zlib_rs::adler32::{adler32, adler32_combine};
use zlib_rs::crc32::{crc32, crc32_combine};
use zlib_rs::{Deflate, DeflateFlush, Inflate, InflateFlush, Status};

use crate::huffman;
use crate::wide::wide;

/// Raw bytes in a block. Larger packs a little tighter, smaller spreads better over the cores.
const BLOCK: usize = 256 << 10;
/// Raw bytes packed at a time. With the packed blocks still being written, this is what a file
/// in the making keeps in memory.
const BATCH: usize = 8 << 20;
/// Neighbouring blocks that share one choice between matching and plain Huffman coding.
const GROUP: usize = 4;
/// Ancillary, private, and not to be copied by a program that changed the image: the version
/// (1), then the rows in each block as a big-endian u32.
const INDEX: &[u8; 4] = b"ssBK";
/// An empty last deflate block, from a byte boundary.
const END: [u8; 5] = [1, 0, 0, 0xFF, 0xFF];

/// How the bytes of a picture are laid out.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    /// Bytes in a row, without a filter byte.
    pub stride: usize,
    /// Bytes from a sample to the same sample of the pixel to the left.
    pub bpp: usize,
    /// Rows get a PNG filter, named by a byte in front of each.
    pub filter: bool,
}

impl Shape {
    /// The shape of rows of `w` pixels with PNG filters.
    pub fn new(w: u32, samples: usize, bits: u8) -> Self {
        Self { stride: (w as usize * samples * bits as usize).div_ceil(8), bpp: samples * (bits as usize).div_ceil(8), filter: true }
    }
    fn block_rows(&self) -> usize {
        (BLOCK / self.stride.max(1)).max(1)
    }
    fn row_len(&self) -> usize {
        self.stride + self.filter as usize
    }
}

/// Runs `f`, and the parallel work in it, on half the cores and behind everything else, so that
/// saving a scan doesn't hold up the picture of it that somebody is waiting for.
pub fn in_background<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let half = std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2));
        rayon::ThreadPoolBuilder::new()
            .num_threads(half)
            .thread_name(|i| format!("save-{i}"))
            .start_handler(|_| lower_priority())
            .build()
            .ok()
    });
    match pool {
        Some(pool) => pool.install(f),
        None => f(),
    }
}

fn lower_priority() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        const BELOW_NORMAL: i32 = -1;
        // SAFETY: the handle always means the calling thread; failure changes nothing.
        unsafe { SetThreadPriority(GetCurrentThread(), BELOW_NORMAL) };
    }
}

// ---------------------------------------------------------------------------------------------
// PNG filters

#[inline(always)]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (pa, pb) = (b as i16 - c as i16, a as i16 - c as i16);
    let pc = (pa + pb).abs();
    let (pa, pb) = (pa.abs(), pb.abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

wide! {
    /// Writes `row` under PNG filter `kind` to `out`.
    fn filter_row(kind: u8, row: &[u8], up: &[u8], bpp: usize, out: &mut [u8]) {
        let n = row.len();
        let (row, up, out) = (&row[..n], &up[..n], &mut out[..n]);
        let head = bpp.min(n);
        for i in 0..head {
            out[i] = row[i].wrapping_sub(match kind {
                0 | 1 => 0,
                2 | 4 => up[i],
                _ => up[i] / 2,
            });
        }
        let (cur, left, above, corner) = (&row[head..], &row[..n - head], &up[head..], &up[..n - head]);
        let m = n - head;
        let (out, cur, left, above, corner) = (&mut out[head..][..m], &cur[..m], &left[..m], &above[..m], &corner[..m]);
        match kind {
            0 => out.copy_from_slice(cur),
            1 => for i in 0..m { out[i] = cur[i].wrapping_sub(left[i]); },
            2 => for i in 0..m { out[i] = cur[i].wrapping_sub(above[i]); },
            3 => for i in 0..m { out[i] = cur[i].wrapping_sub(((left[i] as u16 + above[i] as u16) >> 1) as u8); },
            _ => for i in 0..m { out[i] = cur[i].wrapping_sub(paeth(left[i], above[i], corner[i])); },
        }
    }
}

/// Undoes [`filter_row`] in place.
fn unfilter_row<const BPP: usize>(kind: u8, row: &mut [u8], up: &[u8]) -> Result<(), String> {
    match kind {
        0 => {}
        1 => {
            let mut left = [0u8; BPP];
            for px in row.chunks_exact_mut(BPP) {
                for k in 0..BPP {
                    left[k] = px[k].wrapping_add(left[k]);
                    px[k] = left[k];
                }
            }
        }
        2 => {
            for (v, u) in row.iter_mut().zip(up) {
                *v = v.wrapping_add(*u);
            }
        }
        3 => {
            let mut left = [0u8; BPP];
            for (px, u) in row.chunks_exact_mut(BPP).zip(up.chunks_exact(BPP)) {
                for k in 0..BPP {
                    left[k] = px[k].wrapping_add(((left[k] as u16 + u[k] as u16) / 2) as u8);
                    px[k] = left[k];
                }
            }
        }
        4 => {
            let (mut left, mut corner) = ([0u8; BPP], [0u8; BPP]);
            for (px, u) in row.chunks_exact_mut(BPP).zip(up.chunks_exact(BPP)) {
                for k in 0..BPP {
                    left[k] = px[k].wrapping_add(paeth(left[k], u[k], corner[k]));
                    px[k] = left[k];
                    corner[k] = u[k];
                }
            }
        }
        _ => return Err("invalid PNG filter".into()),
    }
    Ok(())
}

/// About how many bits a row takes once each byte value has a code of its own, up to a constant
/// that is the same for every filter of the row: minus the sum of n·log2 n over the byte values.
fn cost(row: &[u8]) -> f32 {
    static LOG: OnceLock<Vec<f32>> = OnceLock::new();
    let log = LOG.get_or_init(|| (0..1 << 16).map(|n| if n < 2 { 0.0 } else { n as f32 * (n as f32).log2() }).collect());
    let mut sum = 0.0;
    for c in huffman::count(row) {
        sum += log.get(c as usize).copied().unwrap_or_else(|| c as f32 * (c as f32).log2());
    }
    -sum
}

// ---------------------------------------------------------------------------------------------
// Packing

/// What one thread needs to pack blocks.
struct Tools {
    matching: Deflate,
    filtered: Vec<u8>,
    trial: [Vec<u8>; 2],
    probe: Vec<u8>,
}

impl Tools {
    fn new() -> Self {
        Self {
            // Levels 5 and 6 take up to half as long again for 0.2 to 2% on scans.
            matching: Deflate::new(4, false, 15),
            filtered: Vec::new(),
            trial: Default::default(),
            probe: Vec::new(),
        }
    }

    /// Filters `rows` into `self.filtered`, each with the filter that leaves the least to code.
    fn filter(&mut self, rows: &[u8], shape: Shape) {
        self.filtered.clear();
        self.filtered.reserve(rows.len() / shape.stride * shape.row_len());
        let [best, next] = &mut self.trial;
        best.resize(shape.stride, 0);
        next.resize(shape.stride, 0);
        let mut up: Option<&[u8]> = None;
        for row in rows.chunks_exact(shape.stride) {
            let mut kind = 0;
            let mut least = cost(row);
            best.copy_from_slice(row);
            for k in 1..if up.is_some() { 5 } else { 2 } {
                filter_row(k, row, up.unwrap_or(row), shape.bpp, next);
                let c = cost(next);
                if c < least {
                    (kind, least) = (k, c);
                    std::mem::swap(best, next);
                }
            }
            self.filtered.push(kind);
            self.filtered.extend_from_slice(best);
            up = Some(row);
        }
    }
}

/// Deflates all of `data` behind what `out` holds, up to a byte boundary.
fn deflate(z: &mut Deflate, data: &[u8], out: &mut Vec<u8>) {
    z.reset();
    let start = out.len();
    out.resize(start + data.len() + data.len() / 8 + 1024, 0);
    loop {
        let (i, o) = (z.total_in() as usize, z.total_out() as usize);
        // Neither error can happen: the state is valid, and there is always room to write to.
        z.compress(&data[i..], &mut out[start + o..], DeflateFlush::SyncFlush).expect("deflate");
        let end = start + z.total_out() as usize;
        if z.total_in() as usize == data.len() && end < out.len() {
            out.truncate(end);
            return;
        }
        let more = out.len() / 2;
        out.resize(out.len() + more, 0);
    }
}

/// One packed block: the bytes to write, and the checksum and length of what it unpacks to.
struct Packed {
    bytes: Vec<u8>,
    adler: u32,
    raw: u64,
}

/// Whether looking for repeats saves at least a twentieth in data like this. Scanner noise has
/// none, and there plain Huffman coding is about as small and many times faster.
fn repeats_pay(tools: &mut Tools) -> bool {
    const PROBE: usize = 24 << 10;
    let data = &tools.filtered;
    let from = data.len().saturating_sub(PROBE) / 2;
    let probe = &data[from..(from + PROBE).min(data.len())];
    tools.probe.clear();
    deflate(&mut tools.matching, probe, &mut tools.probe);
    let matched = tools.probe.len();
    tools.probe.clear();
    huffman::deflate(probe, &mut tools.probe);
    matched * 20 < tools.probe.len() * 19
}

fn pack_group(rows: &[u8], shape: Shape, png: bool, tools: &mut Tools) -> Vec<Packed> {
    let mut pays = None;
    rows.chunks(shape.block_rows() * shape.stride)
        .map(|block| {
            if shape.filter {
                tools.filter(block, shape);
            } else {
                tools.filtered.clear();
                tools.filtered.extend_from_slice(block);
            }
            let pays = *pays.get_or_insert_with(|| repeats_pay(tools));
            let mut bytes = Vec::with_capacity(block.len() / 2);
            if png {
                bytes.extend_from_slice(b"\0\0\0\0IDAT");
            }
            if pays {
                deflate(&mut tools.matching, &tools.filtered, &mut bytes);
            } else {
                huffman::deflate(&tools.filtered, &mut bytes);
            }
            if png {
                close_chunk(&mut bytes);
            }
            Packed { bytes, adler: adler32(1, &tools.filtered), raw: tools.filtered.len() as u64 }
        })
        .collect()
}

/// Fills in the length of a PNG chunk made in memory and adds its checksum.
fn close_chunk(chunk: &mut Vec<u8>) {
    let len = chunk.len() as u32 - 8;
    chunk[..4].copy_from_slice(&len.to_be_bytes());
    let crc = crc32(0, &chunk[4..]);
    chunk.extend_from_slice(&crc.to_be_bytes());
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut c = vec![0; 4];
    c.extend_from_slice(kind);
    c.extend_from_slice(data);
    close_chunk(&mut c);
    c
}

/// Takes rows and writes them as one zlib stream, or as the IDAT chunks of a PNG.
pub(crate) struct Packer<W: Write + Send> {
    out: W,
    shape: Shape,
    png: bool,
    rows: Vec<u8>,
    ready: Vec<Packed>,
    adler: u32,
}

impl<W: Write + Send> Packer<W> {
    pub fn new(mut out: W, shape: Shape) -> io::Result<Self> {
        out.write_all(&[0x78, 0x9C])?;
        Ok(Self { out, shape, png: false, rows: Vec::new(), ready: Vec::new(), adler: 1 })
    }

    /// Writes everything of a PNG up to its rows. With `index` the file says how it was packed,
    /// so that [`PngBlocks`] can read it.
    pub fn png(out: W, size: (u32, u32), bits: u8, gray: bool, dpi: Option<(f32, f32)>, index: bool) -> io::Result<Self> {
        Self::png_with_icc(out, size, bits, gray, dpi, index, None)
    }

    /// [`Self::png`] with an optional embedded ICC color profile written as an `iCCP` chunk.
    pub fn png_with_icc(
        mut out: W,
        (w, h): (u32, u32),
        bits: u8,
        gray: bool,
        dpi: Option<(f32, f32)>,
        index: bool,
        icc: Option<&[u8]>,
    ) -> io::Result<Self> {
        let (samples, color) = if gray { (1, 0) } else { (3, 2) };
        let shape = Shape::new(w, samples, bits);
        out.write_all(b"\x89PNG\r\n\x1a\n")?;
        let mut head = [w.to_be_bytes(), h.to_be_bytes()].concat();
        head.extend_from_slice(&[bits, color, 0, 0, 0]);
        out.write_all(&chunk(b"IHDR", &head))?;
        if let Some(profile) = icc.filter(|p| crate::icc::is_valid_icc(p)) {
            if let Ok(compressed) = crate::zlib_compress_fast(profile) {
                let mut iccp = Vec::with_capacity(14 + compressed.len());
                iccp.extend_from_slice(b"ICC Profile\0");
                iccp.push(0); // compression method 0 (zlib)
                iccp.extend_from_slice(&compressed);
                out.write_all(&chunk(b"iCCP", &iccp))?;
            }
        }
        if let Some((dx, dy)) = dpi.filter(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite() && *y > 0.0) {
            let per_metre = |d: f32| ((d / 0.0254).round() as u32).to_be_bytes();
            out.write_all(&chunk(b"pHYs", &[&per_metre(dx)[..], &per_metre(dy), &[1]].concat()))?;
        }
        if index {
            out.write_all(&chunk(INDEX, &[&[1][..], &(shape.block_rows() as u32).to_be_bytes()].concat()))?;
        }
        out.write_all(&chunk(b"IDAT", &[0x78, 0x9C]))?;
        Ok(Self { out, shape, png: true, rows: Vec::new(), ready: Vec::new(), adler: 1 })
    }

    fn batch(&self) -> usize {
        let group = self.shape.block_rows() * GROUP * self.shape.stride;
        (BATCH / group).max(1) * group
    }

    /// Adds whole rows.
    pub fn rows(&mut self, mut rows: &[u8]) -> io::Result<()> {
        let batch = self.batch();
        while !rows.is_empty() {
            if self.rows.is_empty() && rows.len() >= batch {
                let (now, later) = rows.split_at(batch);
                self.pack(now)?;
                rows = later;
            } else {
                let (now, later) = rows.split_at(rows.len().min(batch - self.rows.len()));
                self.rows.extend_from_slice(now);
                rows = later;
                self.pack_full(batch)?;
            }
        }
        Ok(())
    }

    /// Adds `n` rows; `fill(i, row)` makes row `i` of them, on any thread.
    pub fn rows_with(&mut self, n: usize, fill: impl Fn(usize, &mut [u8]) + Sync) -> io::Result<()> {
        let (batch, stride) = (self.batch(), self.shape.stride);
        let mut done = 0;
        while done < n {
            let have = self.rows.len();
            let take = (n - done).min((batch - have) / stride);
            self.rows.resize(have + take * stride, 0);
            self.rows[have..].par_chunks_exact_mut(stride).with_min_len(16).enumerate().for_each(|(i, row)| fill(done + i, row));
            done += take;
            self.pack_full(batch)?;
        }
        Ok(())
    }

    fn pack_full(&mut self, batch: usize) -> io::Result<()> {
        if self.rows.len() == batch {
            let rows = std::mem::take(&mut self.rows);
            self.pack(&rows)?;
            self.rows = rows;
            self.rows.clear();
        }
        Ok(())
    }

    /// Packs these rows while the ones packed before are being written.
    fn pack(&mut self, rows: &[u8]) -> io::Result<()> {
        let (shape, png) = (self.shape, self.png);
        let ready = std::mem::take(&mut self.ready);
        let out = &mut self.out;
        let (wrote, groups) = rayon::join(
            || ready.iter().try_for_each(|p| out.write_all(&p.bytes)),
            || {
                rows.par_chunks(shape.block_rows() * GROUP * shape.stride)
                    .map_init(Tools::new, |tools, group| pack_group(group, shape, png, tools))
                    .collect::<Vec<_>>()
            },
        );
        wrote?;
        self.ready = groups.into_iter().flatten().collect();
        for p in &self.ready {
            self.adler = adler32_combine(self.adler, p.adler, p.raw);
        }
        Ok(())
    }

    /// Writes what is left and ends the stream; a PNG is complete after this.
    pub fn finish(mut self) -> io::Result<W> {
        let rest = std::mem::take(&mut self.rows);
        self.pack(&rest)?;
        for p in &self.ready {
            self.out.write_all(&p.bytes)?;
        }
        let end = [&END[..], &self.adler.to_be_bytes()].concat();
        if self.png {
            self.out.write_all(&chunk(b"IDAT", &end))?;
            self.out.write_all(&chunk(b"IEND", &[]))?;
        } else {
            self.out.write_all(&end)?;
        }
        Ok(self.out)
    }
}

// ---------------------------------------------------------------------------------------------
// Unpacking

/// Reads exactly `buf` from `at` without moving a shared file position.
fn read_at(file: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, at)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, buf, at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

/// Where the blocks of a PNG written by [`Packer::png`] lie.
pub(crate) struct PngBlocks {
    /// Rows in each block but the last.
    pub rows: usize,
    len: u64,
    /// Start of a chunk and the length of its data. The first and last hold only the zlib
    /// header and end.
    parts: Vec<(u64, usize)>,
}

impl PngBlocks {
    /// `None` for a PNG that wasn't packed in blocks.
    pub fn find(path: &Path) -> io::Result<Option<Self>> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let (mut at, mut rows, mut parts) = (8, None, Vec::new());
        loop {
            let mut head = [0u8; 8];
            read_at(&file, &mut head, at)?;
            let n = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
            match &head[4..] {
                b"IEND" => break,
                b"IDAT" => {
                    if rows.is_none() {
                        return Ok(None);
                    }
                    parts.push((at, n));
                }
                k if k == INDEX => {
                    let mut data = [0u8; 5];
                    if n != data.len() {
                        return Ok(None);
                    }
                    read_at(&file, &mut data, at + 8)?;
                    let r = u32::from_be_bytes(data[1..].try_into().unwrap());
                    if data[0] != 1 || r == 0 {
                        return Ok(None);
                    }
                    rows = Some(r as usize);
                }
                _ => {}
            }
            at += n as u64 + 12;
        }
        Ok(rows.map(|rows| Self { rows, len, parts }))
    }

    /// Unpacks every block and passes `each` its place in `sinks` and its rows, with the filters
    /// undone. Checks everything a normal PNG reader checks (chunk checksums, that the blocks
    /// join to one complete zlib stream, its checksum) and returns the CRC-32 of the whole file.
    pub fn read<S: Send>(&self, path: &Path, height: usize, shape: Shape, sinks: Vec<S>, each: impl Fn(S, usize, &[u8]) -> Result<(), String> + Sync) -> Result<u32, String> {
        let bad = |what: &str| format!("damaged PNG: {what}");
        let blocks = height.div_ceil(self.rows);
        if self.parts.len() != blocks + 2 || sinks.len() != blocks {
            return Err(bad("wrong number of blocks"));
        }
        let io = |e: io::Error| e.to_string();
        // The bytes between the blocks: the header, and the end.
        let plain = |from: u64, to: u64| -> Result<(u32, Vec<u8>), String> {
            let mut buf = vec![0; usize::try_from(to - from).map_err(|e| e.to_string())?];
            read_at(&File::open(path).map_err(io)?, &mut buf, from).map_err(io)?;
            Ok((crc32(0, &buf), buf))
        };
        let (first, last) = (self.parts[0], self.parts[blocks + 1]);
        let start = first.0 + first.1 as u64 + 12;
        if self.parts.windows(2).any(|p| p[0].0 + p[0].1 as u64 + 12 != p[1].0) || first.1 != 2 || last.1 != 9 {
            return Err(bad("blocks out of order"));
        }
        let (mut file_crc, head) = plain(0, start)?;
        let (tail_crc, tail) = plain(last.0, self.len)?;
        let chunk_ok = |c: &[u8], n: usize| crc32(0, &c[4..8 + n]).to_be_bytes() == c[8 + n..12 + n];
        if !chunk_ok(&head[first.0 as usize..], 2) || head[first.0 as usize + 8..][..2] != [0x78, 0x9C] || !chunk_ok(&tail, 9) || tail[8..13] != END || tail[21..] != chunk(b"IEND", &[]) {
            return Err(bad("wrong stream header or end"));
        }

        let done: Vec<(u32, u64, u32, u64)> = sinks
            .into_par_iter()
            .enumerate()
            .with_min_len(blocks.div_ceil(rayon::current_num_threads() * 4))
            .map_init(
                || (File::open(path), Inflate::new(false, 15), Vec::new(), Vec::new()),
                |(file, z, packed, raw), (i, sink)| {
                    let file = file.as_ref().map_err(|e| e.to_string())?;
                    let (at, n) = self.parts[i + 1];
                    packed.resize(n + 12, 0);
                    read_at(file, packed, at).map_err(io)?;
                    if !chunk_ok(packed, n) {
                        return Err(bad("wrong chunk checksum"));
                    }
                    let rows = self.rows.min(height - i * self.rows);
                    raw.resize(rows * shape.row_len(), 0);
                    inflate_block(z, &packed[8..8 + n], raw).map_err(|e| bad(&e))?;
                    let adler = adler32(1, raw);
                    let tight = if shape.filter { unfilter(raw, shape)? } else { &raw[..] };
                    each(sink, i, tight)?;
                    Ok((crc32(0, packed), packed.len() as u64, adler, (rows * shape.row_len()) as u64))
                },
            )
            .collect::<Result<_, String>>()?;
        let mut sum = 1;
        for (crc, len, adler, raw) in done {
            file_crc = crc32_combine(file_crc, crc, len);
            sum = adler32_combine(sum, adler, raw);
        }
        if tail[13..17] != sum.to_be_bytes() {
            return Err(bad("wrong stream checksum"));
        }
        Ok(crc32_combine(file_crc, tail_crc, tail.len() as u64))
    }
}

/// Unpacks a block that must fill `raw` exactly, refer to nothing before itself, and stop on a
/// byte boundary: only then do the blocks also read as one stream.
fn inflate_block(z: &mut Inflate, data: &[u8], raw: &mut [u8]) -> Result<(), String> {
    z.reset(false);
    z.decompress(data, raw, InflateFlush::NoFlush).map_err(|e| e.as_str().to_string())?;
    if (z.total_in(), z.total_out()) != (data.len() as u64, raw.len() as u64) {
        return Err("block of the wrong length".into());
    }
    match z.decompress(&END, &mut [], InflateFlush::Finish) {
        Ok(Status::StreamEnd) if z.total_in() == (data.len() + END.len()) as u64 => Ok(()),
        _ => Err("block doesn't end where it should".into()),
    }
}

/// Undoes the filters of a block and closes the gaps their tags leave.
fn unfilter(raw: &mut [u8], shape: Shape) -> Result<&[u8], String> {
    let undo = match shape.bpp {
        1 => unfilter_row::<1>,
        2 => unfilter_row::<2>,
        3 => unfilter_row::<3>,
        6 => unfilter_row::<6>,
        _ => return Err("unsupported pixel size".into()),
    };
    let s = shape.stride;
    let rows = raw.len() / (s + 1);
    for y in 0..rows {
        let kind = raw[y * (s + 1)];
        if y == 0 && kind > 1 {
            return Err("damaged PNG: block uses rows before it".into());
        }
        raw.copy_within(y * (s + 1) + 1..(y + 1) * (s + 1), y * s);
        let (above, row) = raw.split_at_mut(y * s);
        let row = &mut row[..s];
        // The first row uses no filter that looks up.
        undo(kind, row, &above[y.saturating_sub(1) * s..])?;
    }
    Ok(&raw[..rows * s])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smooth color with noise and white margins, so that every filter gets picked somewhere.
    fn picture(w: usize, h: usize, sample: usize) -> Vec<u8> {
        let mut seed = 1u32;
        (0..w * h * sample)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (x, y) = (i % (w * sample) / sample, i / (w * sample));
                if y % 97 < 20 || x < w / 8 { 255 } else { ((x * 3 + y * (y % 5) + i % sample * 40) as u8).wrapping_add((seed >> 30) as u8) }
            })
            .collect()
    }

    fn write(path: &Path, w: u32, h: u32, bits: u8, gray: bool, rows: &[u8]) {
        let mut png = Packer::png(File::create(path).unwrap(), (w, h), bits, gray, Some((600.0, 300.0)), true).unwrap();
        // In pieces of odd sizes, through both ways in.
        let stride = rows.len() / h as usize;
        let (a, rest) = rows.split_at(h as usize / 3 * stride);
        png.rows(a).unwrap();
        png.rows_with(rest.len() / stride, |i, row| row.copy_from_slice(&rest[i * stride..][..stride])).unwrap();
        png.finish().unwrap();
    }

    fn read(path: &Path, h: usize, shape: Shape) -> Result<(Vec<u8>, u32), String> {
        let blocks = PngBlocks::find(path).map_err(|e| e.to_string())?.ok_or("no blocks")?;
        let mut out = vec![0; h * shape.stride];
        let crc = blocks.read(path, h, shape, out.chunks_mut(blocks.rows * shape.stride).collect(), |to, _, rows| {
            to.copy_from_slice(rows);
            Ok(())
        })?;
        Ok((out, crc))
    }

    #[test]
    fn any_reader_gets_the_same_rows_back() {
        let path = std::env::temp_dir().join(format!("shinscan-pack-{}.png", std::process::id()));
        for (w, h, bits, gray) in [(1u32, 1u32, 8u8, true), (700, 900, 8, false), (1201, 2003, 8, true), (333, 517, 16, false), (640, 480, 16, true), (90_001, 7, 8, false)] {
            let samples = if gray { 1 } else { 3 };
            let shape = Shape::new(w, samples, bits);
            let rows = picture(w as usize, h as usize, shape.bpp);
            write(&path, w, h, bits, gray, &rows);

            let mut reader = png::Decoder::new(std::io::BufReader::new(File::open(&path).unwrap())).read_info().unwrap();
            assert_eq!(reader.info().pixel_dims.unwrap().xppu, 23622);
            let mut seen = vec![0; rows.len()];
            reader.next_frame(&mut seen).unwrap();
            reader.finish().unwrap();
            assert!(seen == rows, "{w}x{h} at {bits} bits in another reader");

            let (ours, crc) = read(&path, h as usize, shape).unwrap();
            assert!(ours == rows, "{w}x{h} at {bits} bits");
            assert_eq!(crc, crate::crc32_file(&path).unwrap());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_plain_stream_unpacks_in_one_go() {
        for (stride, filter) in [(3000, true), (100, false)] {
            let rows = picture(stride / 3, 1000, 3);
            let rows = &rows[..rows.len() / stride * stride];
            let mut z = Packer::new(Vec::new(), Shape { stride, bpp: 3, filter }).unwrap();
            z.rows(rows).unwrap();
            let mut raw = crate::zlib_decompress(&z.finish().unwrap(), 0).unwrap();
            if filter {
                let mut up = vec![0; stride];
                for row in raw.chunks_exact_mut(stride + 1) {
                    unfilter_row::<3>(row[0], &mut row[1..], &up).unwrap();
                    up.copy_from_slice(&row[1..]);
                }
                raw = raw.chunks_exact(stride + 1).flat_map(|r| &r[1..]).copied().collect();
            }
            assert!(raw == rows);
        }
    }

    #[test]
    fn damage_anywhere_is_noticed() {
        let path = std::env::temp_dir().join(format!("shinscan-pack-damage-{}.png", std::process::id()));
        let (w, h) = (500u32, 700u32);
        let shape = Shape::new(w, 3, 8);
        let rows = picture(w as usize, h as usize, 3);
        write(&path, w, h, 8, false, &rows);
        let good = std::fs::read(&path).unwrap();
        let (_, crc) = read(&path, h as usize, shape).unwrap();
        let first_data = PngBlocks::find(&path).unwrap().unwrap().parts[0].0 as usize;
        for at in (0..good.len()).step_by(good.len() / 150).chain(good.len() - 40..good.len()) {
            let mut bad = good.clone();
            bad[at] ^= 0x10;
            std::fs::write(&path, &bad).unwrap();
            // The header is for the caller to check; the checksum of the file covers it too.
            let seen = read(&path, h as usize, shape);
            assert!(seen.as_ref().map_or(true, |(_, c)| *c != crc), "byte {at}");
            assert!(seen.is_err() || at < first_data, "byte {at}");
        }
        for cut in [good.len() - 1, good.len() / 2, 50] {
            std::fs::write(&path, &good[..cut]).unwrap();
            assert!(read(&path, h as usize, shape).is_err());
        }
        // A block whose own checksum fits but whose rows are not those of the stream.
        let blocks = { std::fs::write(&path, &good).unwrap(); PngBlocks::find(&path).unwrap().unwrap() };
        let (a, b) = (blocks.parts[1], blocks.parts[2]);
        let mut swapped = good[..a.0 as usize].to_vec();
        swapped.extend_from_slice(&good[b.0 as usize..][..b.1 + 12]);
        swapped.extend_from_slice(&good[a.0 as usize..][..a.1 + 12]);
        swapped.extend_from_slice(&good[b.0 as usize + b.1 + 12..]);
        std::fs::write(&path, &swapped).unwrap();
        assert!(read(&path, h as usize, shape).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
