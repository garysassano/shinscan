//! shinscan-target pdf OUT.pdf
//! shinscan-target analyse IMAGE.(png|jpg|bmp|tif) DPI
//! shinscan-target receipt IMAGE DPI OUT   (crop, clean, specks, place on A4, auto levels → OUT.png + OUT.pdf)
//! shinscan-target scan [DPI] [--bits 16] [--save OUT.png]   (first real scanner, flatbed)

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use shinscan_devices::{Backend, ColorMode, Registry, ScanRequest, Source};
use shinscan_image::Image16;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("pdf") if args.len() == 2 => std::fs::write(&args[1], shinscan_target::pdf(&shinscan_target::layout())).map_err(|e| e.to_string()).map(|_| println!("wrote {}", args[1])),
        Some("feeder") if args.len() == 2 => {
            let pages = shinscan_target::feeder_pages();
            let refs: Vec<_> = pages.iter().map(|(l, t)| (l, *t)).collect();
            std::fs::write(&args[1], shinscan_target::pdf_pages(&refs)).map_err(|e| e.to_string()).map(|_| println!("wrote {}", args[1]))
        }
        Some("analyse") if args.len() == 3 => load(&args[1]).and_then(|img| report(&img, args[2].parse().map_err(|_| "DPI must be a number")?)),
        Some("scan") => scan(&args[1..]),
        Some("clean") if args.len() >= 3 => clean(&args[1], args[2].parse().unwrap_or(300.0), args.iter().any(|a| a == "--center"), args.iter().position(|a| a == "--save").and_then(|i| args.get(i + 1))),
        Some("receipt") if args.len() >= 4 => receipt(&args[1], args[2].parse().unwrap_or(300.0), &args[3]),
        Some("straighten") if args.len() >= 3 => straighten(&args[1], args[2].parse().map_err(|_| "DPI must be a number".to_string()).unwrap_or(300.0), args.get(4).filter(|_| args[3] == "--save")),
        _ => Err("usage: shinscan-target pdf OUT.pdf | feeder OUT.pdf | analyse IMAGE DPI | scan [DPI] [--bits 16] [--save OUT.png] | straighten IMAGE DPI [--save OUT.png]".into()),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn load(path: &str) -> Result<Image16, String> {
    let p = Path::new(path);
    match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("tif" | "tiff") => shinscan_image::load_tiff(p),
        _ => shinscan_devices::decode(&std::fs::read(p).map_err(|e| format!("{path}: {e}"))?).map_err(|e| e.message),
    }
}

fn report(img: &Image16, dpi: f32) -> Result<(), String> {
    println!("{}", shinscan_target::analyse(img, dpi, &shinscan_target::layout())?);
    Ok(())
}

fn scan(args: &[String]) -> Result<(), String> {
    let dpi: u32 = args.first().and_then(|a| a.parse().ok()).unwrap_or(300);
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    let bits: u8 = opt("--bits").and_then(|b| b.parse().ok()).unwrap_or(8);
    let mut backends: Vec<Arc<dyn Backend>> = vec![Arc::new(shinscan_devices::escl::EsclBackend::default())];
    #[cfg(windows)]
    backends.push(Arc::new(shinscan_devices::wia::WiaBackend));
    let reg = Registry::new(backends);
    let dev = reg.discover(Duration::from_secs(2)).into_iter().next().ok_or("no scanner found")?;
    let (caps, _) = reg.capabilities(&dev).map_err(|e| e.message)?;
    let fb = caps.sources.iter().find(|s| s.source == Source::Flatbed).ok_or("no flatbed")?;
    if !fb.resolutions.contains(&dpi) {
        return Err(format!("{} offers {:?} dpi", dev.name(), fb.resolutions));
    }
    let req = ScanRequest { source: Source::Flatbed, resolution: dpi, color_mode: ColorMode::Color, bit_depth: bits, area_mm: None };
    eprintln!("scanning the chart on {} at {dpi} dpi...", dev.name());
    let t = std::time::Instant::now();
    let out = reg.scan(&dev, &req, &AtomicBool::new(false), &mut |_| {}).map_err(|e| e.message)?;
    let img = &out.pages[0];
    eprintln!("{}x{} in {:.1} s via {}", img.width, img.height, t.elapsed().as_secs_f64(), out.route.transport.label());
    if let Some(path) = opt("--save") {
        let rgb: Vec<u16> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        shinscan_image::save_png8(Path::new(path), img.width, img.height, &rgb)?;
        eprintln!("saved {path}");
    }
    report(img, dpi as f32)
}

