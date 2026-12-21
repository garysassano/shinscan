//! Independent, synthetic acquisition and storage experiment. No live device access.
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;
const W: usize = 4961;
const H: usize = 7016;
const LINE: usize = W * 3;
const STRIDE: usize = (LINE + 3) & !3;

fn rgb_row(y: usize, out: &mut [u8]) {
    for (x, p) in out.chunks_exact_mut(3).enumerate() {
        let v = if y < 6 && x < 6 {
            [0, 127, 254]
        } else if y >= H - 6 && x >= W - 6 {
            [255, 80, 10]
        } else if y % 123 < 18 && (x + y / 123) % 40 < 18 && x > 200 && x < W - 200 {
            [25, 18, 12]
        } else if y % 359 == 0 {
            [244, 245, 246]
        } else {
            [255; 3]
        };
        p.copy_from_slice(&v);
    }
}
fn bmp(path: &Path) {
    let mut f = BufWriter::new(File::create_new(path).unwrap());
    let mut hdr = [0u8; 54];
    hdr[..2].copy_from_slice(b"BM");
    for (i, n) in [
        (2, 54 + STRIDE * H),
        (10, 54),
        (14, 40),
        (18, W),
        (22, H),
        (34, STRIDE * H),
        (38, 23622),
        (42, 23622),
    ] {
        hdr[i..i + 4].copy_from_slice(&(n as u32).to_le_bytes());
    }
    hdr[26] = 1;
    hdr[28] = 24;
    f.write_all(&hdr).unwrap();
    let mut row = vec![0; STRIDE];
    for y in (0..H).rev() {
        rgb_row(y, &mut row[..LINE]);
        for p in row[..LINE].chunks_exact_mut(3) {
            p.swap(0, 2);
        }
        f.write_all(&row).unwrap();
    }
    f.flush().unwrap();
}
fn verify(path: &Path) {
    let mut reader = png::Decoder::new(BufReader::new(File::open(path).unwrap()))
        .read_info()
        .unwrap();
    let info = reader.info();
    assert_eq!(
        (info.width, info.height, info.color_type, info.bit_depth),
        (
            W as u32,
            H as u32,
            png::ColorType::Rgb,
            png::BitDepth::Eight
        )
    );
    let dpi = info.pixel_dims.unwrap();
    assert_eq!(
        (dpi.xppu, dpi.yppu, dpi.unit),
        (23622, 23622, png::Unit::Meter)
    );
    let mut row = vec![0; LINE];
    for y in 0..H {
        rgb_row(y, &mut row);
        assert!(
            reader.next_row().unwrap().unwrap().data() == row.as_slice(),
            "row {y}"
        );
    }
    assert!(reader.next_row().unwrap().is_none());
}
fn encode(path: &Path, rows: impl IntoIterator<Item = io::Result<Vec<u8>>>) -> io::Result<()> {
    encode_to(BufWriter::new(File::create_new(path)?), rows)
}
fn encode_to(
    mut out: impl Write,
    rows: impl IntoIterator<Item = io::Result<Vec<u8>>>,
) -> io::Result<()> {
    let mut png = png::Encoder::new(&mut out, W as u32, H as u32);
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    png.set_pixel_dims(Some(png::PixelDimensions {
        xppu: 23622,
        yppu: 23622,
        unit: png::Unit::Meter,
    }));
    let mut output = png.write_header()?;
    let mut s = output.stream_writer()?;
    let mut n = 0;
    for b in rows {
        let b = b?;
        n += b.len();
        s.write_all(&b)?;
    }
    if n != LINE * H {
        return Err(io::Error::other("short page"));
    }
    s.finish()?;
    output.finish()?;
    out.flush()
}
fn stream(src: &Path, dest: &Path, cap: usize, stop: usize) -> io::Result<()> {
    let mut f = File::open(src)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(cap);
    let worker = std::thread::spawn(move || -> io::Result<()> {
        for y in (0..H).step_by(64) {
            if y >= stop {
                break;
            }
            let n = 64.min(H - y);
            f.seek(SeekFrom::Start((54 + (H - y - n) * STRIDE) as u64))?;
            let mut b = vec![0; n * STRIDE];
            f.read_exact(&mut b)?;
            let mut out = vec![0; n * LINE];
            for (src, dst) in b.chunks_exact(STRIDE).rev().zip(out.chunks_exact_mut(LINE)) {
                for (p, q) in src.chunks_exact(3).zip(dst.chunks_exact_mut(3)) {
                    q.copy_from_slice(&[p[2], p[1], p[0]]);
                }
            }
            if tx.send(Ok(out)).is_err() {
                break;
            }
        }
        Ok(())
    });
    let tmp = dest.with_extension("part");
    let written = if stop == usize::MAX {
        // A short sink exercises a failed write with the producer still running.
        let mut small = [0u8; 256];
        let _part = File::create_new(&tmp).unwrap();
        encode_to(&mut small[..], rx)
    } else {
        encode(&tmp, rx)
    };
    let produced = worker.join().unwrap();
    if let Err(e) = produced.and(written) {
        fs::remove_file(tmp)?;
        return Err(e);
    }
    fs::rename(tmp, dest)
}
fn acquire(root: &Path, mode: &str, count: usize) {
    let src = root.join("scan.bmp");
    bmp(&src);
    let t = Instant::now();
    let mut wide = Vec::new();
    let mut native = Vec::new();
    let mut first = 0;
    let path = |i: usize| root.join(format!("{i}.png"));
    for i in 0..count {
        match mode {
            "batch" => wide.push(shinscan_devices::decode(&fs::read(&src).unwrap()).unwrap()),
            "native" => {
                let mut buf = fs::read(&src).unwrap();
                for y in 0..H {
                    let pos = 54 + y * STRIDE;
                    for p in buf[pos..pos + LINE].chunks_exact_mut(3) {
                        p.swap(0, 2);
                    }
                }
                native.push(buf);
            }
            "one" => {
                let img = shinscan_devices::decode(&fs::read(&src).unwrap()).unwrap();
                let iter = img.data.chunks(4 * W * 64).map(|c| {
                    Ok(c.chunks_exact(4)
                        .flat_map(|p| [(p[0] / 257) as u8, (p[1] / 257) as u8, (p[2] / 257) as u8])
                        .collect())
                });
                encode(&path(i), iter).unwrap();
            }
            "q0" | "q2" | "q8" => stream(&src, &path(i), mode[1..].parse().unwrap(), H).unwrap(),
            "spool2" => {
                // Replay a forward-only transfer, retaining one seekable page on disk.
                let spool = root.join("incoming.bmp");
                let mut input = File::open(&src).unwrap();
                let mut output = File::create_new(&spool).unwrap();
                let mut buf = vec![0; 256 * 1024];
                loop {
                    let n = input.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    output.write_all(&buf[..n]).unwrap();
                }
                output.flush().unwrap();
                drop(output);
                stream(&spool, &path(i), 2, H).unwrap();
                fs::remove_file(spool).unwrap();
            }
            _ => panic!(),
        }
        if i == 0 && path(i).exists() {
            first = t.elapsed().as_millis();
        }
    }
    for (i, img) in wide.iter().enumerate() {
        let rgb: Vec<u16> = img
            .data
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        shinscan_image::save_png8_dpi(&path(i), W as u32, H as u32, &rgb, Some(600.)).unwrap();
        if i == 0 {
            first = t.elapsed().as_millis();
        }
    }
    for (i, buf) in native.iter().enumerate() {
        encode(
            &path(i),
            buf[54..]
                .chunks_exact(STRIDE)
                .rev()
                .map(|r| Ok(r[..LINE].to_vec())),
        )
        .unwrap();
        if i == 0 {
            first = t.elapsed().as_millis();
        }
    }
    let saved = t.elapsed().as_millis();
    drop((wide, native));
    for i in 0..count {
        verify(&path(i));
        fs::remove_file(path(i)).unwrap();
    }
    println!(
        "{mode},{count},{first},{saved},{}",
        t.elapsed().as_millis() - saved
    );
    fs::remove_file(src).unwrap();
}
fn failures(root: &Path) {
    let src = root.join("scan.bmp");
    let p = root.join("test.png");
    bmp(&src);
    for stop in [0, 64, H / 2, usize::MAX] {
        assert!(stream(&src, &p, 2, stop).is_err());
        assert!(!p.exists() && !p.with_extension("part").exists());
    }
    File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_len((STRIDE * H) as u64)
        .unwrap();
    assert!(stream(&src, &p, 2, H).is_err());
    assert!(!p.exists() && !p.with_extension("part").exists());
    fs::remove_file(src).unwrap();
    println!("early stop / short sink / truncation checks passed");
}

