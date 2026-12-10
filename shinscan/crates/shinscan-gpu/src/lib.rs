//! ShinScan GPU widgets: per-element GPU drawing on top of rune's `Compositor`
//! (design: docs/rune-gaps/G4-gpu-api.md).
//!
//! - [`GpuHost`] is the compositor. It builds the app's shared GPU resources `R` once per device
//!   (on a worker thread in a window, so frame 1 never waits for the GPU; inline when headless),
//!   then runs every registered widget's [`GpuWidget::prepare`] (uniforms, compute passes) before
//!   rune's UI pass and its [`GpuWidget::draw`] at its `El::effect` slot inside that pass.
//! - [`RenderProgram`] / [`ComputeProgram`] reflect bind-group layouts from the WGSL and cache
//!   render pipelines per target format (a layer's format can differ from the window's).
//! - [`Ready`] and [`slot`] cover G3's rule: a widget shows a placeholder until its resources
//!   exist, then fades in.
//! - [`Timing`] replaces each app's own frame-timing plumbing.

mod program;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

pub use program::{ComputeProgram, RenderProgram, Uniform};
use rune::compose::{Compositor, DeviceKey, Frame};
use rune::render::EffectSite;
use rune::{AppHandle, El, Transition, Tx};

/// What the resource builder gets: the device, its queue and the window's target format (warm
/// render pipelines for it, so the first image frame compiles nothing).
pub struct Build<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub format: wgpu::TextureFormat,
}

/// One kind of GPU element, drawn at every `El::effect` slot tagged with its mark.
pub trait GpuWidget<S, R>: 'static {
    /// Before rune's pass, once per slot: read and update app state, write uniforms, record
    /// compute passes. Writes through [`Prepare::write`] are ordered with the passes recorded.
    fn prepare(&mut self, _res: &mut R, _cx: &mut Prepare<'_, '_, S>) {}
    /// Inside rune's pass at the slot, after everything painted below it.
    fn draw(&self, res: &R, cx: &mut Draw<'_, '_>);
}

/// Where a slot is this frame: its `EffectSlot`, copied out so state can be borrowed mutably.
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub mark: u32,
    /// Window device pixels `[x, y, w, h]`.
    pub rect: [f32; 4],
    /// Device pixels per point.
    pub scale: f32,
    /// `El::effect_data`.
    pub data: [f32; 4],
}

impl Slot {
    /// Size in device pixels.
    pub fn size(&self) -> (f32, f32) {
        (self.rect[2], self.rect[3])
    }
}

pub struct Prepare<'f, 'a, S: 'static> {
    frame: &'f mut Frame<'a, S>,
    pub slot: Slot,
}

impl<S: 'static> Prepare<'_, '_, S> {
    pub fn state(&mut self) -> &mut S {
        &mut self.frame.rt.state
    }
    pub fn device(&self) -> &wgpu::Device {
        self.frame.device
    }
    /// For texture uploads (`write_texture`); they land before this frame's commands run.
    pub fn queue(&self) -> &wgpu::Queue {
        self.frame.queue
    }
    pub fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
        self.frame.encoder
    }
    /// Whether outputs must be sRGB-encoded (`Frame::srgb_blend`); the same for every pass.
    pub fn srgb_blend(&self) -> bool {
        self.frame.srgb_blend()
    }
    /// Writes `value` into `uniform`, landing ahead of commands recorded after this call.
    pub fn write<T: bytemuck::Pod>(&mut self, uniform: &Uniform<T>, value: &T) {
        self.frame.write_buffer(&uniform.buffer, 0, bytemuck::bytes_of(value));
    }
}

pub struct Draw<'a, 'p> {
    pub pass: &'a mut wgpu::RenderPass<'p>,
    pub site: &'a EffectSite<'a>,
    device: &'a wgpu::Device,
}

impl Draw<'_, '_> {
    /// Draws `program` as a 4-vertex strip over the slot: the viewport is the slot's rectangle
    /// in this pass (window or isolated layer), the scissor rune's clip, the pipeline the one for
    /// this pass's format. Shaders work in slot-local coordinates, so uniforms don't depend on
    /// where the slot is drawn.
    pub fn quad(&mut self, program: &RenderProgram, groups: &[&wgpu::BindGroup]) {
        let [x, y, w, h] = self.site.instance.rect;
        self.pass.set_viewport(x - self.site.origin[0], y - self.site.origin[1], w, h, 0.0, 1.0);
        self.pass.set_pipeline(&program.pipeline(self.device, self.site.format));
        for (i, g) in groups.iter().enumerate() {
            self.pass.set_bind_group(i as u32, *g, &[]);
        }
        self.pass.draw(0..4, 0..1);
    }
}

