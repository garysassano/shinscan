//! Spike 2: the 16-bit film-negative viewer plus the heavy-UI test, in iced 0.14.
//! The image and histogram are `shader` widgets: one `Primitive` type whose shared `Pipeline`
//! owns the raw 16-bit texture; prepare() writes uniforms and runs the histogram compute pass.
//!
//! SCANLAB_BENCH=<secs> benchmarks (SCANLAB_BENCH_MODE=ui keeps the image still);
//! SCANLAB_SNAP=<png> saves a screenshot and exits. ICED_PRESENT_MODE / WGPU_BACKEND are iced's.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use iced::widget::shader::{self, Viewport};
use iced::widget::{button, checkbox, column, container, pick_list, row, scrollable, slider, space, stack, table, text, text_input};
use iced::{Element, Event, Length, Rectangle, Size, Subscription, Task, mouse, wgpu, window};
use scan_core::ui::{self, Kind, OptionSpec, Row, Value};
use scan_core::{Image16, Params, Stats, Tone, View};

static IMAGE: OnceLock<Arc<Image16>> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();

fn img() -> &'static Image16 {
    IMAGE.get().expect("image loaded in main")
}

// ---------------------------------------------------------------------------------------------
// GPU
// ---------------------------------------------------------------------------------------------

struct Gpu {
    view_pipeline: wgpu::RenderPipeline,
    hist_draw_pipeline: wgpu::RenderPipeline,
    hist_pipeline: wgpu::ComputePipeline,
    view_params: wgpu::Buffer,
    hist_draw_params: wgpu::Buffer,
    bins: wgpu::Buffer,
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
    hist_draw_group: wgpu::BindGroup,
    hist_tone: Option<Tone>,
    encoded: bool,
}