fn straighten(path: &str, dpi: f32, save: Option<&String>) -> Result<(), String> {
    let img = load(path)?;
    let t = std::time::Instant::now();
    let fit = shinscan_image::find_page(&img);
    let found = t.elapsed();
    let out = shinscan_image::straighten(&img, &fit);
    eprintln!("found {fit:?} in {:.0} ms, straightened {}x{} -> {}x{} in {:.0} ms", found.as_secs_f64() * 1000.0, img.width, img.height, out.width, out.height, (t.elapsed() - found).as_secs_f64() * 1000.0);
    if let Some(p) = save {
        let rgb: Vec<u16> = out.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        shinscan_image::save_png8(Path::new(p), out.width, out.height, &rgb)?;
    }
    report(&out, dpi)
}

fn clean(path: &str, dpi: f32, center: bool, save: Option<&String>) -> Result<(), String> {
    let mut img = load(path)?;
    let t = std::time::Instant::now();
    if std::env::args().any(|a| a == "--stains") {
        eprintln!("removed {} stains", shinscan_image::remove_stains(&mut img, dpi));
    }
    let c = shinscan_image::clean_document(&mut img);
    let t1 = t.elapsed();
    let specks = if std::env::args().any(|a| a == "--specks") { shinscan_image::remove_specks(&mut img, dpi) } else { 0 };
    eprintln!("removed {specks} specks");
    let moved = if center { shinscan_image::center_content(&mut img, dpi) } else { None };
    eprintln!("clean {c:?} in {:.0} ms; centre {moved:?} in {:.0} ms", t1.as_secs_f64() * 1000.0, (t.elapsed() - t1).as_secs_f64() * 1000.0);
    if let Some(p) = save {
        let rgb: Vec<u16> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        shinscan_image::save_png8(Path::new(p), img.width, img.height, &rgb)?;
    }
    if std::env::args().any(|a| a == "--no-report") {
        return Ok(());
    }
    report(&img, dpi)
}

/// The app's receipt flow: crop to edges, clean, despeckle, place on A4 at actual size, Auto
/// levels; writes OUT.png and OUT.pdf.
fn receipt(path: &str, dpi: f32, out: &str) -> Result<(), String> {
    let mut img = load(path)?;
    let t = std::time::Instant::now();
    let opts = shinscan_image::PageOptions { straighten: false, crop: true, ..Default::default() };
    let fit = shinscan_image::find_page_with(&img, opts);
    if !fit.is_noop(&img) {
        img = shinscan_image::straighten(&img, &fit);
    }
    eprintln!("tilt {:.2}°, edges found {:?}", fit.measured_deg, fit.edges);
    let item = shinscan_image::find_item(&img, dpi);
    eprintln!("item {item:?} = {:?} mm", item.map(|i| ((i.rect[2] - i.rect[0]) as f32 / dpi * 25.4, (i.rect[3] - i.rect[1]) as f32 / dpi * 25.4)));
    let cleaned = shinscan_image::clean_document(&mut img);
    let specks = shinscan_image::remove_specks(&mut img, dpi);
    let bounds = shinscan_image::content_bounds(&img, dpi);
    let placed = shinscan_image::place_on_paper(&mut img, dpi, (210.0, 297.0), item.map(|i| i.rect));
    let mut tone = shinscan_image::Tone { invert: false, ..Default::default() };
    if let Some(l) = shinscan_image::auto_levels(&img, &tone) {
        tone.levels = l;
    }
    eprintln!("clean {:?}, {specks} specks, content {:?}, {placed:?}, levels {:?} in {} ms", cleaned.map(|c| c.black), bounds, tone.levels, t.elapsed().as_millis());
    let rgb = shinscan_image::develop_rgb16(&img, &tone);
    shinscan_image::save_png8(Path::new(&format!("{out}.png")), img.width, img.height, &rgb)?;
    shinscan_image::save_pdf(Path::new(&format!("{out}.pdf")), img.width, img.height, &rgb, dpi)?;
    eprintln!("{}×{} px; wrote {out}.png and {out}.pdf ({} KB)", img.width, img.height, std::fs::metadata(format!("{out}.pdf")).map(|m| m.len() / 1024).unwrap_or(0));
    Ok(())
}
