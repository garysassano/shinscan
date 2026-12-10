//! Shared, UI-agnostic core for the viewer spike: the 16-bit image, a synthetic film negative,
//! view/tone parameters, and the WGSL shaders both the rune and the egui viewers run.
//!
//! Nothing here depends on wgpu, so both apps compile it against their own wgpu.

pub mod ui;

use rayon::prelude::*;
use std::path::Path;
use std::time::Instant;

/// A 16-bit RGBA image (alpha is reserved for the infrared channel later).
pub struct Image16 {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA, 4 × u16 per pixel.
    pub data: Vec<u16>,
}

impl Image16 {
    pub fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.data)
    }

    /// Average raw RGB (0..1) in a (2r+1)² box around (x, y), for picking the film base.
    pub fn sample(&self, x: i64, y: i64, r: i64) -> [f32; 3] {
        let mut acc = [0f64; 3];
        let mut n = 0f64;
        for yy in (y - r)..=(y + r) {
            for xx in (x - r)..=(x + r) {
                if xx < 0 || yy < 0 || xx >= self.width as i64 || yy >= self.height as i64 {
                    continue;
                }
                let i = ((yy as usize) * self.width as usize + xx as usize) * 4;
                for c in 0..3 {
                    acc[c] += self.data[i + c] as f64 / 65535.0;
                }
                n += 1.0;
            }
        }
        if n == 0.0 {
            return [1.0; 3];
        }
        [(acc[0] / n) as f32, (acc[1] / n) as f32, (acc[2] / n) as f32]
    }
}

/// Orange film mask of the synthetic negative (raw transmittance of unexposed film).
pub const SYNTH_BASE: [f32; 3] = [0.86, 0.55, 0.31];
/// Density range of the synthetic negative in stops: inversion with this `dmax` round-trips.
pub const SYNTH_DMAX: f32 = 5.0;

/// The image the viewers open: `SCANLAB_IMAGE` (a 16- or 8-bit RGB TIFF) if set, otherwise a
/// synthetic negative of `SCANLAB_SIZE` (`WxH`, default 8000x5600 ≈ 45 MP).
pub fn load_from_env() -> Image16 {
    let t = Instant::now();
    let img = match std::env::var("SCANLAB_IMAGE") {
        Ok(path) => load_tiff(Path::new(&path)).unwrap_or_else(|e| panic!("loading {path}: {e}")),
        Err(_) => {
            let (w, h) = std::env::var("SCANLAB_SIZE")
                .ok()
                .and_then(|s| {
                    let (a, b) = s.split_once('x')?;
                    Some((a.parse().ok()?, b.parse().ok()?))
                })
                .unwrap_or((8000, 5600));
            synthetic_negative(w, h)
        }
    };
    eprintln!(
        "[scan-core] image {}x{} ({:.1} MP, {:.0} MB) ready in {:.0} ms",
        img.width,
        img.height,
        img.width as f64 * img.height as f64 / 1e6,
        img.data.len() as f64 * 2.0 / 1e6,
        t.elapsed().as_secs_f64() * 1e3
    );
    img
}

pub fn load_tiff(path: &Path) -> Result<Image16, String> {
    use tiff::decoder::{Decoder, DecodingResult};
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut dec = Decoder::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let (w, h) = dec.dimensions().map_err(|e| e.to_string())?;
    let ct = dec.colortype().map_err(|e| e.to_string())?;
    let channels = match ct {
        tiff::ColorType::RGB(_) => 3,
        tiff::ColorType::RGBA(_) => 4,
        tiff::ColorType::Gray(_) => 1,
        other => return Err(format!("unsupported colour type {other:?}")),
    };
    let raw: Vec<u16> = match dec.read_image().map_err(|e| e.to_string())? {
        DecodingResult::U16(v) => v,
        DecodingResult::U8(v) => v.into_iter().map(|x| x as u16 * 257).collect(),
        _ => return Err("unsupported sample format".into()),
    };
    let mut data = vec![65535u16; w as usize * h as usize * 4];
    data.par_chunks_mut(4).enumerate().for_each(|(i, px)| {
        let s = &raw[i * channels..i * channels + channels];
        match channels {
            1 => {
                px[0] = s[0];
                px[1] = s[0];
                px[2] = s[0];
            }
            _ => px[..3].copy_from_slice(&s[..3]),
        }
    });
    Ok(Image16 { width: w, height: h, data })
}

fn hash(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263);
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    h ^= h >> 16;
    (h & 0xffff) as f32 / 65535.0
}

