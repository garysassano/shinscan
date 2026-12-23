//! Checks card handling on a real scan: `card_check scan.png [dpi] [cut]`. The scan is turned in many
//! ways, as if the card had been laid differently, and each page must come out the same. It
//! prints measurements only, nothing that is on the card.
use shinscan::bench_api as app;
use shinscan_image as si;

/// The scan with everything on it turned clockwise about the glass's center.
fn turned(img: &si::Image16, deg: f32) -> si::Image16 {
    let (w, h) = (img.width as f32, img.height as f32);
    si::straighten(img, &si::PageFit { measured_deg: -deg, angle_deg: -deg, crop: [0.0, 0.0, w, h], edges: [false; 4] })
}

/// The scan with the lid's color everywhere but on the card: the lid doesn't turn with it.
fn alone(img: &si::Image16, dpi: f32) -> si::Image16 {
    let Some(card) = si::lone_card(img, dpi) else { return img.clone() };
    let reach = 48.0 * dpi / 25.4;
    let half = [reach, reach * 32.0 / 48.0];
    let mut out = img.clone();
    let w = img.width as usize;
    for (i, p) in out.data.chunks_exact_mut(4).enumerate() {
        let (dx, dy) = ((i % w) as f32 - card.item.center[0], (i / w) as f32 - card.item.center[1]);
        if dx.abs() > half[0] || dy.abs() > half[1] {
            p[..3].fill(253 * 257);
        }
    }
    out
}

/// Mean difference in levels of 255, over 1 mm squares and at most half a pixel off.
fn difference(a: &si::Image16, b: &si::Image16) -> f32 {
    let (a, b) = (si::reduce(a, 90), si::reduce(b, 90));
    a.data.iter().zip(&b.data).map(|(&x, &y)| x.abs_diff(y) as f32 / 257.0).sum::<f32>() / a.data.len() as f32
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let img = shinscan_devices::decode(&std::fs::read(&args[1]).unwrap()).unwrap();
    let dpi: f32 = args.get(2).map_or(300.0, |v| v.parse().unwrap());
    let mm = dpi / 25.4;
    for (i, card) in si::find_cards(&img, dpi).iter().enumerate() {
        let (it, cut) = (card.item, si::cut_card(&img, dpi, card));
        println!(
            "card {}: {:.2} × {:.2} mm, tilt {:.2}°, corners {:.2} mm, letters {:?}, marks {:.2?}, turn {:?}",
            i + 1, it.size[0] / mm, it.size[1] / mm, it.angle_deg, card.radius_mm, app::readable(&cut, dpi), si::card_marks(&cut, dpi), app::card_turns(&cut, dpi)
        );
        if let Some(out) = args.get(3) {
            let rgb: Vec<u16> = cut.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            si::save_png8_dpi(std::path::Path::new(&format!("{out}-{i}.png")), cut.width, cut.height, &rgb, Some(dpi)).unwrap();
        }
    }
    if si::lone_card(&img, dpi).is_none() {
        println!("not a single card");
        return;
    }
    let opts = si::PageOptions { profile: si::ItemProfile::Card, crop: true, straighten: true, upright: true, ..Default::default() };
    let (first, _) = app::render_page(&std::sync::Arc::new(si::NativeImage::compact(&img)), Some(opts), dpi);
    let mut bad = 0;
    for quarter in 0..4u8 {
        for tilt in [0.0, 1.3, -7.5, 38.0] {
            let scan = si::rotate_quarters(&if tilt == 0.0 { img.clone() } else { turned(&alone(&img, dpi), tilt) }, quarter);
            let t = std::time::Instant::now();
            let found = si::lone_card(&scan, dpi);
            let find_ms = t.elapsed().as_secs_f32() * 1e3;
            let t = std::time::Instant::now();
            let (page, _) = app::render_page(&std::sync::Arc::new(si::NativeImage::compact(&scan)), Some(opts), dpi);
            let ms = t.elapsed().as_secs_f32() * 1e3;
            let same = page.size() == first.size();
            let diff = if same { difference(&page.to_rgba16().unwrap(), &first.to_rgba16().unwrap()) } else { f32::INFINITY };
            let ok = found.is_some() && same && diff < 2.5;
            bad += usize::from(!ok);
            print!("turned {:>5.1}°: {} × {} px, differs {diff:.2}, found in {find_ms:.0} ms, page in {ms:.0} ms", quarter as f32 * 90.0 + tilt, page.width, page.height);
            match found {
                Some(c) => println!(", {:.2} × {:.2} mm, corners {:.2} mm {}", c.item.size[0] / mm, c.item.size[1] / mm, c.radius_mm, if ok { "ok" } else { "BAD" }),
                None => println!(", no card BAD"),
            }
        }
    }
    println!("{bad} of 16 wrong");
}
