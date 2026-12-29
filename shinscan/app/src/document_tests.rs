//! Invented documents, laid on a drawn scanner glass and taken through what happens to a new
//! scan: recognized, split if there are several, set up, and compared with the drawing.
//! `tools/test-documents.py` draws them. Real scans never belong there.

use crate::identify::Kind::{self, *};
use crate::{State, doc, initial_state, jobs, multi};
use shinscan_devices::{ColorMode, ScanRequest, Source};
use shinscan_image::{Image16, NativeImage};
use std::sync::Arc;

const DPI: f32 = 300.0;
const MM: f32 = DPI / 25.4;
/// The glass, in mm.
const GLASS: [f32; 2] = [216.0, 297.0];

/// A drawing: red, green, blue and cover, 0–1, and its size in mm.
struct Drawing {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
    mm: [f32; 2],
}

fn drawing(name: &str) -> Drawing {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/documents").join(format!("{name}.png"));
    let mut d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"))));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().unwrap();
    let per_m = r.info().pixel_dims.unwrap().xppu as f32;
    let mut buf = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut buf).unwrap();
    let n = i.color_type.samples();
    let px = buf[..i.buffer_size()].chunks_exact(n).map(|p| [p[0], p[1], p[2], if n == 4 { p[3] } else { 255 }].map(|v| v as f32 / 255.0)).collect();
    Drawing { w: i.width as usize, h: i.height as usize, px, mm: [i.width, i.height].map(|v| v as f32 / per_m * 1000.0) }
}

impl Drawing {
    /// Between pixels, at millimetres from the middle.
    fn at(&self, u: f32, v: f32) -> [f32; 4] {
        let x = (u / self.mm[0] + 0.5) * self.w as f32 - 0.5;
        let y = (v / self.mm[1] + 0.5) * self.h as f32 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let get = |x: f32, y: f32| {
            let inside = x >= 0.0 && y >= 0.0 && x < self.w as f32 && y < self.h as f32;
            if inside { self.px[y as usize * self.w + x as usize] } else { [0.0; 4] }
        };
        let mut out = [0.0; 4];
        for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
            let k = (1.0 - (x - x0 - dx).abs()) * (1.0 - (y - y0 - dy).abs());
            let p = get(x0 + dx, y0 + dy);
            for c in 0..3 {
                out[c] += k * p[c] * p[3];
            }
            out[3] += k * p[3];
        }
        out
    }
}

/// Something on the glass, later ones on top: which drawing, the middle in mm, and how far it is turned clockwise.
type Laid<'a> = (&'a str, [f32; 2], f32);

fn noise(n: u32) -> f32 {
    let mut v = n.wrapping_mul(0x9E37_79B1);
    v = (v ^ (v >> 15)).wrapping_mul(0x85EB_CA77);
    ((v ^ (v >> 13)) >> 8) as f32 / (1 << 24) as f32
}

/// Between measured points: distance in mm, level of 255.
fn curve(points: &[[f32; 2]], x: f32) -> f32 {
    let i = points.iter().position(|p| p[0] >= x);
    match i {
        Some(0) => points[0][1],
        Some(i) => {
            let ([x0, y0], [x1, y1]) = (points[i - 1], points[i]);
            y0 + (y1 - y0) * (x - x0) / (x1 - x0)
        }
        None => points[points.len() - 1][1],
    }
}

/// How thick a thing is next to a bank card: its shadow is that much weaker.
fn thickness(name: &str) -> f32 {
    match name.split('-').next().unwrap() {
        "card" | "passport" => 1.0,
        "business" | "photo" => 0.35,
        _ => 0.08,
    }
}