// Square fixtures isolate storage tradeoffs from paper geometry and DPI tags.
const N: usize = 2048;
fn fixture(kind: &str) -> (Vec<u8>, usize) {
    let bpp = match kind {
        "gray16" => 2,
        "gray" => 1,
        _ => 3,
    };
    let mut raw = Vec::with_capacity(N * N * bpp);
    let mut s = 37u32;
    let mut next = || {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        s >> 16
    };
    for y in 0..N {
        for x in 0..N {
            let ink = (180..1860).contains(&x)
                && y % 95 < 19
                && (x + y / 95) % 34 < 14
                && (256..1536).contains(&y);
            match kind {
                "gray16" => {
                    let v = if ink { 1931 } else { 12000 + x * 11 + y * 9 };
                    raw.extend(((v + next() as usize % 128) as u16).to_ne_bytes());
                }
                "gray" => raw.push(if ink { 30 } else { 250 + (next() % 5) as u8 }),
                "clean" => raw.extend(if ink { [31, 16, 2] } else { [255; 3] }),
                "noisy" => {
                    for _ in 0..3 {
                        raw.push(if ink {
                            19 + (next() % 4) as u8
                        } else {
                            250 + (next() % 5) as u8
                        });
                    }
                }
                "photo" => {
                    for c in 0..3 {
                        raw.push(
                            ((x * (c + 1) / 32
                                + y * (4 - c) / 48
                                + (x * y / 15000)
                                + next() as usize % 24)
                                % 256) as u8,
                        );
                    }
                }
                _ => panic!(),
            }
        }
    }
    (raw, bpp)
}
fn whole(kind: &str, raw: &[u8], bpp: usize) {
    use zune_core::{bit_depth::BitDepth, colorspace::ColorSpace, options::EncoderOptions};
    for fmt in ["png", "png-none", "jxl"] {
        let mut data = vec![];
        let now = Instant::now();
        if fmt == "jxl" {
            let config = EncoderOptions::new(
                N,
                N,
                if bpp == 3 {
                    ColorSpace::RGB
                } else {
                    ColorSpace::Luma
                },
                if bpp == 2 {
                    BitDepth::Sixteen
                } else {
                    BitDepth::Eight
                },
            );
            zune_jpegxl::JxlSimpleEncoder::new(raw, config)
                .encode(&mut data)
                .unwrap();
        } else {
            let mut enc = png::Encoder::new(&mut data, N as u32, N as u32);
            enc.set_depth(if bpp == 2 {
                png::BitDepth::Sixteen
            } else {
                png::BitDepth::Eight
            });
            enc.set_color(if bpp == 3 {
                png::ColorType::Rgb
            } else {
                png::ColorType::Grayscale
            });
            if fmt == "png-none" {
                enc.set_filter(png::Filter::NoFilter);
            }
            let mut p = enc.write_header().unwrap();
            if bpp == 2 {
                let mut network = raw.to_vec();
                for v in network.chunks_exact_mut(2) {
                    v.swap(0, 1);
                }
                p.write_image_data(&network).unwrap();
            } else {
                p.write_image_data(raw).unwrap();
            }
            p.finish().unwrap();
        }
        let write = now.elapsed().as_micros();
        let now = Instant::now();
        let mut out = vec![0; raw.len()];
        if fmt == "jxl" {
            let img = jxl_oxide::JxlImage::builder()
                .read(data.as_slice())
                .unwrap();
            let frame = img.render_frame(0).unwrap();
            let mut stream = frame.stream();
            if bpp == 2 {
                let mut v = vec![0u16; N * N];
                assert_eq!(stream.write_to_buffer(&mut v), N * N);
                for (p, q) in v.iter().zip(out.chunks_exact_mut(2)) {
                    q.copy_from_slice(&p.to_ne_bytes());
                }
            } else {
                assert_eq!(stream.write_to_buffer(&mut out), raw.len());
            }
        } else {
            let mut dec = png::Decoder::new(io::Cursor::new(&data))
                .read_info()
                .unwrap();
            dec.next_frame(&mut out).unwrap();
            if bpp == 2 {
                for v in out.chunks_exact_mut(2) {
                    v.swap(0, 1);
                }
            }
        }
        let read = now.elapsed().as_micros();
        assert!(out == raw, "{kind} {fmt} mismatch");
        println!(
            "whole,{kind},{fmt},{},{},{write},{read}",
            raw.len(),
            data.len()
        );
    }
}
// A reversible horizontal difference followed by a low/high byte shuffle for gray16.
fn transform(tile: &[u8], size: usize, bpp: usize, inverse: bool, delta: bool) -> Vec<u8> {
    let mut out = vec![0; tile.len()];
    if bpp == 2 {
        let n = tile.len() / 2;
        let mut prev = 0u16;
        for i in 0..n {
            if !delta || i % size == 0 {
                prev = 0
            }
            if inverse {
                let d = u16::from_le_bytes([tile[i], tile[n + i]]);
                prev = prev.wrapping_add(d);
                out[i * 2..i * 2 + 2].copy_from_slice(&prev.to_ne_bytes());
            } else {
                let v = u16::from_ne_bytes([tile[2 * i], tile[2 * i + 1]]);
                let [a, b] = v.wrapping_sub(prev).to_le_bytes();
                out[i] = a;
                out[n + i] = b;
                prev = v;
            }
        }
    } else {
        for (dst, src) in out
            .chunks_exact_mut(size * bpp)
            .zip(tile.chunks_exact(size * bpp))
        {
            dst[..bpp].copy_from_slice(&src[..bpp]);
            for i in bpp..src.len() {
                dst[i] = if inverse {
                    src[i].wrapping_add(dst[i - bpp])
                } else {
                    src[i].wrapping_sub(src[i - bpp])
                };
            }
        }
    }
    out
}
fn cache(root: &Path, kind: &str) {
    let (raw, bpp) = fixture(kind);
    whole(kind, &raw, bpp);
    for size in [128, 256, 512, 1024] {
        let n = N / size;
        let bytes = size * size * bpp;
        for codec in ["raw", "lz4", "z1", "z3", "delta-z1", "shuffle-z1"] {
            if codec == "shuffle-z1" && bpp != 2 {
                continue;
            }
            let path = root.join("tiles");
            let mut z = zstd_native::Compressor::new(if codec == "z3" { 3 } else { 1 });
            let mut dec = zstd_native::Decompressor::new();
            let mut index = vec![];
            let mut tile = Vec::with_capacity(bytes);
            let now = Instant::now();
            let mut f = BufWriter::with_capacity(256 * 1024, File::create_new(&path).unwrap());
            let mut offset = 0u64;
            for y in 0..n {
                for x in 0..n {
                    tile.clear();
                    for row in y * size..(y + 1) * size {
                        let i = (row * N + x * size) * bpp;
                        tile.extend_from_slice(&raw[i..i + size * bpp]);
                    }
                    let mut tag = 0u8;
                    let encoded = if tile.iter().all(|v| *v == 255) {
                        tag = 2;
                        vec![]
                    } else {
                        let b = match codec {
                            "raw" => vec![],
                            "lz4" => lz4_flex::block::compress(&tile),
                            "delta-z1" | "shuffle-z1" => z
                                .compress(&transform(&tile, size, bpp, false, codec == "delta-z1"))
                                .unwrap(),
                            _ => z.compress(&tile).unwrap(),
                        };
                        if b.is_empty() || b.len() >= bytes {
                            tile.clone()
                        } else {
                            tag = 1;
                            b
                        }
                    };
                    f.write_all(&encoded).unwrap();
                    index.push((offset, encoded.len(), tag));
                    offset += encoded.len() as u64;
                }
            }
            f.flush().unwrap();
            drop(f);
            let write = now.elapsed().as_micros();
            let mut file = File::open(&path).unwrap();
            let mut read_tile = |id: usize| {
                let (start, len, tag) = index[id];
                if tag == 2 {
                    return vec![255; bytes];
                }
                file.seek(SeekFrom::Start(start)).unwrap();
                let mut v = vec![0; len];
                file.read_exact(&mut v).unwrap();
                if tag == 0 {
                    return v;
                }
                match codec {
                    "lz4" => lz4_flex::block::decompress(&v, bytes).unwrap(),
                    "delta-z1" | "shuffle-z1" => transform(
                        &dec.decompress(&v).unwrap(),
                        size,
                        bpp,
                        true,
                        codec == "delta-z1",
                    ),
                    _ => dec.decompress(&v).unwrap(),
                }
            };
            let now = Instant::now();
            let mut back = vec![0; raw.len()];
            for y in 0..n {
                for x in 0..n {
                    let chunk = read_tile(y * n + x);
                    assert_eq!(chunk.len(), bytes);
                    for (i, row) in chunk.chunks_exact(size * bpp).enumerate() {
                        let k = ((y * size + i) * N + x * size) * bpp;
                        back[k..k + size * bpp].copy_from_slice(row);
                    }
                }
            }
            let read = now.elapsed().as_micros();
            assert!(back == raw, "{kind} {size} {codec} mismatch");
            // Decode all tiles touching each 256-square viewport, no retained decoded tiles.
            let mut times = [0u128; 64];
            for (i, time) in times.iter_mut().enumerate() {
                let (x, y) = ((67 + i * 853) % (N - 255), (37 + i * 991) % (N - 255));
                let t = Instant::now();
                for ty in y / size..=(y + 255) / size {
                    for tx in x / size..=(x + 255) / size {
                        std::hint::black_box(read_tile(ty * n + tx));
                    }
                }
                *time = t.elapsed().as_micros();
            }
            times.sort();
            println!(
                "tiles,{kind},{size},{codec},{},{write},{read},{},{}",
                offset + index.len() as u64 * 16,
                times[31],
                times[60]
            );

            // Pan across the page, then back. Measure retained decoded pixels separately from scratch.
            if size == 256 && codec == "z1" && kind == "noisy" {
                for cap in [0usize, 4, 8, 16, 64] {
                    let mut hot = std::collections::VecDeque::new();
                    let mut requests = 0;
                    let mut misses = 0;
                    let now = Instant::now();
                    for x in (0..=1792).step_by(32).chain((0..1792).step_by(32).rev()) {
                        let y = 983;
                        for ty in y / size..=(y + 255) / size {
                            for tx in x / size..=(x + 255) / size {
                                let id = ty * n + tx;
                                requests += 1;
                                if let Some(pos) = hot.iter().position(|(key, _)| *key == id) {
                                    let item = hot.remove(pos).unwrap();
                                    hot.push_back(item);
                                } else {
                                    misses += 1;
                                    if !hot.is_empty() && hot.len() == cap {
                                        hot.pop_front();
                                    }
                                    let pixels = read_tile(id);
                                    if cap != 0 {
                                        hot.push_back((id, pixels));
                                    }
                                }
                            }
                        }
                    }
                    println!(
                        "pan,{cap},{requests},{misses},{},{}",
                        hot.len() * bytes,
                        now.elapsed().as_micros()
                    );
                    std::hint::black_box(hot);
                }
            }
            drop(file);
            fs::remove_file(path).unwrap();
        }
    }
}