fn uniform(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of::<Params>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl shader::Pipeline for Gpu {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Gpu {
        let t = Instant::now();
        let img = img();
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
                fragment: Some(wgpu::FragmentState { module: m, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(format.into())] }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        let view_pipeline = render(&view_module, "view");
        let hist_draw_pipeline = render(&draw_module, "hist_draw");
        let hist_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("hist"),
            layout: None,
            module: &hist_module,
            entry_point: Some("accumulate"),
            compilation_options: Default::default(),
            cache: None,
        });
        let view_params = uniform(device, "view params");
        let hist_draw_params = uniform(device, "hist draw params");
        let bins = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bins"),
            size: scan_core::HIST_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let view_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &view_pipeline.get_bind_group_layout(0),
            entries: &[entry(0, view_params.as_entire_binding()), entry(1, wgpu::BindingResource::TextureView(&tex_view))],
        });
        let hist_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &hist_pipeline.get_bind_group_layout(0),
            entries: &[entry(0, view_params.as_entire_binding()), entry(1, wgpu::BindingResource::TextureView(&tex_view)), entry(2, bins.as_entire_binding())],
        });
        let hist_draw_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &hist_draw_pipeline.get_bind_group_layout(0),
            entries: &[entry(0, hist_draw_params.as_entire_binding()), entry(1, bins.as_entire_binding())],
        });
        eprintln!("[iced] GPU setup {:.0} ms, target {format:?}", t.elapsed().as_secs_f64() * 1e3);
        Gpu { view_pipeline, hist_draw_pipeline, hist_pipeline, view_params, hist_draw_params, bins, view_group, hist_group, hist_draw_group, hist_tone: None, encoded: !format.is_srgb() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Slot {
    Image,
    Hist,
}

/// What one shader widget draws this frame. View is in logical pixels; prepare() scales it.
#[derive(Debug)]
struct Prim {
    slot: Slot,
    tone: Tone,
    view: View,
}

impl shader::Primitive for Prim {
    type Pipeline = Gpu;

    fn prepare(&self, gpu: &mut Gpu, device: &wgpu::Device, queue: &wgpu::Queue, bounds: &Rectangle, viewport: &Viewport) {
        let s = viewport.scale_factor();
        let px = (bounds.width * s, bounds.height * s);
        let img_size = (img().width, img().height);
        let mut view = if self.view.zoom == 0.0 { View::fit(img_size, (bounds.width, bounds.height)) } else { self.view };
        view.zoom *= s;
        let p = Params::new([0.0, 0.0, px.0, px.1], px, img_size, view, gpu.encoded, &self.tone);
        match self.slot {
            Slot::Image => {
                queue.write_buffer(&gpu.view_params, 0, bytemuck::bytes_of(&p));
                if gpu.hist_tone != Some(self.tone) {
                    gpu.hist_tone = Some(self.tone);
                    // prepare() has no encoder: record and submit the compute pass ourselves.
                    let mut enc = device.create_command_encoder(&Default::default());
                    enc.clear_buffer(&gpu.bins, 0, None);
                    {
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_pipeline(&gpu.hist_pipeline);
                        pass.set_bind_group(0, &gpu.hist_group, &[]);
                        let (gx, gy) = Params::hist_groups(img_size);
                        pass.dispatch_workgroups(gx, gy, 1);
                    }
                    queue.submit([enc.finish()]);
                }
            }
            Slot::Hist => queue.write_buffer(&gpu.hist_draw_params, 0, bytemuck::bytes_of(&p)),
        }
    }

    fn draw(&self, gpu: &Gpu, pass: &mut wgpu::RenderPass<'_>) -> bool {
        let (pipeline, group) = match self.slot {
            Slot::Image => (&gpu.view_pipeline, &gpu.view_group),
            Slot::Hist => (&gpu.hist_draw_pipeline, &gpu.hist_draw_group),
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..4, 0..1);
        true
    }
}

/// The shader widget's program: draws `Prim`s, turns mouse input into messages.
struct Canvas {
    slot: Slot,
    tone: Tone,
    view: View,
}

#[derive(Default)]
struct Pointer {
    down_at: Option<iced::Point>,
    last_click: Option<Instant>,
}

impl shader::Program<Msg> for Canvas {
    type State = Pointer;
    type Primitive = Prim;

    fn update(&self, st: &mut Pointer, event: &Event, bounds: Rectangle, cursor: mouse::Cursor) -> Option<shader::Action<Msg>> {
        if self.slot != Slot::Image {
            return None;
        }
        let size = (bounds.width, bounds.height);
        if self.view.zoom == 0.0 {
            return Some(shader::Action::publish(Msg::Fit(size)));
        }
        let Event::Mouse(m) = event else { return None };
        match m {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let p = cursor.position_in(bounds)?;
                let double = st.last_click.is_some_and(|t| t.elapsed().as_millis() < 400);
                st.last_click = Some(Instant::now());
                st.down_at = Some(p);
                Some(shader::Action::publish(if double { Msg::Fit(size) } else { Msg::Press([p.x, p.y], size) }).and_capture())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                st.down_at = None;
                None
            }
            mouse::Event::CursorMoved { .. } => {
                let last = st.down_at?;
                let p = cursor.position_in(bounds).unwrap_or(last);
                st.down_at = Some(p);
                Some(shader::Action::publish(Msg::Pan(p.x - last.x, p.y - last.y)).and_capture())
            }
            mouse::Event::WheelScrolled { delta } => {
                let p = cursor.position_in(bounds)?;
                let dy = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y * 50.0,
                    mouse::ScrollDelta::Pixels { y, .. } => *y,
                };
                Some(shader::Action::publish(Msg::Zoom([p.x, p.y], size, (dy * 0.004).exp())).and_capture())
            }
            _ => None,
        }
    }

    fn draw(&self, _: &Pointer, _: mouse::Cursor, _: Rectangle) -> Prim {
        Prim { slot: self.slot, tone: self.tone, view: self.view }
    }
}

// ---------------------------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Msg {
    Frame(Instant),
    Invert(bool),
    Dmax(f32),
    Exposure(f32),
    Black(f32),
    White(f32),
    Gamma(f32),
    TogglePick,
    Reset,
    Fit((f32, f32)),
    Press([f32; 2], (f32, f32)),
    Pan(f32, f32),
    Zoom([f32; 2], (f32, f32), f32),
    FileName(String),
    ToggleGroup(usize),
    Set(usize, Value),
    IntText(usize, String),
    SelectRow(usize),
    Menu(Option<usize>),
    Snap(window::Screenshot),
}

