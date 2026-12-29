//! Reads the samples of a TIFF on all cores, a strip or tile at a time.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use rayon::prelude::*;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::{DEFAULT_ASSUMED_DPI, DepthProvenance, DpiProvenance, SourceColorModel, SourceFacts};

/// An open TIFF whose layout ShinScan can read. The decoder keeps its allocation limit per
/// chunk, even for masters larger than the whole-image limit.
struct TiffRows {
    dec: Decoder<BufReader<File>>,
    size: (u32, u32),
    channels: usize,
    bits: u8,
    /// Size of a strip or tile, how many lie side by side, and how many there are.
    chunk: (u32, u32),
    across: u32,
    count: u32,
    facts: SourceFacts,
}

impl TiffRows {
    fn open(path: &Path) -> Result<Self, String> {
        Self::open_ifd(path, 0)
    }

    fn open_ifd(path: &Path, ifd_index: usize) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut dec = Decoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
        for step in 0..ifd_index {
            if !dec.more_images() {
                return Err(format!("TIFF has only {} page(s); requested page {}", step + 1, ifd_index + 1));
            }
            dec.next_image().map_err(|e| e.to_string())?;
        }
        let (w, h) = dec.dimensions().map_err(|e| e.to_string())?;
        if w == 0 || h == 0 {
            return Err("TIFF has zero dimensions".into());
        }
        let pixels = (w as u64).checked_mul(h as u64).ok_or_else(|| "TIFF dimensions overflow".to_string())?;
        if pixels > 250_000_000 {
            return Err(format!("TIFF is too large ({w}×{h} px)"));
        }

        let ct = dec.colortype().map_err(|e| e.to_string())?;
        let (channels, bits, color_model) = match ct {
            tiff::ColorType::RGB(b) => (3, b, SourceColorModel::Rgb),
            tiff::ColorType::RGBA(b) => (4, b, SourceColorModel::Rgb),
            tiff::ColorType::Gray(1) => (1, 1, SourceColorModel::BlackWhite),
            tiff::ColorType::Gray(b) => (1, b, SourceColorModel::Gray),
            other => return Err(format!("unsupported colour type {other:?}")),
        };

        let tag_f32 = |dec: &mut Decoder<_>, tag: Tag| -> Option<f32> {
            match dec.get_tag(tag).ok()? {
                tiff::decoder::ifd::Value::Rational(n, d) if d > 0 => Some(n as f32 / d as f32),
                tiff::decoder::ifd::Value::SRational(n, d) if d != 0 => Some(n as f32 / d as f32),
                tiff::decoder::ifd::Value::Unsigned(v) => Some(v as f32),
                tiff::decoder::ifd::Value::Short(v) => Some(v as f32),
                tiff::decoder::ifd::Value::Float(v) => Some(v),
                tiff::decoder::ifd::Value::Double(v) => Some(v as f32),
                _ => None,
            }
        };
        let unit = dec.get_tag_u32(Tag::ResolutionUnit).ok().unwrap_or(2);
        let scale = match unit {
            2 => Some(1.0f32),  // Inch
            3 => Some(2.54f32), // Centimeter -> DPI
            _ => None,          // 1 = No absolute unit
        };
        let xres = tag_f32(&mut dec, Tag::XResolution);
        let yres = tag_f32(&mut dec, Tag::YResolution);

