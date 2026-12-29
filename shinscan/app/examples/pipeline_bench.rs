//! Times every step a page goes through, one step at a time, and fingerprints each result, so a
//! speed-up that changes a single pixel shows.
//!
//! ```text
//! cargo run --release -p shinscan --example pipeline_bench -- [--input <folder of scans>]
//!     [--trials 3] [--only <text>] [--pages <text>] [--json <file>]
//! ```
//!
//! Per step: median wall time, CPU time (all threads), the most memory the step added, the size
//! of a written file, and a checksum of the *decoded* result (a file may be packed differently and
//! still hold the same pixels). Without `--input` it uses drawn pages: text, a photo and noise, at
//! 300 and 600 dpi.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use shinscan::bench_api as app;
use shinscan_image::*;

/// Counts live and peak bytes.
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
fn grew(n: usize) {
    PEAK.fetch_max(LIVE.fetch_add(n, Relaxed) + n, Relaxed);
}
// SAFETY: every call is passed on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grew(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        grew(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        grew(n);
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static ALLOC: Counting = Counting;

#[cfg(windows)]
fn cpu_ms() -> f64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
    // SAFETY: four valid out pointers; FILETIME has the size and layout of two u32.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    (k + u) as f64 / 1e4
}
#[cfg(not(windows))]
fn cpu_ms() -> f64 {
    0.0
}

struct Fixture {
    name: String,
    img: Image16,
    dpi: f32,
    meta: SourceFacts,
}

fn noise(i: usize) -> i32 {
    let mut h = (i as u32).wrapping_mul(374_761_393);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) % 5) as i32 - 2
}

fn facts(dpi: f32) -> SourceFacts {
    SourceFacts {
        dpi_x: dpi,
        dpi_y: dpi,
        dpi_provenance: DpiProvenance::Header,
        requested_dpi: None,
        bits_per_sample: 8,
        depth_provenance: DepthProvenance::Header,
        requested_bits: None,
        color_model: SourceColorModel::Rgb,
        route: None,
        lossy_transport: false,
        source_note: None,
        pdf_page_mm: None,
        icc_profile: None,
    }
}

/// An A4 page with lines of marks like text, a photo, a colored stamp, dust and scanner noise.
fn drawn(dpi: f32) -> Image16 {
    let mm = dpi / 25.4;
    let (w, h) = ((210.0 * mm) as usize, (297.0 * mm) as usize);
    let mut data = vec![65535u16; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / mm, y as f32 / mm);
            let mut c = [246, 244, 238];
            let (line, col) = ((v - 25.0) / 5.0, (u - 20.0) / 2.1);
            if (20.0..190.0).contains(&u) && (25.0..170.0).contains(&v) {
                let glyph = (line as usize * 131 + col as usize * 17) % 11;
                let (gx, gy) = (col.fract(), line.fract());
                let tall = glyph % 3 == 0;
                let body = (if tall { 0.1 } else { 0.28 }..0.62).contains(&gy);
                let stem = (0.12..0.3).contains(&gx) || (glyph % 2 == 0 && (0.6..0.78).contains(&gx));
                let bar = (0.12..0.78).contains(&gx) && ((gy - 0.33).abs() < 0.04 || (glyph > 5 && (gy - 0.58).abs() < 0.04));
                if glyph != 1 && body && (stem || bar) {
                    c = [38, 36, 40];
                }
            }
            if (120.0..185.0).contains(&u) && (185.0..260.0).contains(&v) {
                let s = ((u * 0.31).sin() + (v * 0.23).cos()) * 50.0;
                c = [(120.0 + s) as i32, (100.0 + s * 0.6) as i32, (90.0 - s * 0.8) as i32];
            }
            let ring = ((u - 60.0).hypot(v - 220.0) - 18.0).abs();
            if ring < 0.8 {
                c = [190, 40, 50];
            }
            if (u % 23.7).hypot((v - 176.0) % 31.3) < 0.15 {
                c = [90, 90, 90];
            }
            let i = y * w + x;
            for k in 0..3 {
                data[i * 4 + k] = (c[k] + noise(i * 3 + k)).clamp(0, 255) as u16 * 257;
            }
        }
    }
    Image16 { width: w as u32, height: h as u32, data, srgb: true }
}

