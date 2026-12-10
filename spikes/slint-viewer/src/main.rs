//! Spike 2: the 16-bit film-negative viewer plus the heavy-UI test, in Slint 1.19 (Rust + .slint).
//! Slint has no hook into its own render pass, so the image and histogram are rendered with our
//! shaders into wgpu textures (same device, via the rendering notifier) that Slint shows as
//! `Image`s. Options list and table are virtualised by ListView / StandardTableView.
//!
//! SCANLAB_BENCH=<secs> benchmarks (SCANLAB_BENCH_MODE=ui keeps the image still);
//! SCANLAB_SNAP=<png> saves a screenshot (Slint's window grab) and exits.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use scan_core::ui::{self, Kind, OptionSpec, Value};
use scan_core::{Image16, Params, Stats, Tone, View};
use slint::wgpu_30::wgpu;
use slint::{ComponentHandle, Model, ModelRc, SharedString, StandardListViewItem, VecModel};

slint::include_modules!();

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const HIST_PX: (u32, u32) = (672, 200);

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    view_pipeline: wgpu::RenderPipeline,
    hist_draw_pipeline: wgpu::RenderPipeline,
    hist_pipeline: wgpu::ComputePipeline,
    view_params: wgpu::Buffer,
    hist_draw_params: wgpu::Buffer,
    bins: wgpu::Buffer,
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
    hist_draw_group: wgpu::BindGroup,
    image_tex: Option<wgpu::Texture>,
    hist_tex: wgpu::Texture,
    hist_tone: Option<Tone>,
}

fn uniform(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: std::mem::size_of::<Params>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
}

fn target(device: &wgpu::Device, w: u32, h: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("slint target"),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

impl Gpu {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image16) -> Gpu {
        let t = Instant::now();
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("raw16"),
            size: wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let rows = scan_core::upload_rows(img.width);
        let row_bytes = img.width as usize * 8;
        let mut y = 0;
        while y < img.height {
            let h = rows.min(img.height - y);
            let bytes = &img.bytes()[y as usize * row_bytes..(y + h) as usize * row_bytes];
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes as u32), rows_per_image: Some(h) },
                wgpu::Extent3d { width: img.width, height: h, depth_or_array_layers: 1 },
            );
            y += h;
        }
        queue.submit([]);
        let tex_view = texture.create_view(&Default::default());
        let module = |label: &str, src: String| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let view_module = module("view", scan_core::view_wgsl());
        let hist_module = module("hist", scan_core::hist_wgsl());
        let draw_module = module("hist_draw", scan_core::hist_draw_wgsl());
        let render = |m: &wgpu::ShaderModule, label: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: None,
                vertex: wgpu::VertexState { module: m, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: m, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(FORMAT.into())] }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let view_pipeline = render(&view_module, "view");
        let hist_draw_pipeline = render(&draw_module, "hist_draw");
        let hist_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some("hist"), layout: None, module: &hist_module, entry_point: Some("accumulate"), compilation_options: Default::default(), cache: None });
        let view_params = uniform(device, "view params");
        let hist_draw_params = uniform(device, "hist draw params");
        let bins = device.create_buffer(&wgpu::BufferDescriptor { label: Some("bins"), size: scan_core::HIST_BYTES, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let view_group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &view_pipeline.get_bind_group_layout(0), entries: &[entry(0, view_params.as_entire_binding()), entry(1, wgpu::BindingResource::TextureView(&tex_view))] });
        let hist_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &hist_pipeline.get_bind_group_layout(0),
            entries: &[entry(0, view_params.as_entire_binding()), entry(1, wgpu::BindingResource::TextureView(&tex_view)), entry(2, bins.as_entire_binding())],
        });
        let hist_draw_group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &hist_draw_pipeline.get_bind_group_layout(0), entries: &[entry(0, hist_draw_params.as_entire_binding()), entry(1, bins.as_entire_binding())] });
        eprintln!("[slint] GPU setup {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
        let hist_tex = target(device, HIST_PX.0, HIST_PX.1);
        Gpu { device: device.clone(), queue: queue.clone(), view_pipeline, hist_draw_pipeline, hist_pipeline, view_params, hist_draw_params, bins, view_group, hist_group, hist_draw_group, image_tex: None, hist_tex, hist_tone: None }
    }

    fn pass(enc: &mut wgpu::CommandEncoder, tex: &wgpu::Texture, pipeline: &wgpu::RenderPipeline, group: &wgpu::BindGroup) {
        let view = tex.create_view(&Default::default());
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..4, 0..1);
    }

    /// Renders the image (and the histogram when the tone changed) into Slint-visible textures.
    /// Returns new `Image`s when a texture had to be (re)created.
    fn render(&mut self, img_size: (u32, u32), px: (u32, u32), view: View, tone: &Tone) -> (Option<slint::Image>, Option<slint::Image>) {
        let mut new_image = None;
        let mut new_hist = None;
        if self.image_tex.as_ref().map(|t| (t.width(), t.height())) != Some(px) {
            let t = target(&self.device, px.0, px.1);
            new_image = slint::Image::try_from(t.clone()).ok();
            self.image_tex = Some(t);
        }
        let p = Params::new([0.0, 0.0, px.0 as f32, px.1 as f32], (px.0 as f32, px.1 as f32), img_size, view, true, tone);
        self.queue.write_buffer(&self.view_params, 0, bytemuck::bytes_of(&p));
        let mut enc = self.device.create_command_encoder(&Default::default());
        if self.hist_tone != Some(*tone) {
            if self.hist_tone.is_none() {
                new_hist = slint::Image::try_from(self.hist_tex.clone()).ok();
            }
            self.hist_tone = Some(*tone);
            enc.clear_buffer(&self.bins, 0, None);
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.hist_pipeline);
                pass.set_bind_group(0, &self.hist_group, &[]);
                let (gx, gy) = Params::hist_groups(img_size);
                pass.dispatch_workgroups(gx, gy, 1);
            }
            let hp = Params::new([0.0, 0.0, HIST_PX.0 as f32, HIST_PX.1 as f32], (HIST_PX.0 as f32, HIST_PX.1 as f32), img_size, view, true, tone);
            self.queue.write_buffer(&self.hist_draw_params, 0, bytemuck::bytes_of(&hp));
            Gpu::pass(&mut enc, &self.hist_tex, &self.hist_draw_pipeline, &self.hist_draw_group);
        }
        Gpu::pass(&mut enc, self.image_tex.as_ref().unwrap(), &self.view_pipeline, &self.view_group);
        self.queue.submit([enc.finish()]);
        (new_image, new_hist)
    }
}