        let (dpi_x, dpi_y, dpi_provenance, mut source_note) = match (scale, xres, yres) {
            (Some(s), Some(x), Some(y)) => match (SourceFacts::valid_dpi(x * s), SourceFacts::valid_dpi(y * s)) {
                (Some(dx), Some(dy)) => (dx, dy, DpiProvenance::Header, None),
                _ => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid TIFF resolution tag".into())),
            },
            (Some(s), Some(x), None) => match SourceFacts::valid_dpi(x * s) {
                Some(dx) => (dx, dx, DpiProvenance::Header, None),
                None => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid TIFF XResolution tag".into())),
            },
            (Some(s), None, Some(y)) => match SourceFacts::valid_dpi(y * s) {
                Some(dy) => (dy, dy, DpiProvenance::Header, None),
                None => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, Some("invalid TIFF YResolution tag".into())),
            },
            _ => (DEFAULT_ASSUMED_DPI, DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed, None),
        };
        if (dpi_x - dpi_y).abs() > 0.5 && source_note.is_none() {
            source_note = Some(format!("unequal axes ({dpi_x:.0}×{dpi_y:.0} dpi)"));
        }

        if dec.get_tag_u32(Tag::PlanarConfiguration).unwrap_or(1) != 1 {
            return Err("unsupported planar TIFF".into());
        }
        if !matches!(bits, 8 | 16) && !(channels == 1 && matches!(bits, 1 | 2 | 4)) {
            return Err(format!("unsupported {bits}-bit TIFF"));
        }
        if bits < 8 && dec.get_tag_u32(Tag::FillOrder).unwrap_or(1) != 1 {
            return Err("unsupported TIFF bit order".into());
        }
        let (cw, ch) = dec.chunk_dimensions();
        if cw == 0 || ch == 0 {
            return Err("empty TIFF chunk".into());
        }
        let across = w.div_ceil(cw);
        let count = match dec.get_chunk_type() {
            // RowsPerStrip can legally be u32::MAX. Avoid addition overflow in strip_count.
            tiff::decoder::ChunkType::Strip => Ok(h.div_ceil(ch)),
            tiff::decoder::ChunkType::Tile => dec.tile_count(),
        }.map_err(|e| e.to_string())?;
        if count != across * h.div_ceil(ch) {
            return Err("inconsistent TIFF chunk count".into());
        }
        let icc_profile = crate::icc::extract_tiff_icc(&mut dec).map(Arc::<[u8]>::from);
        let facts = SourceFacts {
            dpi_x,
            dpi_y,
            dpi_provenance,
            requested_dpi: None,
            bits_per_sample: bits,
            depth_provenance: DepthProvenance::Header,
            requested_bits: None,
            color_model,
            route: Some("TIFF".into()),
            lossy_transport: false,
            source_note,
            pdf_page_mm: None,
            icc_profile,
        };
        Ok(Self { dec, size: (w, h), channels, bits, chunk: (cw, ch), across, count, facts })
    }

    /// Calls `row(x, y, samples)` for each row of chunk `i`.
    fn chunk(&mut self, i: u32, mut row: impl FnMut(u32, u32, &[u16]) -> Result<(), String>) -> Result<(), String> {
        let ((w, h), (cw, ch), bits) = (self.size, self.chunk, self.bits);
        let x = i % self.across * cw;
        let y = i / self.across * ch;
        let samples = cw.min(w - x) as usize * self.channels;
        let rows = ch.min(h - y) as usize;
        let stride = (samples * bits as usize).div_ceil(8);
        match self.dec.read_chunk(i).map_err(|e| e.to_string())? {
            DecodingResult::U16(v) if bits == 16 && v.len() == samples * rows => {
                for (dy, src) in v.chunks_exact(samples).enumerate() {
                    row(x, y + dy as u32, src)?;
                }
            }
            DecodingResult::U8(v) if bits <= 8 && v.len() == stride * rows => {
                let mut expanded = vec![0; samples];
                let mask = (1u16 << bits) - 1;
                for (dy, src) in v.chunks_exact(stride).enumerate() {
                    // Packed grayscale starts at the high bit of each padded row.
                    for (n, dst) in expanded.iter_mut().enumerate() {
                        let bit = n * bits as usize;
                        let value = src[bit / 8] >> (8 - bits as usize - bit % 8);
                        *dst = (value as u16 & mask) * (u16::MAX / mask);
                    }
                    row(x, y + dy as u32, &expanded)?;
                }
            }
            _ => return Err("unsupported or incomplete TIFF samples".into()),
        }
        Ok(())
    }
}

/// Counts the number of image directories (pages / IFDs) stored in a TIFF file.
pub(crate) fn page_count(path: &Path) -> Result<usize, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut dec = Decoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
    let mut count = 1usize;
    while dec.more_images() {
        dec.next_image().map_err(|e| e.to_string())?;
        count += 1;
        if count > 4096 {
            return Err("TIFF exceeds 4096 pages".into());
        }
    }
    Ok(count)
}