/// The same page as if scanned at twice the resolution, with fresh scanner noise.
fn doubled(img: &Image16) -> Image16 {
    let rgb: Vec<u16> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let (w, h) = (img.width * 2, img.height * 2);
    let big = resample_rgb16(img.width, img.height, &rgb, w, h, ResampleMethod::Lanczos3AntiRing);
    let mut data = vec![65535u16; big.len() / 3 * 4];
    for (i, (d, s)) in data.chunks_exact_mut(4).zip(big.chunks_exact(3)).enumerate() {
        for k in 0..3 {
            d[k] = ((s[k] / 257) as i32 + noise(i * 3 + k)).clamp(0, 255) as u16 * 257;
        }
    }
    Image16 { width: w, height: h, data, srgb: true }
}

/// The time a step measured itself, when only part of its work counts.
fn own_time<T: 'static>(out: &T) -> Option<std::time::Duration> {
    (out as &dyn std::any::Any).downcast_ref::<((Arc<NativeImage>, String), std::time::Duration)>().map(|o| o.1)
}

struct Bench {
    trials: usize,
    only: String,
    fixture: String,
    rows: Vec<serde_json::Value>,
}

/// What a step made: a checksum of it and, for files, the size.
struct Out(u32, u64);

impl From<&Arc<NativeImage>> for Out {
    fn from(i: &Arc<NativeImage>) -> Out {
        (&i.to_rgba16().unwrap()).into()
    }
}
impl From<&Image16> for Out {
    fn from(i: &Image16) -> Out {
        Out(crc32_bytes(i.bytes()) ^ i.width, 0)
    }
}
fn text(d: impl std::fmt::Debug) -> Out {
    Out(crc32_bytes(format!("{d:?}").as_bytes()), 0)
}

impl Bench {
    /// `setup` isn't timed; neither is `check`.
    fn run<S, T: 'static>(&mut self, name: &str, setup: impl Fn() -> S, f: impl Fn(S) -> T, check: impl Fn(&T) -> Out) {
        if !name.contains(&self.only) {
            return;
        }
        let (mut wall, mut cpu, mut peak) = (Vec::new(), Vec::new(), 0);
        let mut sum = None;
        for trial in 0..=self.trials {
            let s = setup();
            let live = LIVE.load(Relaxed);
            PEAK.store(live, Relaxed);
            let (c, t) = (cpu_ms(), Instant::now());
            let out = f(s);
            let ms = own_time(&out).unwrap_or(t.elapsed()).as_secs_f64() * 1e3;
            // The first run only warms up, unless a step is so slow that this doesn't matter.
            if trial > 0 || ms > 1500.0 {
                wall.push(ms);
                cpu.push(cpu_ms() - c);
            }
            peak = peak.max(PEAK.load(Relaxed).saturating_sub(live));
            if sum.is_none() {
                sum = Some(check(&out));
            }
            if wall.len() >= self.trials || wall.iter().sum::<f64>() > 6000.0 {
                break;
            }
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let (w, c, Out(crc, bytes)) = (median(&mut wall), median(&mut cpu), sum.unwrap());
        let mib = peak as f64 / 1048576.0;
        println!("{:<14} {:<34} {w:>9.1} ms  cpu {c:>9.0}  +{mib:>7.1} MiB  {crc:08x} {bytes}", self.fixture, name);
        self.rows.push(serde_json::json!({ "page": self.fixture, "step": name, "ms": w, "min_ms": wall[0], "cpu_ms": c, "peak_mib": mib, "crc": format!("{crc:08x}"), "bytes": bytes }));
    }
}