/// What a flatbed sees, as measured on an office all-in-one at 300 dpi: the lid is even and
/// clipped at 253, and so is white paper. The lamp stands on one side, so there is a dark line
/// below a thing, a faint one at its sides and none above it. The glass is dark at its left and
/// lower ends. A passport lifts the lid, which is then a little darker than white
/// paper. `dirty` adds as many specks as that glass had, and two hairs.
fn scan(things: &[Laid], dirty: bool) -> Image16 {
    use rayon::prelude::*;
    const LID: f32 = 253.0;
    const BELOW: [[f32; 2]; 8] = [[0.0, 60.0], [0.1, 70.0], [0.2, 104.0], [0.3, 112.0], [0.45, 175.0], [0.7, 235.0], [1.0, 251.0], [1.3, LID]];
    const BESIDE: [[f32; 2]; 7] = [[0.0, 227.0], [0.1, 223.0], [0.2, 233.0], [0.3, 240.0], [0.45, 246.0], [0.7, 251.0], [1.0, LID]];
    const LEFT: [[f32; 2]; 5] = [[0.1, 27.0], [0.3, 32.0], [0.6, 53.0], [1.0, 241.0], [1.5, LID]];
    const END: [[f32; 2]; 6] = [[0.1, 100.0], [0.3, 88.0], [0.6, 66.0], [1.0, 53.0], [1.5, 115.0], [2.2, LID]];
    let lifted = if things.iter().any(|t| t.0.starts_with("passport")) { 4.0 } else { 0.0 };
    let things: Vec<_> = things.iter().map(|&(name, at, turn)| (drawing(name), thickness(name), at, turn.to_radians().sin_cos())).collect();
    // Place, radius and how much darker: a few are strong, most are faint.
    let specks: Vec<[f32; 4]> = (0..170).map(|i| {
        let [x, y, r, d] = [1, 2, 3, 4].map(|k| noise(i * 4 + k));
        let depth = if i < 22 { 80.0 + 60.0 * d } else if i < 64 { 30.0 + 50.0 * d } else { 12.0 + 18.0 * d };
        [x * GLASS[0], y * GLASS[1], 0.05 + 0.1 * r, depth]
    }).collect();
    let (w, h) = ((GLASS[0] * MM).round() as usize, (GLASS[1] * MM).round() as usize);
    let mut data = vec![u16::MAX; w * h * 4];
    data.par_chunks_mut(w * 4).enumerate().for_each(|(row, line)| {
        let y = (row as f32 + 0.5) / MM;
        let near: Vec<_> = specks.iter().filter(|s| dirty && (s[1] - y).abs() < 0.5).collect();
        for (col, out) in line.chunks_exact_mut(4).enumerate() {
            let x = (col as f32 + 0.5) / MM;
            let mut lid = curve(&LEFT, x).min(curve(&END, GLASS[1] - y)) - lifted;
            let mut top = [0.0; 4];
            for (d, thick, [cx, cy], (s, c)) in &things {
                let (dx, dy) = (x - cx, y - cy);
                let (u, v) = (dx * c + dy * s, dy * c - dx * s);
                let (a, b) = (u.abs() - d.mm[0] / 2.0, v.abs() - d.mm[1] / 2.0);
                let far = a.max(0.0).hypot(b.max(0.0));
                if far > 2.0 {
                    continue;
                }
                // The way the nearest side faces: down the glass is 1.
                let down = if a > b { u.signum() * s } else { v.signum() * c };
                let far = far / thick.max(0.35);
                // Thin paper hardly shows at its sides, and what faces the lamp gets a little light.
                let beside = (LID - curve(&BESIDE, far)) * (1.0 - down.abs()) * if *thick < 0.1 { 0.25 } else { 1.0 };
                lid -= (beside + (LID - curve(&BELOW, far)) * down.max(0.0)) * thick;
                if down < -0.5 && far < 1.2 {
                    lid += 1.0;
                }
                let p = d.at(u, v);
                for k in 0..4 {
                    top[k] = p[k] + top[k] * (1.0 - p[3]);
                }
            }
            let mut dust = 0.0f32;
            for s in &near {
                dust = dust.max(s[3] * (1.6 - (x - s[0]).hypot(y - s[1]) / s[2]).clamp(0.0, 1.0));
            }
            let hair = |across: f32, along: bool| if dirty && along { 60.0 * (1.5 - across.abs() / 0.05).clamp(0.0, 1.0) } else { 0.0 };
            dust = dust.max(hair(x - 7.0 - 4.0 * (y / 5.0).sin(), (180.0..200.0).contains(&y)));
            dust = dust.max(hair(y - 250.0 - 3.0 * (x / 7.0).sin(), (120.0..150.0).contains(&x)));
            let grain = (noise((row * w + col) as u32) - 0.5) * 4.0;
            for k in 0..3 {
                // Paper is lighter than the scanner can tell.
                let v = (top[k] * 262.0 + top[3] * grain).min(top[3] * LID) + lid * (1.0 - top[3]) - dust;
                out[k] = (v.round().clamp(0.0, 254.0) as u16) * 257;
            }
        }
    });
    Image16 { width: w as u32, height: h as u32, data, srgb: true }
}

