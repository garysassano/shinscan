//! Offline checks against the public feeder test. Run with the companion manifest.
#[path = "../../../../shinscan/app/src/pdf.rs"]
#[allow(dead_code)]
mod pdf;

use shinscan_image as si;
use std::io::{Cursor, Read, Write};
use std::time::Instant;

fn flate(name: &str, data: &[u8]) {
    let now = Instant::now();
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(data).unwrap();
    let bytes = z.finish().unwrap();
    println!("{name},{},{}", bytes.len(), now.elapsed().as_millis());
    let mut decoded = Vec::new();
    flate2::read::ZlibDecoder::new(&bytes[..])
        .read_to_end(&mut decoded)
        .unwrap();
    assert!(decoded.as_slice() == data);
}

fn test_bw(w: u32, h: u32, gray: &[u8]) {
    use fax::Color::{Black, White};
    let width = u16::try_from(w).unwrap();
    let height = u16::try_from(h).unwrap();
    let mut packed = Vec::new();
    for row in gray.chunks_exact(w as usize) {
        for chunk in row.chunks(8) {
            packed.push(
                chunk
                    .iter()
                    .enumerate()
                    .fold(0u8, |a, (i, v)| a | (u8::from(*v >= 128) << (7 - i))),
            );
        }
    }
    flate("packed1-flate", &packed);
    let now = Instant::now();
    let mut enc = fax::encoder::Encoder::new(fax::VecWriter::new());
    for row in gray.chunks_exact(w as usize) {
        enc.encode_line(
            row.iter().map(|v| if *v < 128 { Black } else { White }),
            width,
        )
        .unwrap();
    }
    let bytes = enc.finish().unwrap().finish();
    println!("packed1-g4,{},{}", bytes.len(), now.elapsed().as_millis());
    let mut i = 0;
    fax::decoder::decode_g4(bytes.iter().copied(), width, Some(height), |line| {
        let mut count = 0;
        for pel in fax::decoder::pels(line, width) {
            assert_eq!(pel == White, gray[i] >= 128);
            i += 1;
            count += 1;
        }
        assert_eq!(count, w);
    })
    .unwrap();
    assert_eq!(i, gray.len());
}

fn test_png(w: u32, h: u32, raw: &[u8], bits: png::BitDepth) {
    for (name, filter) in [
        ("default", None),
        ("none", Some(png::Filter::NoFilter)),
        ("up", Some(png::Filter::Up)),
        ("min-entropy", Some(png::Filter::MinEntropy)),
    ] {
        let now = Instant::now();
        let mut bytes = Vec::new();
        let mut p = png::Encoder::new(&mut bytes, w, h);
        p.set_color(png::ColorType::Rgb);
        p.set_depth(bits);
        p.set_pixel_dims(Some(png::PixelDimensions {
            xppu: 11811,
            yppu: 11811,
            unit: png::Unit::Meter,
        }));
        if let Some(f) = filter {
            p.set_filter(f);
        }
        let mut writer = p.write_header().unwrap();
        writer.write_image_data(raw).unwrap();
        writer.finish().unwrap();
        println!(
            "png-{bits:?}-{name},{},{}",
            bytes.len(),
            now.elapsed().as_millis()
        );
        let mut rd = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        let mut out = vec![0; raw.len()];
        let info = rd.next_frame(&mut out).unwrap();
        assert_eq!((info.width, info.height, info.bit_depth), (w, h, bits));
        assert!(out.as_slice() == raw);
    }
}

