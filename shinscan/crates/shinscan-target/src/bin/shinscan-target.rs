//! shinscan-target pdf OUT.pdf
//! shinscan-target feeder OUT.pdf
//! shinscan-target analyse IMAGE.(png|jpg|bmp|tif) [DPI]
//! shinscan-target receipt IMAGE DPI OUT   (straighten, crop, clean, specks, place on A4, auto levels → OUT.png + OUT.pdf)
//! shinscan-target scan [DPI] [--bits 8|16] [--save OUT.(png|tif)]   (first real scanner, flatbed)
//! shinscan-target straighten IMAGE DPI [--save OUT.png]
//! shinscan-target clean IMAGE DPI [--center] [--specks] [--stains] [--save OUT.png]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use shinscan_devices::{Backend, ColorMode, Registry, ScanRequest, Source, SourceFacts};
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
        Some("analyse") if args.len() == 2 || args.len() == 3 => {
            load_with_meta(&args[1]).and_then(|(img, meta)| {
                let dpi = match args.get(2) {
                    Some(arg) => {
                        let d: f32 = arg.parse().map_err(|_| "DPI must be a number".to_string())?;
                        if !meta.is_assumed() && (meta.dpi() - d).abs() > 1.5 {
                            eprintln!("note: image header reports {}, overriding with {d} dpi", meta.dpi_label());
                        }
                        d
                    }
                    None => {
                        eprintln!("source metadata: {}", meta.detail_label());
                        meta.dpi()
                    }
                };
                report(&img, dpi)
            })
        }
        Some("scan") => scan(&args[1..]),
        Some("clean") if args.len() >= 3 => clean(&args[1], args[2].parse().unwrap_or(300.0), args.iter().any(|a| a == "--center"), args.iter().position(|a| a == "--save").and_then(|i| args.get(i + 1))),
        Some("receipt") if args.len() >= 4 => receipt(&args[1], args[2].parse().unwrap_or(300.0), &args[3]),
        Some("straighten") if args.len() >= 3 => straighten(&args[1], args[2].parse().map_err(|_| "DPI must be a number".to_string()).unwrap_or(300.0), args.get(4).filter(|_| args[3] == "--save")),
        _ => Err("usage: shinscan-target pdf OUT.pdf | feeder OUT.pdf | analyse IMAGE [DPI] | scan [DPI] [--bits 8|16] [--save OUT.(png|tif)] | straighten IMAGE DPI [--save OUT.png]".into()),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn load_with_meta(path: &str) -> Result<(Image16, SourceFacts), String> {
    let p = Path::new(path);
    match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("tif" | "tiff") => shinscan_image::load_tiff_with_meta(p),
        _ => shinscan_devices::decode_with_meta(&std::fs::read(p).map_err(|e| format!("{path}: {e}"))?).map_err(|e| e.message),
    }
}

fn load(path: &str) -> Result<Image16, String> {
    load_with_meta(path).map(|(img, _)| img)
}

fn report(img: &Image16, dpi: f32) -> Result<(), String> {
    println!("{}", shinscan_target::analyse(img, dpi, &shinscan_target::layout())?);
    Ok(())
}

/// Saves a captured or processed image preserving depth (16-bit PNG/TIFF when > 8 bits or
/// samples are not exact 8-bit multiples of 257) and recording physical DPI density.
fn save_with_depth_and_dpi(path: &Path, img: &Image16, bits: u8, dpi: f32) -> Result<(), String> {
    let rgb: Vec<u16> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let is_tiff = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    let eight_bit_exact = bits <= 8 && rgb.iter().all(|&v| v % 257 == 0);
    if is_tiff {
        shinscan_image::save_tiff16_dpi(path, img.width, img.height, &rgb, Some(dpi))
    } else if eight_bit_exact {
        shinscan_image::save_png8_dpi(path, img.width, img.height, &rgb, Some(dpi))
    } else {
        shinscan_image::save_png16_dpi(path, img.width, img.height, &rgb, Some(dpi))
    }
}

fn scan(args: &[String]) -> Result<(), String> {
    let dpi: u32 = args.first().and_then(|a| a.parse().ok()).unwrap_or(300);
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    let bits: u8 = opt("--bits").and_then(|b| b.parse().ok()).unwrap_or(8);
    let mut backends: Vec<Arc<dyn Backend>> = vec![Arc::new(shinscan_devices::escl::EsclBackend::default())];
    #[cfg(windows)]
    {
        backends.push(Arc::new(shinscan_devices::twain::TwainBackend));
        backends.push(Arc::new(shinscan_devices::wia::WiaBackend));
    }
    let reg = Registry::new(backends);
    let dev = reg.discover(Duration::from_secs(2)).into_iter().next().ok_or("no scanner found")?;
    let (caps, _) = reg.capabilities(&dev).map_err(|e| e.message)?;
    let fb = caps.sources.iter().find(|s| s.source == Source::Flatbed).ok_or("no flatbed")?;
    let req = ScanRequest { source: Source::Flatbed, resolution: dpi, color_mode: ColorMode::Color, bit_depth: bits, area_mm: None };
    if !fb.allows(&req) {
        return Err(format!(
            "{} flatbed does not support {dpi} dpi {bits}-bit color (resolutions: {:?}, color bit depths: {:?})",
            dev.name(),
            fb.resolutions,
            fb.bit_depths_for(ColorMode::Color)
        ));
    }
    eprintln!("scanning the chart on {} at {dpi} dpi ({bits}-bit)...", dev.name());
    let t = std::time::Instant::now();
    let out = reg.scan(&dev, &req, &AtomicBool::new(false), &mut |_| {}).map_err(|e| e.message)?;
    let img = &out.pages[0].to_rgba16()?;
    let meta = out.page_meta.first().cloned().unwrap_or_else(|| SourceFacts::from_request(dpi, bits, shinscan_image::SourceColorModel::Rgb, out.route.transport.label()));
    eprintln!(
        "{}x{} in {:.1} s via {} ({})",
        img.width,
        img.height,
        t.elapsed().as_secs_f64(),
        out.route.transport.label(),
        meta.detail_label()
    );
    if let Some(path) = opt("--save") {
        let out_path = Path::new(path);
        save_with_depth_and_dpi(out_path, img, meta.bits_per_sample, meta.dpi())?;
        eprintln!("saved {path} ({}-bit, {:.0} dpi)", if meta.bits_per_sample > 8 { 16 } else { 8 }, meta.dpi());
    }
    report(img, meta.dpi())
}