/// The finished pages of a new scan, several things split into a page each.
fn finished(img: Image16) -> State {
    let mut s = initial_state();
    let req = ScanRequest { source: Source::Flatbed, resolution: DPI as u32, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
    let mut page = doc::new_page(&mut s, img, req, String::new());
    page.auto_identify = true;
    let id = page.id;
    s.pages.push(page);
    doc::select(&mut s, 0);
    let p = &s.pages[0];
    let (cap, rev, dpi) = (p.capture_id, p.rev, p.dpi());
    let capture = s.captures.get(cap).unwrap().resident.clone().unwrap();
    let (image, result) = jobs::render_job(&jobs::RenderJob { id, rev, capture, region: None, opts: None, turns: jobs::Turns::default(), dpi, axes: (dpi, dpi), fed_trim_mm: None });
    let small = Arc::new(image.reduce(jobs::THUMB_MAX));
    crate::handle(&mut s, jobs::Event::Processed { id, rev, image, small, result });
    if s.pages[0].offer.is_some() {
        s.panel_tab = crate::workspace::IDENTIFY;
        multi::offer(&mut s);
        multi::split(&mut s);
    }
    for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
        doc::render_now(&mut s, id);
    }
    s
}

/// Brightness at two points a millimetre.
struct Gray {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

const FINE: f32 = 2.0;

/// `at` gives the brightness at a place in mm; four places a cell are averaged.
fn gray(mm: [f32; 2], at: impl Fn(f32, f32) -> f32) -> Gray {
    let [w, h] = mm.map(|v| (v * FINE).round() as usize);
    let cell = |i: usize| {
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        (0..16).map(|k| at((x + (k % 4) as f32 / 4.0 + 0.125) / FINE, (y + (k / 4) as f32 / 4.0 + 0.125) / FINE)).sum::<f32>() / 16.0
    };
    Gray { w, h, v: (0..w * h).map(cell).collect() }
}

/// How alike the drawing and the page are where they lie best on each other, from −1 to 1, and
/// where that is, in mm. 2 mm along the edges are left out: shadows and torn ends.
fn alike(drawn: &Gray, page: &Gray) -> (f32, [f32; 2]) {
    let spare = |a: usize, b: usize| b as i32 - a as i32;
    let (sx, sy) = (spare(drawn.w, page.w), spare(drawn.h, page.h));
    let edge = (2.0 * FINE) as i32;
    let score = |ox: i32, oy: i32, step: usize| {
        let (mut n, mut a, mut b, mut aa, mut bb, mut ab) = (0.0f64, 0.0, 0.0, 0.0, 0.0, 0.0);
        for y in (edge..drawn.h as i32 - edge).step_by(step) {
            for x in (edge..drawn.w as i32 - edge).step_by(step) {
                let (px, py) = (x + ox, y + oy);
                if px < 0 || py < 0 || px >= page.w as i32 || py >= page.h as i32 {
                    continue;
                }
                let (p, q) = (drawn.v[y as usize * drawn.w + x as usize] as f64, page.v[py as usize * page.w + px as usize] as f64);
                n += 1.0;
                a += p;
                b += q;
                aa += p * p;
                bb += q * q;
                ab += p * q;
            }
        }
        // Where the page is empty, nothing is alike.
        ((ab - a * b / n) / ((aa - a * a / n) * (bb - b * b / n)).max(1e-4 * n * n * 1e-4).sqrt()) as f32
    };
    // Around the middle, and anywhere on a sheet larger than the item.
    let reach = |s: i32| s.min(0) - 16..=s.max(0) + 16;
    let mut best = (f32::MIN, 0, 0);
    for oy in reach(sy) {
        for ox in reach(sx) {
            let v = score(ox, oy, 3);
            if v > best.0 {
                best = (v, ox, oy);
            }
        }
    }
    (score(best.1, best.2, 1), [best.1 as f32 / FINE, best.2 as f32 / FINE])
}

fn light(p: [f32; 3]) -> f32 {
    0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]
}

