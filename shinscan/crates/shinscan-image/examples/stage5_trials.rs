//! Stage 5 controlled codec & lossless size trial harness.
//! Benchmarks one change at a time against the baseline across representative fixtures
//! (document, noisy paper, photo, smooth 16-bit gradient, nearly blank, odd-width, sparse Blend)
//! while verifying exact decoded pixel equality.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use shinscan_image::{
    JPEG_QUALITY, PdfColorSpace, PdfSheet, PdfStreamWriter, save_jpeg_mode, save_png8_dpi,
    save_png16_dpi, save_tiff_streamed,
};

struct Fixture {
    name: &'static str,
    width: u32,
    height: u32,
    dpi: (f32, f32),
    rgb16: Vec<u16>,
    gray: bool,
}

fn make_fixtures() -> Vec<Fixture> {
    let mut out = Vec::new();
    // 1. Clean text document with white margins, crisp text, faint footer, and 1 colored stamp (A4 @ 300 dpi: 2480x3508).
    {
        let (w, h) = (2480u32, 3508u32);
        let mut rgb = vec![65_535u16; w as usize * h as usize * 3];
        for y in 220..3100usize {
            if (y / 36) % 2 == 0 {
                for x in 200..2200usize {
                    if (x / 7 + y / 5) % 4 == 0 && (y % 36) < 18 {
                        let o = (y * w as usize + x) * 3;
                        rgb[o] = 5_140;
                        rgb[o + 1] = 5_140;
                        rgb[o + 2] = 5_140;
                    }
                }
            }
        }
        // Faint footer.
        for y in 3320..3340usize {
            for x in 800..1680usize {
                if (x / 4 + y) % 3 == 0 {
                    let o = (y * w as usize + x) * 3;
                    rgb[o] = 56_026;
                    rgb[o + 1] = 56_026;
                    rgb[o + 2] = 56_026;
                }
            }
        }
        // Colored stamp.
        for y in 2600..2860usize {
            for x in 1700..2150usize {
                let o = (y * w as usize + x) * 3;
                if ((x + y) / 4) % 2 == 0 {
                    rgb[o] = 51_400;
                    rgb[o + 1] = 10_280;
                    rgb[o + 2] = 12_850;
                }
            }
        }
        out.push(Fixture { name: "doc_300_rgb", width: w, height: h, dpi: (300.0, 300.0), rgb16: rgb, gray: false });
    }
    // 2. Noisy scanned paper with dark text (A4 @ 300 dpi, gray8-exact).
    {
        let (w, h) = (2480u32, 3508u32);
        let mut rgb = vec![0u16; w as usize * h as usize * 3];
        let mut state: u32 = 0x1234_5678;
        for y in 0..h as usize {
            for x in 0..w as usize {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((state >> 24) as u8) % 16;
                let mut v8 = 248u8.saturating_sub(noise);
                if (300..3200).contains(&y) && (220..2260).contains(&x) && (y % 40) < 16 && ((x / 6 + y / 4) % 5 == 0) {
                    v8 = 24 + (noise / 4);
                }
                let v16 = v8 as u16 * 257;
                let o = (y * w as usize + x) * 3;
                rgb[o] = v16;
                rgb[o + 1] = v16;
                rgb[o + 2] = v16;
            }
        }
        out.push(Fixture { name: "noisy_300_gray", width: w, height: h, dpi: (300.0, 300.0), rgb16: rgb, gray: true });
    }
    // 3. Photograph with smooth tone + fine sensor texture (1800x1200 RGB16 with real low bytes).
    {
        let (w, h) = (1800u32, 1200u32);
        let mut rgb = vec![0u16; w as usize * h as usize * 3];
        let mut state: u32 = 0x9E37_79B9;
        for y in 0..h as usize {
            for x in 0..w as usize {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((state >> 20) as i32 & 0x1FF) - 256;
                let r = ((x * 58_000 / w as usize) as i32 + grain + 3000).clamp(0, 65_535) as u16;
                let g = ((y * 54_000 / h as usize) as i32 + grain + 5000).clamp(0, 65_535) as u16;
                let b = ((((x + y) * 30_000) / (w + h) as usize) as i32 + grain + 10_000).clamp(0, 65_535) as u16;
                let o = (y * w as usize + x) * 3;
                rgb[o] = r;
                rgb[o + 1] = g;
                rgb[o + 2] = b;
            }
        }
        out.push(Fixture { name: "photo_rgb16", width: w, height: h, dpi: (300.0, 300.0), rgb16: rgb, gray: false });
    }
    // 4. Smooth 16-bit gradient (1200x900 RGB16).
    {
        let (w, h) = (1200u32, 900u32);
        let mut rgb = vec![0u16; w as usize * h as usize * 3];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let o = (y * w as usize + x) * 3;
                rgb[o] = ((x * 65_535) / (w as usize - 1)) as u16;
                rgb[o + 1] = ((y * 65_535) / (h as usize - 1)) as u16;
                rgb[o + 2] = (((x + y) * 65_535) / (w as usize + h as usize - 2)) as u16;
            }
        }
        out.push(Fixture { name: "gradient_rgb16", width: w, height: h, dpi: (300.0, 300.0), rgb16: rgb, gray: false });
    }
    // 5. Nearly blank page + sparse Blend sheet (odd width 1241x1753, white outer margins).
    {
        let (w, h) = (1241u32, 1753u32);
        let mut rgb = vec![65_535u16; w as usize * h as usize * 3];
        // Small receipt embedded in upper-middle area.
        for y in 300..900usize {
            for x in 320..920usize {
                let o = (y * w as usize + x) * 3;
                let v = if (y % 28) < 10 && (x % 9) < 5 { 6_425u16 } else { 63_479u16 };
                rgb[o] = v;
                rgb[o + 1] = v;
                rgb[o + 2] = v;
            }
        }
        out.push(Fixture { name: "sparse_odd_blend", width: w, height: h, dpi: (300.0, 300.0), rgb16: rgb, gray: true });
    }
    out
}

