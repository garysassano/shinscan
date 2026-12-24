use shinscan_image as si;

fn check(name: &str, src: &str) {
    let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
}

#[test]
fn shaders_validate() {
    check("view", &si::view_wgsl());
    check("hist", &si::hist_wgsl());
    check("hist_draw", &si::hist_draw_wgsl());
}

#[test]
fn params_is_1184_bytes() {
    // 9 vec4s (144) + the 16-point tone curve (256) + channel-curve counts (16) + three 16-point
    // channel curves (768), matching `Params` in common.wgsl.
    assert_eq!(std::mem::size_of::<si::Params>(), 1184);
}

/// A channel's own curve changes that channel only, and comes before the RGB curve.
#[test]
fn channel_curves_apply_to_their_channel_before_the_rgb_curve() {
    let lift = si::Curve::new(&[[0.0, 0.0], [0.5, 0.75], [1.0, 1.0]]);
    let mut t = si::Tone { invert: false, srgb_input: true, ..si::Tone::default() };
    t.channel_curves[0] = lift;
    let out = si::develop_px([0.5, 0.5, 0.5], &t);
    assert!((out[0] - 0.75).abs() < 1e-5 && (out[1] - 0.5).abs() < 1e-5 && (out[2] - 0.5).abs() < 1e-5, "{out:?}");
    // Then the RGB curve: red goes through both.
    t.curve = lift;
    let out = si::develop_px([0.5, 0.5, 0.5], &t);
    assert!((out[0] - lift.eval(0.75)).abs() < 1e-5 && (out[1] - 0.75).abs() < 1e-5, "{out:?}");
    // The GPU gets each channel's points in its own block.
    let p = si::Params::new([0.0; 4], (1.0, 1.0), (1, 1), si::View::default(), true, &t);
    assert_eq!(p.curve_n, [3.0, 0.0, 0.0, 0.0]);
    assert_eq!(p.curve_rgb[1][..2], [0.5, 0.75]);
    assert_eq!(p.curve_rgb[si::CURVE_MAX], [0.0; 4]);
}

/// The tone curve applies last, to every channel, the same way the shader does.
#[test]
fn the_tone_curve_applies_last() {
    let curve = si::Curve::new(&[[0.0, 0.0], [0.5, 0.75], [1.0, 1.0]]);
    let t = si::Tone { invert: false, srgb_input: true, curve, ..si::Tone::default() };
    let out = si::develop_px([0.5, 0.25, 1.0], &t);
    assert!((out[0] - 0.75).abs() < 1e-5, "{out:?}");
    assert!((out[1] - curve.eval(0.25)).abs() < 1e-6 && out[1] > 0.25);
    assert_eq!(out[2], 1.0);
}

#[test]
fn negative_develops_to_grey_ramp() {
    let img = si::synthetic_negative(400, 280);
    let rgb = si::develop_rgb16(&img, &si::Tone::default());
    let i = (245 * 400 + 200) * 3;
    let (r, g, b) = (rgb[i] as i32, rgb[i + 1] as i32, rgb[i + 2] as i32);
    assert!((r - g).abs() < 3000 && (g - b).abs() < 3000, "grey stays grey: {r} {g} {b}");
    let bins = si::histogram(&img, &si::Tone::default());
    assert_eq!(bins[..256].iter().sum::<u32>(), 100 * 70);
}

#[test]
fn print_develops_without_inversion() {
    let img = si::synthetic_print(400, 280);
    let tone = si::Tone { invert: false, ..si::Tone::default() };
    let rgb = si::develop_rgb16(&img, &tone);
    // Bottom-left of the grey ramp is black, bottom-right is white.
    let px = |x: usize| rgb[(245 * 400 + x) * 3] as i32;
    assert!(px(30) < px(370), "ramp rises: {} {}", px(30), px(370));
}