struct App {
    tone: Tone,
    view: View,
    picking: bool,
    stats: Stats,
    bench: Option<f64>,
    last_frame: Option<Instant>,
    frames: u64,
    specs: Vec<OptionSpec>,
    values: Vec<Value>,
    int_text: Vec<String>,
    groups_open: [bool; 6],
    file_name: String,
    rows: Vec<Row>,
    selected_row: Option<usize>,
    open_menu: Option<usize>,
    view_ms: std::cell::Cell<f64>,
    view_sum: std::cell::Cell<f64>,
    update_sum: f64,
    pending_ms: f64,
    first_logged: bool,
}

fn boot() -> (App, Task<Msg>) {
    let specs = ui::option_specs();
    let values = ui::default_values(&specs);
    let int_text = values.iter().map(|v| if let Value::Int(i) = v { i.to_string() } else { String::new() }).collect();
    let app = App {
        tone: Tone::default(),
        view: View::default(),
        picking: false,
        stats: Stats::default(),
        bench: scan_core::bench_seconds(),
        last_frame: None,
        frames: 0,
        specs,
        values,
        int_text,
        groups_open: [true; 6],
        file_name: "scan####.tif".into(),
        rows: ui::rows(),
        selected_row: None,
        open_menu: None,
        view_ms: Default::default(),
        view_sum: Default::default(),
        update_sum: 0.0,
        pending_ms: 0.0,
        first_logged: false,
    };
    (app, Task::none())
}

fn update(a: &mut App, msg: Msg) -> Task<Msg> {
    let t0 = Instant::now();
    let mut task = Task::none();
    match msg {
        Msg::Frame(now) => {
            if !a.first_logged {
                a.first_logged = true;
                scan_core::cpu_mark();
                eprintln!("[iced] first frame {:.0} ms after start", STARTED.get().unwrap().elapsed().as_secs_f64() * 1e3);
            }
            if let Some(last) = a.last_frame.replace(now) {
                a.stats.intervals_ms.push((now - last).as_secs_f64() * 1e3);
            }
            a.frames += 1;
            // CPU the app saw since the last frame: every update() plus the last view().
            a.stats.work_ms.push(a.pending_ms + a.view_ms.get());
            a.pending_ms = 0.0;
            if let Ok(path) = std::env::var("SCANLAB_SNAP") {
                if a.frames == 5 && !path.is_empty() {
                    task = window::latest().and_then(window::screenshot).map(Msg::Snap);
                }
            }
            if let Some(b) = a.bench {
                ui::bench_option_step(a.frames, &a.specs, &mut a.values);
                let i = (a.frames as usize * 7) % a.specs.len();
                if let Value::Int(v) = a.values[i] {
                    a.int_text[i] = v.to_string();
                }
                let t = STARTED.get().unwrap().elapsed().as_secs_f64();
                if scan_core::bench_animates_image() && a.view.zoom > 0.0 {
                    let fit = View::fit((img().width, img().height), (1240.0, 720.0));
                    scan_core::bench_step(t, fit, &mut a.tone, &mut a.view);
                }
                if t > b {
                    eprintln!("{}", a.stats.report("iced"));
                    let n = a.stats.work_ms.len().max(1) as f64;
                    eprintln!("[iced] mean update {:.3} ms, mean view {:.3} ms (layout/draw not visible to the app)", a.update_sum / n, a.view_sum.get() / n);
                    let (ws, peak) = scan_core::memory_mb();
                    eprintln!("[iced] memory working set {ws:.0} MB, peak {peak:.0} MB");
                    a.bench = None;
                    return iced::exit();
                }
            }
        }
        Msg::Invert(b) => a.tone.invert = b,
        Msg::Dmax(v) => a.tone.dmax = v,
        Msg::Exposure(v) => a.tone.exposure = v,
        Msg::Black(v) => a.tone.black = v,
        Msg::White(v) => a.tone.white = v,
        Msg::Gamma(v) => a.tone.gamma = v,
        Msg::TogglePick => a.picking = !a.picking,
        Msg::Reset => {
            a.tone = Tone::default();
            a.view.zoom = 0.0;
        }
        Msg::Fit(size) => a.view = View::fit((img().width, img().height), size),
        Msg::Press(p, size) => {
            if a.picking {
                let ip = a.view.to_image(p, size);
                a.tone.base = img().sample(ip[0] as i64, ip[1] as i64, 4);
                a.picking = false;
            }
        }
        Msg::Pan(dx, dy) => {
            if !a.picking {
                a.view.pan(dx, dy);
            }
        }
        Msg::Zoom(p, size, f) => a.view.zoom_at(p, size, f),
        Msg::FileName(s) => a.file_name = s,
        Msg::ToggleGroup(g) => a.groups_open[g] = !a.groups_open[g],
        Msg::Set(i, v) => a.values[i] = v,
        Msg::IntText(i, s) => {
            if let (Ok(v), Kind::Int { min, max }) = (s.parse::<i64>(), &a.specs[i].kind) {
                a.values[i] = Value::Int(v.clamp(*min, *max));
            }
            a.int_text[i] = s;
        }
        Msg::SelectRow(i) => a.selected_row = Some(i),
        Msg::Menu(m) => a.open_menu = m,
        Msg::Snap(shot) => {
            let path = std::env::var("SCANLAB_SNAP").unwrap();
            let file = std::fs::File::create(&path).expect("snapshot file");
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), shot.size.width, shot.size.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&shot.rgba).unwrap();
            eprintln!("[iced] snapshot saved to {path}");
            return iced::exit();
        }
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    a.update_sum += ms;
    a.pending_ms += ms;
    task
}