fn to_u8_rows(f: &Fixture) -> Vec<u8> {
    let ch = if f.gray { 1 } else { 3 };
    let mut out = Vec::with_capacity(f.width as usize * f.height as usize * ch);
    for p in f.rgb16.chunks_exact(3) {
        if f.gray {
            out.push(((p[0] as u32 + 128) / 257) as u8);
        } else {
            out.push(((p[0] as u32 + 128) / 257) as u8);
            out.push(((p[1] as u32 + 128) / 257) as u8);
            out.push(((p[2] as u32 + 128) / 257) as u8);
        }
    }
    out
}

fn write_png8_with_filter(path: &Path, w: u32, h: u32, gray: bool, data: &[u8], filter: png::Filter) -> (u64, f64) {
    let t0 = Instant::now();
    let file = BufWriter::new(File::create(path).unwrap());
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Eight);
    enc.set_filter(filter);
    let mut writer = enc.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let bytes = std::fs::metadata(path).unwrap().len();
    (bytes, ms)
}

fn sample_choose_png_filter(w: u32, h: u32, gray: bool, data: &[u8]) -> (png::Filter, f64) {
    let t0 = Instant::now();
    let row_bytes = w as usize * if gray { 1 } else { 3 };
    let strip_h = 8usize.min(h as usize);
    let mut sample = Vec::with_capacity(row_bytes * strip_h * 3);
    for frac in [20usize, 50, 80] {
        let y0 = (h as usize * frac / 100).min(h as usize - strip_h);
        sample.extend_from_slice(&data[y0 * row_bytes..(y0 + strip_h) * row_bytes]);
    }
    let sh = (sample.len() / row_bytes) as u32;
    let measure = |filt: png::Filter| -> usize {
        let mut buf = Vec::new();
        let mut enc = png::Encoder::new(&mut buf, w, sh);
        enc.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(filt);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&sample).unwrap();
        wr.finish().unwrap();
        buf.len()
    };
    let sz_adapt = measure(png::Filter::Adaptive);
    let sz_none = measure(png::Filter::NoFilter);
    let sz_sub = measure(png::Filter::Sub);
    let chosen = if sz_none * 100 < sz_adapt * 98 && sz_none <= sz_sub {
        png::Filter::NoFilter
    } else if sz_sub * 100 < sz_adapt * 98 {
        png::Filter::Sub
    } else {
        png::Filter::Adaptive
    };
    (chosen, t0.elapsed().as_secs_f64() * 1e3)
}

