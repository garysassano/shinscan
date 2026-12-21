//! Rebuilds the small sizes of `assets/shinscan.ico` from `assets/shinscan-small.svg`:
//! `cargo run --release -p shinscan --example icons [folder for PNG previews]`.
//! Sizes from 64 px keep the picture they have (drawn from `shinscan.svg`). Everything up to
//! 128 px is stored as a bitmap, which Windows loads without its PNG decoder.

use std::path::Path;

fn main() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let svg = std::fs::read(assets.join("shinscan-small.svg")).unwrap();
    let ico = std::fs::read(assets.join("shinscan.ico")).unwrap();
    let preview = std::env::args_os().nth(1);
    let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    let mut frames = Vec::new();
    for entry in ico[6..].chunks_exact(16).take(ico[4] as usize).enumerate().map(|(i, _)| 6 + 16 * i) {
        let size = if ico[entry] == 0 { 256 } else { ico[entry] as u32 };
        let old = &ico[u32_at(entry + 12)..][..u32_at(entry + 8)];
        let data = if size < 64 {
            let (w, h, rgba) = rune::svg_rgba_with_options(&svg, &rune::SvgRasterOptions::new(size)).unwrap();
            assert_eq!((w, h), (size, size));
            if let Some(dir) = &preview {
                let file = std::fs::File::create(Path::new(dir).join(format!("small-{size}.png"))).unwrap();
                let mut enc = png::Encoder::new(file, w, h);
                enc.set_color(png::ColorType::Rgba);
                enc.write_header().unwrap().write_image_data(&rgba).unwrap();
            }
            bitmap(size, &rgba)
        } else if size <= 128 && old.starts_with(b"\x89PNG") {
            let mut reader = png::Decoder::new(std::io::Cursor::new(old)).read_info().unwrap();
            let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut rgba).unwrap();
            assert_eq!((info.width, info.color_type), (size, png::ColorType::Rgba));
            bitmap(size, &rgba)
        } else {
            old.to_vec()
        };
        frames.push((size, data));
    }
    let mut out = vec![0, 0, 1, 0, frames.len() as u8, 0];
    let mut at = 6 + 16 * frames.len();
    for (size, data) in &frames {
        out.extend([*size as u8, *size as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += data.len();
    }
    frames.iter().for_each(|(_, data)| out.extend(data));
    std::fs::write(assets.join("shinscan.ico"), out).unwrap();
}

/// An icon's bitmap: a BITMAPINFOHEADER of twice the height, BGRA rows bottom first, and an
/// empty mask (the alpha channel says what shows).
fn bitmap(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [40, size, size * 2, 1 | 32 << 16, 0, size * size * 4, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    for row in rgba.chunks_exact(size as usize * 4).rev() {
        row.chunks_exact(4).for_each(|p| out.extend([p[2], p[1], p[0], p[3]]));
    }
    out.resize(out.len() + (size.div_ceil(32) * 4 * size) as usize, 0);
    out
}