fn test_rgb(w: u32, h: u32, raw: &[u8]) {
    use tiff::decoder::{Decoder, DecodingResult};
    use tiff::encoder::{
        Compression, DeflateLevel, Predictor, Rational, TiffEncoder, colortype::RGB16,
    };
    use tiff::tags::ResolutionUnit;
    test_png(w, h, raw, png::BitDepth::Eight);
    let mut s = 123u32;
    let rgb: Vec<u16> = raw
        .iter()
        .map(|v| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (*v as u16) * 256 + (s >> 24) as u16
        })
        .collect();
    for (name, compression, predictor) in [
        ("raw", Compression::Uncompressed, Predictor::None),
        (
            "deflate",
            Compression::Deflate(DeflateLevel::Balanced),
            Predictor::None,
        ),
        (
            "deflate-h",
            Compression::Deflate(DeflateLevel::Balanced),
            Predictor::Horizontal,
        ),
        ("lzw-h", Compression::Lzw, Predictor::Horizontal),
    ] {
        let now = Instant::now();
        let mut buf = Cursor::new(Vec::new());
        {
            let mut tiff = TiffEncoder::new(&mut buf)
                .unwrap()
                .with_compression(compression)
                .with_predictor(predictor);
            let mut t = tiff.new_image::<RGB16>(w, h).unwrap();
            t.resolution(ResolutionUnit::Inch, Rational { n: 30000, d: 100 });
            t.write_data(&rgb).unwrap();
        }
        println!(
            "tiff16-{name},{},{}",
            buf.get_ref().len(),
            now.elapsed().as_millis()
        );
        buf.set_position(0);
        let mut d = Decoder::new(buf).unwrap();
        assert_eq!(d.dimensions().unwrap(), (w, h));
        let DecodingResult::U16(values) = d.read_image().unwrap() else {
            panic!()
        };
        assert!(values == rgb);
    }
    let be: Vec<u8> = rgb.iter().flat_map(|v| v.to_be_bytes()).collect();
    test_png(w, h, &be, png::BitDepth::Sixteen);
}
fn test_page(i: usize, img: si::Image16, dpi: f32) {
    let (w, h) = img.size();
    println!("page={i} size={w}x{h} dpi={dpi}");
    let gray: Vec<u8> = img
        .data
        .chunks_exact(4)
        .map(|p| {
            assert!(p[0] == p[1] && p[1] == p[2]);
            (p[0] >> 8) as u8
        })
        .collect();
    flate("gray8-flate", &gray);
    let mut up = Vec::new();
    for (y, row) in gray.chunks_exact(w as usize).enumerate() {
        up.push(2);
        if y == 0 {
            up.extend_from_slice(row)
        } else {
            up.extend(
                row.iter()
                    .zip(&gray[(y - 1) * w as usize..])
                    .map(|(a, b)| a.wrapping_sub(*b)),
            );
        }
    }
    flate("gray8-up", &up);
    test_bw(w, h, &gray);
    #[cfg(feature = "jbig")]
    test_jbig(w, h, &gray);
    if i == 1 && std::env::var_os("SKIP_RGB").is_none() {
        let mut s = 42u32;
        let noisy: Vec<u8> = gray
            .iter()
            .flat_map(|v| [*v; 3])
            .map(|v| {
                if v != 255 {
                    return v;
                };
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                250 + ((s >> 16) % 5) as u8
            })
            .collect();
        test_rgb(w, h, &noisy);
        let mut reference = None;
        for opt in [false, true] {
            let now = Instant::now();
            let mut bytes = Vec::new();
            let mut enc = jpeg_encoder::Encoder::new(&mut bytes, 92);
            enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
            enc.set_optimized_huffman_tables(opt);
            enc.encode(
                &noisy,
                w.try_into().unwrap(),
                h.try_into().unwrap(),
                jpeg_encoder::ColorType::Rgb,
            )
            .unwrap();
            println!(
                "jpeg-q92-opt-{opt},{},{}",
                bytes.len(),
                now.elapsed().as_millis()
            );
            let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(&bytes));
            let pixels = decoder.decode().unwrap();
            if !opt {
                reference = Some(pixels)
            } else {
                assert!(reference.as_ref().unwrap() == &pixels);
            }
        }
    }
}
fn original(img: &si::Image16, streamed: bool) {
    let (w, h) = img.size();
    let scratch = std::env::temp_dir().join(format!("shinscan-probe-{}", std::process::id()));
    std::fs::create_dir(&scratch).unwrap();
    let path = scratch.join("original.png");
    if streamed {
        let mut p = png::Encoder::new(
            std::io::BufWriter::new(std::fs::File::create_new(&path).unwrap()),
            w,
            h,
        );
        p.set_color(png::ColorType::Rgb);
        p.set_depth(png::BitDepth::Eight);
        p.set_pixel_dims(Some(png::PixelDimensions {
            xppu: 23622,
            yppu: 23622,
            unit: png::Unit::Meter,
        }));
        let mut output = p.write_header().unwrap();
        let mut stream = output.stream_writer().unwrap();
        let mut row = Vec::with_capacity(w as usize * 3);
        for src in img.data.chunks_exact(w as usize * 4) {
            row.clear();
            row.extend(
                src.chunks_exact(4)
                    .flat_map(|p| p[..3].iter().map(|v| (v / 257) as u8)),
            );
            stream.write_all(&row).unwrap();
        }
        stream.finish().unwrap();
        output.finish().unwrap();
    } else {
        let rgb: Vec<u16> = img
            .data
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        assert!(rgb.iter().all(|v| v % 257 == 0));
        si::save_png8_dpi(&path, w, h, &rgb, Some(600.)).unwrap();
    }
    let size = path.metadata().unwrap().len();
    let mut rd = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()))
        .read_info()
        .unwrap();
    assert_eq!(rd.info().pixel_dims.unwrap().xppu, 23622);
    for src in img.data.chunks_exact(w as usize * 4) {
        let row = rd.next_row().unwrap().unwrap();
        assert!(
            row.data()
                .iter()
                .map(|v| *v as u16 * 257)
                .eq(src.chunks_exact(4).flat_map(|p| p[..3].iter().copied()))
        );
    }
    assert!(rd.next_row().unwrap().is_none());
    drop(rd);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(scratch).unwrap();
    print!("{size},");
}