/// 24 patches, roughly the classic colour checker in display-encoded sRGB.
const PATCHES: [[f32; 3]; 24] = [
    [0.45, 0.32, 0.26], [0.76, 0.58, 0.50], [0.36, 0.48, 0.61], [0.35, 0.42, 0.26],
    [0.51, 0.50, 0.69], [0.39, 0.74, 0.67], [0.85, 0.47, 0.17], [0.29, 0.36, 0.65],
    [0.76, 0.33, 0.38], [0.36, 0.24, 0.42], [0.62, 0.74, 0.25], [0.89, 0.63, 0.18],
    [0.17, 0.24, 0.59], [0.27, 0.58, 0.29], [0.69, 0.19, 0.23], [0.93, 0.78, 0.13],
    [0.73, 0.33, 0.58], [0.0, 0.52, 0.65], [0.95, 0.95, 0.95], [0.78, 0.78, 0.78],
    [0.63, 0.63, 0.63], [0.48, 0.48, 0.48], [0.33, 0.33, 0.33], [0.2, 0.2, 0.2],
];

/// The positive scene, display-encoded 0..1, at normalised (u, v).
fn scene(u: f32, v: f32, w: f32, h: f32) -> [f32; 3] {
    // Background: a soft colour gradient.
    let mut c = [0.25 + 0.5 * u, 0.3 + 0.4 * v, 0.7 - 0.4 * u * v];
    // Colour checker, left half.
    let (px, py, pw, ph) = (0.05, 0.12, 0.42, 0.42);
    if u > px && u < px + pw && v > py && v < py + ph {
        let fx = (u - px) / pw * 6.0;
        let fy = (v - py) / ph * 4.0;
        let (ix, iy) = (fx as usize, fy as usize);
        let inset = fx.fract() > 0.08 && fx.fract() < 0.92 && fy.fract() > 0.08 && fy.fract() < 0.92;
        c = if inset { PATCHES[(iy.min(3)) * 6 + ix.min(5)] } else { [0.05; 3] };
    }
    // Zone plate, right: shows aliasing when zoomed out.
    let (cx, cy, r) = (0.74, 0.36, 0.22);
    let dx = (u - cx) * w / h;
    let dy = v - cy;
    let d2 = dx * dx + dy * dy;
    if d2 < r * r {
        let g = 0.5 + 0.5 * (d2 * 9000.0).cos();
        c = [g, g, g];
    }
    // Fine lines, top-right: one image pixel wide every 4 pixels.
    if u > 0.55 && v < 0.08 {
        let x = (u * w) as u32;
        let on = x % 4 == 0;
        c = if on { [0.95; 3] } else { [0.1; 3] };
    }
    // 21-step grey ramp along the bottom.
    if v > 0.82 && v < 0.94 && u > 0.05 && u < 0.95 {
        let s = (((u - 0.05) / 0.9) * 21.0).floor().min(20.0) / 20.0;
        c = [s, s, s];
    }
    c
}

/// A synthetic colour negative: `raw = base · 2^(-scene · dmax)` plus grain, so inverting with
/// `SYNTH_BASE` and `SYNTH_DMAX` recovers the scene.
pub fn synthetic_negative(width: u32, height: u32) -> Image16 {
    let (w, h) = (width as f32, height as f32);
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        let v = y as f32 / h;
        for x in 0..width as usize {
            let u = x as f32 / w;
            let p = scene(u, v, w, h);
            for c in 0..3 {
                let grain = (hash(x as u32 * 3 + c as u32, y as u32) - 0.5) * 0.06;
                let d = (p[c] * SYNTH_DMAX + grain).max(0.0);
                let t = SYNTH_BASE[c] * (-d).exp2();
                row[x * 4 + c] = (t.clamp(0.0, 1.0) * 65535.0) as u16;
            }
            row[x * 4 + 3] = 65535;
        }
    });
    Image16 { width, height, data }
}

/// Tone controls the user changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub invert: bool,
    pub base: [f32; 3],
    pub dmax: f32,
    pub black: f32,
    pub white: f32,
    pub gamma: f32,
    pub exposure: f32,
}

impl Default for Tone {
    fn default() -> Self {
        Tone { invert: true, base: SYNTH_BASE, dmax: SYNTH_DMAX, black: 0.0, white: 1.0, gamma: 1.0, exposure: 0.0 }
    }
}

/// Pan/zoom: `center` in image pixels, `zoom` in target pixels per image pixel (0 = fit pending).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub center: [f32; 2],
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        View { center: [0.0, 0.0], zoom: 0.0 }
    }
}