/// The checksum of a written file's pixels.
fn file_out(path: &Path) -> Out {
    let bytes = std::fs::read(path).unwrap();
    let crc = match path.extension().and_then(|e| e.to_str()) {
        Some("tif") => Out::from(&load_tiff(path).unwrap()).0,
        Some("png") => {
            let mut dec = png::Decoder::new(std::io::Cursor::new(&bytes));
            dec.set_transformations(png::Transformations::IDENTITY);
            let mut r = dec.read_info().unwrap();
            let mut buf = vec![0; r.output_buffer_size().unwrap()];
            r.next_frame(&mut buf).unwrap();
            crc32_bytes(&buf)
        }
        Some("pdf") => pdf_pixels(&bytes),
        _ => crc32_bytes(&bytes),
    };
    Out(crc, bytes.len() as u64)
}

/// Unpacks every Flate image in a PDF, with the PNG predictors undone, so it doesn't matter
/// how a stream was packed.
fn pdf_pixels(b: &[u8]) -> u32 {
    let find = |from: usize, what: &[u8]| b[from..].windows(what.len()).position(|w| w == what).map(|i| from + i);
    let mut all = Vec::new();
    let mut at = 0;
    while let Some(s) = find(at, b"/Subtype /Image") {
        let start = find(s, b"stream\n").unwrap() + 7;
        let end = find(start, b"\nendstream").unwrap();
        let head = String::from_utf8_lossy(&b[s..start]).to_string();
        at = end;
        if !head.contains("/FlateDecode") {
            all.extend_from_slice(&b[start..end]);
            continue;
        }
        let raw = zlib_decompress(&b[start..end], 0).unwrap();
        if head.contains("/Predictor") {
            let num = |k: &str| head.split(k).nth(1).unwrap().split_whitespace().next().unwrap().parse::<usize>().unwrap();
            let (stride, bpp) = (num("/Columns ") * num("/Colors "), num("/Colors "));
            let mut prev = vec![0u8; stride];
            for row in raw.chunks_exact(stride + 1) {
                let mut cur = row[1..].to_vec();
                for i in 0..stride {
                    let left = if i >= bpp { cur[i - bpp] } else { 0 };
                    let corner = if i >= bpp { prev[i - bpp] } else { 0 };
                    cur[i] = cur[i].wrapping_add(match row[0] {
                        0 => 0,
                        1 => left,
                        2 => prev[i],
                        3 => ((left as u16 + prev[i] as u16) / 2) as u8,
                        4 => {
                            let (a, b, c) = (left as i32, prev[i] as i32, corner as i32);
                            let p = a + b - c;
                            let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                            if pa <= pb && pa <= pc { left } else if pb <= pc { prev[i] } else { corner }
                        }
                        t => panic!("PNG filter {t} not expected"),
                    });
                }
                all.extend_from_slice(&cur);
                prev = cur;
            }
        } else {
            all.extend_from_slice(&raw);
        }
    }
    crc32_bytes(&all)
}