struct St {
    img: Arc<Image16>,
    tone: Tone,
    view: View,
    picking: bool,
    dirty: bool,
    drag_last: [f32; 2],
    specs: Vec<OptionSpec>,
    values: Vec<Value>,
    groups_open: [bool; 6],
    /// Model row of each option, when its group is open.
    row_of: Vec<Option<usize>>,
    stats: Stats,
    last_frame: Option<Instant>,
    frames: u64,
    bench: Option<f64>,
    render_sum: f64,
    tick_sum: f64,
    started: Instant,
    first_logged: bool,
}

fn opt_row(spec: &OptionSpec, i: usize, v: &Value) -> OptRow {
    let mut r = OptRow { header: false, open: false, group: 0, index: i as i32, label: spec.label.clone().into(), kind: 0, b: false, f: 0.0, min: 0.0, max: 1.0, i: 0, choice: 0, choices: ModelRc::default(), text: SharedString::new() };
    match (&spec.kind, v) {
        (Kind::Bool, Value::Bool(b)) => r.b = *b,
        (Kind::Float { min, max }, Value::Float(f)) => {
            r.kind = 1;
            (r.min, r.max, r.f) = (*min, *max, *f);
        }
        (Kind::Int { min, max }, Value::Int(x)) => {
            r.kind = 2;
            (r.min, r.max, r.i) = (*min as f32, *max as f32, *x as i32);
        }
        (Kind::Choice(c), Value::Choice(x)) => {
            r.kind = 3;
            r.choice = *x as i32;
            r.choices = ModelRc::new(VecModel::from(c.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>()));
        }
        (Kind::Text, Value::Text(t)) => {
            r.kind = 4;
            r.text = t.into();
        }
        _ => {}
    }
    r
}

