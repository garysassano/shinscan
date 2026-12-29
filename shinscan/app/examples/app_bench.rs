//! Reproducible whole-app benchmark runner exercising the real `shinscan-devices::Registry`,
//! `shinscan::jobs`, binder (`State`, `doc`, `page_state`), verified originals archive, GPU
//! residency estimator, and streaming exporters.
//!
//! Generates numbered, distinct pages on demand (never retaining input pages in the feeder) and
//! stops safely before memory exhaustion, recording the exact cutoff page if reached.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use shinscan::bench_api as app;
use shinscan_devices::{
    Backend, Capabilities, ColorMode, Error, ErrorKind, Found, Image16, Progress, Registry, Route,
    ScanRequest, Scanner, Source, SourceCaps, SourceColorModel, SourceFacts, Transport,
};
use shinscan_image::{NativeImage,
    DepthProvenance, DpiProvenance, ExportDpi, ExportEncoding, ExportFormat, ExportOptions,
    Filters, Mark, PageOptions, View,
};

struct Crc32(u32);
impl Crc32 {
    fn new() -> Self {
        Self(0xFFFF_FFFF)
    }
    fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u32;
            for _ in 0..8 {
                let mask = (self.0 & 1).wrapping_neg();
                self.0 = (self.0 >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    fn sum(&self) -> u32 {
        !self.0
    }
}

const BENCH_ADDR: &str = "shinscan-bench-feeder";

#[derive(Clone, Debug, Serialize)]
struct ScenarioConfig {
    name: String,
    pages: usize,
    dpi: u32,
    duplex: bool,
    profile: String,
    slow_disk_ms: u64,
    max_rss_mib: u64,
}

#[derive(Clone, Debug, Serialize)]
struct PageFixtureHash {
    page: usize,
    width: u32,
    height: u32,
    dpi_x: f32,
    dpi_y: f32,
    bits: u8,
    color: String,
    blank: bool,
    crc32: u32,
}

#[derive(Clone, Debug, Serialize)]
struct CutoffInfo {
    at_page: usize,
    reason: String,
    rss_mib: f64,
}

#[derive(Clone, Debug, Serialize)]
struct CaptureMetrics {
    pages_requested: usize,
    pages_delivered: usize,
    pages_in_binder: usize,
    skipped_blanks: usize,
    verified_originals: usize,
    failed_originals: usize,
    first_usable_ms: Option<f64>,
    first_verified_ms: Option<f64>,
    final_save_ms: f64,
    elapsed_ms: f64,
    cpu_ms: f64,
    queue_hwm_originals: usize,
    queue_hwm_renders: usize,
    tracked_bytes_by_owner: app::TrackedBytes,
    disk_originals_bytes: u64,
    disk_peak_bytes: u64,
    proc_write_bytes: u64,
    rss_mib: f64,
    private_mib: f64,
    peak_rss_mib: f64,
    helper_rss_mib: f64,
}

#[derive(Clone, Debug, Serialize)]
struct IdleMetrics {
    pages_in_binder: usize,
    resident_originals: usize,
    resident_renders: usize,
    tracked_bytes_by_owner: app::TrackedBytes,
    rss_mib: f64,
    private_mib: f64,
    peak_rss_mib: f64,
}

#[derive(Clone, Debug, Serialize)]
struct EditMetrics {
    ops_count: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    tracked_bytes_by_owner: app::TrackedBytes,
    peak_rss_mib: f64,
}

#[derive(Clone, Debug, Serialize)]
struct ZoomMetrics {
    steps: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    gpu_residency_est_bytes: u64,
    peak_rss_mib: f64,
}

#[derive(Clone, Debug, Serialize)]
struct ExportMetrics {
    format: String,
    dpi_policy: String,
    encoding: String,
    files_written: usize,
    export_bytes: u64,
    elapsed_ms: f64,
    cpu_ms: f64,
    binder_rss_before_mib: f64,
    peak_rss_mib: f64,
    export_delta_rss_mib: f64,
    peak_disk_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
struct PhasesReport {
    capture: CaptureMetrics,
    idle: IdleMetrics,
    edit: EditMetrics,
    zoom: ZoomMetrics,
    export: ExportMetrics,
}

#[derive(Clone, Debug, Serialize)]
struct BenchReport {
    scenario: ScenarioConfig,
    cutoff: Option<CutoffInfo>,
    fixture_batch_hash: String,
    fixture_pages: Vec<PageFixtureHash>,
    measured_vs_estimated: &'static str,
    phases: PhasesReport,
}

/// Page specification generated on demand per page index.
struct PageSpec {
    width: u32,
    height: u32,
    dpi_x: f32,
    dpi_y: f32,
    bits: u8,
    color: SourceColorModel,
    blank: bool,
    faint_back: bool,
}

fn page_spec(cfg: &ScenarioConfig, page_1based: usize) -> PageSpec {
    let a4 = |dpi: u32| -> (u32, u32) {
        let w = (210.0f32 / 25.4 * dpi as f32).round() as u32;
        let h = (297.0f32 / 25.4 * dpi as f32).round() as u32;
        (w, h)
    };
    let (base_w, base_h) = a4(cfg.dpi);
    match cfg.profile.as_str() {
        "rgb8" => PageSpec {
            width: base_w,
            height: base_h,
            dpi_x: cfg.dpi as f32,
            dpi_y: cfg.dpi as f32,
            bits: 8,
            color: SourceColorModel::Rgb,
            blank: false,
            faint_back: false,
        },
        "rgb16" | "stress1200" => PageSpec {
            width: base_w,
            height: base_h,
            dpi_x: cfg.dpi as f32,
            dpi_y: cfg.dpi as f32,
            bits: 16,
            color: SourceColorModel::Rgb,
            blank: false,
            faint_back: false,
        },
        "gray8" => PageSpec {
            width: base_w,
            height: base_h,
            dpi_x: cfg.dpi as f32,
            dpi_y: cfg.dpi as f32,
            bits: 8,
            color: SourceColorModel::Gray,
            blank: false,
            faint_back: false,
        },
        "gray16" => PageSpec {
            width: base_w,
            height: base_h,
            dpi_x: cfg.dpi as f32,
            dpi_y: cfg.dpi as f32,
            bits: 16,
            color: SourceColorModel::Gray,
            blank: false,
            faint_back: false,
        },
        "odd" => PageSpec {
            width: base_w | 1,
            height: base_h | 1,
            dpi_x: cfg.dpi as f32,
            dpi_y: cfg.dpi as f32,
            bits: 8,
            color: SourceColorModel::Rgb,
            blank: false,
            faint_back: false,
        },
        "unequal" => PageSpec {
            // Rotated unequal DPI (e.g. 600 × 300 or 300 × 150) keeping A4 physical extent.
            width: base_w,
            height: (base_h / 2).max(1),
            dpi_x: cfg.dpi as f32,
            dpi_y: (cfg.dpi as f32) * 0.5,
            bits: 8,
            color: SourceColorModel::Rgb,
            blank: false,
            faint_back: false,
        },
        // "mixed": cycles through RGB8, Gray8, RGB16, Gray16, odd width, unequal DPI;
        // on duplex, even pages include blank backs and faint show-through backs.
        _ => {
            if cfg.duplex && page_1based % 2 == 0 {
                let is_faint = (page_1based / 2) % 2 == 0;
                return PageSpec {
                    width: base_w,
                    height: base_h,
                    dpi_x: cfg.dpi as f32,
                    dpi_y: cfg.dpi as f32,
                    bits: 8,
                    color: SourceColorModel::Gray,
                    blank: !is_faint,
                    faint_back: is_faint,
                };
            }
            match (page_1based - 1) % 6 {
                0 => PageSpec {
                    width: base_w,
                    height: base_h,
                    dpi_x: cfg.dpi as f32,
                    dpi_y: cfg.dpi as f32,
                    bits: 8,
                    color: SourceColorModel::Rgb,
                    blank: false,
                    faint_back: false,
                },
                1 => PageSpec {
                    width: base_w,
                    height: base_h,
                    dpi_x: cfg.dpi as f32,
                    dpi_y: cfg.dpi as f32,
                    bits: 8,
                    color: SourceColorModel::Gray,
                    blank: false,
                    faint_back: false,
                },
                2 => PageSpec {
                    width: base_w,
                    height: base_h,
                    dpi_x: cfg.dpi as f32,
                    dpi_y: cfg.dpi as f32,
                    bits: 16,
                    color: SourceColorModel::Rgb,
                    blank: false,
                    faint_back: false,
                },
                3 => PageSpec {
                    width: base_w,
                    height: base_h,
                    dpi_x: cfg.dpi as f32,
                    dpi_y: cfg.dpi as f32,
                    bits: 16,
                    color: SourceColorModel::Gray,
                    blank: false,
                    faint_back: false,
                },
                4 => PageSpec {
                    width: base_w | 1,
                    height: base_h | 1,
                    dpi_x: cfg.dpi as f32,
                    dpi_y: cfg.dpi as f32,
                    bits: 8,
                    color: SourceColorModel::Rgb,
                    blank: false,
                    faint_back: false,
                },
                _ => PageSpec {
                    width: base_w,
                    height: (base_h / 2).max(1),
                    dpi_x: cfg.dpi as f32,
                    dpi_y: (cfg.dpi as f32) * 0.5,
                    bits: 8,
                    color: SourceColorModel::Rgb,
                    blank: false,
                    faint_back: false,
                },
            }
        }
    }
}

/// Deterministically generates one distinct numbered page on demand with:
/// - noisy paper background (250..=254)
/// - photo-like smooth gradient patch (and meaningful 16-bit low bytes when 16-bit)
/// - crisp text-like bars + tiny 1–2 px punctuation dots
/// - faint footer line at ~245
/// - one colored stamp in the bottom-right corner (on RGB pages)
/// - unique page-number binary bar strip at the top so every page has distinct pixels
fn generate_page(page_1based: usize, spec: &PageSpec) -> (Image16, SourceFacts, u32) {
    let w = spec.width as usize;
    let h = spec.height as usize;
    let mut data = vec![65_535u16; w * h * 4];
    let gray = spec.color != SourceColorModel::Rgb;
    let is_16 = spec.bits == 16;

    // Footer band (~92% down), photo patch (top-left quadrant), stamp (bottom-right),
    // unique page-index bars (top margin).
    let footer_y = (h * 92 / 100).min(h.saturating_sub(3));
    let photo_x0 = w / 10;
    let photo_x1 = (w * 45 / 100).max(photo_x0 + 1);
    let photo_y0 = h * 15 / 100;
    let photo_y1 = (h * 38 / 100).max(photo_y0 + 1);
    let stamp_x0 = w * 72 / 100;
    let stamp_x1 = (w * 86 / 100).max(stamp_x0 + 1);
    let stamp_y0 = h * 76 / 100;
    let stamp_y1 = (h * 84 / 100).max(stamp_y0 + 1);

    let mut crc = Crc32::new();

    for y in 0..h {
        let mut s = (page_1based as u32)
            .wrapping_mul(2654435761)
            .wrapping_add((y as u32).wrapping_mul(2246822519))
            ^ 0x9E37_79B9;
        let row = &mut data[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            let n0 = ((s >> 16) % 5) as u16;
            let px = &mut row[x * 4..x * 4 + 4];
            if spec.blank {
                let v = (252 + (n0 % 4)) * 257;
                px[0] = v;
                px[1] = v;
                px[2] = v;
                px[3] = 65_535;
                continue;
            }
            if spec.faint_back {
                let is_show = (w / 6..w * 5 / 6).contains(&x) && y % 90 < 12 && (x + page_1based * 17) % 36 < 16;
                let v = if is_show { 236 * 257 } else { (251 + n0) * 257 };
                px[0] = v;
                px[1] = v;
                px[2] = v;
                px[3] = 65_535;
                continue;
            }

            // Default: subtle paper noise 250..=254
            let (mut r, mut g, mut b) = if gray {
                let base = (250 + n0) * 257;
                let v = if is_16 { base.saturating_sub(((x + y + page_1based) % 211) as u16) } else { base };
                (v, v, v)
            } else {
                let r8 = 250 + n0;
                let g8 = 250 + (((s >> 21) % 5) as u16);
                let b8 = 250 + (((s >> 26) % 5) as u16);
                if is_16 {
                    let lo = ((x.wrapping_mul(7) + y.wrapping_mul(13) + page_1based * 31) % 251) as u16;
                    (
                        (r8 * 257).saturating_sub(lo),
                        (g8 * 257).saturating_sub(lo / 2),
                        (b8 * 257).saturating_sub(lo / 3),
                    )
                } else {
                    (r8 * 257, g8 * 257, b8 * 257)
                }
            };

            // Unique page-number binary strip in top margin
            if (h / 40..h / 28).contains(&y) && (w / 10..w * 9 / 10).contains(&x) {
                let bit_idx = ((x - w / 10) * 16) / (w * 8 / 10).max(1);
                if (page_1based >> (bit_idx & 15)) & 1 == 1 {
                    let ink = 28 * 257;
                    r = ink;
                    g = ink;
                    b = ink;
                }
            } else if (photo_y0..photo_y1).contains(&y) && (photo_x0..photo_x1).contains(&x) {
                // Smooth photo/gradient patch (meaningful 16-bit low bytes when 16-bit)
                let u = (x - photo_x0) as u32 * 65_535 / (photo_x1 - photo_x0) as u32;
                let v = (y - photo_y0) as u32 * 65_535 / (photo_y1 - photo_y0) as u32;
                if gray {
                    let val = ((u + v) / 2) as u16;
                    let q = if is_16 { val } else { (val / 257) * 257 };
                    r = q;
                    g = q;
                    b = q;
                } else {
                    let rv = (12_000 + u * 2 / 3).min(65_535) as u16;
                    let gv = (14_000 + v * 2 / 3).min(65_535) as u16;
                    let bv = (50_000u32.saturating_sub((u + v) / 4)) as u16;
                    if is_16 {
                        r = rv;
                        g = gv;
                        b = bv;
                    } else {
                        r = (rv / 257) * 257;
                        g = (gv / 257) * 257;
                        b = (bv / 257) * 257;
                    }
                }
            } else if !gray && (stamp_y0..stamp_y1).contains(&y) && (stamp_x0..stamp_x1).contains(&x) {
                // One distinct colored stamp (blue/red border + inner fill)
                let border = x < stamp_x0 + 6 || x + 6 >= stamp_x1 || y < stamp_y0 + 6 || y + 6 >= stamp_y1;
                if border || (x + y + page_1based) % 9 < 3 {
                    r = 28 * 257;
                    g = 64 * 257;
                    b = 196 * 257;
                }
            } else if (footer_y..footer_y + 3).contains(&y) && (w / 5..w * 4 / 5).contains(&x) {
                // Faint footer line at level 245
                let v = 245 * 257;
                r = v;
                g = v;
                b = v;
            } else if (h * 42 / 100..h * 72 / 100).contains(&y) && (w / 10..w * 9 / 10).contains(&x) {
                // Crisp text lines + tiny 1-2 px punctuation dots
                let line_y = y % 72;
                let word_x = (x + (y / 72) * 19 + page_1based * 11) % 44;
                if line_y < 14 && word_x < 22 {
                    let ink = 22 * 257;
                    r = ink;
                    g = ink;
                    b = ink;
                } else if (12..14).contains(&line_y) && (24..26).contains(&word_x) {
                    // Tiny decimal/period punctuation dot
                    let ink = 18 * 257;
                    r = ink;
                    g = ink;
                    b = ink;
                }
            }
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 65_535;
        }
        // Sample every 16th row plus first and last rows into CRC for fast deterministic fixture hash.
        if y == 0 || y + 1 == h || y % 16 == 0 {
            crc.update(bytemuck::cast_slice(row));
        }
    }

    let mut meta = SourceFacts {
        dpi_x: spec.dpi_x,
        dpi_y: spec.dpi_y,
        dpi_provenance: DpiProvenance::Confirmed,
        requested_dpi: Some(spec.dpi_x.round() as u32),
        bits_per_sample: spec.bits,
        depth_provenance: DepthProvenance::Confirmed,
        requested_bits: Some(spec.bits),
        color_model: spec.color,
        route: Some("Bench feeder".into()),
        lossy_transport: false,
        source_note: None,
        pdf_page_mm: None,
        icc_profile: None,
    };
    if (spec.dpi_x - spec.dpi_y).abs() > 0.5 {
        meta.source_note = Some(format!("unequal axes ({:.0}×{:.0} dpi)", spec.dpi_x, spec.dpi_y));
    }

    (Image16 { width: spec.width, height: spec.height, data, srgb: true }, meta, crc.sum())
}

struct SharedFeederState {
    hashes: Vec<PageFixtureHash>,
    cutoff: Option<CutoffInfo>,
}

struct BenchFeederBackend {
    cfg: ScenarioConfig,
    shared: Arc<Mutex<SharedFeederState>>,
}

impl Backend for BenchFeederBackend {
    fn transport(&self) -> Transport {
        Transport::Synthetic
    }

    fn discover(&self, _timeout: Duration) -> Vec<Found> {
        vec![Found {
            identity: format!("test:{BENCH_ADDR}"),
            make: "ShinScan".into(),
            model: "Bench Feeder".into(),
            route: Route { transport: Transport::Synthetic, address: BENCH_ADDR.into() },
        }]
    }

    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        if route.address != BENCH_ADDR {
            return Err(Error::new(ErrorKind::Unreachable, "unknown bench address"));
        }
        Ok(Box::new(BenchFeeder {
            cfg: self.cfg.clone(),
            shared: self.shared.clone(),
        }))
    }
}

struct BenchFeeder {
    cfg: ScenarioConfig,
    shared: Arc<Mutex<SharedFeederState>>,
}

impl Scanner for BenchFeeder {
    fn capabilities(&mut self) -> Result<Capabilities, Error> {
        let caps = |source| SourceCaps {
            source,
            resolutions: vec![150, 300, 600, 1200],
            color_modes: vec![ColorMode::Color, ColorMode::Gray],
            bit_depths: vec![8, 16],
            max_area_mm: (210.0, 297.0),
            infrared: false,
            profiles: Vec::new(),
        };
        Ok(Capabilities {
            sources: vec![caps(Source::Adf), caps(Source::AdfDuplex), caps(Source::Flatbed)],
        })
    }

    fn scan(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Vec<NativeImage>, Error> {
        self.scan_with_meta(req, cancel, progress)
            .map(|v| v.into_iter().map(|(img, _)| img).collect())
    }

    fn scan_with_meta(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
        let mut out = Vec::new();
        let route = Route { transport: Transport::Synthetic, address: BENCH_ADDR.into() };
        self.scan_incremental(0, &route, req, cancel, progress, &mut |p| {
            out.push((p.image, p.meta));
            Ok(())
        })?;
        Ok(out)
    }

    fn scan_incremental(
        &mut self,
        job_id: u64,
        route: &Route,
        req: &ScanRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
        on_page: &mut dyn FnMut(shinscan_devices::DeliveredPage) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        progress(Progress::Started);
        let mut delivered = 0usize;
        for p in 1..=self.cfg.pages {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            let spec = page_spec(&self.cfg, p);
            let next_bytes_mib = (spec.width as f64 * spec.height as f64 * 8.0) / (1024.0 * 1024.0);
            let mem = read_proc_mem();
            if mem.rss_mib + next_bytes_mib > self.cfg.max_rss_mib as f64
                || (mem.sys_avail_mib > 0.0 && mem.sys_avail_mib - next_bytes_mib < 1400.0)
            {
                let reason = format!(
                    "safe cutoff before page {p}: rss={:.1}MiB next={:.1}MiB (max_rss={}MiB, sys_avail={:.1}MiB)",
                    mem.rss_mib, next_bytes_mib, self.cfg.max_rss_mib, mem.sys_avail_mib
                );
                self.shared.lock().unwrap().cutoff = Some(CutoffInfo {
                    at_page: p,
                    reason,
                    rss_mib: mem.rss_mib,
                });
                break;
            }
            let (img, meta, crc32) = generate_page(p, &spec);
            self.shared.lock().unwrap().hashes.push(PageFixtureHash {
                page: p,
                width: spec.width,
                height: spec.height,
                dpi_x: spec.dpi_x,
                dpi_y: spec.dpi_y,
                bits: spec.bits,
                color: spec.color.label().to_owned(),
                blank: spec.blank,
                crc32,
            });
            progress(Progress::Page(p));
            on_page(shinscan_devices::DeliveredPage {
                job_id,
                sequence: p,
                side: shinscan_devices::PageSide::for_request(req.source, p),
                route: route.clone(),
                image: NativeImage::from_rgba16_with_facts(&img, &meta),
                meta,
            })?;
            delivered += 1;
            progress(Progress::Fraction(p as f32 / self.cfg.pages as f32));
        }
        Ok(delivered)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ProcMem {
    rss_mib: f64,
    peak_rss_mib: f64,
    private_mib: f64,
    sys_avail_mib: f64,
    write_bytes: u64,
}

fn read_proc_mem() -> ProcMem {
    #[cfg(target_os = "linux")]
    {
        let mut m = ProcMem::default();
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                        m.rss_mib = kb / 1024.0;
                    }
                } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                        m.peak_rss_mib = kb / 1024.0;
                    }
                }
            }
        }
        if let Ok(smaps) = std::fs::read_to_string("/proc/self/smaps_rollup") {
            let mut priv_kb = 0.0f64;
            for line in smaps.lines() {
                if let Some(rest) = line.strip_prefix("Private_Dirty:").or_else(|| line.strip_prefix("Private_Clean:")) {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                        priv_kb += kb;
                    }
                }
            }
            m.private_mib = priv_kb / 1024.0;
        }
        if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
            for line in meminfo.lines() {
                if let Some(rest) = line.strip_prefix("MemAvailable:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                        m.sys_avail_mib = kb / 1024.0;
                    }
                }
            }
        }
        if let Ok(io_text) = std::fs::read_to_string("/proc/self/io") {
            let mut wchar = 0u64;
            let mut wbytes = 0u64;
            for line in io_text.lines() {
                if let Some(rest) = line.strip_prefix("wchar:") {
                    wchar = rest.trim().parse::<u64>().unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("write_bytes:") {
                    wbytes = rest.trim().parse::<u64>().unwrap_or(0);
                }
            }
            m.write_bytes = wchar.max(wbytes);
        }
        m
    }
    #[cfg(not(target_os = "linux"))]
    {
        ProcMem::default()
    }
}