fn steps(b: &mut Bench, fx: &Fixture, dir: &Path) {
    let (img, dpi) = (&fx.img, fx.dpi);
    b.fixture = fx.name.clone();
    let copy = || img.clone();
    let edit = |b: &mut Bench, name: &str, f: &dyn Fn(&mut Image16)| {
        b.run(name, copy, |mut i| { f(&mut i); i }, |i| i.into());
    };

    // Arriving pages.
    let native = Arc::new(NativeImage::from_rgba16_with_facts(img, &fx.meta));
    b.run("in: compact", || (), |_| NativeImage::from_rgba16_with_facts(img, &fx.meta), |n| Out(crc32_bytes(&n.bytes), n.bytes.len() as u64));
    b.run("in: expand", || (), |_| native.to_rgba16().unwrap(), |i| i.into());
    b.run("in: thumbnail (compact)", || (), |_| native.reduce(320), |i| i.into());
    b.run("in: thumbnail (page)", || (), |_| reduce(img, 320), |i| i.into());
    let id = std::cell::Cell::new(0);
    let fresh = || {
        id.set(id.get() + 1);
        let d = dir.join(format!("o{}", id.get()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    };
    b.run("save original, checked", fresh, |d| app::save_original(&native, &fx.meta, &d, 1).unwrap(), |p| file_out(p));
    let master = app::save_original(&native, &fx.meta, &fresh(), 1).unwrap();
    let crc = crc32_file(&master).unwrap();
    b.run("reload original", || (), |_| load_master_native(&master, native.size(), Some(crc), true).unwrap().0, |n| Out(crc32_bytes(&n.bytes), 0));

    // The same page as a 16-bit scan, with noise in the low bits as a real one has.
    if ["save 16-bit original", "reload 16-bit original"].iter().any(|n| n.contains(&b.only)) {
        let mut deep = img.clone();
        for (i, v) in deep.data.iter_mut().enumerate().filter(|(i, _)| i % 4 != 3) {
            *v ^= (noise(i) + 2) as u16 * 13;
        }
        let meta = SourceFacts { bits_per_sample: 16, ..fx.meta.clone() };
        let deep = NativeImage::from_rgba16_with_facts(&deep, &meta);
        b.run("save 16-bit original", fresh, |d| app::save_original(&deep, &meta, &d, 1).unwrap(), |p| file_out(p));
        let master = app::save_original(&deep, &meta, &fresh(), 1).unwrap();
        let crc = crc32_file(&master).unwrap();
        b.run("reload 16-bit original", || (), |_| load_master_native(&master, deep.size(), Some(crc), true).unwrap().0, |n| Out(crc32_bytes(&n.bytes), 0));
    }

    // Finding things.
    let page = PageOptions { straighten: true, crop: true, ..Default::default() };
    b.run("find: ink", || (), |_| ink(&*native), |d| text(d));
    b.run("find: page edges", || (), |_| fit_scan(&*native, dpi, page), |d| text(d));
    b.run("find: items", || (), |_| suggest_area(&*native, dpi), |d| text(d));
    b.run("find: content", || (), |_| content_bounds(&*native, dpi), |d| text(d));
    b.run("find: which way up", || (), |_| upright(&*native, dpi), |d| text(d));

    // Single fixes.
    let fit = PageFit { measured_deg: 0.7, angle_deg: 0.7, crop: [20.0, 20.0, img.width as f32 - 20.0, img.height as f32 - 20.0], edges: [true; 4] };
    b.run("fix: straighten", || (), |_| straighten(&*native, &fit), |i| i.into());
    b.run("fix: straighten, full depth", || (), |_| straighten(img, &fit), |i| i.into());
    b.run("fix: quarter turn", || (), |_| Arc::new(native.rotate_quarters(1)), |i| i.into());
    b.run("fix: gray", || (), |_| Arc::new(native.gray().unwrap()), |i| i.into());
    edit(b, "fix: borders", &|i| { clean_borders(i, dpi); });
    edit(b, "fix: paper white, ink black", &|i| { clean_document(i); });
    let mut clean = img.clone();
    clean_document(&mut clean);
    b.run("fix: specks", || clean.clone(), |mut i| { remove_dust(&mut i, dpi); i }, |i| i.into());
    edit(b, "fix: stains", &|i| { remove_stains(i, dpi); });
    edit(b, "fix: black and white", &|i| to_black_and_white(i, dpi));
    edit(b, "filter: sharpen", &|i| apply_filters(i, Filters { sharpen: 1, ..Default::default() }, dpi));
    edit(b, "filter: grain", &|i| apply_filters(i, Filters { grain: 1, ..Default::default() }, dpi));
    edit(b, "filter: descreen", &|i| apply_filters(i, Filters { descreen: true, ..Default::default() }, dpi));

    // Whole recipes, as picked in the app.
    let doc = PageOptions { paper: Some((210.0, 297.0)), sheet_mode: SheetMode::Blend, clean: true, despeckle: true, upright: true, ..page };
    let recipes = [
        ("page: new, no fixes", None),
        ("page: Document", Some(doc)),
        ("page: Text", Some(PageOptions { color: OutputColor::Gray, filters: Filters { sharpen: 1, ..Default::default() }, ..doc })),
        ("page: Magazine", Some(PageOptions { clean: false, despeckle: false, upright: false, filters: Filters { descreen: true, ..Default::default() }, ..doc })),
        ("page: B&W with stains", Some(PageOptions { color: OutputColor::BlackAndWhite, stains: true, ..doc })),
    ];
    for (name, opts) in recipes {
        b.run(name, || (), |_| app::render_page(&native, opts, dpi), |(i, r)| Out(Out::from(i).0 ^ crc32_bytes(r.as_bytes()), 0));
    }

    // What a new scan feels like: its first picture is made while its original is being saved.
    b.run(
        "page: new, during a save",
        fresh,
        |d| {
            std::thread::scope(|s| {
                let save = s.spawn(|| app::save_original(&native, &fx.meta, &d, 1).unwrap());
                std::thread::sleep(std::time::Duration::from_millis(20));
                let t = Instant::now();
                let out = app::render_page(&native, None, dpi);
                let ms = t.elapsed();
                save.join().unwrap();
                (out, ms)
            })
        },
        |((i, r), _)| Out(Out::from(i).0 ^ crc32_bytes(r.as_bytes()), 0),
    );

    // Tone and export of the finished Document page.
    let done = app::render_page(&native, Some(doc), dpi).0;
    let plain = Tone { invert: false, srgb_input: true, ..Default::default() };
    let toned = Tone { exposure: 0.1, gamma: 1.1, black: 0.02, curve: Curve::new(&[[0.0, 0.0], [0.4, 0.35], [1.0, 1.0]]), ..plain };
    let hash = |v: &[u16]| Out(crc32_bytes(bytemuck::cast_slice(v)), 0);
    b.run("tone: plain", || (), |_| develop_rgb16(&done, &plain), |v| hash(v));
    b.run("tone: edited", || (), |_| develop_rgb16(&done, &toned), |v| hash(v));
    b.run("tone: histogram", || (), |_| histogram(&done, &toned), |v| Out(crc32_bytes(bytemuck::cast_slice(v)), 0));
    let film = synthetic_negative(img.width, img.height);
    b.run("tone: film negative", || (), |_| develop_rgb16(&film, &Tone::default()), |v| hash(v));
    b.run("film: sharpen", || film.clone(), |mut i| { apply_filters(&mut i, Filters { sharpen: 1, negative: true, ..Default::default() }, dpi); i }, |i| i.into());
    drop(film);

    use ExportEncoding as E;
    use ExportFormat as F;
    let half = ExportDpi::Max((dpi / 2.0) as u32);
    let cases = [
        ("export: PDF", F::Pdf, E::MatchPage, ExportDpi::Original, plain, &done),
        ("export: PDF, edited tone", F::Pdf, E::MatchPage, ExportDpi::Original, toned, &done),
        ("export: PDF, half resolution", F::Pdf, E::MatchPage, half, plain, &done),
        ("export: PDF, black and white", F::Pdf, E::Bw1, ExportDpi::Original, plain, &done),
        ("export: PNG", F::Png, E::MatchPage, ExportDpi::Original, plain, &done),
        ("export: TIFF 16-bit", F::Tiff, E::Rgb16, ExportDpi::Original, plain, &done),
        ("export: JPEG", F::Jpeg, E::MatchPage, ExportDpi::Original, plain, &done),
    ];
    let raw = native.clone();
    let cases = cases.into_iter().chain([("export: PDF, untouched scan", F::Pdf, E::MatchPage, ExportDpi::Original, plain, &raw)]);
    for (name, format, encoding, res, tone, src) in cases {
        let opts = ExportOptions { format, encoding, dpi: res, ..Default::default() };
        b.run(name, fresh, |d| app::export_image(src.clone(), dpi, tone, &d.join("page").with_extension(format.ext()), opts).unwrap().remove(0), |p| file_out(p));
    }
    for (name, dpi_out) in [("export: PDF, 6 pages", ExportDpi::Original), ("export: PDF, 6 pages, half", half)] {
        let opts = ExportOptions { format: F::Pdf, encoding: E::MatchPage, dpi: dpi_out, ..Default::default() };
        let pages: Vec<_> = (0..6).map(|i| if i % 2 == 0 { done.clone() } else { raw.clone() }).collect();
        b.run(name, fresh, |d| app::export_images(&pages, dpi, plain, &d.join("pages.pdf"), opts).unwrap().remove(0), |p| file_out(p));
    }
    // Pages dropped from memory: reloaded, rendered and written, one after the other or overlapped.
    let half = ExportOptions { format: F::Pdf, encoding: E::MatchPage, dpi: half, ..Default::default() };
    let full = ExportOptions { dpi: ExportDpi::Original, ..half };
    for (name, page, opts) in [("scans", None, full), ("Documents", Some(doc), full), ("Documents, half", Some(doc), half)] {
        for (how, budget) in [("in turn", 1), ("overlapped", 2 << 30)] {
            let scans = vec![(master.clone(), crc); 4];
            b.run(&format!("batch: 4 {name}, {how}"), fresh, |d| app::export_scans(&scans, native.size(), dpi, page, &d.join("pages.pdf"), opts, budget).unwrap().remove(0), |p| file_out(p));
        }
    }
}

fn main() {
    let (mut input, mut json, mut trials, mut only, mut pages) = (None, None, 3, String::new(), String::new());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let v = args.next().unwrap_or_else(|| panic!("{a} needs a value"));
        match a.as_str() {
            "--input" => input = Some(PathBuf::from(v)),
            "--json" => json = Some(v),
            "--trials" => trials = v.parse().unwrap(),
            "--only" => only = v,
            "--pages" => pages = v,
            _ => panic!("unknown option {a}"),
        }
    }
    let mut fixtures = Vec::new();
    let mut add = |name: &str, make: &dyn Fn() -> (Image16, f32)| {
        for (name, double) in [(name.to_string(), false), (format!("{name}@2x"), true)] {
            if name.contains(&pages) {
                let (img, dpi) = make();
                let (img, dpi) = if double { (doubled(&img), dpi * 2.0) } else { (img, dpi) };
                fixtures.push(Fixture { name, img, dpi, meta: facts(dpi) });
            }
        }
    };
    if let Some(dir) = input {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "png")).collect();
        files.sort();
        for f in files {
            add(&f.file_stem().unwrap().to_string_lossy(), &|| {
                let mut head = [0u8; 24];
                std::fs::File::open(&f).unwrap().read_exact(&mut head).unwrap();
                let at = |i: usize| u32::from_be_bytes(head[i..i + 4].try_into().unwrap());
                let (n, m) = load_master_native(&f, (at(16), at(20)), None, true).unwrap();
                (n.to_rgba16().unwrap(), m.dpi_x)
            });
        }
    } else {
        add("drawn", &|| (drawn(300.0), 300.0));
    }
    let dir = std::env::temp_dir().join(format!("shinscan-pipeline-bench-{}", std::process::id()));
    let mut b = Bench { trials, only, fixture: String::new(), rows: Vec::new() };
    for fx in &fixtures {
        steps(&mut b, fx, &dir);
    }
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(path) = json {
        std::fs::write(path, serde_json::to_string_pretty(&b.rows).unwrap()).unwrap();
    }
}