fn compare(name: &str, page: &NativeImage) -> (f32, [f32; 2], [f32; 2]) {
    let d = drawing(name);
    let drawn = gray(d.mm, |x, y| {
        let p = d.at(x - d.mm[0] / 2.0, y - d.mm[1] / 2.0);
        light([p[0], p[1], p[2]]) + 1.0 - p[3]
    });
    let img = page.to_rgba16().unwrap();
    let mm = [img.width as f32 / MM, img.height as f32 / MM];
    let page = gray(mm, |x, y| {
        let i = ((y * MM) as usize).min(img.height as usize - 1) * img.width as usize + ((x * MM) as usize).min(img.width as usize - 1);
        light([0, 1, 2].map(|c| img.data[i * 4 + c] as f32 / 65535.0))
    });
    let (same, at) = alike(&drawn, &page);
    (same, at, [mm[0] - d.mm[0], mm[1] - d.mm[1]])
}

/// How a document must come out.
struct Expect {
    name: &'static str,
    kinds: &'static [Kind],
    /// Least likeness to the drawing. Cleaning and black on white take some away.
    alike: f32,
    /// Cut at its own edges, to a millimetre. Otherwise it lies whole on its sheet.
    cut: bool,
}

const fn expect(name: &'static str, kinds: &'static [Kind], alike: f32, cut: bool) -> Expect {
    Expect { name, kinds, alike, cut }
}

const PAGES: [Expect; 5] = [
    expect("letter", &[Document], 0.93, false),
    expect("contract", &[Text], 0.9, false),
    expect("faded-copy", &[Faded], 0.85, false),
    expect("letter-with-pictures", &[Document], 0.95, false),
    expect("magazine", &[Document], 0.95, false),
];
const SMALLER: [Expect; 13] = [
    expect("notes", &[Text, Document], 0.75, false),
    // White paper on a white lid: its edges can't be seen.
    expect("invoice", &[Text, Document], 0.78, false),
    expect("receipt-80", &[Receipt], 0.75, true),
    expect("receipt-58", &[Receipt], 0.75, true),
    expect("receipt-torn", &[Receipt], 0.8, true),
    expect("card-front", &[Id], 0.99, true),
    expect("card-back", &[Id], 0.99, true),
    expect("business-card", &[Business], 0.9, true),
    expect("business-card-us", &[Business], 0.9, true),
    expect("passport-open", &[Passport], 0.95, true),
    expect("passport-closed", &[Passport], 0.9, true),
    expect("photo", &[Photo], 0.99, true),
    expect("nearly-blank", &[Raw], 0.95, false),
];

/// What is wrong with a finished page, if anything.
fn wrong(e: &Expect, p: &doc::Page, turn: f32) -> Option<String> {
    let mut page = p.rendered.as_ref().unwrap().clone();
    if e.name == "photo" {
        // Nothing on a photo tells which way is up: it stays as it lies.
        page = Arc::new(page.rotate_quarters((4 - (turn / 90.0).round() as i32).rem_euclid(4) as u8));
    }
    let (alike, _, larger) = compare(e.name, &page);
    let tilt = turn - (turn / 90.0).round() * 90.0;
    // Something split off is cut out straight, and only what is left is measured.
    let tilt = if p.region.is_some() { 0.0 } else { tilt };
    let tilted = p.angle.is_some_and(|a| (a - tilt).abs() > 0.35);
    let sized = !e.cut || larger.iter().all(|v| v.abs() <= 1.2);
    let right = e.kinds.contains(&p.kind) && alike >= e.alike && sized && !tilted;
    (!right).then(|| format!("{} laid at {turn}°: {:?}, alike {alike:.3}, larger by {larger:.1?} mm, tilt {:?}, turned {}", e.name, p.kind, p.angle, p.auto_turns))
}

