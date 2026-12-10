//! Spike: the same 16-bit film-negative viewer as egui-viewer, in rune.
//! A `Compositor` owns the GPU work: a fragment shader develops each screen pixel of the image
//! slot from the raw 16-bit texture, and a compute pass builds the histogram another slot draws.
//!
//! SCANLAB_IMAGE=<tiff> or SCANLAB_SIZE=WxH picks the image; SCANLAB_BENCH=<secs> benchmarks.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use rune::{App, AppSpec, Cx, Drag, El, Phase, ScrollSpec, TextEdit, Tx, WheelEvent, col, row, text};
use rune_gpu_widget::{self as gw, Build, ComputeProgram, Draw, GpuHost, GpuWidget, Prepare, Ready, RenderProgram, Timing, Uniform};
use rune_kit::{Button, Cell, Checkbox, Collapsible, Kit, Menu, MenuItem, Menubar, MenubarMenu, NumberField, NumberFieldState, Select, Slider, Switch, Table, TableColumn, TableState, TextInput, root};
use scan_core::ui::{self, Kind, OptionSpec, Row, Value};
use scan_core::{Image16, Params, Stats, Tone, View};

const IMAGE_SLOT: u32 = 1;
const HIST_SLOT: u32 = 2;

static IMAGE: OnceLock<Arc<Image16>> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();
static READY: OnceLock<Ready> = OnceLock::new();

thread_local! {
    /// The theme, built once: `Kit::neutral` derives its palette, too slow to repeat per view.
    static KIT: Kit = Kit::neutral(true);
}

fn img() -> &'static Image16 {
    IMAGE.get().expect("image loaded in main")
}

struct State {
    tone: Tone,
    view: View,
    picking: bool,
    /// Image slot size in target pixels, as last drawn.
    rect_px: (f32, f32),
    /// Target pixels per layout point.
    scale: f32,
    drag_center: [f32; 2],
    stats: Stats,
    bench: Option<f64>,
    /// Sums for the benchmark breakdown: rune's update (view, layout) and our render.
    update_sum: f64,
    render_sum: f64,
    prep_sum: f64,
    draw_sum: f64,
    frames: u64,
    /// The GPU widgets' resources exist (G3: placeholders until then, then a fade-in).
    gpu_ready: bool,
    first_image_logged: bool,
    // Spike 2: heavy UI. rune keeps widget state (text, number drafts, open menus) in app state.
    specs: Vec<OptionSpec>,
    values: Vec<Value>,
    edits: Vec<TextEdit>,
    nums: Vec<NumberFieldState>,
    open_select: Option<usize>,
    groups_open: [bool; 6],
    file_name: TextEdit,
    rows: Vec<Row>,
    table: TableState,
    open_menu: Option<String>,
}

fn init() -> State {
    let specs = ui::option_specs();
    let values = ui::default_values(&specs);
    let edits = values.iter().map(|v| TextEdit::new(if let Value::Text(t) = v { t.as_str() } else { "" })).collect();
    let nums = values.iter().map(|v| NumberFieldState::new(if let Value::Int(i) = v { Some(*i as f64) } else { None })).collect();
    State {
        tone: Tone::default(),
        view: View::default(),
        picking: false,
        rect_px: (0.0, 0.0),
        scale: 1.0,
        drag_center: [0.0; 2],
        stats: Stats::default(),
        bench: scan_core::bench_seconds(),
        update_sum: 0.0,
        render_sum: 0.0,
        prep_sum: 0.0,
        draw_sum: 0.0,
        frames: 0,
        gpu_ready: gw::starts_ready(),
        first_image_logged: false,
        specs,
        values,
        edits,
        nums,
        open_select: None,
        groups_open: [true; 6],
        file_name: TextEdit::new("scan####.tif"),
        rows: ui::rows(),
        table: TableState::new(),
        open_menu: None,
    }
}