#[test]
fn samples_and_files_round_trip() {
    let gray8 = [0u8, 128, 255, 64];
    let img = si::Image16::from_samples(2, 2, 1, si::Samples::U8(&gray8)).unwrap();
    assert_eq!(&img.data[4..8], &[128 * 257, 128 * 257, 128 * 257, 65535]);
    let dir = std::env::temp_dir().join(format!("shinscan-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rgb: Vec<u16> = img.data.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let tif = dir.join("t.tif");
    si::save_tiff16(&tif, 2, 2, &rgb).unwrap();
    let back = si::load_tiff(&tif).unwrap();
    assert_eq!(back.data, img.data);
    si::save_png8(&dir.join("t.png"), 2, 2, &rgb).unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lossless_gray_and_color_can_share_a_document() {
    let dir = std::env::temp_dir().join(format!("shinscan-gray-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let gray = [0, 0, 0, 128, 128, 128, 255, 255, 255].map(|n| n * 257u16);
    let mut stamp = gray;
    stamp[4] += 257;
    let png = dir.join("gray.png");
    si::save_png8_dpi(&png, 3, 1, &gray, Some(300.0)).unwrap();
    let mut decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(png).unwrap())).read_info().unwrap();
    assert_eq!(decoder.info().color_type, png::ColorType::Grayscale);
    let mut values = [0; 3];
    decoder.next_frame(&mut values).unwrap();
    assert_eq!(values, [0, 128, 255]);
    drop(decoder);
    let pdf = dir.join("mixed.pdf");
    let pages = [&gray, &stamp].map(|rgb16| si::PdfPage { width: 3, height: 1, dpi: 300.0, rgb16, sheet: None });
    si::save_pdf_pages(&pdf, &pages).unwrap();
    let data = std::fs::read(&pdf).unwrap();
    let objects = String::from_utf8_lossy(&data);
    assert_eq!(objects.matches("/ColorSpace /DeviceGray").count(), 1);
    assert_eq!(objects.matches("/ColorSpace /DeviceRGB").count(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn pdf_embed_sheet_preserves_item_pixel_bounds_inside_a4_mediabox() {
    let dir = std::env::temp_dir().join(format!("shinscan-embed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("receipt-on-a4.pdf");
    let rgb = vec![32_000u16; 60 * 120 * 3];
    let item_mm = (60.0 / 72.0 * 25.4, 120.0 / 72.0 * 25.4);
    let sheet_mm = si::resolve_sheet_mm((210.0, 297.0), si::SheetOrientation::Portrait, item_mm);
    let offset_mm = si::sheet_offset_mm(sheet_mm, item_mm, si::SheetAlign::Center);
    let page = si::PdfPage {
        width: 60,
        height: 120,
        rgb16: &rgb,
        dpi: 72.0,
        sheet: Some(si::PdfSheet { size_mm: sheet_mm, offset_mm }),
    };
    si::save_pdf_pages(&pdf, &[page]).unwrap();
    let text = String::from_utf8_lossy(&std::fs::read(&pdf).unwrap()).into_owned();
    assert!(text.contains("/MediaBox [0 0 595.276 841.890]"), "expected A4 MediaBox: {text}");
    assert!(text.contains("/Width 60 /Height 120"), "embedded image must preserve receipt pixel size: {text}");
    assert!(text.contains("q 60.000 0 0 120.000 "), "CTM must place image at physical size: {text}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn exports_record_their_resolution_and_jpeg_stays_close() {
    let dir = std::env::temp_dir().join(format!("shinscan-dpi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // A 64 × 48 page: paper with a dark bar and a red stamp, as display-encoded RGB16.
    let (w, h) = (64u32, 48u32);
    let rgb: Vec<u16> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let px: [u8; 3] = if (10..14).contains(&y) { [20, 20, 20] } else if (40..56).contains(&x) && (25..40).contains(&y) { [200, 30, 40] } else { [250, 250, 248] };
            px.map(|v| v as u16 * 257)
        })
        .collect();
    let (tif, png, jpg) = (dir.join("p.tif"), dir.join("p.png"), dir.join("p.jpg"));
    si::save_tiff16_dpi(&tif, w, h, &rgb, Some(300.0)).unwrap();
    si::save_png8_dpi(&png, w, h, &rgb, Some(300.0)).unwrap();
    si::save_jpeg(&jpg, w, h, &rgb, Some(300.0), si::JPEG_QUALITY).unwrap();

    // TIFF: XResolution 300/1 per inch, pixels unchanged.
    let mut dec = tiff::decoder::Decoder::new(std::fs::File::open(&tif).unwrap()).unwrap();
    let xres = match dec.get_tag(tiff::tags::Tag::XResolution).unwrap() {
        tiff::decoder::ifd::Value::Rational(n, d) => n as f32 / d as f32,
        other => panic!("XResolution {other:?}"),
    };
    assert!((xres - 300.0).abs() < 0.01, "TIFF {xres} dpi");
    assert_eq!(si::load_tiff(&tif).unwrap().data.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect::<Vec<_>>(), rgb);
    // PNG: pHYs 11811 px/m (300 dpi).
    let info = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&png).unwrap())).read_info().unwrap().info().pixel_dims.unwrap();
    assert_eq!((info.xppu, info.unit), (11811, png::Unit::Meter));
    // JPEG: JFIF density 300 per inch; 4:4:4 keeps the stamp red and the bar dark.
    let mut d = jpeg_decoder::Decoder::new(std::fs::File::open(&jpg).unwrap());
    let px = d.decode().unwrap();
    let bytes = std::fs::read(&jpg).unwrap();
    let jfif = bytes.windows(5).position(|b| b == b"JFIF\0").unwrap();
    assert_eq!((bytes[jfif + 7], u16::from_be_bytes([bytes[jfif + 8], bytes[jfif + 9]])), (1, 300), "JFIF units and x density");
    let at = |x: u32, y: u32| { let i = ((y * w + x) * 3) as usize; [px[i], px[i + 1], px[i + 2]] };
    let close = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(p, q)| (*p as i32 - q as i32).abs() <= 6);
    assert!(close(at(5, 12), [20, 20, 20]), "bar {:?}", at(5, 12));
    assert!(close(at(48, 32), [200, 30, 40]), "stamp {:?}", at(48, 32));
    assert!(close(at(5, 40), [250, 250, 248]), "paper {:?}", at(5, 40));
    assert!(si::save_jpeg(&dir.join("big.jpg"), 70_000, 1, &[], None, 90).unwrap_err().contains("too large"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn srgb_scans_are_shown_as_delivered() {
    // A scanner's sRGB grey 128 must stay 128: no second gamma.
    let img = si::Image16::from_samples(1, 1, 3, si::Samples::U8(&[128, 64, 200])).unwrap();
    assert!(img.srgb);
    let out = si::develop_rgb16(&img, &si::Tone { invert: false, ..si::Tone::default() });
    assert_eq!(out.iter().map(|&v| (v as f32 / 257.0).round() as u8).collect::<Vec<_>>(), [128, 64, 200]);
}

/// A yellowed page (paper 235/225/200) with grey-brown ink (60/55/50) and a tinted grey patch.
fn yellowed_page() -> si::Image16 {
    let (w, h) = (60u32, 60u32);
    let mut px = Vec::new();
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(match (x, y) {
                (_, 0..10) => &[60u8, 55, 50],
                (0..20, 20..40) => &[150, 140, 120],
                _ => &[235, 225, 200],
            });
        }
    }
    si::Image16::from_samples(w, h, 3, si::Samples::U8(&px)).unwrap()
}

fn developed_at(img: &si::Image16, t: &si::Tone, x: u32, y: u32) -> [u8; 3] {
    let i = (y * img.width + x) as usize * 4;
    let raw = [0, 1, 2].map(|c| img.data[i + c] as f32 / 65535.0);
    si::develop_px(raw, &si::Tone { srgb_input: true, ..*t }).map(|v| (v * 255.0).round() as u8)
}

#[test]
fn samplers_work_like_photoshops_eyedroppers() {
    let img = yellowed_page();
    let mut t = si::Tone { invert: false, ..si::Tone::default() };
    { let c = si::sampler::pick(&img, &t, 40, 50, 2); si::sampler::set_white(&mut t.levels, c); }
    assert_eq!(developed_at(&img, &t, 40, 50), [255, 255, 255], "white sampler on paper: pure white, tint gone");
    { let c = si::sampler::pick(&img, &t, 30, 5, 2); si::sampler::set_black(&mut t.levels, c); }
    assert_eq!(developed_at(&img, &t, 30, 5), [0, 0, 0], "black sampler on ink: pure black");
    assert_eq!(developed_at(&img, &t, 40, 50), [255, 255, 255], "paper stays white");
    let before = developed_at(&img, &t, 10, 30);
    assert!(before[0] as i32 - before[2] as i32 > 8, "the grey patch is still tinted: {before:?}");
    { let c = si::sampler::pick(&img, &t, 10, 30, 2); si::sampler::set_grey(&mut t.levels, c); }
    let after = developed_at(&img, &t, 10, 30);
    assert!(after.iter().max().unwrap() - after.iter().min().unwrap() <= 2, "grey sampler: neutral {after:?}");
    let lum = |c: [u8; 3]| 0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32;
    assert!((lum(after) - lum(before)).abs() < 3.0, "same brightness");
    // The image itself never changes: the samplers only edit the recipe.
    assert_eq!(img.data, yellowed_page().data);
}

#[test]
fn auto_levels_whiten_paper_and_blacken_ink() {
    let img = yellowed_page();
    let mut t = si::Tone { invert: false, ..si::Tone::default() };
    t.levels = si::auto_levels(&img, &t).unwrap();
    let paper = developed_at(&img, &t, 40, 50);
    let ink = developed_at(&img, &t, 30, 5);
    assert!(paper.iter().all(|&v| v == 255), "paper {paper:?}");
    assert!(ink.iter().all(|&v| v <= 12), "ink {ink:?}");
    // GPU and CPU agree on the layout of the new uniforms.
    let p = si::Params::new([0.0; 4], (1.0, 1.0), (1, 1), si::View::default(), true, &t);
    assert_eq!(p.lv_white[..3], t.levels.white[..]);
}

#[test]
fn a_receipt_is_placed_at_actual_size_in_the_middle_of_a4() {
    // 200 dpi scan of the glass (white lid) with a 58 mm wide receipt's printing near the top-left.
    let dpi = 200.0;
    let mm = |v: f32| (v / 25.4 * dpi) as u32;
    let (w, h) = (mm(216.0), mm(297.0));
    let mut px = vec![250u8; (w * h * 3) as usize];
    let lines: Vec<(u32, u32, u32, u32)> = (0..20).map(|i| (mm(12.0), mm(15.0 + i as f32 * 5.0), mm(12.0 + 50.0 - (i % 3) as f32 * 8.0), mm(17.0 + i as f32 * 5.0))).collect();
    for &(x0, y0, x1, y1) in &lines {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 3) as usize;
                px[i..i + 3].copy_from_slice(&[20, 20, 20]);
            }
        }
    }
    let mut img = si::Image16::from_samples(w, h, 3, si::Samples::U8(&px)).unwrap();
    let before = img.clone();
    // Exact rectangle of the dark pixels.
    let ink_box = |im: &si::Image16| {
        let mut b = [usize::MAX, usize::MAX, 0, 0];
        for (i, p) in im.data.chunks_exact(4).enumerate() {
            if p[0] < 30000 {
                let (x, y) = (i % im.width as usize, i / im.width as usize);
                b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
            }
        }
        b
    };
    let [bx0, by0, bx1, by1] = ink_box(&img);
    let placed = si::place_on_paper(&mut img, dpi, (210.0, 297.0), None);
    let si::Placement::Placed { item_mm } = placed else { panic!("{placed:?}") };
    assert!((item_mm.0 - 56.0).abs() < 2.0 && (item_mm.1 - 103.0).abs() < 2.0, "{item_mm:?}");
    assert_eq!((img.width, img.height), ((210.0 / 25.4 * dpi as f32).round() as u32, (297.0 / 25.4 * dpi as f32).round() as u32));
    // Centred: equal margins left/right and top/bottom (to a pixel), and the printing copied
    // pixel for pixel (no resampling).
    let [cx0, cy0, cx1, cy1] = ink_box(&img);
    let (lm, rm) = (cx0 as i64, img.width as i64 - cx1 as i64);
    let (tm, bm) = (cy0 as i64, img.height as i64 - cy1 as i64);
    assert!((lm - rm).abs() <= 2 * (dpi / 25.4) as i64 && (tm - bm).abs() <= 2 * (dpi / 25.4) as i64, "margins {lm} {rm} {tm} {bm}");
    let (dx, dy) = (cx0 as i64 - bx0 as i64, cy0 as i64 - by0 as i64);
    for y in by0..by1 {
        for x in bx0..bx1 {
            let a = &before.data[(y * before.width as usize + x) * 4..][..3];
            let b = &img.data[((y as i64 + dy) as usize * img.width as usize + (x as i64 + dx) as usize) * 4..][..3];
            assert_eq!(a, b);
        }
    }
    // As a PDF, the page is A4 in points.
    let dir = std::env::temp_dir().join(format!("shinscan-pdf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rgb = si::develop_rgb16(&img, &si::Tone { invert: false, ..si::Tone::default() });
    si::save_pdf(&dir.join("r.pdf"), img.width, img.height, &rgb, dpi).unwrap();
    let pdf = String::from_utf8_lossy(&std::fs::read(dir.join("r.pdf")).unwrap()).into_owned();
    let mb: Vec<f32> = pdf.split("/MediaBox [").nth(1).unwrap().split(']').next().unwrap().split_whitespace().map(|v| v.parse().unwrap()).collect();
    assert!((mb[2] - 595.3).abs() < 1.0 && (mb[3] - 841.9).abs() < 1.0, "{mb:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// An A4 letter scanned on a glass wider than A4 (216 × 297 mm, like the HP's): Place on A4
/// gives exactly an A4 page, at the same scale, losing no printed pixel, whether the printing
/// stops short of 210 mm or runs a little beyond it.
#[test]
fn a_full_page_on_a_bigger_glass_becomes_a4_without_scaling_or_loss() {
    let dpi = 200.0;
    let mm = |v: f32| (v / 25.4 * dpi) as u32;
    for right_mm in [195.0, 213.0] {
        let (w, h) = (mm(216.0), mm(296.9));
        let mut px = vec![250u8; (w * h * 3) as usize];
        for i in 0..40 {
            let (y0, y1) = (mm(20.0 + i as f32 * 6.0), mm(22.0 + i as f32 * 6.0));
            for y in y0..y1 {
                for x in mm(15.0)..mm(right_mm) {
                    let k = ((y * w + x) * 3) as usize;
                    px[k..k + 3].copy_from_slice(&[10, 10, 10]);
                }
            }
        }
        let mut img = si::Image16::from_samples(w, h, 3, si::Samples::U8(&px)).unwrap();
        let before = img.clone();
        let p = si::place_on_paper(&mut img, dpi, (210.0, 297.0), None);
        let si::Placement::Framed { offset_mm, .. } = p else { panic!("{p:?}") };
        assert_eq!((img.width, img.height), ((210.0f32 / 25.4 * dpi).round() as u32, (297.0f32 / 25.4 * dpi).round() as u32));
        // Same scale and every dark pixel kept: the output is the scan shifted by a whole offset.
        let ox = (offset_mm.0 / 25.4 * dpi).round() as usize;
        assert_eq!(ox == 0, right_mm < 210.0, "the window moves only when the printing needs it ({offset_mm:?})");
        let dark_before = before.data.chunks_exact(4).filter(|p| p[0] < 30000).count();
        let dark_after = img.data.chunks_exact(4).filter(|p| p[0] < 30000).count();
        assert_eq!(dark_before, dark_after, "no printed pixel lost");
        for y in (0..h as usize).step_by(7) {
            for x in (ox..w as usize).step_by(5).filter(|&x| x - ox < img.width as usize) {
                assert_eq!(before.data[(y * w as usize + x) * 4], img.data[(y * img.width as usize + x - ox) * 4]);
            }
        }
    }
}

#[test]
fn quarter_turns_are_lossless_and_reduce_averages() {
    use shinscan_image::{Image16, reduce, rotate_quarters};
    // 3 × 2: pixel value = index.
    let data: Vec<u16> = (0..6u16).flat_map(|i| [i, i, i, 65535]).collect();
    let img = Image16 { width: 3, height: 2, data, srgb: true };
    let r = rotate_quarters(&img, 1);
    assert_eq!((r.width, r.height), (2, 3));
    // Clockwise: the bottom-left pixel (3) goes to the top-left.
    let px = |i: &Image16, x: usize, y: usize| i.data[(y * i.width as usize + x) * 4];
    assert_eq!([px(&r, 0, 0), px(&r, 1, 0), px(&r, 0, 2), px(&r, 1, 2)], [3, 0, 5, 2]);
    let back = rotate_quarters(&rotate_quarters(&rotate_quarters(&r, 1), 1), 1);
    assert!(back.data == img.data && back.width == 3);
    assert!(rotate_quarters(&img, 2).data.iter().step_by(4).copied().eq([5, 4, 3, 2, 1, 0]));
    let small = reduce(&img, 2);
    assert_eq!((small.width, small.height), (2, 1));
    assert_eq!(px(&small, 0, 0), (0 + 1 + 3 + 4) / 4);
}

/// A fed sheet with a printed ruler near its left edge on the feeder's white background: the
/// ruler must not be taken for the page edge (it was, and the corner marks beyond it were cut),
/// while a page on a dark background is still cropped at its edge. Fed sheets frame centred.
#[test]
fn printing_is_never_cut_as_a_page_edge_and_fed_sheets_frame_centred() {
    let dpi = 100.0;
    let mm = |v: f32| (v / 25.4 * dpi) as usize;
    let (w, h) = (mm(215.9), mm(297.0));
    let paint = |px: &mut [u8], x0: usize, x1: usize, y0: usize, y1: usize, v: u8| {
        for y in y0..y1 {
            for x in x0..x1 {
                let k = (y * w + x) * 3;
                px[k..k + 3].copy_from_slice(&[v; 3]);
            }
        }
    };
    let sheet = |lid: u8| {
        let mut px = vec![lid; w * h * 3];
        // A4 sheet centred across the width (as the feeder registers it).
        let left = (w - mm(210.0)) / 2;
        paint(&mut px, left, left + mm(210.0), 0, h, 252);
        // Ruler line 15 mm in, with ticks on its inner side, and corner dots 10 mm in.
        let rx = left + mm(15.0);
        paint(&mut px, rx, rx + 1, mm(15.0), h - mm(15.0), 20);
        for i in 0..250 {
            let y = mm(20.0) + i * mm(1.0);
            paint(&mut px, rx, rx + mm(if i % 10 == 0 { 4.0 } else { 2.0 }), y, y + 1, 20);
        }
        for (cx, cy) in [(10.0, 10.0), (10.0, 287.0), (200.0, 10.0), (200.0, 287.0)] {
            paint(&mut px, left + mm(cx - 2.0), left + mm(cx + 2.0), mm(cy - 2.0), mm(cy + 2.0), 20);
        }
        // Text block.
        for i in 0..30 {
            paint(&mut px, left + mm(30.0), left + mm(180.0), mm(40.0 + i as f32 * 7.0), mm(42.0 + i as f32 * 7.0), 20);
        }
        (si::Image16::from_samples(w as u32, h as u32, 3, si::Samples::U8(&px)).unwrap(), left)
    };
    let opts = si::PageOptions { crop: true, ..Default::default() };
    let dots = |img: &si::Image16| img.data.chunks_exact(4).filter(|p| p[0] < 30000).count();

    // White background: no printed pixel may be cut.
    let (img, left) = sheet(255);
    let mut fit = si::find_page_with(&img, opts);
    si::keep_printing(&mut fit, &img, dpi);
    let cut = si::straighten(&img, &fit);
    assert_eq!(dots(&cut), dots(&img), "printing cut at {:?}", fit.crop);
    // Framed as A4, the fed sheet's window is centred: the corner dots sit 10 mm in on both sides.
    let mut a4 = cut.clone();
    let p = si::place_on_paper_fed(&mut a4, dpi, (210.0, 297.0), None, true);
    assert!(matches!(p, si::Placement::Framed { .. }), "{p:?}");
    let row = mm(10.0);
    let xs: Vec<usize> = (0..a4.width as usize).filter(|&x| a4.data[(row * a4.width as usize + x) * 4] < 30000).collect();
    let (l, r) = (xs[0], a4.width as usize - 1 - xs[xs.len() - 1]);
    assert!(l.abs_diff(r) <= 2 && l.abs_diff(mm(8.0)) <= 2, "dots {l} / {r} px from the sides (left margin {left})");
    assert_eq!(dots(&a4), dots(&img), "no printed pixel lost in framing");

    // Dark background: the sheet's real edges are still found and cut.
    let (img, left) = sheet(60);
    let mut fit = si::find_page_with(&img, opts);
    si::keep_printing(&mut fit, &img, dpi);
    assert!(fit.edges[0] && (fit.crop[0] - left as f32).abs() <= mm(2.0) as f32, "edge {:?} (sheet at {left})", fit.crop);
}

/// Blank, see-through (the back of a printed sheet) and printed pages are told apart; one short
/// line of small text is enough to count as printed.
#[test]
fn blank_show_through_and_printed_pages_are_told_apart() {
    let (w, h) = (850usize, 1100usize); // letter at 100 dpi
    let page = |marks: &[(usize, usize, usize, usize, u8)]| {
        let mut px = vec![253u8; w * h * 3];
        for &(x0, x1, y0, y1, v) in marks {
            for y in y0..y1 {
                for x in x0..x1 {
                    px[(y * w + x) * 3..][..3].copy_from_slice(&[v; 3]);
                }
            }
        }
        si::Image16::from_samples(w as u32, h as u32, 3, si::Samples::U8(&px)).unwrap()
    };
    assert_eq!(si::ink(&page(&[])), si::Ink::Blank);
    // Show-through: big shapes and text lines, all faint (200 on 253 paper).
    let faint: Vec<_> = (0..20).map(|i| (100, 700, 100 + i * 40, 110 + i * 40, 200)).collect();
    assert_eq!(si::ink(&page(&faint)), si::Ink::FaintOnly);
    // One 6 pt line of real ink (about 1 × 60 mm of strokes at 30% coverage).
    assert_eq!(si::ink(&page(&[(100, 340, 500, 503, 40)])), si::Ink::Printed);
}

#[test]
fn streamed_master_preserves_16bit_low_bytes_and_600_dpi_density() {
    let dir = std::env::temp_dir().join(format!("shinscan-master-stream-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Genuine 16-bit ramp with distinct low bytes (not multiples of 257).
    let (w, h) = (64u32, 32u32);
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let v = ((y * w + x) * 31 + 7) as u16;
            data.extend_from_slice(&[v, v.wrapping_add(13), v.wrapping_add(29), 65535]);
        }
    }
    let img = si::Image16 { width: w, height: h, data, srgb: true };
    let tif = dir.join("scan0001-original.tif");
    let (fmt, bytes) = si::save_original_rgba16(&tif, &img, 16, Some((600.0, 600.0)), false).unwrap();
    assert_eq!(fmt, si::MasterFormat::Tiff16Rgb);
    assert!(bytes > 0);
    let (reopened, meta) = si::load_tiff_with_meta(&tif).unwrap();
    assert_eq!(reopened.data, img.data, "16-bit Deflate TIFF must round-trip exact low bytes");
    assert!((meta.dpi() - 600.0).abs() < 0.5, "got {} dpi", meta.dpi());
    assert_eq!(meta.bits_per_sample, 16);
    std::fs::remove_dir_all(&dir).ok();
}

/// Text-like lines (x-height bands with more ascenders than descenders, as in Latin text) are
/// recognised in all four turns; a page of only solid blocks is left alone.
#[test]
fn pages_are_turned_upright_from_their_text() {
    let (w, h) = (1240usize, 1754usize); // A4 at 150 dpi
    let mut px = vec![250u8; w * h * 3];
    let mut dot = |x: usize, y: usize| px[(y * w + x) * 3..][..3].copy_from_slice(&[20; 3]);
    for line in 0..40 {
        let base = 150 + line * 35; // baseline
        for ch in 0..90 {
            let x0 = 100 + ch * 11;
            // x-height body 10 rows, 7 columns wide (rows base-10 .. base).
            for y in base - 10..base {
                for x in x0..x0 + 7 {
                    dot(x, y);
                }
            }
            // Every 3rd letter has an ascender (6 rows above), every 9th a descender (5 below).
            if ch % 3 == 0 {
                for y in base - 16..base - 10 {
                    dot(x0, y);
                    dot(x0 + 1, y);
                }
            }
            if ch % 9 == 4 {
                for y in base..base + 5 {
                    dot(x0 + 5, y);
                    dot(x0 + 6, y);
                }
            }
        }
    }
    let page = si::Image16::from_samples(w as u32, h as u32, 3, si::Samples::U8(&px)).unwrap();
    for q in 0..4u8 {
        let turned = si::rotate_quarters(&page, q);
        let u = si::upright(&turned, 150.0).unwrap_or_else(|| panic!("no answer at {q} turns"));
        assert_eq!(u.turns, (4 - q) % 4, "turned {q}: {u:?}");
    }
    let mut blocks = vec![250u8; w * h * 3];
    for y in 300..700 {
        for x in 200..1000 {
            blocks[(y * w + x) * 3..][..3].copy_from_slice(&[20; 3]);
        }
    }
    let blocks = si::Image16::from_samples(w as u32, h as u32, 3, si::Samples::U8(&blocks)).unwrap();
    assert_eq!(si::upright(&blocks, 150.0), None);
}

/// Faded print (a thermal receipt: ink at 75% of the paper) becomes black text only when asked;
/// the normal clean-up leaves it as it was (faint ink is not mistaken for print by default).
#[test]
fn faded_ink_is_restored_to_black() {
    let (w, h) = (600usize, 800usize);
    let mut px = vec![242u8; w * h * 3];
    for line in 0..20 {
        for y in 100 + line * 30..104 + line * 30 {
            for x in (60..540).filter(|x| x % 9 < 3) {
                px[(y * w + x) * 3..][..3].copy_from_slice(&[182; 3]);
            }
        }
    }
    let page = si::Image16::from_samples(w as u32, h as u32, 3, si::Samples::U8(&px)).unwrap();
    assert_eq!(si::ink(&page), si::Ink::FaintOnly);
    let stroke = |img: &si::Image16| img.data[((101 * w) + 63) * 4] as f32 / 65535.0; // 63 % 9 == 0: a stroke
    let paper = |img: &si::Image16| img.data[((20 * w) + 20) * 4] as f32 / 65535.0;
    let mut normal = page.clone();
    si::clean_document(&mut normal);
    assert!(stroke(&normal) > 0.6, "normal clean-up keeps faint ink faint: {}", stroke(&normal));
    let mut restored = page.clone();
    si::clean_document_with(&mut restored, true);
    assert!(stroke(&restored) < 0.1 && paper(&restored) > 0.99, "restored ink {} paper {}", stroke(&restored), paper(&restored));
}

/// A crop turned with its page keeps the same pixels: crop-then-turn equals turn-then-turned-crop.
#[test]
fn a_hand_crop_turns_with_its_page() {
    use shinscan_image::{crop_fraction, rotate_quarters, turn_crop};
    let (w, h) = (40u32, 30u32);
    let data: Vec<u16> = (0..w * h).flat_map(|i| [(i % w) as u16 * 1000, (i / w) as u16 * 1000, 7, 65535]).collect();
    let img = si::Image16 { width: w, height: h, data, srgb: false };
    let crop = [0.25, 0.1, 0.75, 0.6];
    let c = crop_fraction(&img, crop);
    assert_eq!((c.width, c.height), (20, 15));
    assert_eq!(&c.data[..2], &[10_000, 3_000]); // the first kept pixel is (10, 3)
    for q in 1..4 {
        let a = rotate_quarters(&c, q as u8);
        let b = crop_fraction(&rotate_quarters(&img, q as u8), turn_crop(crop, q));
        assert_eq!((a.width, a.height), (b.width, b.height), "turn {q}");
        assert!(a.data == b.data, "turn {q}");
        assert!(turn_crop(turn_crop(crop, q), -q).iter().zip(crop).all(|(a, b)| (a - b).abs() < 1e-6));
    }
}

/// Clean-up strength: Gentle keeps light greys and leaves ink short of black, Normal makes
/// paper white and ink black, Strong also whitens light greys.
#[test]
fn cleanup_strength_orders_its_effects() {
    let (w, h) = (600usize, 800usize);
    let mut px = vec![230u8; w * h * 3];
    let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize, v: u8| {
        for y in y0..y1 {
            for x in x0..x1 {
                px[(y * w + x) * 3..][..3].copy_from_slice(&[v; 3]);
            }
        }
    };
    for line in 0..10 {
        for x in (60..540).step_by(12) {
            fill(x, 100 + line * 30, x + 6, 112 + line * 30, 60); // text-like strokes
        }
    }
    fill(300, 500, 310, 510, 200); // a light grey mark (pencil)
    let page = si::Image16::from_samples(w as u32, h as u32, 3, si::Samples::U8(&px)).unwrap();
    let at = |img: &si::Image16, x: usize, y: usize| img.data[(y * w + x) * 4] as f32 / 65535.0;
    let run = |s: si::Strength| {
        let mut img = page.clone();
        si::clean_document_at(&mut img, false, s).unwrap();
        (at(&img, 63, 105), at(&img, 305, 505), at(&img, 20, 20))
    };
    let (g, n, s) = (run(si::Strength::Gentle), run(si::Strength::Normal), run(si::Strength::Strong));
    // Paper is white at every strength.
    assert!(g.2 > 0.99 && n.2 > 0.99 && s.2 > 0.99, "paper {g:?} {n:?} {s:?}");
    // Ink: black from Normal up, still grey at Gentle.
    assert!(g.0 > 0.08 && n.0 < 0.02 && s.0 < 0.02, "ink {} {} {}", g.0, n.0, s.0);
    // The light grey mark: kept at Gentle and Normal, white at Strong.
    assert!(g.1 < 0.95 && n.1 < 0.97 && s.1 > 0.99, "grey {} {} {}", g.1, n.1, s.1);
}

/// Unevenly lit warm gray paper with black print, a gray patch, a red one and a wide pale yellow one.
fn shaded_form() -> (si::Image16, impl Fn(&si::Image16, usize, usize) -> [f32; 3]) {
    let (w, h) = (900usize, 1200usize);
    let ink = |x: usize, y: usize| match (x, y) {
        (100..800, 100..400) if y % 30 < 12 && x % 12 < 6 => [0.22, 0.22, 0.22],
        (100..220, 500..620) => [0.5, 0.5, 0.5],
        (300..420, 500..620) => [0.8, 0.2, 0.25],
        (100..800, 750..1000) => [1.0, 0.96, 0.7],
        _ => [1.0, 1.0, 1.0],
    };
    let data = (0..w * h).flat_map(|i| {
        let (x, y) = (i % w, i / w);
        let light = 0.92 - 0.1 * x as f32 / w as f32;
        let p = ink(x, y);
        let v = |c: usize, paper: f32| (p[c] * paper * light * 65535.0) as u16;
        [v(0, 1.0), v(1, 0.98), v(2, 0.94), 65535]
    }).collect();
    (si::Image16 { width: w as u32, height: h as u32, data, srgb: true },
        move |img: &si::Image16, x, y| [0, 1, 2].map(|c| img.data[(y * w + x) * 4 + c] as f32 / 65535.0))
}

/// Cleaning the paper is not a contrast setting: print and colours keep how dark they are.
#[test]
fn clean_paper_whitens_the_paper_and_nothing_else() {
    let (page, at) = shaded_form();
    for strength in [si::Strength::Gentle, si::Strength::Normal, si::Strength::Strong] {
        let mut img = page.clone();
        si::fix_paper_and_ink(&mut img, si::PaperInk { whiten: true, strength, ..Default::default() }).unwrap();
        for (x, y) in [(20, 20), (880, 20), (450, 700), (880, 1180)] {
            assert!(at(&img, x, y).iter().all(|&v| v > 0.995), "{strength:?} paper at {x},{y}: {:?}", at(&img, x, y));
        }
        for (what, x, y, want) in [
            ("print", 111, 125, [0.22, 0.22, 0.22]), ("print in the shade", 795, 125, [0.22, 0.22, 0.22]),
            ("gray", 160, 560, [0.5, 0.5, 0.5]), ("red", 360, 560, [0.8, 0.2, 0.25]), ("pale yellow", 450, 875, [1.0, 0.96, 0.7]),
        ] {
            let got = at(&img, x, y);
            assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.04), "{strength:?} {what}: {got:?}, not {want:?}");
        }
    }
}

#[test]
fn darken_makes_the_ink_black_and_leaves_the_paper() {
    let (page, at) = shaded_form();
    let mut img = page.clone();
    si::fix_paper_and_ink(&mut img, si::PaperInk { darken: true, ..Default::default() }).unwrap();
    assert!(at(&img, 111, 125).iter().all(|&v| v < 0.03), "print {:?}", at(&img, 111, 125));
    for (x, y) in [(20, 20), (880, 20), (880, 1180)] {
        let (a, b) = (at(&img, x, y), at(&page, x, y));
        assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02), "paper at {x},{y}: {a:?} from {b:?}");
    }
    let mut same = page.clone();
    assert!(si::fix_paper_and_ink(&mut same, si::PaperInk::default()).is_none() && same.data == page.data);
}

#[test]
fn straighten_fills_empty_rotated_corners_with_paper_color() {
    // A white paper scan with a dark 2 px scanner border along the very outside rim:
    // rotating by 4° must fill the empty corner wedges with clean paper color, NOT smear the dark rim.
    let (w, h) = (300u32, 400u32);
    let mut img = si::Image16 { width: w, height: h, data: vec![61000; (w * h * 4) as usize], srgb: true };
    for y in 0..h as usize {
        for x in 0..w as usize {
            if x == 0 || y == 0 || x + 1 == w as usize || y + 1 == h as usize {
                let p = &mut img.data[(y * w as usize + x) * 4..];
                p[..3].fill(4000); // dark scanner border
            }
        }
    }
    let fit = si::PageFit { measured_deg: 4.0, angle_deg: 4.0, crop: [0.0, 0.0, w as f32, h as f32], edges: [false; 4] };
    let out = si::straighten(&img, &fit);
    // All four rotated corners must be filled with clean paper (~61000), not dark rim (~4000).
    for (cx, cy) in [(0, 0), (w as usize - 1, 0), (0, h as usize - 1), (w as usize - 1, h as usize - 1)] {
        let v = out.data[(cy * w as usize + cx) * 4];
        assert!(v > 58000, "corner ({cx},{cy}) should be paper-filled, got {v}");
    }
}

#[test]
fn clean_borders_removes_scan_edge_defects_while_preserving_content() {
    let (w, h, dpi) = (600usize, 800usize, 150.0); // ~100×135 mm, max_depth ~24 px (4 mm)
    let mut img = si::Image16 { width: w as u32, height: h as u32, data: vec![62000; w * h * 4], srgb: true };
    let mut paint = |x0: usize, y0: usize, x1: usize, y1: usize, v: u16| {
        for y in y0..y1 {
            for x in x0..x1 {
                img.data[(y * w + x) * 4..][..3].fill(v);
            }
        }
    };
    // Narrow 8 px (1.3 mm) dark scanner border defect along left and top edges -> MUST be cleaned.
    paint(0, 0, 8, h, 8000);
    paint(0, 0, w, 6, 10000);
    // Real document text at 15 mm inside (x = 90..250, y = 90..110) -> MUST be preserved.
    paint(90, 90, 250, 110, 5000);
    // A printed rule / graphic touching the right edge and extending 15 mm inward -> MUST be preserved.
    paint(w - 90, 350, w, 390, 6000);

    let cleaned = si::clean_borders(&mut img, dpi);
    assert!(cleaned > 4000, "expected border defects cleaned, got {cleaned}");
    // Left and top scanner shadow strips are gone (filled to clean paper ~62000).
    assert!(img.data[(400 * w + 2) * 4] > 58000, "left scanner rim should be cleaned");
    assert!(img.data[(2 * w + 300) * 4] > 58000, "top scanner rim should be cleaned");
    // Interior text is 100% untouched.
    assert!(img.data[(100 * w + 150) * 4] < 8000, "document text must stay untouched");
    // Right-edge graphic extending deeper than 4 mm into the page is 100% untouched.
    assert!(img.data[(370 * w + w - 4) * 4] < 8000, "content crossing 4 mm border must stay untouched");
}

#[test]
fn two_lone_characters_in_a_corner_are_never_taken_for_staple_holes() {
    let (w, h, dpi) = (1200usize, 1600usize, 150.0); // ~203×271 mm
    // Pairs 7 to 15 mm apart with nothing else near: digits, bullets, penciled letters.
    for (pw, ph, dx, dy, v) in [(10, 16, 65, 0, 4_000), (7, 7, 0, 60, 4_000), (12, 16, 60, 10, 28_000)] {
        for (cx, cy) in [(70, 60), (w - 150, 60), (70, h - 150), (w - 150, h - 150)] {
            let mut img = si::Image16 { width: w as u32, height: h as u32, data: vec![64000; w * h * 4], srgb: true };
            for (x0, y0) in [(cx, cy), (cx + dx, cy + dy)] {
                for y in y0..y0 + ph {
                    (x0..x0 + pw).for_each(|x| img.data[(y * w + x) * 4..][..3].fill(v));
                }
            }
            let before = img.data.clone();
            assert_eq!(si::remove_dust(&mut img, dpi), 0, "{pw}×{ph} at {cx},{cy}");
            assert!(img.data == before);
        }
    }
}

#[test]
fn a4_blend_preserves_light_blue_footer_near_bottom_and_deepens_normal_body_text() {
    // 150 dpi flatbed scan slightly taller than A4 (216 × 300 mm = 1276 × 1772 px; A4 = 1240 × 1754 px).
    let dpi = 150.0f32;
    let (w, h) = (1276usize, 1772usize);
    let mut img = si::Image16 { width: w as u32, height: h as u32, data: vec![63200; w * h * 4], srgb: true };
    for p in img.data.chunks_exact_mut(4) {
        p[3] = 65535;
    }
    let mut fill_rgb = |x0: usize, y0: usize, x1: usize, y1: usize, rgb: [u16; 3]| {
        for y in y0..y1 {
            for x in x0..x1 {
                img.data[(y * w + x) * 4..][..3].copy_from_slice(&rgb);
            }
        }
    };
    // Solid very dark horizontal rule (~0.06 lum) at top + body text strokes (~0.17 lum) in middle.
    fill_rgb(80, 120, 1140, 145, [4000, 4000, 4000]);
    for row_i in 0..12 {
        let y0 = 260 + row_i * 60;
        for x in (100..1080).step_by(20) {
            fill_rgb(x, y0, x + 12, y0 + 10, [11200, 11200, 11200]);
        }
    }
    // Fine light-blue footer near the very bottom (y = 1732..1756, ~5 mm from scan bottom,
    // past A4 height if window starts at y=0 without seeing the footer!).
    let footer_rgb = [37500u16, 42500, 54000]; // light blue (~0.66 lum, chroma ~0.25)
    for x in (300..960).step_by(8) {
        fill_rgb(x, 1738, x + 4, 1746, footer_rgb);
    }

    // 1. content_bounds must detect the light-blue footer near the bottom.
    let cb = si::content_bounds(&img, dpi).expect("content bounds must be found");
    assert!(cb[3] >= 1744, "content_bounds must include light-blue footer (got bottom={})", cb[3]);

    // 2. Normal clean-up must deepen regular body text cleanly while preserving the colored footer.
    let mut cleaned = img.clone();
    si::clean_document_at(&mut cleaned, false, si::Strength::Normal).unwrap();
    let body_lum = cleaned.data[(265 * w + 105) * 4] as f32 / 65535.0;
    assert!(body_lum < 0.08, "Normal clean-up should deepen regular body text cleanly, got {body_lum:.3}");
    let fp = &cleaned.data[(1742 * w + 302) * 4..];
    assert!(fp[2] > fp[0] + 8000, "light-blue footer must keep its blue hue ({:?})", &fp[..3]);

    // 3. Framing onto A4 (Blend) must keep the light-blue footer completely inside the A4 page.
    let placement = si::place_on_paper_fed(&mut cleaned, dpi, (210.0, 297.0), None, false);
    assert!(matches!(placement, si::Placement::Framed { .. }), "expected Framed placement, got {placement:?}");
    assert_eq!(cleaned.size(), (1240, 1754));
    // Verify blue footer pixels are present in the bottom 120 px of the resulting A4 sheet.
    let blue_footer_px = (1630..1754usize)
        .flat_map(|y| (250..1000usize).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let p = &cleaned.data[(y * 1240 + x) * 4..];
            p[2] > p[0].saturating_add(8000)
        })
        .count();
    assert!(blue_footer_px > 200, "light-blue footer must survive A4 Blend without clipping (found {blue_footer_px} px)");
}

/// Paired positive + do-no-harm test for dust-speck filtering in `content_bounds`:
/// an isolated 2×2 mm dust crumb on the flatbed glass must not inflate receipt bounds,
/// while a real distant printed footer and marks on a sparse page are always preserved.
#[test]
fn content_bounds_ignores_isolated_glass_dust_speck_but_keeps_distant_footer_and_sparse_notes() {
    let dpi = 150.0f32;
    let ppmm = dpi / 25.4;
    let (w, h) = ((216.0 * ppmm).round() as usize, (297.0 * ppmm).round() as usize);
    let make_blank = || si::Image16 { width: w as u32, height: h as u32, data: vec![64500u16; w * h * 4], srgb: true };
    let paint = |img: &mut si::Image16, x0_mm: f32, y0_mm: f32, x1_mm: f32, y1_mm: f32| {
        let (x0, y0) = ((x0_mm * ppmm).round() as usize, (y0_mm * ppmm).round() as usize);
        let (x1, y1) = ((x1_mm * ppmm).round() as usize, (y1_mm * ppmm).round() as usize);
        for y in y0..y1.min(h) {
            for x in x0..x1.min(w) {
                let p = &mut img.data[(y * w + x) * 4..];
                p[..3].fill(8000);
                p[3] = 65535;
            }
        }
    };

    // 1. Positive: receipt body (80..128 mm, 70..150 mm) + isolated 2×2 mm dust crumb at (20, 30 mm).
    let mut receipt_with_dust = make_blank();
    for row in 0..10 {
        let y = 72.0 + row as f32 * 7.5;
        paint(&mut receipt_with_dust, 82.0, y, 126.0, y + 3.0);
    }
    paint(&mut receipt_with_dust, 20.0, 30.0, 22.0, 32.0); // isolated 2×2 mm lint crumb
    let cb = si::content_bounds(&receipt_with_dust, dpi).expect("receipt bounds must be found");
    let left_mm = cb[0] as f32 / ppmm;
    let top_mm = cb[1] as f32 / ppmm;
    assert!(left_mm > 75.0 && top_mm > 65.0, "isolated glass dust crumb must be ignored (got left={left_mm:.1} mm, top={top_mm:.1} mm)");

    // 2. Do-no-harm: A4 body + real distant footer (18×3 mm) 55 mm below body must be kept.
    let mut with_footer = make_blank();
    for row in 0..8 {
        let y = 30.0 + row as f32 * 10.0;
        paint(&mut with_footer, 25.0, y, 185.0, y + 4.0);
    }
    paint(&mut with_footer, 95.0, 260.0, 113.0, 263.0); // distant printed footer
    let cb_f = si::content_bounds(&with_footer, dpi).expect("document with footer must be found");
    assert!(cb_f[3] as f32 / ppmm >= 261.0, "real distant footer must be preserved (got bottom={:.1} mm)", cb_f[3] as f32 / ppmm);

    // 3. Do-no-harm: sparse page with only a small 3×3 mm mark must still be kept.
    let mut sparse = make_blank();
    paint(&mut sparse, 40.0, 50.0, 43.0, 53.0);
    let cb_s = si::content_bounds(&sparse, dpi).expect("small mark on sparse page must not be dropped");
    assert!((cb_s[0] as f32 / ppmm - 40.0).abs() <= 2.0);
}