fn tone_slider<'a>(name: &str, v: f32, range: std::ops::RangeInclusive<f32>, msg: fn(f32) -> Msg) -> Element<'a, Msg> {
    column![text(format!("{name}: {v:.2}")).size(13), slider(range, v, msg).step(0.001_f32)].spacing(2).into()
}

fn option_row(a: &App, i: usize) -> Element<'_, Msg> {
    let spec = &a.specs[i];
    let control: Element<'_, Msg> = match (&spec.kind, &a.values[i]) {
        (Kind::Bool, Value::Bool(b)) => checkbox(*b).on_toggle(move |b| Msg::Set(i, Value::Bool(b))).into(),
        (Kind::Float { min, max }, Value::Float(v)) => row![slider(*min..=*max, *v, move |v| Msg::Set(i, Value::Float(v))).step(0.01_f32), text(format!("{v:.2}")).size(13).width(36)].spacing(6).into(),
        (Kind::Int { .. }, Value::Int(_)) => text_input("", &a.int_text[i]).on_input(move |s| Msg::IntText(i, s)).width(80).size(13).into(),
        (Kind::Choice(c), Value::Choice(sel)) => pick_list(c.as_slice(), Some(c[*sel]), move |x: &'static str| {
            let idx = ui::option_specs_choice_index(x);
            Msg::Set(i, Value::Choice(idx))
        })
        .text_size(13)
        .into(),
        (Kind::Text, Value::Text(t)) => text_input("", t).on_input(move |s| Msg::Set(i, Value::Text(s))).size(13).into(),
        _ => text("?").into(),
    };
    row![text(&spec.label).size(13).width(150), control].spacing(8).align_y(iced::Alignment::Center).into()
}

fn options_panel(a: &App) -> Element<'_, Msg> {
    let mut list = column![].spacing(4).padding(iced::Padding { right: 12.0, ..iced::Padding::ZERO });
    for (g, group) in ui::GROUPS.iter().enumerate() {
        let arrow = if a.groups_open[g] { "▾" } else { "▸" };
        list = list.push(button(text(format!("{arrow} {group}")).size(14)).style(button::text).on_press(Msg::ToggleGroup(g)));
        if a.groups_open[g] {
            for i in (0..a.specs.len()).filter(|&i| a.specs[i].group == *group) {
                list = list.push(option_row(a, i));
            }
        }
    }
    scrollable(list).height(Length::Fill).into()
}

fn queue_table(a: &App) -> Element<'_, Msg> {
    let cols = (0..5).map(|c| {
        table::column(text(ui::TABLE_COLUMNS[c]).size(13), move |i: usize| -> Element<'_, Msg> {
            let label = text(a.rows[i].cell(c)).size(13);
            button(label).style(if a.selected_row == Some(i) { button::primary } else { button::text }).padding(0).on_press(Msg::SelectRow(i)).into()
        })
        .width(if c == 0 { Length::Fixed(50.0) } else { Length::Fill })
    });
    scrollable(table(cols, 0..a.rows.len())).height(220).into()
}