fn slider(k: &Kit, key: &'static str, name: &str, v: f32, range: std::ops::RangeInclusive<f32>, set: fn(&mut State, f32)) -> El {
    Slider::new(key, v)
        .range(range)
        .label(format!("{name}: {v:.2}"))
        .value_text(format!("{v:.2}"))
        .fill()
        .on_change(move |s: &mut State, v, _| set(s, v))
        .build(k)
}

/// One option row: label plus the control for its kind.
fn option_row(s: &State, k: &Kit, i: usize, layer: &mut Vec<El>) -> El {
    let spec = &s.specs[i];
    let control = match (&spec.kind, &s.values[i]) {
        (Kind::Bool, Value::Bool(b)) => Checkbox::new(*b).on_toggle(move |s: &mut State| {
            if let Value::Bool(b) = &mut s.values[i] {
                *b = !*b;
            }
        }).build(k),
        (Kind::Float { min, max }, Value::Float(v)) => Slider::new(spec.key.clone(), *v)
            .range(*min..=*max)
            .value_text(format!("{v:.2}"))
            .fill()
            .on_change(move |s: &mut State, v, _| s.values[i] = Value::Float(v))
            .build(k),
        (Kind::Int { min, max }, Value::Int(_)) => NumberField::new(&s.nums[i])
            .label(spec.label.clone())
            .range(*min as f64..=*max as f64)
            .integer()
            .stepper(true)
            .on_edit(move |s: &mut State| &mut s.nums[i])
            .on_change(move |s: &mut State, v| {
                if let Some(v) = v {
                    s.values[i] = Value::Int(v as i64);
                }
            })
            .build(k),
        (Kind::Choice(choices), Value::Choice(c)) => {
            let names: Vec<&str> = choices.clone();
            Select::new(spec.key.clone(), &names)
                .current(Some(choices[*c]))
                .open(s.open_select == Some(i))
                .on_toggle(move |s: &mut State| s.open_select = if s.open_select == Some(i) { None } else { Some(i) })
                .on_close(|s: &mut State| s.open_select = None)
                .on_choose(move |s: &mut State, id: &str, _: &mut Tx| {
                    if let Kind::Choice(c) = &s.specs[i].kind {
                        s.values[i] = Value::Choice(c.iter().position(|x| *x == id).unwrap_or(0));
                    }
                    s.open_select = None;
                })
                .build(k, layer)
        }
        (Kind::Text, Value::Text(_)) => TextInput::new(&s.edits[i])
            .label(spec.label.clone())
            .on_edit(move |s: &mut State| &mut s.edits[i])
            .on_change(move |s: &mut State, _| s.values[i] = Value::Text(s.edits[i].text.clone()))
            .build(k),
        _ => text("?"),
    };
    row()
        .key(spec.key.clone())
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(spec.label.clone()).font(k.ty.text_small).color(k.c.text_muted).w(150.0))
        .child(col().grow(1.0).child(control))
}

fn options_panel(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut list = col().key("options").w_full().gap(6.0).padding(4.0);
    for (g, group) in ui::GROUPS.iter().enumerate() {
        let mut body = col().w_full().gap(6.0);
        if s.groups_open[g] {
            for i in (0..s.specs.len()).filter(|&i| s.specs[i].group == *group) {
                body = body.child(option_row(s, k, i, layer));
            }
        }
        list = list.child(Collapsible::new(*group, s.groups_open[g]).child(body).on_toggle(move |s: &mut State| s.groups_open[g] = !s.groups_open[g]).build(k));
    }
    col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(list)
}

fn queue_table(s: &State, k: &Kit) -> El {
    let mut t = Table::new(|s: &State| &s.table, |s: &mut State| &mut s.table, |s: &State| s.rows.len(), |s: &State, i| Cow::Owned(s.rows[i].frame.to_string())).name("Scan queue");
    for (c, name) in ui::TABLE_COLUMNS.iter().enumerate() {
        let col = TableColumn::new(["0", "1", "2", "3", "4"][c], *name);
        t = t.column(if c == 0 { col.width(50.0) } else { col.flex(1.0).min(60.0) });
    }
    t.cell(|s: &State, i, col| Cell::text(s.rows[i].cell(col.parse().unwrap_or(0)))).zebra(true).build(s, k).w_full().h(220.0)
}