#[cfg(feature = "jbig")]
fn test_jbig(w: u32, h: u32, gray: &[u8]) {
    use jbig2enc_rust::{BilevelImage, DocumentEncoder, Preset};
    let mut encoder = DocumentEncoder::new(Preset::Lossless.config()).unwrap();
    let now = Instant::now();
    encoder
        .add_page(&BilevelImage::gray8(w, h, gray, 128).unwrap())
        .unwrap();
    let output = encoder.finish_pdf().unwrap();
    let global = output.global_segments.as_deref().unwrap_or_default();
    assert_eq!(output.page_streams.len(), 1);
    let page = &output.page_streams[0];
    println!(
        "packed1-jbig2,{},{}",
        global.len() + page.len(),
        now.elapsed().as_millis()
    );
    let settings = hayro_jbig2::DecodeSettings::default();
    let globals =
        (!global.is_empty()).then(|| hayro_jbig2::Globals::new(global, &settings).unwrap());
    let bitmap = hayro_jbig2::Page::new_embedded(page, globals.as_ref(), &settings)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!((bitmap.width(), bitmap.height()), (w, h));
    assert!(
        bitmap
            .data_u8()
            .unwrap()
            .into_iter()
            .eq(gray.iter().map(|v| if *v < 128 { 0 } else { 255 }))
    );
}
fn memory(mode: &str) {
    let (width, height) = (4961u32, 7016u32);
    let mut img = si::Image16 {
        width,
        height,
        srgb: true,
        data: vec![65535; width as usize * height as usize * 4],
    };
    for y in 0..height as usize {
        for x in 0..width as usize {
            if y % 100 < 12 && x % 44 < 19 {
                img.data[4 * (y * width as usize + x)..][..3].copy_from_slice(&[
                    15 * 257,
                    16 * 257,
                    17 * 257,
                ])
            }
        }
    }
    let mut f = si::Filters::default();
    let t = Instant::now();
    match mode {
        "base" => (),
        "save8" | "stream8" => original(&img, mode == "stream8"),
        "descreen" => f.descreen = true,
        "sharpen" => f.sharpen = 1,
        "grain" => f.grain = 1,
        "specks" => {
            si::remove_specks_at(&mut img, 600., si::Strength::Normal);
        }
        "clean" => {
            si::clean_document(&mut img);
        }
        _ => panic!("unknown test"),
    }
    si::apply_filters(&mut img, f, 600.);
    std::hint::black_box(&img);
    println!("{mode},{}", t.elapsed().as_millis());
}
#[cfg(feature = "resize")]
fn resize(mode: &str) {
    use fast_image_resize as fir;
    use pic_scale::{ImageSize, ImageStore, ImageStoreMut, ResamplingFunction, Scaler};
    let (w, h) = (4960usize + usize::from(mode.ends_with("-odd")), 7016usize);
    let (dw, dh) = (w / 2, h / 2);
    let sample = |i: usize| -> u16 {
        if i / w % 100 < 12 && i % w % 44 < 19 {
            4000
        } else {
            63000
        }
    };
    fn measure_impl(mode: &str, mut run: impl FnMut()) {
        run();
        let mut times = [0u128; 5];
        for time in &mut times {
            let start = Instant::now();
            run();
            *time = start.elapsed().as_micros();
        }
        times.sort();
        println!("{mode},{}", times[2]);
    }
    match mode {
        "pic" | "pic-odd" => {
            let input: Vec<u16> = (0..w * h).map(sample).collect();
            let mut src = ImageStore::<u16, 1>::from_slice(&input, w, h).unwrap();
            src.bit_depth = 16;
            let mut dst = ImageStoreMut::<u16, 1>::alloc_with_depth(dw, dh, 16);
            let scaler = Scaler::new(ResamplingFunction::Lanczos3);
            let plan = scaler
                .plan_planar_resampling16(ImageSize::new(w, h), ImageSize::new(dw, dh), 16)
                .unwrap();
            measure_impl(mode, || {
                plan.resample(&src, &mut dst).unwrap();
                std::hint::black_box(dst.as_bytes());
            });
            assert!((dst.as_bytes()[220 * dw + 200]).abs_diff(63000) < 20);
        }
        "fir" | "fir-odd" => {
            use fir::pixels::U16;
            let input: Vec<U16> = (0..w * h).map(|i| U16::new(sample(i))).collect();
            let src = fir::images::TypedImageRef::new(w as u32, h as u32, &input).unwrap();
            let mut dst = fir::images::TypedImage::<U16>::new(dw as u32, dh as u32);
            let mut scaler = fir::Resizer::new();
            let opts = fir::ResizeOptions::new()
                .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Lanczos3));
            measure_impl(mode, || {
                scaler.resize_typed(&src, &mut dst, &opts).unwrap();
                std::hint::black_box(dst.pixels());
            });
            assert!(dst.pixels()[220 * dw + 200].0.abs_diff(63000) < 20);
        }
        "box2" => {
            let input: Vec<u16> = (0..w * h).map(sample).collect();
            let mut dst = vec![0u16; dw * dh];
            measure_impl(mode, || {
                for (rows, out) in input.chunks_exact(2 * w).zip(dst.chunks_exact_mut(dw)) {
                    let (a, b) = rows.split_at(w);
                    for ((aa, bb), dest) in a.chunks_exact(2).zip(b.chunks_exact(2)).zip(out) {
                        *dest = ((aa[0] as u32 + aa[1] as u32 + bb[0] as u32 + bb[1] as u32 + 2)
                            / 4) as u16;
                    }
                }
                std::hint::black_box(&dst);
            });
            assert_eq!(dst[220 * dw + 200], 63000);
        }
        _ => unreachable!(),
    }
}
fn main() {
    #[cfg(feature = "resize")]
    if let Some(arg) = std::env::args().nth(1) {
        if matches!(arg.as_str(), "pic" | "fir" | "box2" | "pic-odd" | "fir-odd") {
            return resize(&arg);
        }
    }
    if let Some(arg) = std::env::args().nth(1) {
        return memory(&arg);
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../docs/print/shinscan-feeder-test.pdf");
    println!("codec,bytes,encode_ms");
    pdf::render_pages(
        std::fs::read(path).unwrap(),
        |_| {},
        |i, _, result| {
            let (img, dpi) = result.unwrap();
            if matches!(i, 0 | 2 | 5) {
                test_page(i + 1, img, dpi);
            }
        },
    )
    .unwrap();
}
