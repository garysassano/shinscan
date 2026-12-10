//! Interactive histogram with levels markers.
//!
//! The bars are drawn by a fragment shader straight from the GPU bins (`array<u32, 1024>`: R, G,
//! B, luminance), through G4's `rune-gpu-widget`. Markers, their strip and the level lines are a
//! rune `canvas_with` shape layered above the effect slot, so they stay crisp, theme-coloured and
//! need no GPU readback. Clipping indicators are computed in the shader from the same bins.

use std::rc::Rc;

use bytemuck::{Pod, Zeroable};
use rune::{Color, Cursor, Drag, El, LineCap, Phase, Shape, Tx, canvas_with, col, el};
use rune_gpu_widget::{Build, Draw, GpuWidget, Prepare, RenderProgram, Uniform};
use rune_kit::Kit;

pub const BINS: usize = 256;
pub const CHANNELS: usize = 4;

/// Input levels: black and white points (0..1) and gamma (output = t^(1/gamma)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    pub black: f32,
    pub white: f32,
    pub gamma: f32,
}

impl Default for Levels {
    fn default() -> Self {
        Levels { black: 0.0, white: 1.0, gamma: 1.0 }
    }
}

impl Levels {
    /// Where the grey marker sits: the input that maps to 0.5.
    pub fn mid(&self) -> f32 {
        self.black + (self.white - self.black) * 0.5f32.powf(self.gamma)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    Black,
    Gamma,
    White,
}

/// Widget state behind the histogram's lens.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LevelsEdit {
    grab: Option<(Marker, Levels)>,
}

/// What the shader shows, read from app state in `prepare`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HistView {
    /// 0 = RGB overlaid, 1..=3 = one channel, 4 = luminance.
    pub channel: u32,
    pub log: bool,
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> (&'a mut Levels, &'a mut LevelsEdit)>;

const STRIP: f32 = 16.0;
const HIT: f32 = 10.0;

pub struct Histogram<S> {
    key: String,
    lens: Lens<S>,
    commit: Option<Rc<dyn Fn(&mut S, Levels)>>,
    height: f32,
}

impl<S: 'static> Histogram<S> {
    pub fn new(key: impl Into<String>, lens: impl for<'a> Fn(&'a mut S) -> (&'a mut Levels, &'a mut LevelsEdit) + 'static) -> Self {
        Histogram { key: key.into(), lens: Rc::new(lens), commit: None, height: 120.0 }
    }
    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }
    /// Once per finished marker drag, with the levels before it (the app's undo hook).
    pub fn on_commit(mut self, f: impl Fn(&mut S, Levels) + 'static) -> Self {
        self.commit = Some(Rc::new(f));
        self
    }

    /// `bars` is the GPU slot (or its placeholder) from `rune_gpu_widget::slot`.
    pub fn build(self, k: &Kit, lv: Levels, bars: El) -> El {
        let (line, strip_bg, ink) = (k.c.text_strong, k.c.bg_deep, k.c.border_strong);
        let lines = canvas_with(move |[w, h], _| {
            let mut s = Shape::new();
            for (x, a) in [(lv.black, 0.9), (lv.mid(), 0.45), (lv.white, 0.9)] {
                s = s.line([x * w, 0.0], [x * w, h], 1.0, LineCap::Butt, line.alpha(a));
            }
            s
        })
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .a11y_hidden();
        let plot = el().key("bars-frame").w_full().h(self.height).radius(4.0).fill(strip_bg).child(bars.absolute(0.0, 0.0).w_full().h_full()).child(lines);

        let markers = canvas_with(move |[w, h], _| {
            let mut s = Shape::new();
            for (x, fill) in [(lv.black, Color::BLACK), (lv.mid(), Color::WHITE.mix(Color::BLACK, 0.5)), (lv.white, Color::WHITE)] {
                let x = x * w;
                let tri = vec![[x, 1.0], [x + 6.5, h - 2.0], [x - 6.5, h - 2.0]];
                s = s.fill(tri.clone(), fill);
                s = s.stroke_path(&rune::Path::new().polygon(tri).close(), 1.0, LineCap::Round, ink);
            }
            s
        })
        .key("markers")
        .w_full()
        .h(STRIP)
        .a11y_hidden();

        let lens = self.lens.clone();
        let commit = self.commit.clone();
        col()
            .key(self.key)
            .w_full()
            .gap(2.0)
            .cursor(Cursor::ResizeEw)
            .role("group")
            .label("Levels")
            .child(plot)
            .child(markers)
            .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                let (lv, e) = lens(s);
                let x = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
                match d.phase {
                    Phase::Down => {
                        let near = [(Marker::Black, lv.black), (Marker::Gamma, lv.mid()), (Marker::White, lv.white)]
                            .into_iter()
                            .map(|(m, v)| (m, ((v - x) * d.w).abs()))
                            .filter(|(_, dist)| *dist <= HIT)
                            .min_by(|a, b| a.1.total_cmp(&b.1));
                        e.grab = near.map(|(m, _)| (m, *lv));
                    }
                    Phase::Move => {
                        let Some((m, _)) = e.grab else { return };
                        match m {
                            Marker::Black => lv.black = x.min(lv.white - 0.02),
                            Marker::White => lv.white = x.max(lv.black + 0.02),
                            Marker::Gamma => {
                                let t = ((x - lv.black) / (lv.white - lv.black)).clamp(0.03, 0.97);
                                lv.gamma = (t.ln() / 0.5f32.ln()).clamp(0.1, 10.0);
                            }
                        }
                    }
                    Phase::Up => {
                        let Some((_, before)) = e.grab.take() else { return };
                        if d.cancelled() {
                            *lv = before;
                        } else if *lv != before
                            && let Some(c) = &commit
                        {
                            c(s, before);
                        }
                    }
                }
            })
    }
}