fn read_cpu_ms() -> f64 {
    #[cfg(target_os = "linux")]
    {
        // /proc/self/stat fields 14 (utime) and 15 (stime) in clock ticks (usually 100 Hz).
        if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
            if let Some(after_comm) = stat.rsplit_once(") ").map(|(_, r)| r) {
                let fields: Vec<&str> = after_comm.split_whitespace().collect();
                if fields.len() > 13 {
                    let utime = fields[11].parse::<u64>().unwrap_or(0);
                    let stime = fields[12].parse::<u64>().unwrap_or(0);
                    return (utime + stime) as f64 * 10.0;
                }
            }
        }
        0.0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0.0
    }
}

fn dir_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                total = total.saturating_add(dir_bytes(&p));
            } else if let Ok(meta) = e.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Measures peak live RSS (MiB) over the exact duration of `f` using a 2 ms sampler thread,
/// independent of earlier phases' lifetime `VmHWM`.
fn measure_phase_peak_rss<R>(f: impl FnOnce() -> R) -> (R, f64) {
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(Mutex::new(read_proc_mem().rss_mib));
    let stop_bg = stop.clone();
    let peak_bg = peak.clone();
    let sampler = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            let cur = read_proc_mem().rss_mib;
            let mut p = peak_bg.lock().unwrap();
            if cur > *p {
                *p = cur;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let res = f();
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    let cur = read_proc_mem().rss_mib;
    let p = peak.lock().unwrap().max(cur);
    (res, p)
}

fn parse_args() -> (ScenarioConfig, PathBuf) {
    let mut args = std::env::args().skip(1);
    let mut cfg = ScenarioConfig {
        name: "custom".into(),
        pages: 1,
        dpi: 300,
        duplex: false,
        profile: "mixed".into(),
        slow_disk_ms: 0,
        max_rss_mib: 4500,
    };
    let mut work_dir = std::env::temp_dir().join(format!("shinscan-app-bench-{}", std::process::id()));
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--scenario" => cfg.name = args.next().expect("--scenario value"),
            "--pages" => cfg.pages = args.next().expect("--pages").parse().expect("pages u64"),
            "--dpi" => cfg.dpi = args.next().expect("--dpi").parse().expect("dpi u32"),
            "--duplex" => cfg.duplex = true,
            "--profile" => cfg.profile = args.next().expect("--profile"),
            "--slow-disk-ms" => cfg.slow_disk_ms = args.next().expect("--slow-disk-ms").parse().expect("ms"),
            "--max-rss-mib" => cfg.max_rss_mib = args.next().expect("--max-rss-mib").parse().expect("mib"),
            "--work-dir" => work_dir = PathBuf::from(args.next().expect("--work-dir")),
            other => panic!("unknown arg: {other}"),
        }
    }
    (cfg, work_dir)
}