fn write_tiff_predictor_trial(path: &Path, f: &Fixture, sixteen_bit: bool, horiz_diff: bool) -> (u64, f64) {
    use tiff::encoder::{Rational, TiffEncoder};
    use tiff::tags::Tag;
    let t0 = Instant::now();
    let ch = if f.gray { 1usize } else { 3usize };
    let depth = if sixteen_bit { 16u16 } else { 8u16 };
    let bps = if sixteen_bit { 2usize } else { 1usize };
    let row_px = f.width as usize;
    let rows_per_strip = (4 * 1024 * 1024 / (row_px * ch * bps)).clamp(1, 64).min(f.height as usize);

    let mut file = BufWriter::new(File::create(path).unwrap());
    let mut enc = TiffEncoder::new(&mut file).unwrap();
    let mut dir = enc.image_directory().unwrap();
    dir.write_tag(Tag::ImageWidth, f.width).unwrap();
    dir.write_tag(Tag::ImageLength, f.height).unwrap();
    dir.write_tag(Tag::BitsPerSample, &[depth; 3][..ch]).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, ch as u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, if f.gray { 1u16 } else { 2u16 }).unwrap();
    dir.write_tag(Tag::Compression, 8u16).unwrap();
    dir.write_tag(Tag::Predictor, if horiz_diff { 2u16 } else { 1u16 }).unwrap();
    dir.write_tag(Tag::RowsPerStrip, rows_per_strip as u32).unwrap();
    dir.write_tag(Tag::ResolutionUnit, 2u16).unwrap();
    dir.write_tag(Tag::XResolution, Rational { n: (f.dpi.0 * 100.0).round() as u32, d: 100 }).unwrap();
    dir.write_tag(Tag::YResolution, Rational { n: (f.dpi.1 * 100.0).round() as u32, d: 100 }).unwrap();

    let mut offsets = Vec::new();
    let mut sizes = Vec::new();
    let mut raw = Vec::with_capacity(rows_per_strip * row_px * ch * bps);
    let mut comp = Vec::new();
    for y0 in (0..f.height as usize).step_by(rows_per_strip) {
        let y1 = (y0 + rows_per_strip).min(f.height as usize);
        raw.clear();
        for y in y0..y1 {
            let row = &f.rgb16[y * row_px * 3..(y + 1) * row_px * 3];
            match (sixteen_bit, f.gray, horiz_diff) {
                (true, true, false) => {
                    for p in row.chunks_exact(3) {
                        raw.extend_from_slice(&p[0].to_ne_bytes());
                    }
                }
                (true, true, true) => {
                    let mut prev = 0u16;
                    for p in row.chunks_exact(3) {
                        let d = p[0].wrapping_sub(prev);
                        prev = p[0];
                        raw.extend_from_slice(&d.to_ne_bytes());
                    }
                }
                (true, false, false) => {
                    raw.extend_from_slice(bytemuck::cast_slice(row));
                }
                (true, false, true) => {
                    let mut prev = [0u16; 3];
                    for p in row.chunks_exact(3) {
                        for c in 0..3 {
                            let d = p[c].wrapping_sub(prev[c]);
                            prev[c] = p[c];
                            raw.extend_from_slice(&d.to_ne_bytes());
                        }
                    }
                }
                (false, true, false) => {
                    for p in row.chunks_exact(3) {
                        raw.push(((p[0] as u32 + 128) / 257) as u8);
                    }
                }
                (false, true, true) => {
                    let mut prev = 0u8;
                    for p in row.chunks_exact(3) {
                        let v = ((p[0] as u32 + 128) / 257) as u8;
                        raw.push(v.wrapping_sub(prev));
                        prev = v;
                    }
                }
                (false, false, false) => {
                    for &v in row {
                        raw.push(((v as u32 + 128) / 257) as u8);
                    }
                }
                (false, false, true) => {
                    let mut prev = [0u8; 3];
                    for p in row.chunks_exact(3) {
                        for c in 0..3 {
                            let v = ((p[c] as u32 + 128) / 257) as u8;
                            raw.push(v.wrapping_sub(prev[c]));
                            prev[c] = v;
                        }
                    }
                }
            }
        }
        comp.clear();
        let mut z = ZlibEncoder::new(&mut comp, Compression::default());
        z.write_all(&raw).unwrap();
        z.finish().unwrap();
        let off = dir.write_data(comp.as_slice()).unwrap();
        offsets.push(off as u32);
        sizes.push(comp.len() as u32);
    }
    dir.write_tag(Tag::StripOffsets, offsets.as_slice()).unwrap();
    dir.write_tag(Tag::StripByteCounts, sizes.as_slice()).unwrap();
    dir.finish().unwrap();
    file.flush().unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1e3;

    // Verify exact decode parity with tiff::decoder!
    let mut dec = tiff::decoder::Decoder::new(File::open(path).unwrap()).unwrap();
    let decoded = dec.read_image().unwrap();
    match (sixteen_bit, decoded) {
        (true, tiff::decoder::DecodingResult::U16(got)) => {
            if f.gray {
                assert_eq!(got.len(), f.width as usize * f.height as usize);
                for (i, p) in f.rgb16.chunks_exact(3).enumerate() {
                    assert_eq!(got[i], p[0], "TIFF16 gray mismatch at {i}");
                }
            } else {
                assert_eq!(got, f.rgb16, "TIFF16 RGB mismatch");
            }
        }
        (false, tiff::decoder::DecodingResult::U8(got)) => {
            let expected = to_u8_rows(f);
            assert_eq!(got, expected, "TIFF8 mismatch");
        }
        _ => panic!("unexpected decoded TIFF type"),
    }
    (std::fs::metadata(path).unwrap().len(), ms)
}