fn menu_bar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let menus = ui::MENUS.iter().map(|(name, items)| {
        let mut m = Menu::new(name.to_lowercase());
        for it in items.iter() {
            m = m.item(MenuItem::new(*it).on_select(|s: &mut State| s.open_menu = None));
        }
        MenubarMenu::new(*name, m)
    });
    Menubar::new("menubar").open(s.open_menu.as_deref()).on_open_change(|s: &mut State, open| s.open_menu = open.map(str::to_owned)).menus(menus).build(k, layer)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = KIT.with(|k| k.clone());
    let mut layer = Vec::new();
    let info = |t: String| text(t).font(k.caption()).color(k.c.text_muted);
    let n = s.stats.intervals_ms.len();
    let frame = if n > 0 {
        let recent = &s.stats.intervals_ms[n.saturating_sub(60)..];
        recent.iter().sum::<f64>() / recent.len() as f64
    } else {
        0.0
    };
    let (ws, _) = scan_core::memory_mb();
    let t = &s.tone;
    let controls = col()
        .w(360.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .fill(k.c.bg_base)
        .child(Switch::new(t.invert).label("Negative (invert)").on_toggle(|s: &mut State| s.tone.invert = !s.tone.invert).build(&k))
        .child(slider(&k, "dmax", "Density range (stops)", t.dmax, 1.0..=8.0, |s, v| s.tone.dmax = v))
        .child(slider(&k, "exposure", "Exposure (stops)", t.exposure, -2.0..=2.0, |s, v| s.tone.exposure = v))
        .child(slider(&k, "black", "Black point", t.black, 0.0..=0.5, |s, v| s.tone.black = v))
        .child(slider(&k, "white", "White point", t.white, 0.5..=1.0, |s, v| s.tone.white = v))
        .child(slider(&k, "gamma", "Gamma", t.gamma, 0.3..=3.0, |s, v| s.tone.gamma = v))
        .child(info(format!("Film base {:.3} {:.3} {:.3}", t.base[0], t.base[1], t.base[2])))
        .child(
            row()
                .gap(8.0)
                .child(Button::new(if s.picking { "Click the image…" } else { "Pick film base" }).on_press(|s: &mut State| s.picking = !s.picking).build(&k))
                .child(
                    Button::new("Reset")
                        .on_press(|s: &mut State| {
                            s.tone = Tone::default();
                            s.view.zoom = 0.0;
                        })
                        .build(&k),
                ),
        )
        .child(info(format!("Zoom {:.1}%  ·  frame {frame:.2} ms  ·  {ws:.0} MB", s.view.zoom * 100.0)))
        .child(gw::slot(s.gpu_ready, HIST_SLOT, "hist", col).w_full().h(100.0))
        .child(TextInput::new(&s.file_name).label("File name").on_edit(|s: &mut State| &mut s.file_name).build(&k))
        .child(options_panel(s, &k, &mut layer));

    let image = gw::slot(s.gpu_ready, IMAGE_SLOT, "image", || col().center().child(info("Preparing image…".into())))
        .w_full()
        .grow(1.0)
        .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| {
            let p = [d.x * s.scale, d.y * s.scale];
            match d.phase {
                Phase::Down if d.clicks == 2 => s.view.zoom = 0.0,
                Phase::Down if s.picking => {
                    let ip = s.view.to_image(p, s.rect_px);
                    s.tone.base = img().sample(ip[0] as i64, ip[1] as i64, 4);
                    s.picking = false;
                }
                Phase::Down => s.drag_center = s.view.center,
                Phase::Move if !s.picking => {
                    s.view.center = [s.drag_center[0] - d.dx * s.scale / s.view.zoom, s.drag_center[1] - d.dy * s.scale / s.view.zoom];
                }
                _ => {}
            }
        })
        .on_wheel(|s: &mut State, e: WheelEvent, _: &mut Tx| {
            let p = [e.x * s.scale, e.y * s.scale];
            s.view.zoom_at(p, s.rect_px, (e.dy * 0.004).exp());
            true
        });

    let bar = menu_bar(s, &k, &mut layer);
    let body = col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(bar)
        .child(row().w_full().grow(1.0).min_h(0.0).child(controls).child(col().grow(1.0).h_full().min_h(0.0).child(image).child(queue_table(s, &k))));
    root(body, layer)
}

fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let shown = READY.get().is_some_and(|r| r.sync(&mut s.gpu_ready, tx));
    let Some(b) = s.bench else { return shown };
    s.frames += 1;
    ui::bench_option_step(s.frames, &s.specs, &mut s.values);
    // Mirror the change into the widget state rune's text and number fields display.
    let i = (s.frames as usize * 7) % s.specs.len();
    match &s.values[i] {
        Value::Text(t) => s.edits[i] = TextEdit::new(t.as_str()),
        Value::Int(v) => s.nums[i] = NumberFieldState::new(Some(*v as f64)),
        _ => {}
    }
    if s.rect_px.0 > 0.0 && scan_core::bench_animates_image() {
        let fit = View::fit((img().width, img().height), s.rect_px);
        scan_core::bench_step(t, fit, &mut s.tone, &mut s.view);
    }
    if t > b {
        eprintln!("{}", s.stats.report("rune"));
        let n = s.stats.work_ms.len().max(1) as f64;
        eprintln!("[rune] mean update (view+layout) {:.3} ms, mean render/encode {:.3} ms", s.update_sum / n, s.render_sum / n);
        eprintln!("[rune]   of which widgets' prepare {:.3} ms, UI pass with widgets' draw {:.3} ms", s.prep_sum / n, s.draw_sum / n);
        let (ws, peak) = scan_core::memory_mb();
        eprintln!("[rune] memory working set {ws:.0} MB, peak {peak:.0} MB");
        s.bench = None;
        tx.quit();
    }
    true
}


// ---------------------------------------------------------------------------------------------
// GPU, on rune-gpu-widget (G4): shared resources built per device on a worker, two widgets.
// ---------------------------------------------------------------------------------------------

/// Resources the image and histogram widgets share.
struct Res {
    view: RenderProgram,
    hist_draw: RenderProgram,
    hist: ComputeProgram,
    view_params: Uniform<Params>,
    hist_params: Uniform<Params>,
    hist_draw_params: Uniform<Params>,
    bins: wgpu::Buffer,
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
    hist_draw_group: wgpu::BindGroup,
    /// Tone the histogram was last built for.
    hist_tone: Option<Tone>,
}

/// The raw scan as an `Rgba16Uint` texture, uploaded in chunks.
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image16) -> wgpu::TextureView {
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
    texture.create_view(&Default::default())
}