fn straighten(path: &str, dpi: f32, save: Option<&String>) -> Result<(), String> {
    let img = load(path)?;
    let t = std::time::Instant::now();
    let fit = shinscan_image::find_page(&img);
    let found = t.elapsed();
    let out = shinscan_image::straighten(&img, &fit);
    eprintln!("found {fit:?} in {:.0} ms, straightened {}x{} -> {}x{} in {:.0} ms", found.as_secs_f64() * 1000.0, img.width, img.height, out.width, out.height, (t.elapsed() - found).as_secs_f64() * 1000.0);
    if let Some(p) = save {
        save_with_depth_and_dpi(Path::new(p), &out, 8, dpi)?;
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
    let specks = if std::env::args().any(|a| a == "--specks") { shinscan_image::remove_dust(&mut img, dpi) } else { 0 };
    eprintln!("removed {specks} specks");
    let moved = if center { shinscan_image::center_content(&mut img, dpi) } else { None };
    eprintln!("clean {c:?} in {:.0} ms; centre {moved:?} in {:.0} ms", t1.as_secs_f64() * 1000.0, (t.elapsed() - t1).as_secs_f64() * 1000.0);
    if let Some(p) = save {
        save_with_depth_and_dpi(Path::new(p), &img, 8, dpi)?;
    }
    if std::env::args().any(|a| a == "--no-report") {
        return Ok(());
    }
    report(&img, dpi)
}

/// The app's receipt flow: straighten by the printing, crop to edges, clean, despeckle, place on A4 at actual size, Auto
/// levels; writes OUT.png and OUT.pdf.
fn receipt(path: &str, dpi: f32, out: &str) -> Result<(), String> {
    let mut img = load(path)?;
    let t = std::time::Instant::now();
    let opts = shinscan_image::PageOptions { straighten: true, crop: true, profile: shinscan_image::ItemProfile::Receipt, ..Default::default() };
    let (fit, outlined) = shinscan_image::fit_scan(&img, dpi, opts);
    if !fit.is_noop(&img) {
        img = shinscan_image::straighten(&img, &fit);
    }
    eprintln!("tilt {:.2}°, edges found {:?}", fit.measured_deg, fit.edges);
    // Cut to its outline already, or still to be found.
    let item = if outlined { None } else { shinscan_image::find_item(&img, dpi) };
    eprintln!("item {item:?} = {:?} mm", item.map(|i| ((i.rect[2] - i.rect[0]) as f32 / dpi * 25.4, (i.rect[3] - i.rect[1]) as f32 / dpi * 25.4)));
    let cleaned = shinscan_image::clean_document(&mut img);
    let specks = shinscan_image::remove_dust(&mut img, dpi);
    let bounds = shinscan_image::content_bounds(&img, dpi);
    let placed = shinscan_image::place_on_paper(&mut img, dpi, (210.0, 297.0), item.map(|i| i.rect));
    let mut tone = shinscan_image::Tone { invert: false, ..Default::default() };
    if let Some(l) = shinscan_image::auto_levels(&img, &tone) {
        tone.levels = l;
    }
    eprintln!("clean {:?}, {specks} specks, content {:?}, {placed:?}, levels {:?} in {} ms", cleaned.map(|c| c.black), bounds, tone.levels, t.elapsed().as_millis());
    let rgb = shinscan_image::develop_rgb16(&img, &tone);
    shinscan_image::save_png8_dpi(Path::new(&format!("{out}.png")), img.width, img.height, &rgb, Some(dpi))?;
    shinscan_image::save_pdf(Path::new(&format!("{out}.pdf")), img.width, img.height, &rgb, dpi)?;
    eprintln!("{}×{} px; wrote {out}.png and {out}.pdf ({} KB)", img.width, img.height, std::fs::metadata(format!("{out}.pdf")).map(|m| m.len() / 1024).unwrap_or(0));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_save_preserves_16_bit_samples_and_600_dpi_density() {
        let dir = std::env::temp_dir().join(format!("shinscan-target-16bit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png_path = dir.join("scan16.png");
        // Distinct low-byte 16-bit ramp that would be destroyed by 8-bit save_png8.
        let data = vec![
            1001, 2003, 3005, 65535,
            4007, 5009, 6011, 65535,
            7013, 8015, 9017, 65535,
            10019, 11021, 12023, 65535,
        ];
        let img = Image16 { width: 2, height: 2, data, srgb: true };
        save_with_depth_and_dpi(&png_path, &img, 16, 600.0).unwrap();
        let (reopened, meta) = load_with_meta(png_path.to_str().unwrap()).unwrap();
        assert_eq!(reopened.data, img.data, "16-bit PNG must preserve exact low-byte samples");
        assert_eq!(meta.bits_per_sample, 16);
        assert!((meta.dpi() - 600.0).abs() < 0.5, "got {} dpi", meta.dpi());
        assert_eq!(meta.dpi_provenance, shinscan_image::DpiProvenance::Header);
        std::fs::remove_dir_all(&dir).ok();
    }
}