impl View {
    pub fn fit(img: (u32, u32), rect: (f32, f32)) -> View {
        let zoom = (rect.0 / img.0 as f32).min(rect.1 / img.1 as f32);
        View { center: [img.0 as f32 / 2.0, img.1 as f32 / 2.0], zoom }
    }
    /// Image pixel under a point at `p` (target pixels, relative to the rect's top-left).
    pub fn to_image(&self, p: [f32; 2], rect: (f32, f32)) -> [f32; 2] {
        [self.center[0] + (p[0] - rect.0 / 2.0) / self.zoom, self.center[1] + (p[1] - rect.1 / 2.0) / self.zoom]
    }
    /// Zoom by `factor` keeping the image pixel under `p` fixed.
    pub fn zoom_at(&mut self, p: [f32; 2], rect: (f32, f32), factor: f32) {
        let before = self.to_image(p, rect);
        self.zoom = (self.zoom * factor).clamp(0.01, 64.0);
        let after = self.to_image(p, rect);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }
    pub fn pan(&mut self, dx_px: f32, dy_px: f32) {
        self.center[0] -= dx_px / self.zoom;
        self.center[1] -= dy_px / self.zoom;
    }
}

/// Uniform block shared by every shader. Six vec4s, 96 bytes; keep in sync with `COMMON`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Params {
    /// Where to draw in the pass's target, in pixels: x, y, w, h.
    pub rect: [f32; 4],
    /// Target width/height, image width/height.
    pub sizes: [f32; 4],
    /// Centre x/y in image pixels, zoom, 1 when the target wants sRGB-encoded output.
    pub view: [f32; 4],
    /// Film base rgb, invert flag.
    pub base: [f32; 4],
    /// Black, white, gamma, exposure.
    pub tone: [f32; 4],
    /// dmax, histogram stride, 0, 0.
    pub misc: [f32; 4],
}

pub const HIST_STRIDE: u32 = 4;
/// Histogram compute workgroup is 16×16 sample points.
pub const HIST_WG: u32 = 16;

impl Params {
    pub fn new(rect: [f32; 4], target: (f32, f32), img: (u32, u32), view: View, encoded: bool, tone: &Tone) -> Params {
        Params {
            rect,
            sizes: [target.0, target.1, img.0 as f32, img.1 as f32],
            view: [view.center[0], view.center[1], view.zoom, if encoded { 1.0 } else { 0.0 }],
            base: [tone.base[0], tone.base[1], tone.base[2], if tone.invert { 1.0 } else { 0.0 }],
            tone: [tone.black, tone.white, tone.gamma, tone.exposure],
            misc: [tone.dmax, HIST_STRIDE as f32, 0.0, 0.0],
        }
    }
    /// Workgroups for the histogram pass over an image.
    pub fn hist_groups(img: (u32, u32)) -> (u32, u32) {
        let sx = img.0.div_ceil(HIST_STRIDE);
        let sy = img.1.div_ceil(HIST_STRIDE);
        (sx.div_ceil(HIST_WG), sy.div_ceil(HIST_WG))
    }
}

pub const HIST_BINS: usize = 256;
pub const HIST_BYTES: u64 = (HIST_BINS * 3 * 4) as u64;

const COMMON: &str = include_str!("shaders/common.wgsl");
const VIEW: &str = include_str!("shaders/view.wgsl");
const HIST: &str = include_str!("shaders/hist.wgsl");
const HIST_DRAW: &str = include_str!("shaders/hist_draw.wgsl");

/// Image view: vertex `vs`, fragment `fs`. Group 0: 0 = Params, 1 = texture_2d<u32>.
pub fn view_wgsl() -> String {
    format!("{COMMON}\n{VIEW}")
}
/// Histogram: compute `accumulate`. Group 0: 0 = Params, 1 = texture_2d<u32>, 2 = bins (storage rw).
pub fn hist_wgsl() -> String {
    format!("{COMMON}\n{HIST}")
}
/// Histogram plot: vertex `vs`, fragment `fs`. Group 0: 0 = Params, 1 = bins (storage read).
pub fn hist_draw_wgsl() -> String {
    format!("{COMMON}\n{HIST_DRAW}")
}

/// Rows per upload chunk so one staging copy stays under ~64 MB.
pub fn upload_rows(width: u32) -> u32 {
    ((64u64 << 20) / (width as u64 * 8)).max(1) as u32
}

/// Simple frame statistics for the benchmarks.
#[derive(Default)]
pub struct Stats {
    pub intervals_ms: Vec<f64>,
    pub work_ms: Vec<f64>,
}