fn build(b: &Build<'_>) -> Res {
    let t = Instant::now();
    let device = b.device;
    let tex_view = upload(device, b.queue, img());
    let view = RenderProgram::new(device, "view", &scan_core::view_wgsl());
    let hist_draw = RenderProgram::new(device, "hist_draw", &scan_core::hist_draw_wgsl());
    let hist = ComputeProgram::new(device, "hist", &scan_core::hist_wgsl(), "accumulate");
    view.warm(device, b.format);
    hist_draw.warm(device, b.format);
    let (view_params, hist_params, hist_draw_params) = (Uniform::new(device, "view"), Uniform::new(device, "hist"), Uniform::new(device, "hist draw"));
    let bins = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("bins"),
        size: scan_core::HIST_BYTES,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let tex = wgpu::BindingResource::TextureView(&tex_view);
    let view_group = view.bind(device, 0, &[view_params.binding(), tex.clone()]);
    let hist_group = hist.bind(device, 0, &[hist_params.binding(), tex, bins.as_entire_binding()]);
    let hist_draw_group = hist_draw.bind(device, 0, &[hist_draw_params.binding(), bins.as_entire_binding()]);
    eprintln!("[rune-g4] GPU build (upload, shaders, pipelines) {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
    Res { view, hist_draw, hist, view_params, hist_params, hist_draw_params, bins, view_group, hist_group, hist_draw_group, hist_tone: None }
}

fn img_size() -> (u32, u32) {
    (img().width, img().height)
}

/// The developed image; owns the histogram compute pass, which only its tone drives.
struct ImageWidget;

impl GpuWidget<State, Res> for ImageWidget {
    fn prepare(&mut self, res: &mut Res, cx: &mut Prepare<'_, '_, State>) {
        let (size, scale, srgb) = (cx.slot.size(), cx.slot.scale, cx.srgb_blend());
        let s = cx.state();
        s.scale = scale;
        s.rect_px = size;
        if s.view.zoom == 0.0 {
            s.view = View::fit(img_size(), size);
        }
        let (view, tone) = (s.view, s.tone);
        cx.write(&res.view_params, &Params::new([0.0, 0.0, size.0, size.1], size, img_size(), view, srgb, &tone));
        if res.hist_tone != Some(tone) {
            res.hist_tone = Some(tone);
            cx.write(&res.hist_params, &Params::new([0.0; 4], (1.0, 1.0), img_size(), View { center: [0.0; 2], zoom: 1.0 }, true, &tone));
            cx.encoder().clear_buffer(&res.bins, 0, None);
            let (gx, gy) = Params::hist_groups(img_size());
            res.hist.dispatch(cx.encoder(), &[&res.hist_group], [gx, gy, 1]);
        }
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        cx.quad(&res.view, &[&res.view_group]);
    }
}

/// The histogram plot, straight from the GPU bins.
struct HistWidget;

impl GpuWidget<State, Res> for HistWidget {
    fn prepare(&mut self, res: &mut Res, cx: &mut Prepare<'_, '_, State>) {
        let (size, srgb) = (cx.slot.size(), cx.srgb_blend());
        let s = cx.state();
        let (view, tone) = (s.view, s.tone);
        cx.write(&res.hist_draw_params, &Params::new([0.0, 0.0, size.0, size.1], size, img_size(), view, srgb, &tone));
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        cx.quad(&res.hist_draw, &[&res.hist_draw_group]);
    }
}

fn timing(s: &mut State, t: &Timing) {
    if t.dt > 0.0 {
        s.stats.intervals_ms.push(t.dt * 1e3);
    }
    let render = t.prepare_ms + t.draw_ms;
    s.update_sum += t.update_ms;
    s.render_sum += render;
    s.prep_sum += t.prepare_ms;
    s.draw_sum += t.draw_ms;
    s.stats.work_ms.push(t.update_ms + render);
    if t.ready && !s.first_image_logged {
        s.first_image_logged = true;
        scan_core::cpu_mark();
        eprintln!("[rune-g4] frame {} first with the image, {:.0} ms after start", t.frame, STARTED.get().unwrap().elapsed().as_secs_f64() * 1e3);
    }
}

fn main() {
    STARTED.set(Instant::now()).ok();
    IMAGE.set(Arc::new(scan_core::load_from_env())).ok();
    let bench = scan_core::bench_seconds().is_some();
    let app = App::new(AppSpec { poll: Some(poll), ..AppSpec::new("SCAN-LAB spike — rune G4", (1600.0, 1000.0), init, view) });
    let host = GpuHost::new(build).widget(IMAGE_SLOT, ImageWidget).widget(HIST_SLOT, HistWidget).wake(app.handle()).animating(bench).on_timing(timing);
    READY.set(host.ready()).ok();
    app.gpu_limits(|adapter, limits| {
        limits.max_texture_dimension_2d = adapter.max_texture_dimension_2d;
    })
    .vsync(!bench)
    .compositor(host)
    .run();
}