// ---- GPU side -------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct HistParams {
    /// w, h (px), output already encoded (1/0), log scale (1/0).
    pub a: [f32; 4],
    /// black, white, channel, backdrop mode (1/0).
    pub b: [f32; 4],
}

pub const HIST_WGSL: &str = include_str!("hist.wgsl");

/// The histogram's GPU resources: one bins buffer, one program, a uniform per drawing widget.
pub struct HistRes {
    pub program: RenderProgram,
    /// The app's histogram compute pass writes this buffer.
    #[allow(dead_code)]
    pub bins: wgpu::Buffer,
    pub uniforms: Vec<(Uniform<HistParams>, wgpu::BindGroup)>,
}

impl HistRes {
    /// `widgets` is how many slots draw the bins (each gets its own uniform). The bins come from
    /// the CPU here; in the app the histogram compute pass writes the same buffer.
    pub fn new(b: &Build<'_>, widgets: usize, bins: &[u32]) -> HistRes {
        let device = b.device;
        let program = RenderProgram::new(device, "hist_plot", HIST_WGSL);
        program.warm(device, b.format);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bins"),
            size: (BINS * CHANNELS * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        b.queue.write_buffer(&buf, 0, bytemuck::cast_slice(bins));
        let uniforms = (0..widgets)
            .map(|_| {
                let u = Uniform::new(device, "hist_plot");
                let g = program.bind(device, 0, &[u.binding(), buf.as_entire_binding()]);
                (u, g)
            })
            .collect();
        HistRes { program, bins: buf, uniforms }
    }
}

/// Draws the bins at its slots. `index` picks its uniform; `read` gets what to show from app state.
pub struct HistWidget<S> {
    pub index: usize,
    pub backdrop: bool,
    pub read: fn(&S) -> (HistView, Levels),
}

impl<S: 'static> GpuWidget<S, HistRes> for HistWidget<S> {
    fn prepare(&mut self, res: &mut HistRes, cx: &mut Prepare<'_, '_, S>) {
        let (size, srgb) = (cx.slot.size(), cx.srgb_blend());
        let (v, lv) = (self.read)(cx.state());
        let p = HistParams {
            a: [size.0, size.1, if srgb { 1.0 } else { 0.0 }, if v.log { 1.0 } else { 0.0 }],
            b: [lv.black, lv.white, v.channel as f32, if self.backdrop { 1.0 } else { 0.0 }],
        };
        cx.write(&res.uniforms[self.index].0, &p);
    }

    fn draw(&self, res: &HistRes, cx: &mut Draw<'_, '_>) {
        cx.quad(&res.program, &[&res.uniforms[self.index].1]);
    }
}

/// A plausible scan's bins: R, G, B humps, a luminance hump, blown highlights in red and crushed
/// shadows in blue, so the clipping indicators have something to show.
pub fn synthetic_bins() -> Vec<u32> {
    let g = |x: f32, c: f32, s: f32| (-((x - c) / s).powi(2) * 0.5).exp();
    let mut out = vec![0u32; BINS * CHANNELS];
    let shape = [(0.62, 0.16, 0.22), (0.50, 0.14, 0.25), (0.36, 0.15, 0.30), (0.50, 0.15, 0.26)];
    for (ch, (c, s, second)) in shape.into_iter().enumerate() {
        for i in 0..BINS {
            let x = i as f32 / 255.0;
            let v = g(x, c, s) + 0.55 * g(x, second, 0.05) + 0.08;
            out[ch * BINS + i] = (v * 4000.0) as u32;
        }
    }
    out[255] += 60_000; // red highlights clipped
    out[2 * BINS] += 45_000; // blue shadows crushed
    out
}