fn pdf_flate_predictor_size(w: u32, _h: u32, gray: bool, data: &[u8], predictor: u8) -> (usize, f64) {
    let t0 = Instant::now();
    let ch = if gray { 1usize } else { 3usize };
    let stride = w as usize * ch;
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    match predictor {
        1 => {
            z.write_all(data).unwrap();
        }
        12 => {
            // PNG Up filter (type byte 2 per row).
            let mut prev = vec![0u8; stride];
            let mut filt = vec![0u8; stride + 1];
            filt[0] = 2;
            for row in data.chunks_exact(stride) {
                for i in 0..stride {
                    filt[i + 1] = row[i].wrapping_sub(prev[i]);
                }
                z.write_all(&filt).unwrap();
                prev.copy_from_slice(row);
            }
        }
        15 => {
            // PNG Optimum: pick minimum sum-of-abs-deltas across None(0), Sub(1), Up(2), Paeth(4) per row.
            let mut prev = vec![0u8; stride];
            let mut cand = [
                vec![0u8; stride + 1],
                vec![0u8; stride + 1],
                vec![0u8; stride + 1],
                vec![0u8; stride + 1],
            ];
            cand[0][0] = 0;
            cand[1][0] = 1;
            cand[2][0] = 2;
            cand[3][0] = 4;
            for row in data.chunks_exact(stride) {
                let mut scores = [0u64; 4];
                for i in 0..stride {
                    let cur = row[i];
                    let a = if i >= ch { row[i - ch] } else { 0 };
                    let b = prev[i];
                    let c = if i >= ch { prev[i - ch] } else { 0 };
                    let p = a as i32 + b as i32 - c as i32;
                    let pa = (p - a as i32).abs();
                    let pb = (p - b as i32).abs();
                    let pc = (p - c as i32).abs();
                    let pr = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
                    let v0 = cur;
                    let v1 = cur.wrapping_sub(a);
                    let v2 = cur.wrapping_sub(b);
                    let v4 = cur.wrapping_sub(pr);
                    cand[0][i + 1] = v0;
                    cand[1][i + 1] = v1;
                    cand[2][i + 1] = v2;
                    cand[3][i + 1] = v4;
                    scores[0] += (v0 as i8).unsigned_abs() as u64;
                    scores[1] += (v1 as i8).unsigned_abs() as u64;
                    scores[2] += (v2 as i8).unsigned_abs() as u64;
                    scores[3] += (v4 as i8).unsigned_abs() as u64;
                }
                let best = scores.iter().enumerate().min_by_key(|&(_, s)| *s).unwrap().0;
                z.write_all(&cand[best]).unwrap();
                prev.copy_from_slice(row);
            }
        }
        _ => unreachable!(),
    }
    let out = z.finish().unwrap();
    (out.len(), t0.elapsed().as_secs_f64() * 1e3)
}

/// Direct streaming JPEG row buffer over `&[u16]` (zero full-page `Vec<u8>` allocation!).
struct Rgb16JpegRows<'a> {
    rgb16: &'a [u16],
    width: u16,
    height: u16,
    gray: bool,
}

impl jpeg_encoder::ImageBuffer for Rgb16JpegRows<'_> {
    fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
        if self.gray { jpeg_encoder::JpegColorType::Luma } else { jpeg_encoder::JpegColorType::Ycbcr }
    }
    fn width(&self) -> u16 { self.width }
    fn height(&self) -> u16 { self.height }
    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let w = self.width as usize;
        let row = &self.rgb16[y as usize * w * 3..(y as usize + 1) * w * 3];
        if self.gray {
            let y_buf = &mut buffers[0];
            for p in row.chunks_exact(3) {
                y_buf.push(((p[0] as u32 + 128) / 257) as u8);
            }
        } else {
            let [y_buf, cb_buf, cr_buf, _] = buffers;
            for p in row.chunks_exact(3) {
                let r = ((p[0] as u32 + 128) / 257) as u8;
                let g = ((p[1] as u32 + 128) / 257) as u8;
                let b = ((p[2] as u32 + 128) / 257) as u8;
                let (yv, cb, cr) = jpeg_encoder::rgb_to_ycbcr(r, g, b);
                y_buf.push(yv);
                cb_buf.push(cb);
                cr_buf.push(cr);
            }
        }
    }
}