fn build_options(st: &mut St) -> ModelRc<OptRow> {
    let mut rows = Vec::new();
    st.row_of = vec![None; st.specs.len()];
    for (g, group) in ui::GROUPS.iter().enumerate() {
        let mut h = opt_row(&st.specs[0], 0, &Value::Bool(false));
        (h.header, h.open, h.group, h.label) = (true, st.groups_open[g], g as i32, (*group).into());
        rows.push(h);
        if st.groups_open[g] {
            for i in (0..st.specs.len()).filter(|&i| st.specs[i].group == *group) {
                st.row_of[i] = Some(rows.len());
                rows.push(opt_row(&st.specs[i], i, &st.values[i]));
            }
        }
    }
    ModelRc::new(VecModel::from(rows))
}

fn push_tone(app: &AppWindow, st: &St) {
    let t = &st.tone;
    app.set_invert(t.invert);
    app.set_dmax(t.dmax);
    app.set_exposure(t.exposure);
    app.set_black(t.black);
    app.set_white(t.white);
    app.set_gamma(t.gamma);
    app.set_base_text(format!("Film base {:.3} {:.3} {:.3}", t.base[0], t.base[1], t.base[2]).into());
    app.set_picking(st.picking);
}

fn pull_tone(app: &AppWindow, st: &mut St) {
    st.tone.invert = app.get_invert();
    st.tone.dmax = app.get_dmax();
    st.tone.exposure = app.get_exposure();
    st.tone.black = app.get_black();
    st.tone.white = app.get_white();
    st.tone.gamma = app.get_gamma();
}

fn image_px(app: &AppWindow) -> (f32, f32) {
    let s = app.window().scale_factor();
    ((app.get_image_w() * s).round(), (app.get_image_h() * s).round())
}