/// Runs `each` for every chunk with its item of `sinks`, on all cores. Every thread reads
/// through a decoder of its own.
fn chunks<S: Send>(path: &Path, ifd_index: usize, first: TiffRows, sinks: Vec<S>, each: impl Fn(&mut TiffRows, u32, S) -> Result<(), String> + Sync) -> Result<(), String> {
    let least = sinks.len().div_ceil(rayon::current_num_threads() * 4).max(1);
    let first = std::sync::Mutex::new(Some(first));
    sinks.into_par_iter().enumerate().with_min_len(least).try_for_each_init(
        || match first.lock().ok().and_then(|mut f| f.take()) {
            Some(open) => Ok(open),
            None => TiffRows::open_ifd(path, ifd_index),
        },
        |tiff, (i, sink)| each(tiff.as_mut().map_err(|e| e.clone())?, i as u32, sink),
    )
}

/// Passes each row of each strip or tile to `row(x, y, samples)`, on any thread, once `accept`
/// agreed to the size and the number of channels.
pub(crate) fn visit(
    path: &Path,
    accept: impl FnOnce((u32, u32), usize) -> Result<(), String>,
    row: impl Fn(u32, u32, &[u16]) -> Result<(), String> + Sync,
) -> Result<SourceFacts, String> {
    let tiff = TiffRows::open(path)?;
    accept(tiff.size, tiff.channels)?;
    let (facts, count) = (tiff.facts.clone(), tiff.count as usize);
    chunks(path, 0, tiff, vec![(); count], |tiff, i, ()| tiff.chunk(i, &row))?;
    Ok(facts)
}

/// Reads the first IFD of a TIFF into a new buffer of `T`.
#[allow(clippy::type_complexity)]
pub(crate) fn read<T: Copy + Send + Sync>(
    path: &Path,
    accept: impl FnOnce((u32, u32), usize) -> Result<usize, String>,
    fill: T,
    convert: impl Fn(usize, &[u16], &mut [T]) + Sync,
) -> Result<((u32, u32), Vec<T>, SourceFacts), String> {
    read_ifd(path, 0, accept, fill, convert)
}

/// Reads IFD `ifd_index` (0-based) of a single- or multi-page TIFF into a new buffer of `T`.
#[allow(clippy::type_complexity)]
pub(crate) fn read_ifd<T: Copy + Send + Sync>(
    path: &Path,
    ifd_index: usize,
    accept: impl FnOnce((u32, u32), usize) -> Result<usize, String>,
    fill: T,
    convert: impl Fn(usize, &[u16], &mut [T]) + Sync,
) -> Result<((u32, u32), Vec<T>, SourceFacts), String> {
    let mut tiff = TiffRows::open_ifd(path, ifd_index)?;
    let per_pixel = accept(tiff.size, tiff.channels)?;
    let (size, channels, facts, rows) = (tiff.size, tiff.channels, tiff.facts.clone(), tiff.chunk.1 as usize);
    let stride = size.0 as usize * per_pixel;
    let mut data = Vec::new();
    data.try_reserve_exact(stride * size.1 as usize).map_err(|e| e.to_string())?;
    data.resize(stride * size.1 as usize, fill);
    if tiff.across == 1 {
        let strips = data.chunks_mut(stride.saturating_mul(rows)).collect();
        chunks(path, ifd_index, tiff, strips, |tiff, i, strip| {
            tiff.chunk(i, |_, y, samples| {
                convert(channels, samples, &mut strip[y as usize % rows * stride..][..stride]);
                Ok(())
            })
        })?;
    } else {
        for i in 0..tiff.count {
            tiff.chunk(i, |x, y, samples| {
                let at = y as usize * stride + x as usize * per_pixel;
                convert(channels, samples, &mut data[at..at + samples.len() / channels * per_pixel]);
                Ok(())
            })?;
        }
    }
    Ok((size, data, facts))
}