fn menu_bar(a: &App) -> Element<'_, Msg> {
    let mut bar = row![].spacing(2);
    for (m, (name, _)) in ui::MENUS.iter().enumerate() {
        let open = a.open_menu == Some(m);
        bar = bar.push(button(text(*name).size(14)).style(if open { button::primary } else { button::text }).on_press(Msg::Menu(if open { None } else { Some(m) })));
    }
    container(bar).padding(2).width(Length::Fill).into()
}

fn menu_overlay(a: &App) -> Option<Element<'_, Msg>> {
    let m = a.open_menu?;
    let mut items = column![].spacing(0).width(160);
    for it in ui::MENUS[m].1 {
        items = items.push(button(text(*it).size(14)).style(button::text).width(Length::Fill).on_press(Msg::Menu(None)));
    }
    let x = ui::MENUS[..m].iter().map(|(n, _)| n.len() as f32 * 8.0 + 22.0).sum::<f32>();
    Some(column![space().height(34), row![space().width(x), container(items).style(container::bordered_box).padding(4)]].into())
}

fn view(a: &App) -> Element<'_, Msg> {
    let t0 = Instant::now();
    let t = &a.tone;
    let n = a.stats.intervals_ms.len();
    let frame = if n > 0 {
        let r = &a.stats.intervals_ms[n.saturating_sub(60)..];
        r.iter().sum::<f64>() / r.len() as f64
    } else {
        0.0
    };
    let (ws, _) = scan_core::memory_mb();
    let controls = column![
        checkbox(t.invert).label("Negative (invert)").on_toggle(Msg::Invert),
        tone_slider("Density range (stops)", t.dmax, 1.0..=8.0, Msg::Dmax),
        tone_slider("Exposure (stops)", t.exposure, -2.0..=2.0, Msg::Exposure),
        tone_slider("Black point", t.black, 0.0..=0.5, Msg::Black),
        tone_slider("White point", t.white, 0.5..=1.0, Msg::White),
        tone_slider("Gamma", t.gamma, 0.3..=3.0, Msg::Gamma),
        text(format!("Film base {:.3} {:.3} {:.3}", t.base[0], t.base[1], t.base[2])).size(13),
        row![button(if a.picking { "Click the image…" } else { "Pick film base" }).on_press(Msg::TogglePick), button("Reset").on_press(Msg::Reset)].spacing(8),
        text(format!("Zoom {:.1}%  ·  frame {frame:.2} ms  ·  {ws:.0} MB", a.view.zoom * 100.0)).size(13),
        shader(Canvas { slot: Slot::Hist, tone: a.tone, view: a.view }).width(Length::Fill).height(100),
        row![text("File name").size(13), text_input("", &a.file_name).on_input(Msg::FileName).size(13)].spacing(8).align_y(iced::Alignment::Center),
        options_panel(a),
    ]
    .spacing(8)
    .padding(12)
    .width(360);
    let image = shader(Canvas { slot: Slot::Image, tone: a.tone, view: a.view }).width(Length::Fill).height(Length::Fill);
    let body = column![menu_bar(a), row![controls, column![image, queue_table(a)].width(Length::Fill)].height(Length::Fill)];
    let out: Element<'_, Msg> = match menu_overlay(a) {
        Some(o) => stack![body, o].into(),
        None => body.into(),
    };
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    a.view_ms.set(ms);
    a.view_sum.set(a.view_sum.get() + ms);
    out
}

fn shader<P: shader::Program<Msg>>(p: P) -> iced::widget::Shader<Msg, P> {
    iced::widget::shader(p)
}

fn subscription(a: &App) -> Subscription<Msg> {
    if a.bench.is_some() || std::env::var("SCANLAB_SNAP").is_ok() { window::frames().map(Msg::Frame) } else { Subscription::none() }
}

fn main() -> iced::Result {
    STARTED.set(Instant::now()).ok();
    IMAGE.set(Arc::new(scan_core::load_from_env())).ok();
    if scan_core::bench_seconds().is_some() && std::env::var("ICED_PRESENT_MODE").is_err() {
        // SAFETY: single-threaded, before iced starts.
        unsafe { std::env::set_var("ICED_PRESENT_MODE", "no_vsync") };
    }
    iced::application(boot, update, view)
        .title("SCAN-LAB spike — iced")
        .subscription(subscription)
        .theme(|_: &App| iced::Theme::Dark)
        .window_size(Size::new(1600.0, 1000.0))
        .run()
}