fn main() {
    let dir = std::env::temp_dir().join(format!("shinscan-stage5-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fixtures = make_fixtures();

    println!("== Trial A: Current Baseline Codec Timing (PNG8, PNG16, TIFF16, PDF Flate) ==");
    for f in &fixtures {
        let p_png8 = dir.join(format!("{}-base.png", f.name));
        let t0 = Instant::now();
        save_png8_dpi(&p_png8, f.width, f.height, &f.rgb16, Some(f.dpi.0)).unwrap();
        let png8_ms = t0.elapsed().as_secs_f64() * 1e3;
        let png8_b = std::fs::metadata(&p_png8).unwrap().len();

        let p_png16 = dir.join(format!("{}-base16.png", f.name));
        let t0 = Instant::now();
        save_png16_dpi(&p_png16, f.width, f.height, &f.rgb16, Some(f.dpi.0)).unwrap();
        let png16_ms = t0.elapsed().as_secs_f64() * 1e3;
        let png16_b = std::fs::metadata(&p_png16).unwrap().len();

        let p_tif = dir.join(format!("{}-base16.tif", f.name));
        let t0 = Instant::now();
        save_tiff_streamed(&p_tif, f.width, f.height, Some(f.dpi), true, f.gray, |sink| {
            sink(0, f.height as usize, &f.rgb16)
        })
        .unwrap();
        let tif_ms = t0.elapsed().as_secs_f64() * 1e3;
        let tif_b = std::fs::metadata(&p_tif).unwrap().len();

        let p_pdf = dir.join(format!("{}-base.pdf", f.name));
        let t0 = Instant::now();
        let mut pw = PdfStreamWriter::new(&p_pdf).unwrap();
        pw.write_page_rgb16(
            f.width,
            f.height,
            &f.rgb16,
            (f.width as f32 / f.dpi.0 * 25.4, f.height as f32 / f.dpi.1 * 25.4),
            None,
            Some(f.gray),
        )
        .unwrap();
        pw.finish(&[]).unwrap();
        let pdf_ms = t0.elapsed().as_secs_f64() * 1e3;
        let pdf_b = std::fs::metadata(&p_pdf).unwrap().len();

        println!(
            "  {:<18} PNG8={:8}B ({:6.1}ms) | PNG16={:9}B ({:6.1}ms) | TIFF16={:9}B ({:6.1}ms) | PDF={:8}B ({:6.1}ms)",
            f.name, png8_b, png8_ms, png16_b, png16_ms, tif_b, tif_ms, pdf_b, pdf_ms
        );
    }

    println!("\n== Trial B: PNG8 Filter Selection (Adaptive vs NoFilter vs Sub vs Strip-Sampled) ==");
    for f in &fixtures {
        let u8data = to_u8_rows(f);
        let (b_ad, t_ad) = write_png8_with_filter(&dir.join("f_ad.png"), f.width, f.height, f.gray, &u8data, png::Filter::Adaptive);
        let (b_no, t_no) = write_png8_with_filter(&dir.join("f_no.png"), f.width, f.height, f.gray, &u8data, png::Filter::NoFilter);
        let (b_su, t_su) = write_png8_with_filter(&dir.join("f_su.png"), f.width, f.height, f.gray, &u8data, png::Filter::Sub);
        let (chosen, t_samp) = sample_choose_png_filter(f.width, f.height, f.gray, &u8data);
        let (b_ch, t_ch) = write_png8_with_filter(&dir.join("f_ch.png"), f.width, f.height, f.gray, &u8data, chosen);
        println!(
            "  {:<18} Adapt={:8}B ({:5.1}ms) | None={:8}B ({:5.1}ms) | Sub={:8}B ({:5.1}ms) | Sampled({:?})={:8}B ({:5.1}ms + {:.1}ms samp, {:+.1}%)",
            f.name,
            b_ad,
            t_ad,
            b_no,
            t_no,
            b_su,
            t_su,
            chosen,
            b_ch,
            t_ch,
            t_samp,
            (b_ch as f64 - b_ad as f64) * 100.0 / b_ad as f64
        );
    }

    println!("\n== Trial C: TIFF Deflate Predictor 1 (None) vs Predictor 2 (Horizontal Differencing) ==");
    for f in &fixtures {
        let (b8_1, t8_1) = write_tiff_predictor_trial(&dir.join("t8_1.tif"), f, false, false);
        let (b8_2, t8_2) = write_tiff_predictor_trial(&dir.join("t8_2.tif"), f, false, true);
        let (b16_1, t16_1) = write_tiff_predictor_trial(&dir.join("t16_1.tif"), f, true, false);
        let (b16_2, t16_2) = write_tiff_predictor_trial(&dir.join("t16_2.tif"), f, true, true);
        println!(
            "  {:<18} TIFF8: P1={:8}B ({:5.1}ms) vs P2={:8}B ({:5.1}ms, {:+.1}%) | TIFF16: P1={:9}B ({:5.1}ms) vs P2={:9}B ({:5.1}ms, {:+.1}%)",
            f.name,
            b8_1,
            t8_1,
            b8_2,
            t8_2,
            (b8_2 as f64 - b8_1 as f64) * 100.0 / b8_1 as f64,
            b16_1,
            t16_1,
            b16_2,
            t16_2,
            (b16_2 as f64 - b16_1 as f64) * 100.0 / b16_1 as f64
        );
    }

    println!("\n== Trial D: PDF Flate Row Predictors (None vs Predictor 12 Up vs Predictor 15 Optimum) ==");
    for f in &fixtures {
        let u8data = to_u8_rows(f);
        let (b1, t1) = pdf_flate_predictor_size(f.width, f.height, f.gray, &u8data, 1);
        let (b12, t12) = pdf_flate_predictor_size(f.width, f.height, f.gray, &u8data, 12);
        let (b15, t15) = pdf_flate_predictor_size(f.width, f.height, f.gray, &u8data, 15);
        println!(
            "  {:<18} None={:8}B ({:5.1}ms) | Up(12)={:8}B ({:5.1}ms, {:+.1}%) | Opt(15)={:8}B ({:5.1}ms, {:+.1}%)",
            f.name,
            b1,
            t1,
            b12,
            t12,
            (b12 as f64 - b1 as f64) * 100.0 / b1 as f64,
            b15,
            t15,
            (b15 as f64 - b1 as f64) * 100.0 / b1 as f64
        );
    }

    println!("\n== Trial E: JPEG Direct Row Input + Optimized Huffman Tables (pixel-identical check) ==");
    for f in &fixtures {
        let p_old = dir.join("j_old.jpg");
        let p_new = dir.join("j_new.jpg");
        let t0 = Instant::now();
        save_jpeg_mode(&p_old, f.width, f.height, &f.rgb16, Some(f.dpi), JPEG_QUALITY, f.gray).unwrap();
        let t_old = t0.elapsed().as_secs_f64() * 1e3;
        let b_old = std::fs::metadata(&p_old).unwrap().len();

        let t0 = Instant::now();
        let mut enc = jpeg_encoder::Encoder::new_file(&p_new, JPEG_QUALITY).unwrap();
        enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
        enc.set_optimized_huffman_tables(true);
        enc.set_density(jpeg_encoder::Density::Inch { x: f.dpi.0.round() as u16, y: f.dpi.1.round() as u16 });
        let rows = Rgb16JpegRows { rgb16: &f.rgb16, width: f.width as u16, height: f.height as u16, gray: f.gray };
        enc.encode_image(rows).unwrap();
        let t_new = t0.elapsed().as_secs_f64() * 1e3;
        let b_new = std::fs::metadata(&p_new).unwrap().len();

        let dec_old = jpeg_decoder::Decoder::new(File::open(&p_old).unwrap()).decode().unwrap();
        let dec_new = jpeg_decoder::Decoder::new(File::open(&p_new).unwrap()).decode().unwrap();
        let max_diff = dec_old
            .iter()
            .zip(&dec_new)
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        println!(
            "  {:<18} Old={:8}B ({:5.1}ms) | Stream+OptHuff={:8}B ({:5.1}ms, {:+.1}%) | decoded max_diff={}",
            f.name,
            b_old,
            t_old,
            b_new,
            t_new,
            (b_new as f64 - b_old as f64) * 100.0 / b_old as f64,
            max_diff
        );
    }

    println!("\n== Trial F: Sparse Blend PDF Exact-White Outer Margin Omission ==");
    let sparse = fixtures.iter().find(|f| f.name == "sparse_odd_blend").unwrap();
    let p_full = dir.join("sparse_full.pdf");
    let p_trim = dir.join("sparse_trim.pdf");
    let phys = (sparse.width as f32 / sparse.dpi.0 * 25.4, sparse.height as f32 / sparse.dpi.1 * 25.4);
    let mut pw = PdfStreamWriter::new(&p_full).unwrap();
    pw.write_page_rgb16(sparse.width, sparse.height, &sparse.rgb16, phys, None, Some(true)).unwrap();
    pw.finish(&[]).unwrap();
    let b_full = std::fs::metadata(&p_full).unwrap().len();

    // Find exact non-white bounding box.
    let (mut x0, mut y0, mut x1, mut y1) = (sparse.width as usize, sparse.height as usize, 0usize, 0usize);
    for y in 0..sparse.height as usize {
        for x in 0..sparse.width as usize {
            let o = (y * sparse.width as usize + x) * 3;
            let r = (sparse.rgb16[o] as u32 + 128) / 257;
            let g = (sparse.rgb16[o + 1] as u32 + 128) / 257;
            let b = (sparse.rgb16[o + 2] as u32 + 128) / 257;
            if r != 255 || g != 255 || b != 255 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    let tw = (x1 - x0) as u32;
    let th = (y1 - y0) as u32;
    let mut cropped = Vec::with_capacity(tw as usize * th as usize * 3);
    for y in y0..y1 {
        let s = (y * sparse.width as usize + x0) * 3;
        cropped.extend_from_slice(&sparse.rgb16[s..s + tw as usize * 3]);
    }
    let item_mm = (tw as f32 / sparse.dpi.0 * 25.4, th as f32 / sparse.dpi.1 * 25.4);
    let offset_mm = (x0 as f32 / sparse.dpi.0 * 25.4, y0 as f32 / sparse.dpi.1 * 25.4);
    let mut pw = PdfStreamWriter::new(&p_trim).unwrap();
    pw.write_page_rgb16(tw, th, &cropped, item_mm, Some(PdfSheet { size_mm: phys, offset_mm }), Some(true)).unwrap();
    pw.finish(&[]).unwrap();
    let b_trim = std::fs::metadata(&p_trim).unwrap().len();
    println!(
        "  sparse_odd_blend   Full={b_full}B -> ExactWhiteTrim={b_trim}B ({:+.1}%, bounds={x0},{y0}..{x1},{y1})",
        (b_trim as f64 - b_full as f64) * 100.0 / b_full as f64
    );

    println!("\n== Trial G: 1-bit B&W PDF — Packed Flate vs CCITT Group 4 (fax crate + Ghostscript verification) ==");
    let bw_cases: Vec<(&str, u32, u32, Vec<u8>)> = vec![
        ("bw_text_300", 2480, 3508, {
            let stride = 2480usize.div_ceil(8);
            let mut buf = vec![0xFFu8; stride * 3508];
            for y in 220..3100usize {
                if (y % 36) < 16 {
                    for x in 200..2200usize {
                        if (x / 7 + y / 5) % 4 == 0 {
                            buf[y * stride + (x >> 3)] &= !(0x80u8 >> (x & 7));
                        }
                    }
                }
            }
            buf
        }),
        ("bw_odd_1241", 1241, 1753, {
            let stride = 1241usize.div_ceil(8);
            let mut buf = vec![0xFFu8; stride * 1753];
            for y in 100..1600usize {
                for x in 80..1160usize {
                    if ((x / 5) ^ (y / 7)) % 5 == 0 && (y % 24) < 12 {
                        buf[y * stride + (x >> 3)] &= !(0x80u8 >> (x & 7));
                    }
                }
            }
            buf
        }),
        ("bw_dense_dither", 1200, 1200, {
            let stride = 1200usize.div_ceil(8);
            let mut buf = vec![0xFFu8; stride * 1200];
            for y in 0..1200usize {
                for x in 0..1200usize {
                    if (x + y) % 2 == 0 {
                        buf[y * stride + (x >> 3)] &= !(0x80u8 >> (x & 7));
                    }
                }
            }
            buf
        }),
        ("bw_blank_white", 2480, 3508, vec![0xFFu8; 2480usize.div_ceil(8) * 3508]),
    ];
    for (name, w, h, packed) in &bw_cases {
        let p_flate = dir.join(format!("{name}_flate.pdf"));
        let phys = (*w as f32 / 300.0 * 25.4, *h as f32 / 300.0 * 25.4);
        let t0 = Instant::now();
        let mut pw = PdfStreamWriter::new(&p_flate).unwrap();
        pw.write_page_raw_samples(*w, *h, packed, PdfColorSpace::DeviceGray1, phys, None).unwrap();
        pw.finish(&[]).unwrap();
        let t_flate = t0.elapsed().as_secs_f64() * 1e3;
        let b_flate = std::fs::metadata(&p_flate).unwrap().len();

        let t0 = Instant::now();
        let g4_bytes = {
            use fax::encoder::Encoder as FaxEncoder;
            use fax::{Color, VecWriter};
            let writer = VecWriter::new();
            let mut enc = FaxEncoder::new(writer);
            let stride = (*w as usize).div_ceil(8);
            for y in 0..*h as usize {
                let row = &packed[y * stride..(y + 1) * stride];
                enc.encode_line(
                    (0..*w as usize).map(|x| {
                        let bit = (row[x >> 3] >> (7 - (x & 7))) & 1;
                        if bit == 1 { Color::White } else { Color::Black }
                    }),
                    *w as u16,
                )
                .unwrap();
            }
            enc.finish().unwrap().finish()
        };
        let t_g4 = t0.elapsed().as_secs_f64() * 1e3;
        // Write a standalone CCITT Group 4 PDF and verify Ghostscript renders it identically to Flate!
        let p_g4 = dir.join(format!("{name}_g4.pdf"));
        {
            let (iw, ih) = (phys.0 / 25.4 * 72.0, phys.1 / 25.4 * 72.0);
            let content = format!("q {iw:.3} 0 0 {ih:.3} 0 0 cm /Im0 Do Q\n");
            let mut pdf = Vec::new();
            let mut offs = [0usize; 5];
            pdf.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
            offs[0] = pdf.len();
            pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
            offs[1] = pdf.len();
            pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
            offs[2] = pdf.len();
            pdf.extend_from_slice(
                format!(
                    "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {iw:.3} {ih:.3}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n"
                )
                .as_bytes(),
            );
            offs[3] = pdf.len();
            pdf.extend_from_slice(
                format!(
                    "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} /BlackIs1 false >> /Length {} >>\nstream\n",
                    g4_bytes.len()
                )
                .as_bytes(),
            );
            pdf.extend_from_slice(&g4_bytes);
            pdf.extend_from_slice(b"\nendstream\nendobj\n");
            offs[4] = pdf.len();
            pdf.extend_from_slice(
                format!("5 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n", content.len()).as_bytes(),
            );
            let xref = pdf.len();
            pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
            for o in offs {
                pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
            }
            pdf.extend_from_slice(format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
            std::fs::write(&p_g4, &pdf).unwrap();
        }
        let b_g4 = std::fs::metadata(&p_g4).unwrap().len();
        // Verify with Ghostscript (independent PDF reader) that Flate and G4 render identically!
        let gs_flate = dir.join(format!("{name}_flate.pgm"));
        let gs_g4 = dir.join(format!("{name}_g4.pgm"));
        let s1 = std::process::Command::new("gs")
            .args(["-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=pgmraw", "-r72", "-o"])
            .arg(&gs_flate)
            .arg(&p_flate)
            .status();
        let s2 = std::process::Command::new("gs")
            .args(["-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=pgmraw", "-r72", "-o"])
            .arg(&gs_g4)
            .arg(&p_g4)
            .status();
        let gs_match = match (s1, s2) {
            (Ok(a), Ok(b)) if a.success() && b.success() => {
                std::fs::read(&gs_flate).unwrap() == std::fs::read(&gs_g4).unwrap()
            }
            _ => false,
        };
        println!(
            "  {:<18} Flate={:7}B ({:4.1}ms) | CCITT-G4={:7}B ({:4.1}ms, {:+.1}%) | gs_render_exact={}",
            name,
            b_flate,
            t_flate,
            b_g4,
            t_g4,
            (b_g4 as f64 - b_flate as f64) * 100.0 / b_flate as f64,
            gs_match
        );
    }

    println!("\n== Trial H (Conditional): Exact Palette PNG (<=256 unique colors) ==");
    for f in &fixtures {
        let u8data = to_u8_rows(f);
        let ch = if f.gray { 1 } else { 3 };
        let mut map = std::collections::HashMap::<[u8; 3], u8>::new();
        let mut pal = Vec::new();
        let mut eligible = true;
        for px in u8data.chunks_exact(ch) {
            let key = if f.gray { [px[0], px[0], px[0]] } else { [px[0], px[1], px[2]] };
            if !map.contains_key(&key) {
                if pal.len() >= 256 {
                    eligible = false;
                    break;
                }
                let idx = pal.len() as u8;
                pal.push(key);
                map.insert(key, idx);
            }
        }
        if !eligible {
            println!("  {:<18} >256 unique colors (not eligible)", f.name);
        } else {
            let (b_base, _) = write_png8_with_filter(&dir.join("pal_base.png"), f.width, f.height, f.gray, &u8data, png::Filter::Adaptive);
            let idx_data: Vec<u8> = u8data
                .chunks_exact(ch)
                .map(|px| {
                    let key = if f.gray { [px[0], px[0], px[0]] } else { [px[0], px[1], px[2]] };
                    map[&key]
                })
                .collect();
            let flat_pal: Vec<u8> = pal.iter().flat_map(|c| *c).collect();
            let p_pal = dir.join("pal_idx.png");
            let t0 = Instant::now();
            let file = BufWriter::new(File::create(&p_pal).unwrap());
            let mut enc = png::Encoder::new(file, f.width, f.height);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(&flat_pal);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&idx_data).unwrap();
            wr.finish().unwrap();
            let t_pal = t0.elapsed().as_secs_f64() * 1e3;
            let b_pal = std::fs::metadata(&p_pal).unwrap().len();
            println!(
                "  {:<18} colors={:3} Base={:7}B | Palette={:7}B ({:4.1}ms, {:+.1}%)",
                f.name,
                pal.len(),
                b_base,
                b_pal,
                t_pal,
                (b_pal as f64 - b_base as f64) * 100.0 / b_base as f64
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}