fn main() -> Result<(), slint::PlatformError> {
    let started = Instant::now();
    let img = Arc::new(scan_core::load_from_env());
    // Slint's defaults ask for WebGL2-level limits (no storage buffers in fragment shaders, 8K
    // textures); the histogram and large scans need desktop limits.
    let mut settings = slint::wgpu_30::WGPUSettings::default();
    settings.device_required_limits = wgpu::Limits { max_texture_dimension_2d: 16384, ..wgpu::Limits::default() };
    slint::BackendSelector::new().require_wgpu_30(slint::wgpu_30::WGPUConfiguration::Automatic(settings)).select()?;
    let app = AppWindow::new()?;
    let specs = ui::option_specs();
    let values = ui::default_values(&specs);
    let st = Rc::new(RefCell::new(St {
        img,
        tone: Tone::default(),
        view: View::default(),
        picking: false,
        dirty: true,
        drag_last: [0.0; 2],
        specs,
        values,
        groups_open: [true; 6],
        row_of: Vec::new(),
        stats: Stats::default(),
        last_frame: None,
        frames: 0,
        bench: scan_core::bench_seconds(),
        render_sum: 0.0,
        tick_sum: 0.0,
        started,
        first_logged: false,
    }));
    let gpu: Rc<RefCell<Option<Gpu>>> = Rc::new(RefCell::new(None));
    {
        let mut s = st.borrow_mut();
        app.set_options(build_options(&mut s));
        push_tone(&app, &s);
    }
    let queue: Vec<ModelRc<StandardListViewItem>> = ui::rows()
        .iter()
        .map(|r| ModelRc::new(VecModel::from((0..5).map(|c| StandardListViewItem::from(SharedString::from(r.cell(c)))).collect::<Vec<_>>())))
        .collect();
    app.set_queue(ModelRc::new(VecModel::from(queue)));

    // Rendering: our shaders into textures right before Slint draws; frame timing after.
    let (aw, sc, gc) = (app.as_weak(), st.clone(), gpu.clone());
    app.window()
        .set_rendering_notifier(move |state, api| {
            let Some(app) = aw.upgrade() else { return };
            match (state, api) {
                (slint::RenderingState::RenderingSetup, slint::GraphicsAPI::WGPU30 { device, queue, .. }) => {
                    let s = sc.borrow();
                    *gc.borrow_mut() = Some(Gpu::new(device, queue, &s.img));
                }
                (slint::RenderingState::BeforeRendering, _) => {
                    let mut s = sc.borrow_mut();
                    let px = image_px(&app);
                    let size_changed = gc.borrow().as_ref().and_then(|g| g.image_tex.as_ref().map(|t| (t.width() as f32, t.height() as f32))) != Some(px);
                    if !(s.dirty || size_changed) || px.0 < 1.0 {
                        return;
                    }
                    let t0 = Instant::now();
                    let img_size = (s.img.width, s.img.height);
                    if s.view.zoom == 0.0 {
                        s.view = View::fit(img_size, px);
                    }
                    s.dirty = false;
                    let (view, tone) = (s.view, s.tone);
                    let mut g = gc.borrow_mut();
                    if let Some(g) = g.as_mut() {
                        let (ni, nh) = g.render(img_size, (px.0 as u32, px.1 as u32), view, &tone);
                        if let Some(i) = ni {
                            app.set_image(i);
                        }
                        if let Some(h) = nh {
                            app.set_histogram(h);
                        }
                    }
                    s.render_sum += t0.elapsed().as_secs_f64() * 1e3;
                }
                (slint::RenderingState::AfterRendering, _) => {
                    let mut s = sc.borrow_mut();
                    let now = Instant::now();
                    if !s.first_logged {
                        s.first_logged = true;
                        scan_core::cpu_mark();
                        eprintln!("[slint] first frame {:.0} ms after start", s.started.elapsed().as_secs_f64() * 1e3);
                    }
                    if let Some(last) = s.last_frame.replace(now) {
                        s.stats.intervals_ms.push((now - last).as_secs_f64() * 1e3);
                    }
                }
                _ => {}
            }
        })
        .map_err(|e| slint::PlatformError::Other(format!("{e:?}")))?;

    let dirty = |s: &Rc<RefCell<St>>, aw: &slint::Weak<AppWindow>| {
        s.borrow_mut().dirty = true;
        if let Some(a) = aw.upgrade() {
            a.window().request_redraw();
        }
    };
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_tone_changed(move || {
        let a = aw.unwrap();
        pull_tone(&a, &mut sc.borrow_mut());
        dirty(&sc, &aw);
    });
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_toggle_pick(move || {
        let mut s = sc.borrow_mut();
        s.picking = !s.picking;
        aw.unwrap().set_picking(s.picking);
    });
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_reset(move || {
        {
            let mut s = sc.borrow_mut();
            s.tone = Tone::default();
            s.view.zoom = 0.0;
            push_tone(&aw.unwrap(), &s);
        }
        dirty(&sc, &aw);
    });
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_toggle_group(move |g| {
        let mut s = sc.borrow_mut();
        s.groups_open[g as usize] = !s.groups_open[g as usize];
        aw.unwrap().set_options(build_options(&mut s));
    });
    let sc = st.clone();
    app.on_set_bool(move |i, v| sc.borrow_mut().values[i as usize] = Value::Bool(v));
    let sc = st.clone();
    app.on_set_float(move |i, v| sc.borrow_mut().values[i as usize] = Value::Float(v));
    let sc = st.clone();
    app.on_set_int(move |i, v| sc.borrow_mut().values[i as usize] = Value::Int(v as i64));
    let sc = st.clone();
    app.on_set_choice(move |i, v| sc.borrow_mut().values[i as usize] = Value::Choice(v as usize));
    let sc = st.clone();
    app.on_set_text(move |i, v| sc.borrow_mut().values[i as usize] = Value::Text(v.into()));
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_pointer_down(move |x, y, clicks| {
        let a = aw.unwrap();
        let sf = a.window().scale_factor();
        let p = [x * sf, y * sf];
        {
            let mut s = sc.borrow_mut();
            s.drag_last = p;
            if clicks == 2 {
                s.view.zoom = 0.0;
            } else if s.picking {
                let ip = s.view.to_image(p, image_px(&a));
                s.tone.base = s.img.sample(ip[0] as i64, ip[1] as i64, 4);
                s.picking = false;
                push_tone(&a, &s);
            }
        }
        dirty(&sc, &aw);
    });
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_pointer_move(move |x, y| {
        let sf = aw.unwrap().window().scale_factor();
        {
            let mut s = sc.borrow_mut();
            let p = [x * sf, y * sf];
            let (dx, dy) = (p[0] - s.drag_last[0], p[1] - s.drag_last[1]);
            s.drag_last = p;
            s.view.pan(dx, dy);
        }
        dirty(&sc, &aw);
    });
    let (aw, sc) = (app.as_weak(), st.clone());
    app.on_wheel(move |x, y, d| {
        let a = aw.unwrap();
        let sf = a.window().scale_factor();
        let px = image_px(&a);
        sc.borrow_mut().view.zoom_at([x * sf, y * sf], px, (d * 0.004).exp());
        dirty(&sc, &aw);
    });

    // Info line, refreshed a few times a second.
    let info_timer = slint::Timer::default();
    let (aw, sc) = (app.as_weak(), st.clone());
    info_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        let s = sc.borrow();
        let n = s.stats.intervals_ms.len();
        let r = &s.stats.intervals_ms[n.saturating_sub(60)..];
        let frame = if r.is_empty() { 0.0 } else { r.iter().sum::<f64>() / r.len() as f64 };
        let (ws, _) = scan_core::memory_mb();
        aw.unwrap().set_info(format!("Zoom {:.1}%  ·  frame {frame:.2} ms  ·  {ws:.0} MB", s.view.zoom * 100.0).into());
    });

    // Benchmark / snapshot driver: one step per tick, as fast as Slint will present.
    let tick = slint::Timer::default();
    let (aw, sc) = (app.as_weak(), st.clone());
    let snap = std::env::var("SCANLAB_SNAP").ok();
    if st.borrow().bench.is_some() || snap.is_some() {
        tick.start(slint::TimerMode::Repeated, Duration::from_millis(1), move || {
            let a = aw.unwrap();
            let t0 = Instant::now();
            let mut s = sc.borrow_mut();
            if s.last_frame.is_none() {
                return;
            }
            s.frames += 1;
            if let Some(path) = &snap {
                if s.stats.intervals_ms.len() >= 5 {
                    drop(s); // take_snapshot renders synchronously, re-entering the notifier.
                    match a.window().take_snapshot() {
                        Ok(buf) => {
                            let file = std::fs::File::create(path).expect("snapshot file");
                            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), buf.width(), buf.height());
                            enc.set_color(png::ColorType::Rgba);
                            enc.set_depth(png::BitDepth::Eight);
                            enc.write_header().unwrap().write_image_data(buf.as_bytes()).unwrap();
                            eprintln!("[slint] snapshot saved to {path}");
                        }
                        Err(e) => eprintln!("[slint] snapshot failed: {e}"),
                    }
                    std::process::exit(0);
                }
                return;
            }
            let Some(b) = s.bench else { return };
            let frames = s.frames;
            let St { specs, values, .. } = &mut *s;
            ui::bench_option_step(frames, specs, values);
            let i = (frames as usize * 7) % s.specs.len();
            if let Some(r) = s.row_of[i] {
                let row = opt_row(&s.specs[i], i, &s.values[i]);
                a.get_options().set_row_data(r, row);
            }
            let t = s.started.elapsed().as_secs_f64();
            if scan_core::bench_animates_image() {
                let px = image_px(&a);
                if px.0 > 0.0 {
                    let fit = View::fit((s.img.width, s.img.height), px);
                    let St { tone, view, .. } = &mut *s;
                    scan_core::bench_step(t, fit, tone, view);
                    push_tone(&a, &s);
                    s.dirty = true;
                }
            }
            a.window().request_redraw();
            s.tick_sum += t0.elapsed().as_secs_f64() * 1e3;
            s.stats.work_ms.push(t0.elapsed().as_secs_f64() * 1e3);
            if t > b {
                eprintln!("{}", s.stats.report("slint"));
                let n = s.stats.intervals_ms.len().max(1) as f64;
                eprintln!("[slint] mean app tick {:.3} ms, mean our GPU encode {:.3} ms (Slint's own layout/render not visible to the app)", s.tick_sum / n, s.render_sum / n);
                let (ws, peak) = scan_core::memory_mb();
                eprintln!("[slint] memory working set {ws:.0} MB, peak {peak:.0} MB");
                std::process::exit(0);
            }
        });
    }
    app.run()
}