/// Whether the GPU resources exist on the current device. Starts true when headless (`--snap`
/// builds inline, so the first frame can show the slots).
#[derive(Clone)]
pub struct Ready(Arc<AtomicBool>);

impl Ready {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    /// For `poll`: copies readiness into app state; on becoming ready, asks for an animated
    /// commit so [`slot`]'s opacity transition fades the widget in. True when `shown` changed.
    pub fn sync(&self, shown: &mut bool, tx: &mut Tx) -> bool {
        let now = self.get();
        if now == *shown {
            return false;
        }
        *shown = now;
        if now {
            tx.animated();
        }
        true
    }
}

/// Initial value of the app's "GPU ready" flag (true when headless).
pub fn starts_ready() -> bool {
    rune::is_headless()
}

/// The element for a GPU widget: its effect slot once `ready`, else `placeholder` under the key
/// `<key>-wait`. Size and input handlers go on the result, so layout doesn't jump. Built from plain
/// values only, so it is `memo`-friendly.
pub fn slot(ready: bool, mark: u32, key: &str, placeholder: impl FnOnce() -> El) -> El {
    if ready { rune::effect(mark).key(key.to_owned()).transition(Transition::opacity()) } else { placeholder().key(format!("{key}-wait")) }
}

/// Per-frame numbers for apps that report them (benchmarks, an fps readout).
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// Frames rendered by this host so far, this one included.
    pub frame: u64,
    /// Seconds since the previous frame (0 on the first).
    pub dt: f64,
    /// rune's `Runtime::frame` (handlers, view, layout, animation), ms.
    pub update_ms: f64,
    /// All widgets' `prepare`, ms.
    pub prepare_ms: f64,
    /// rune's UI upload and pass, widgets' `draw` included, ms.
    pub draw_ms: f64,
    /// Whether the widgets' resources existed this frame.
    pub ready: bool,
}

type Builder<R> = Arc<dyn Fn(&Build<'_>) -> R + Send + Sync>;

/// The compositor: holds the resources, the widgets, and the frame sequence.
pub struct GpuHost<S: 'static, R> {
    build: Builder<R>,
    widgets: Vec<(u32, Box<dyn GpuWidget<S, R>>)>,
    res: Option<(DeviceKey, R)>,
    pending: Option<(DeviceKey, mpsc::Receiver<R>)>,
    ready: Ready,
    handle: Option<AppHandle<S>>,
    timing: Option<Box<dyn FnMut(&mut S, &Timing)>>,
    animating: bool,
    frames: u64,
    slots: Vec<Slot>,
}