// Sample-space half-size reduction. Vertical stripes isolate the horizontal response.
fn quality() {
    use pic_scale::{ImageSize, ImageStore, ImageStoreMut, ResamplingFunction as F, Scaler};
    let (w, h) = (2048, 256);
    let (dw, dh) = (w / 2, h / 2);
    let mut input = vec![0u16; w * h];
    for (y, row) in input.chunks_exact_mut(w).enumerate() {
        for (x, p) in row.iter_mut().enumerate() {
            *p = match y / 64 {
                0 | 1 => (32768.
                    + 18000.
                        * (std::f64::consts::TAU * x as f64 * if y < 64 { 0.15 } else { 0.34 })
                            .sin())
                .round() as u16,
                2 => {
                    if x >= 1024 {
                        52000
                    } else {
                        12000
                    }
                }
                _ => {
                    if x == 1025 {
                        58000
                    } else {
                        60000
                    }
                }
            };
        }
    }
    let mut src = ImageStore::<u16, 1>::from_slice(&input, w, h).unwrap();
    src.bit_depth = 16;
    for filter in [
        None,
        Some(F::Bilinear),
        Some(F::BSpline),
        Some(F::MitchellNetravalli),
        Some(F::CatmullRom),
        Some(F::Lanczos2),
        Some(F::Lanczos3),
    ] {
        let mut dst = ImageStoreMut::<u16, 1>::alloc_with_depth(dw, dh, 16);
        let reference;
        let data = if let Some(f) = filter {
            let scaler = Scaler::new(f);
            let plan = scaler
                .plan_planar_resampling16(ImageSize::new(w, h), ImageSize::new(dw, dh), 16)
                .unwrap();
            plan.resample(&src, &mut dst).unwrap();
            dst.as_bytes()
        } else {
            reference = input
                .chunks_exact(2 * w)
                .flat_map(|rows| {
                    rows[..w]
                        .chunks_exact(2)
                        .zip(rows[w..].chunks_exact(2))
                        .map(|(a, b)| {
                            ((a[0] as u32 + a[1] as u32 + b[0] as u32 + b[1] as u32 + 2) / 4) as u16
                        })
                })
                .collect::<Vec<_>>();
            &reference[..]
        };
        // Check the cost in aliasing of clipping a sharp kernel to local input extrema.
        // The measured rows are constant vertically, so horizontal bounds suffice here.
        let label = filter.map_or("box".into(), |f| format!("{f:?}"));
        let mut variants = vec![(label, data.to_vec())];
        if matches!(filter, Some(F::Lanczos3)) {
            for pad in [0, 1] {
                let mut limited = data.to_vec();
                for y in [16, 48, 80, 112] {
                    for x in 1..dw - 1 {
                        let start = 2 * y * w + 2 * x;
                        let v = &input[start - pad..start + 2 + pad];
                        limited[y * dw + x] = data[y * dw + x]
                            .clamp(*v.iter().min().unwrap(), *v.iter().max().unwrap());
                    }
                }
                variants.push((format!("Lanczos3-clamp{}", 2 + 2 * pad), limited));
            }
        }
        for (name, data) in variants {
            let row = |y: usize| &data[y * dw + 12..y * dw + 1012];
            let gain = |y| {
                let v = row(y);
                let mean = v.iter().map(|&x| x as f64).sum::<f64>() / v.len() as f64;
                (2. * v.iter().map(|&x| (x as f64 - mean).powi(2)).sum::<f64>() / v.len() as f64)
                    .sqrt()
                    / 180.
            };
            let edge = row(80);
            let halo = (12000u16.saturating_sub(*edge.iter().min().unwrap()))
                .max(edge.iter().max().unwrap().saturating_sub(52000))
                as f64
                / 400.;
            let faint = (row(112)[0] - row(112).iter().min().unwrap()) as f64 / 20.;
            println!(
                "quality,{},{:.2},{:.2},{:.2},{:.2}",
                name,
                gain(16),
                gain(48),
                halo,
                faint
            );
        }
    }
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let root = std::env::temp_dir().join(format!("shinscan-storage-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    match args[1].as_str() {
        "quality" => quality(),
        "cache" => {
            for kind in ["clean", "noisy", "gray", "gray16", "photo"] {
                cache(&root, kind)
            }
        }
        "fail" => failures(&root),
        mode => acquire(&root, mode, args[2].parse().unwrap()),
    }
    fs::remove_dir(root).unwrap();
}