fn main() {
    let (cfg, work_dir) = parse_args();
    let folder = work_dir.join("exports");
    let originals = work_dir.join("originals");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&originals).unwrap();

    app::set_slow_disk_ms(cfg.slow_disk_ms);

    let shared = Arc::new(Mutex::new(SharedFeederState {
        hashes: Vec::new(),
        cutoff: None,
    }));
    let backend = Arc::new(BenchFeederBackend {
        cfg: cfg.clone(),
        shared: shared.clone(),
    });
    let registry = Registry::new(vec![backend]);
    let devices = registry.discover(Duration::from_secs(1));
    let device = devices[0].clone();
    app::init_headless(registry);

    let mut s = app::initial_state();
    app::configure_folders(&mut s, &folder, &originals, true, cfg.duplex);

    // =========================================================================
    // Phase 1: Capture + Verified Originals Archive + Initial Renders
    // =========================================================================
    let req = ScanRequest {
        source: if cfg.duplex { Source::AdfDuplex } else { Source::Adf },
        resolution: cfg.dpi,
        color_mode: ColorMode::Color,
        bit_depth: if cfg.profile.contains("16") || cfg.profile == "stress1200" { 16 } else { 8 },
        area_mm: None,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let t_cap = Instant::now();
    let cpu_cap_start = read_cpu_ms();
    let io_cap_start = read_proc_mem().write_bytes;

    app::start_scan(&mut s, device, req, cancel);

    let mut first_usable_ms: Option<f64> = None;
    let mut first_verified_ms: Option<f64> = None;
    let mut queue_hwm_originals = 0usize;
    let mut queue_hwm_renders = 0usize;
    let mut peak_rss_cap = 0.0f64;
    let mut peak_priv_cap = 0.0f64;
    let mut disk_peak_bytes = 0u64;
    let mut scan_done = false;

    loop {
        for kind in app::drain_and_handle(&mut s) {
            match kind {
                app::EventKind::ScanFinished => scan_done = true,
                app::EventKind::Processed if first_usable_ms.is_none() => {
                    first_usable_ms = Some(round1(t_cap.elapsed().as_secs_f64() * 1e3));
                }
                app::EventKind::SavedOriginalOk if first_verified_ms.is_none() => {
                    first_verified_ms = Some(round1(t_cap.elapsed().as_secs_f64() * 1e3));
                }
                _ => {}
            }
        }
        queue_hwm_originals = queue_hwm_originals.max(app::queued_original_count(&s));
        queue_hwm_renders = queue_hwm_renders.max(app::pending_render_count(&s));
        let mem = read_proc_mem();
        peak_rss_cap = peak_rss_cap.max(mem.peak_rss_mib).max(mem.rss_mib);
        peak_priv_cap = peak_priv_cap.max(mem.private_mib);
        disk_peak_bytes = disk_peak_bytes.max(dir_bytes(&work_dir));

        if scan_done && !app::saves_pending(&s) && app::pending_render_count(&s) == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let cap_elapsed_ms = round1(t_cap.elapsed().as_secs_f64() * 1e3);
    let cap_cpu_ms = round1((read_cpu_ms() - cpu_cap_start).max(0.0));
    let mem_after_cap = read_proc_mem();
    let disk_originals_bytes = dir_bytes(&originals);
    disk_peak_bytes = disk_peak_bytes.max(dir_bytes(&work_dir));

    let hashes = shared.lock().unwrap().hashes.clone();
    let cutoff = shared.lock().unwrap().cutoff.clone();
    let mut batch_crc = Crc32::new();
    for h in &hashes {
        batch_crc.update(&h.page.to_le_bytes());
        batch_crc.update(&h.width.to_le_bytes());
        batch_crc.update(&h.height.to_le_bytes());
        batch_crc.update(&h.crc32.to_le_bytes());
    }
    let fixture_batch_hash = format!("{:08x}", batch_crc.sum());

    let capture_metrics = CaptureMetrics {
        pages_requested: cfg.pages,
        pages_delivered: hashes.len(),
        pages_in_binder: app::page_count(&s),
        skipped_blanks: app::skipped_blank_count(&s),
        verified_originals: app::verified_original_count(&s),
        failed_originals: app::failed_original_count(&s),
        first_usable_ms,
        first_verified_ms,
        final_save_ms: cap_elapsed_ms,
        elapsed_ms: cap_elapsed_ms,
        cpu_ms: cap_cpu_ms,
        queue_hwm_originals,
        queue_hwm_renders,
        tracked_bytes_by_owner: app::tracked_bytes(&s),
        disk_originals_bytes,
        disk_peak_bytes,
        proc_write_bytes: mem_after_cap.write_bytes.saturating_sub(io_cap_start),
        rss_mib: round1(mem_after_cap.rss_mib),
        private_mib: round1(mem_after_cap.private_mib),
        peak_rss_mib: round1(peak_rss_cap),
        helper_rss_mib: 0.0,
    };

    // =========================================================================
    // Phase 2: Idle Binder
    // =========================================================================
    let idle_tracked = app::tracked_bytes(&s);
    let mem_idle = read_proc_mem();
    let idle_metrics = IdleMetrics {
        pages_in_binder: app::page_count(&s),
        resident_originals: idle_tracked.unique_originals,
        resident_renders: idle_tracked.unique_renders,
        tracked_bytes_by_owner: idle_tracked,
        rss_mib: round1(mem_idle.rss_mib),
        private_mib: round1(mem_idle.private_mib),
        peak_rss_mib: round1(mem_idle.peak_rss_mib),
    };

    // =========================================================================
    // Phase 3: Editing (select, tone, brush mark + redaction, rotate, filter)
    // =========================================================================
    let mut edit_latencies = Vec::new();
    if app::page_count(&s) > 0 {
        app::select_page(&mut s, 0);
        // Synchronous tone edits (interactive slider ticks)
        for step in 0..10 {
            let t0 = Instant::now();
            app::edit_exposure(&mut s, step as f32 * 0.02);
            edit_latencies.push(t0.elapsed().as_secs_f64() * 1e3);
        }
        // Brush mark + redaction
        {
            let t0 = Instant::now();
            app::add_mark_and_redaction(
                &mut s,
                Mark::WhiteArea([[0.05, 0.05], [0.12, 0.05], [0.12, 0.12], [0.05, 0.12]]),
                [0.20, 0.20, 0.35, 0.25],
            );
            edit_latencies.push(t0.elapsed().as_secs_f64() * 1e3);
        }
        // Apply a clean + sharpen recipe on page 0 synchronously (skip heavy 1200 dpi filter OOM)
        if cfg.dpi <= 600 {
            let t0 = Instant::now();
            app::apply_recipe_and_render_now(
                &mut s,
                PageOptions {
                    clean: true,
                    despeckle: true,
                    filters: Filters { sharpen: 1, ..Default::default() },
                    ..Default::default()
                },
            );
            edit_latencies.push(t0.elapsed().as_secs_f64() * 1e3);
        }
    }
    edit_latencies.sort_by(f64::total_cmp);
    let mem_edit = read_proc_mem();
    let edit_metrics = EditMetrics {
        ops_count: edit_latencies.len(),
        p50_ms: round2(percentile(&edit_latencies, 0.50)),
        p95_ms: round2(percentile(&edit_latencies, 0.95)),
        max_ms: round2(edit_latencies.last().copied().unwrap_or(0.0)),
        tracked_bytes_by_owner: app::tracked_bytes(&s),
        peak_rss_mib: round1(mem_edit.peak_rss_mib),
    };

    // =========================================================================
    // Phase 4: Zoom, Pan & Page Switching (GPU residency estimate + interaction latency)
    // =========================================================================
    let mut zoom_latencies = Vec::new();
    let mut max_gpu_est = 0u64;
    let n_pages = app::page_count(&s);
    if n_pages > 0 {
        let viewport = (1200.0f32, 840.0f32);
        for step in 0..30 {
            let t0 = Instant::now();
            let page_idx = step % n_pages;
            app::select_page(&mut s, page_idx);
            app::show_before(&mut s, step % 6 == 3);
            if let Some(img_sz) = app::shown_image_size(&s) {
                let mut v = View::fit(img_sz, viewport);
                v.zoom_at([600.0, 420.0], viewport, 1.0 / v.zoom.max(0.01)); // 1:1
                v.pan(48.0 * (step % 5) as f32, 32.0 * (step % 3) as f32);
                app::set_view(&mut s, v);
                let est = app::estimate_gpu_residency(&s, 16_384);
                max_gpu_est = max_gpu_est.max(est);
            }
            zoom_latencies.push(t0.elapsed().as_secs_f64() * 1e3);
        }
        app::show_before(&mut s, false);
    }
    zoom_latencies.sort_by(f64::total_cmp);
    let mem_zoom = read_proc_mem();
    let zoom_metrics = ZoomMetrics {
        steps: zoom_latencies.len(),
        p50_ms: round2(percentile(&zoom_latencies, 0.50)),
        p95_ms: round2(percentile(&zoom_latencies, 0.95)),
        max_ms: round2(zoom_latencies.last().copied().unwrap_or(0.0)),
        gpu_residency_est_bytes: max_gpu_est,
        peak_rss_mib: round1(mem_zoom.peak_rss_mib),
    };

    // =========================================================================
    // Phase 5: Export (measured above loaded binder)
    // =========================================================================
    let mem_before_exp = read_proc_mem();
    let export_opts = ExportOptions {
        format: ExportFormat::Pdf,
        dpi: if cfg.dpi > 300 { ExportDpi::Max(300) } else { ExportDpi::Original },
        encoding: ExportEncoding::MatchPage,
        ..Default::default()
    };
    let exp_path = folder.join("bench-export.pdf");
    let t_exp = Instant::now();
    let cpu_exp_start = read_cpu_ms();
    let (exp_files, exp_phase_peak_rss) = measure_phase_peak_rss(|| {
        app::export_all(&s, &exp_path, export_opts)
            .unwrap_or_else(|e| panic!("export failed: {e}"))
    });
    let exp_elapsed_ms = round1(t_exp.elapsed().as_secs_f64() * 1e3);
    let exp_cpu_ms = round1((read_cpu_ms() - cpu_exp_start).max(0.0));
    let export_bytes: u64 = exp_files
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    let peak_disk_exp = disk_peak_bytes.max(dir_bytes(&work_dir));

    let export_metrics = ExportMetrics {
        format: export_opts.format.label().into(),
        dpi_policy: export_opts.dpi.label(),
        encoding: export_opts.encoding.label().into(),
        files_written: exp_files.len(),
        export_bytes,
        elapsed_ms: exp_elapsed_ms,
        cpu_ms: exp_cpu_ms,
        binder_rss_before_mib: round1(mem_before_exp.rss_mib),
        peak_rss_mib: round1(exp_phase_peak_rss),
        export_delta_rss_mib: round1((exp_phase_peak_rss - mem_before_exp.rss_mib).max(0.0)),
        peak_disk_bytes: peak_disk_exp,
    };

    app::finish_saves(&mut s);

    let report = BenchReport {
        scenario: cfg,
        cutoff,
        fixture_batch_hash,
        fixture_pages: hashes,
        measured_vs_estimated: "OS-measured: rss_mib, private_mib, peak_rss_mib, cpu_ms, proc_write_bytes, disk_*; tracked: tracked_bytes_by_owner (deduplicated Arc capacity); estimated: gpu_residency_est_bytes (from gpu::estimate_residency_bytes).",
        phases: PhasesReport {
            capture: capture_metrics,
            idle: idle_metrics,
            edit: edit_metrics,
            zoom: zoom_metrics,
            export: export_metrics,
        },
    };
    println!("{}", serde_json::to_string(&report).unwrap());
}