impl<S: 'static, R: Send + 'static> GpuHost<S, R> {
    /// `build` makes the shared resources on a device; it runs on a worker thread in a window.
    pub fn new(build: impl Fn(&Build<'_>) -> R + Send + Sync + 'static) -> Self {
        GpuHost {
            build: Arc::new(build),
            widgets: Vec::new(),
            res: None,
            pending: None,
            // Headless builds inline on the first render, so the first view may already show slots
            // (and `poll`, which runs before that render, must not hide them).
            ready: Ready(Arc::new(AtomicBool::new(starts_ready()))),
            handle: None,
            timing: None,
            animating: false,
            frames: 0,
            slots: Vec::new(),
        }
    }

    /// Draws `widget` at slots tagged `mark`.
    pub fn widget(mut self, mark: u32, widget: impl GpuWidget<S, R>) -> Self {
        self.widgets.push((mark, Box::new(widget)));
        self
    }

    /// Wakes the app when the worker has built the resources (`App::handle`).
    pub fn wake(mut self, handle: AppHandle<S>) -> Self {
        self.handle = Some(handle);
        self
    }

    /// Called after every frame with its [`Timing`].
    pub fn on_timing(mut self, f: impl FnMut(&mut S, &Timing) + 'static) -> Self {
        self.timing = Some(Box::new(f));
        self
    }

    /// Keeps frames coming while true (benchmarks, animations driven from `poll`).
    pub fn animating(mut self, on: bool) -> Self {
        self.animating = on;
        self
    }

    /// The readiness flag, for `poll` ([`Ready::sync`]).
    pub fn ready(&self) -> Ready {
        self.ready.clone()
    }

    /// Makes sure resources for `f`'s device exist or are being built; true once they exist.
    fn ensure(&mut self, f: &Frame<'_, S>) -> bool
    where
        AppHandle<S>: Send,
    {
        let key = f.device_key();
        if self.res.as_ref().is_some_and(|(k, _)| *k == key) {
            return true;
        }
        if self.res.take().is_some() {
            self.ready.0.store(false, Ordering::Release);
        }
        if let Some((k, rx)) = &self.pending {
            if *k != key {
                self.pending = None; // built for a device that's gone: whatever it sends is dropped
            } else if let Ok(r) = rx.try_recv() {
                self.pending = None;
                self.res = Some((key, r));
                return true;
            } else {
                return false;
            }
        }
        if rune::is_headless() {
            self.res = Some((key, (self.build)(&Build { device: f.device, queue: f.queue, format: f.format })));
            self.ready.0.store(true, Ordering::Release);
            return true;
        }
        let (send, recv) = mpsc::channel();
        let (device, queue, format) = (f.device.clone(), f.queue.clone(), f.format);
        let (build, ready, handle) = (Arc::clone(&self.build), self.ready.clone(), self.handle.clone());
        std::thread::Builder::new()
            .name("gpu-widget-build".into())
            .spawn(move || {
                let r = build(&Build { device: &device, queue: &queue, format });
                // Uploads queued by `build` execute before the widgets first draw.
                queue.submit([]);
                device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).ok();
                if send.send(r).is_ok() {
                    ready.0.store(true, Ordering::Release);
                    if let Some(h) = handle {
                        h.wake();
                    }
                }
            })
            .expect("spawn GPU build worker");
        self.pending = Some((key, recv));
        false
    }
}

impl<S: 'static, R: Send + 'static> Compositor<S> for GpuHost<S, R>
where
    AppHandle<S>: Send,
{
    fn render(&mut self, f: &mut Frame<'_, S>) {
        self.frames += 1;
        let ready = self.ensure(f);
        let (mut prepare_ms, t0) = (0.0, Instant::now());
        if let Some((_, res)) = self.res.as_mut().filter(|_| ready) {
            self.slots.clear();
            for s in f.rt.effect_slots() {
                if self.widgets.iter().any(|(m, _)| *m == s.mark) {
                    self.slots.push(Slot { mark: s.mark, rect: s.rect, scale: s.scale, data: s.data });
                }
            }
            for &slot in &self.slots {
                if let Some((_, w)) = self.widgets.iter_mut().find(|(m, _)| *m == slot.mark) {
                    w.prepare(res, &mut Prepare { frame: f, slot });
                }
            }
            prepare_ms = t0.elapsed().as_secs_f64() * 1e3;
            // What `Frame::draw_ui` does, with a hook. Not reachable from outside rune: element
            // shaders, layer masks and motion blurs (see G4-gpu-api.md, "Fork change").
            let (device, queue, clear) = (f.device, f.queue, f.rt.clear_color());
            f.ui.set_fade_stops(f.rt.fade_stops());
            f.ui.prepare(device, queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
            let (widgets, res) = (&self.widgets, &*res);
            f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
                if let Some((_, w)) = widgets.iter().find(|(m, _)| *m == site.mark) {
                    w.draw(res, &mut Draw { pass, site, device });
                }
            });
        } else {
            f.draw_ui();
        }
        let draw_ms = t0.elapsed().as_secs_f64() * 1e3 - prepare_ms;
        if let Some(cb) = &mut self.timing {
            let t = Timing { frame: self.frames, dt: f.dt, update_ms: f.update_ms, prepare_ms, draw_ms, ready };
            cb(&mut f.rt.state, &t);
        }
    }

    fn release_gpu(&mut self) {
        self.res = None;
        self.pending = None;
        self.ready.0.store(false, Ordering::Release);
    }

    fn animating(&self) -> bool {
        self.animating
    }
}