/// Windows without a language to read can't tell which way up capitals are.
fn reads() -> bool {
    crate::ocr::readable(&Image16 { width: 64, height: 64, data: vec![u16::MAX; 64 * 64 * 4], srgb: true }, DPI).is_some()
}

#[test]
fn every_document_is_recognized_and_comes_out_like_its_drawing() {
    use rayon::prelude::*;
    let mut cases: Vec<(&Expect, [f32; 2], f32)> = Vec::new();
    for e in &PAGES {
        // Against the corner of the glass, as sheets lie.
        let d = drawing(e.name).mm;
        cases.extend([0.0, 1.5, 180.0].map(|turn| (e, [d[0] / 2.0, d[1] / 2.0], turn)));
    }
    for e in &SMALLER {
        let turns: &[f32] = match e.name {
            "nearly-blank" => &[0.0],
            _ => &[0.0, 2.4, 90.0, 178.5, 270.0],
        };
        cases.extend(turns.iter().map(|&turn| (e, if e.name == "nearly-blank" { [105.0, 148.5] } else { [105.0, 130.0] }, turn)));
    }
    if !reads() {
        cases.retain(|c| c.2.abs() < 45.0);
    }
    // Four at a time, for the memory.
    let wrong: Vec<String> = cases.chunks(4).flat_map(|part| part.par_iter().filter_map(|&(e, at, turn)| {
        let s = finished(scan(&[(e.name, at, turn)], true));
        if s.pages.len() == 1 { wrong(e, &s.pages[0], turn) } else { Some(format!("{} at {turn}° became {} pages", e.name, s.pages.len())) }
    }).collect::<Vec<_>>()).collect();
    assert!(wrong.is_empty(), "{} of {} are wrong:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

#[test]
fn several_documents_in_one_scan_come_apart() {
    use rayon::prelude::*;
    let scans: [&[Laid]; 3] = [
        &[("card-front", [60.0, 60.0], 2.0), ("card-back", [140.0, 170.0], -1.5)],
        &[("passport-closed", [60.0, 80.0], 1.0), ("receipt-58", [160.0, 80.0], -1.0), ("card-front", [65.0, 200.0], 0.0), ("card-back", [160.0, 215.0], 3.0)],
        &[("photo", [90.0, 70.0], 0.8), ("card-front", [80.0, 190.0], -2.0)],
    ];
    let wrong: Vec<String> = scans.par_iter().flat_map_iter(|things| {
        let s = finished(scan(things, true));
        let mut out = Vec::new();
        if s.pages.len() != things.len() {
            out.push(format!("{things:?} became {} pages", s.pages.len()));
        }
        // Each page is one of them: the one its middle lies on.
        for p in s.pages.iter().filter(|p| p.region.is_some()) {
            let it = p.region.unwrap();
            let far = |t: &Laid| (it.center[0] / MM - t.1[0]).hypot(it.center[1] / MM - t.1[1]);
            let t = things.iter().min_by(|a, b| far(a).total_cmp(&far(b))).unwrap();
            let e = SMALLER.iter().find(|e| e.name == t.0).unwrap();
            // Among others a photo has no type of its own.
            let e = &Expect { kinds: if e.name == "photo" { &[Raw, Photo] } else { e.kinds }, ..*e };
            out.extend(wrong(e, p, t.2));
        }
        out
    }).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn squares_on_a_sheet_are_no_cards_and_a_tidy_block_of_cards_is() {
    let found = |things: &[Laid]| {
        let img = scan(things, true);
        let cards = shinscan_image::find_cards(&img, DPI);
        shinscan_image::things(&img, DPI, &cards).iter().filter(|t| t.look == shinscan_image::Look::Card).count()
    };
    assert_eq!(found(&[("notes", [105.0, 130.0], 0.0)]), 0);
    for gap in [0.4, 3.0] {
        let (x, y) = (85.6 + gap, 53.98 + gap);
        let four = [[60.0, 60.0], [60.0 + x, 60.0], [60.0, 60.0 + y], [60.0 + x, 60.0 + y]].map(|at| ("card-front", at, 0.0));
        assert_eq!(found(&four), 4, "{gap} mm apart");
    }
}