impl Stats {
    pub fn report(&self, name: &str) -> String {
        fn pct(v: &[f64], p: f64) -> f64 {
            if v.is_empty() {
                return 0.0;
            }
            let mut s = v.to_vec();
            s.sort_by(|a, b| a.partial_cmp(b).unwrap());
            s[((s.len() - 1) as f64 * p) as usize]
        }
        let mean = |v: &[f64]| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
        let proc = match cpu_since_mark(self.intervals_ms.len()) {
            Some((per_frame, pct)) => format!(" | process cpu {per_frame:.3}ms/frame ({pct:.0}% of a core)"),
            None => String::new(),
        };
        format!(
            "[{name}] frames={} interval mean={:.2}ms p50={:.2} p95={:.2} p99={:.2} max={:.2} | cpu work mean={:.3}ms p95={:.3}",
            self.intervals_ms.len(),
            mean(&self.intervals_ms),
            pct(&self.intervals_ms, 0.5),
            pct(&self.intervals_ms, 0.95),
            pct(&self.intervals_ms, 0.99),
            pct(&self.intervals_ms, 1.0),
            mean(&self.work_ms),
            pct(&self.work_ms, 0.95),
        ) + &proc
    }
}

/// Benchmark driver: when `SCANLAB_BENCH=<seconds>` is set, each frame animates zoom and tone
/// (forcing a histogram recompute every frame) and the app prints stats and exits at the end.
pub fn bench_seconds() -> Option<f64> {
    std::env::var("SCANLAB_BENCH").ok().and_then(|s| s.parse().ok())
}

/// The animated state at time `t` for the benchmark.
pub fn bench_step(t: f64, fit: View, tone: &mut Tone, view: &mut View) {
    let s = (t * 0.7).sin() as f32 * 0.5 + 0.5; // 0..1
    view.zoom = fit.zoom * (1.0 + s * 15.0);
    view.center = [
        fit.center[0] * (1.0 + 0.4 * (t * 0.31).sin() as f32),
        fit.center[1] * (1.0 + 0.4 * (t * 0.23).cos() as f32),
    ];
    tone.exposure = ((t * 1.3).sin() as f32) * 0.5;
    tone.black = 0.05 + 0.05 * (t * 0.9).sin() as f32;
}

/// Resident and peak memory of this process, in MB (Windows; 0 elsewhere).
pub fn memory_mb() -> (f64, f64) {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[allow(non_snake_case)]
        struct Pmc {
            cb: u32,
            PageFaultCount: u32,
            PeakWorkingSetSize: usize,
            WorkingSetSize: usize,
            QuotaPeakPagedPoolUsage: usize,
            QuotaPagedPoolUsage: usize,
            QuotaPeakNonPagedPoolUsage: usize,
            QuotaNonPagedPoolUsage: usize,
            PagefileUsage: usize,
            PeakPagefileUsage: usize,
        }
        #[link(name = "psapi")]
        unsafe extern "system" {
            fn GetProcessMemoryInfo(p: isize, c: *mut Pmc, cb: u32) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
        }
        let mut c: Pmc = unsafe { std::mem::zeroed() };
        c.cb = std::mem::size_of::<Pmc>() as u32;
        let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
        if ok != 0 {
            return (c.WorkingSetSize as f64 / 1e6, c.PeakWorkingSetSize as f64 / 1e6);
        }
    }
    (0.0, 0.0)
}

/// `SCANLAB_BENCH_MODE=ui` keeps the image still in the benchmark, so only the UI changes
/// (one option per frame); the default animates the image and changes an option every frame.
pub fn bench_animates_image() -> bool {
    std::env::var("SCANLAB_BENCH_MODE").map(|m| m != "ui").unwrap_or(true)
}

/// Total CPU time this process has used (all threads, user + kernel), in ms.
pub fn process_cpu_ms() -> f64 {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn GetProcessTimes(p: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        }
        let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0 {
            return (k + u) as f64 / 1e4;
        }
    }
    0.0
}

static CPU_MARK: std::sync::Mutex<Option<(f64, std::time::Instant)>> = std::sync::Mutex::new(None);

/// Call once when the first frame is shown: the benchmark report then includes whole-process
/// CPU per frame from here on (every thread, the framework's included), which is comparable
/// across frameworks even when the app can't see the framework's own work.
pub fn cpu_mark() {
    let mut m = CPU_MARK.lock().unwrap();
    if m.is_none() {
        *m = Some((process_cpu_ms(), std::time::Instant::now()));
    }
}

/// Whole-process CPU since `cpu_mark`, per frame, and as a share of one core.
pub fn cpu_since_mark(frames: usize) -> Option<(f64, f64)> {
    let (cpu0, t0) = (*CPU_MARK.lock().unwrap())?;
    let cpu = process_cpu_ms() - cpu0;
    let wall = t0.elapsed().as_secs_f64() * 1e3;
    Some((cpu / frames.max(1) as f64, cpu / wall.max(1e-3) * 100.0))
}
