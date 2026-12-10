//! Spike: the same 16-bit film-negative viewer as egui-viewer, in rune.
//! A `Compositor` owns the GPU work: a fragment shader develops each screen pixel of the image
//! slot from the raw 16-bit texture, and a compute pass builds the histogram another slot draws.
//!
//! SCANLAB_IMAGE=<tiff> or SCANLAB_SIZE=WxH picks the image; SCANLAB_BENCH=<secs> benchmarks.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::{App, AppSpec, Cx, Drag, El, GrowthSpec, Phase, ScrollSpec, TextEdit, Tx, WheelEvent, col, effect, memo, row, text};
use rune_kit::{Button, Cell, Checkbox, Collapsible, Kit, Menu, MenuItem, Menubar, MenubarMenu, NumberField, NumberFieldState, Select, Slider, Switch, Table, TableColumn, TableState, TextInput, root};
use scan_core::ui::{self, Kind, OptionSpec, Row, Value};
use scan_core::{Image16, Params, Stats, Tone, View};

const IMAGE_SLOT: u32 = 1;
const HIST_SLOT: u32 = 2;

static IMAGE: OnceLock<Arc<Image16>> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();

thread_local! {
    /// The theme, built once: `Kit::neutral` derives its palette, too slow to repeat per view.
    static KIT: Kit = Kit::neutral(true);
    /// G1 timers: app-side view build (whole view, and the options panel inside it), ms.
    static VIEW_MS: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
    static PANEL_MS: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

/// G1 variant: base (eager, as rune-viewer), memo, virt (virtual_rows per group), virtmemo.
fn variant() -> &'static str {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| std::env::var("SCANLAB_G1").unwrap_or_else(|_| "base".into()))
}
fn uses_memo() -> bool { variant().contains("memo") }
fn uses_virt() -> bool { variant().starts_with("virt") }
fn open_mode() -> bool { std::env::var("SCANLAB_BENCH_MODE").is_ok_and(|m| m == "open") }

/// One frame's G1 record.
struct Rec { update: f64, render: f64, phases: [f64; 12], view_app: f64, panel: f64, shown: bool }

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
    // G1
    rev: Vec<u64>,
    show_options: bool,
    group_rows: Vec<Vec<usize>>,
    rec: Vec<Rec>,
}

fn init() -> State {
    let specs = ui::option_specs();
    let values = ui::default_values(&specs);
    let edits = values.iter().map(|v| TextEdit::new(if let Value::Text(t) = v { t.as_str() } else { "" })).collect();
    let group_rows: Vec<Vec<usize>> = ui::GROUPS.iter().map(|g| (0..specs.len()).filter(|&i| specs[i].group == *g).collect()).collect();
    let nums = values.iter().map(|v| NumberFieldState::new(if let Value::Int(i) = v { Some(*i as f64) } else { None })).collect();
    let specs_len = specs.len();
    let mut st = State {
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
        rev: vec![0; specs_len],
        show_options: !open_mode(),
        group_rows: Vec::new(),
        rec: Vec::new(),
    };
    st.group_rows = group_rows;
    st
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

fn select_for(s: &State, i: usize) -> Select {
    let spec = &s.specs[i];
    let (Kind::Choice(choices), Value::Choice(c)) = (&spec.kind, &s.values[i]) else { unreachable!() };
    let names: Vec<&str> = choices.clone();
    Select::new(spec.key.clone(), &names)
        .current(Some(choices[*c]))
        .open(s.open_select == Some(i))
        .on_toggle(move |s: &mut State| {
            s.rev[i] += 1;
            s.open_select = if s.open_select == Some(i) { None } else { Some(i) }
        })
        .on_close(move |s: &mut State| {
            s.rev[i] += 1;
            s.open_select = None
        })
        .on_choose(move |s: &mut State, id: &str, _: &mut Tx| {
            if let Kind::Choice(c) = &s.specs[i].kind {
                s.values[i] = Value::Choice(c.iter().position(|x| *x == id).unwrap_or(0));
            }
            s.rev[i] += 1;
            s.open_select = None;
        })
}

/// One option row: label plus the control for its kind. `layer` is None when the row may be
/// memoised or virtualised: a select then builds its trigger only, and the view adds the open
/// select's overlay at the root.
fn option_row(s: &State, k: &Kit, i: usize, layer: Option<&mut Vec<El>>) -> El {
    let spec = &s.specs[i];
    let control = match (&spec.kind, &s.values[i]) {
        (Kind::Bool, Value::Bool(b)) => Checkbox::new(*b).on_toggle(move |s: &mut State| {
            if let Value::Bool(b) = &mut s.values[i] {
                *b = !*b;
            }
            s.rev[i] += 1;
        }).build(k),
        (Kind::Float { min, max }, Value::Float(v)) => Slider::new(spec.key.clone(), *v)
            .range(*min..=*max)
            .value_text(format!("{v:.2}"))
            .fill()
            .on_change(move |s: &mut State, v, _| {
                s.values[i] = Value::Float(v);
                s.rev[i] += 1;
            })
            .build(k),
        (Kind::Int { min, max }, Value::Int(_)) => NumberField::new(&s.nums[i])
            .label(spec.label.clone())
            .range(*min as f64..=*max as f64)
            .integer()
            .stepper(true)
            .on_edit(move |s: &mut State| {
                s.rev[i] += 1;
                &mut s.nums[i]
            })
            .on_change(move |s: &mut State, v| {
                if let Some(v) = v {
                    s.values[i] = Value::Int(v as i64);
                }
                s.rev[i] += 1;
            })
            .build(k),
        (Kind::Choice(_), Value::Choice(_)) => match layer {
            Some(layer) => select_for(s, i).build(k, layer),
            None => select_for(s, i).build_trigger(k),
        },
        (Kind::Text, Value::Text(_)) => TextInput::new(&s.edits[i])
            .label(spec.label.clone())
            .on_edit(move |s: &mut State| {
                s.rev[i] += 1;
                &mut s.edits[i]
            })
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

/// A row for the memo/virt variants: memoised on the option's revision when `memo` is on.
fn lazy_row(s: &State, k: &Kit, i: usize) -> El {
    if uses_memo() {
        let version = (s.rev[i], s.open_select == Some(i), &s.edits[i]);
        memo(s.specs[i].key.clone(), version, || option_row(s, k, i, None))
    } else {
        option_row(s, k, i, None)
    }
}

fn options_panel(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let t = Instant::now();
    let mut list = col().key("options").w_full().gap(6.0).padding(4.0);
    for (g, group) in ui::GROUPS.iter().enumerate() {
        let mut body = col().w_full().gap(6.0);
        if s.groups_open[g] {
            if uses_virt() {
                let overscan: f32 = std::env::var("SCANLAB_G1_OVERSCAN").ok().and_then(|v| v.parse().ok()).unwrap_or(2.0);
                body = body.key(format!("rows{g}")).growth(GrowthSpec::default()).virtual_rows(
                    s.group_rows[g].len(),
                    34.0,
                    move |s: &State, j| s.specs[s.group_rows[g][j]].key.as_str().into(),
                    move |s: &State, j| KIT.with(|k| lazy_row(s, k, s.group_rows[g][j])),
                ).virtual_overscan(overscan, (overscan * 0.5).min(1.75));
            } else {
                for &i in &s.group_rows[g] {
                    body = body.child(if variant() == "base" { option_row(s, k, i, Some(layer)) } else { lazy_row(s, k, i) });
                }
            }
        }
        list = list.child(Collapsible::new(*group, s.groups_open[g]).child(body).on_toggle(move |s: &mut State| s.groups_open[g] = !s.groups_open[g]).build(k));
    }
    if variant() != "base" {
        if let Some(i) = s.open_select {
            select_for(s, i).build_overlay(k, layer);
        }
    }
    let el = col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(list);
    PANEL_MS.with(|c| c.set(c.get() + t.elapsed().as_secs_f64() * 1e3));
    el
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
    let tv = Instant::now();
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
        .child(effect(HIST_SLOT).key("hist").w_full().h(100.0))
        .child(TextInput::new(&s.file_name).label("File name").on_edit(|s: &mut State| &mut s.file_name).build(&k))
        .child(if s.show_options { options_panel(s, &k, &mut layer) } else { col().w_full().grow(1.0).min_h(0.0) });

    let image = effect(IMAGE_SLOT)
        .key("image")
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
    let out = root(body, layer);
    VIEW_MS.with(|c| c.set(c.get() + tv.elapsed().as_secs_f64() * 1e3));
    out
}

fn fmt_rec(r: &Rec) -> String {
    let p = &r.phases;
    format!(
        "total {:7.2} | update {:7.2} render {:5.2} | app view {:6.2} (panel {:6.2}) | rune view {:6.2} commit {:6.2} layout {:6.2} text {:6.2} paint {:5.2} apply {:5.2}",
        r.update + r.render, r.update, r.render, r.view_app, r.panel, p[0], p[1], p[2], p[3], p[4], p[5]
    )
}

fn mean_rec(rs: &[&Rec]) -> Rec {
    let n = rs.len().max(1) as f64;
    let mut m = Rec { update: 0.0, render: 0.0, phases: [0.0; 12], view_app: 0.0, panel: 0.0, shown: true };
    for r in rs {
        m.update += r.update / n;
        m.render += r.render / n;
        m.view_app += r.view_app / n;
        m.panel += r.panel / n;
        for i in 0..12 {
            m.phases[i] += r.phases[i] / n;
        }
    }
    m
}

fn g1_report(rec: &[Rec]) {
    let v = variant();
    if let Some(r) = rec.first() {
        eprintln!("[g1 {v}] first frame   {}", fmt_rec(r));
    }
    // Steady: panel shown, not within 5 frames of a switch, not the first 10 frames.
    let steady: Vec<&Rec> = (10..rec.len()).filter(|&k| (k - 5..=k).all(|j| rec[j].shown)).map(|k| &rec[k]).collect();
    let mut totals: Vec<f64> = steady.iter().map(|r| r.update + r.render).collect();
    totals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if !steady.is_empty() {
        eprintln!("[g1 {v}] steady mean   {} (n={}, median total {:.2}, p95 {:.2})", fmt_rec(&mean_rec(&steady)), steady.len(), totals[totals.len() / 2], totals[(totals.len() - 1) * 95 / 100]);
    }
    let hidden: Vec<&Rec> = (10..rec.len()).filter(|&k| (k - 5..=k).all(|j| !rec[j].shown)).map(|k| &rec[k]).collect();
    if !hidden.is_empty() {
        eprintln!("[g1 {v}] hidden mean   {} (n={})", fmt_rec(&mean_rec(&hidden)), hidden.len());
    }
    let opens: Vec<usize> = (1..rec.len()).filter(|&k| rec[k].shown && !rec[k - 1].shown).collect();
    for (n, &k) in opens.iter().enumerate() {
        let next3: f64 = rec[k + 1..(k + 4).min(rec.len())].iter().map(|r| r.update + r.render).sum();
        if n < 3 || n + 1 == opens.len() {
            eprintln!("[g1 {v}] open #{n:<2}      {} | next 3 frames {:.2}", fmt_rec(&rec[k]), next3);
        }
    }
    if opens.len() > 1 {
        let later: Vec<&Rec> = opens[1..].iter().map(|&k| &rec[k]).collect();
        eprintln!("[g1 {v}] open mean 1.. {} (n={})", fmt_rec(&mean_rec(&later)), later.len());
    }
}

fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let Some(b) = s.bench else { return false };
    s.frames += 1;
    if open_mode() {
        // Panel hidden for 30 frames, shown for 30: each switch to shown is a panel-open hitch.
        s.show_options = (s.frames / 30) % 2 == 1;
    } else {
        ui::bench_option_step(s.frames, &s.specs, &mut s.values);
        // Mirror the change into the widget state rune's text and number fields display.
        let i = (s.frames as usize * 7) % s.specs.len();
        s.rev[i] += 1;
        match &s.values[i] {
            Value::Text(t) => s.edits[i] = TextEdit::new(t.as_str()),
            Value::Int(v) => s.nums[i] = NumberFieldState::new(Some(*v as f64)),
            _ => {}
        }
    }
    if s.rect_px.0 > 0.0 && scan_core::bench_animates_image() && !open_mode() {
        let fit = View::fit((img().width, img().height), s.rect_px);
        scan_core::bench_step(t, fit, &mut s.tone, &mut s.view);
    }
    if t > b {
        eprintln!("{}", s.stats.report("rune"));
        let n = s.stats.work_ms.len().max(1) as f64;
        eprintln!("[rune] mean update (view+layout) {:.3} ms, mean render/encode {:.3} ms", s.update_sum / n, s.render_sum / n);
        eprintln!("[rune]   of which ui.prepare {:.3} ms, ui.draw_with {:.3} ms", s.prep_sum / n, s.draw_sum / n);
        g1_report(&s.rec);
        let (ws, peak) = scan_core::memory_mb();
        eprintln!("[rune] memory working set {ws:.0} MB, peak {peak:.0} MB");
        s.bench = None;
        tx.quit();
    }
    true
}

/// GPU resources on one device.
struct Gpu {
    key: DeviceKey,
    view_module: wgpu::ShaderModule,
    draw_module: wgpu::ShaderModule,
    view_layout: wgpu::BindGroupLayout,
    draw_layout: wgpu::BindGroupLayout,
    /// Render pipelines by target format: a layer's can differ from the window's.
    view_pipelines: std::collections::HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    draw_pipelines: std::collections::HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    hist_pipeline: wgpu::ComputePipeline,
    view_params: wgpu::Buffer,
    hist_draw_params: wgpu::Buffer,
    bins: wgpu::Buffer,
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
    hist_draw_group: wgpu::BindGroup,
}

fn layout_entry(binding: u32, stage: wgpu::ShaderStages, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: stage, ty, count: None }
}

impl Gpu {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, key: DeviceKey, img: &Image16) -> Gpu {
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
        eprintln!("[rune] texture upload queued in {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
        let tex_view = texture.create_view(&Default::default());

        let module = |label: &str, src: String| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let view_module = module("view", scan_core::view_wgsl());
        let hist_module = module("hist", scan_core::hist_wgsl());
        let draw_module = module("hist_draw", scan_core::hist_draw_wgsl());

        use wgpu::ShaderStages as St;
        let uniform_ty = wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None };
        let tex_ty = wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view"),
            entries: &[layout_entry(0, St::VERTEX_FRAGMENT, uniform_ty), layout_entry(1, St::FRAGMENT, tex_ty)],
        });
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hist_draw"),
            entries: &[
                layout_entry(0, St::VERTEX_FRAGMENT, uniform_ty),
                layout_entry(1, St::FRAGMENT, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }),
            ],
        });
        let hist_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("hist"),
            layout: None,
            module: &hist_module,
            entry_point: Some("accumulate"),
            compilation_options: Default::default(),
            cache: None,
        });
        let uniform = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: std::mem::size_of::<Params>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let view_params = uniform("view params");
        let hist_draw_params = uniform("hist draw params");
        let bins = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bins"),
            size: scan_core::HIST_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let view_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &view_layout,
            entries: &[entry(0, view_params.as_entire_binding()), entry(1, wgpu::BindingResource::TextureView(&tex_view))],
        });
        let hist_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &hist_pipeline.get_bind_group_layout(0),
            entries: &[entry(0, view_params.as_entire_binding()), entry(1, wgpu::BindingResource::TextureView(&tex_view)), entry(2, bins.as_entire_binding())],
        });
        let hist_draw_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &draw_layout,
            entries: &[entry(0, hist_draw_params.as_entire_binding()), entry(1, bins.as_entire_binding())],
        });
        Gpu {
            key,
            view_module,
            draw_module,
            view_layout,
            draw_layout,
            view_pipelines: Default::default(),
            draw_pipelines: Default::default(),
            hist_pipeline,
            view_params,
            hist_draw_params,
            bins,
            view_group,
            hist_group,
            hist_draw_group,
        }
    }
}

fn pipeline<'a>(
    cache: &'a mut std::collections::HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> &'a wgpu::RenderPipeline {
    cache.entry(format).or_insert_with(|| {
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(layout)], immediate_size: 0 });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&pl),
            vertex: wgpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(format.into())] }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        })
    })
}

#[derive(Default)]
struct Scan {
    gpu: Option<Gpu>,
    hist_tone: Option<Tone>,
    bench: bool,
    first_frame_logged: bool,
}

impl Compositor<State> for Scan {
    fn render(&mut self, f: &mut Frame<'_, State>) {
        let t0 = Instant::now();
        if self.gpu.as_ref().map(|g| g.key) != Some(f.device_key()) {
            let tg = Instant::now();
            self.gpu = Some(Gpu::new(f.device, f.queue, f.device_key(), img()));
            eprintln!("[rune] our GPU setup (texture, shaders, pipelines) {:.0} ms", tg.elapsed().as_secs_f64() * 1e3);
            self.hist_tone = None;
        }
        let gpu = self.gpu.as_mut().unwrap();
        let img_size = (img().width, img().height);

        let scale = f.rt.env().scale;
        let (tone, mut view, mut rect_px) = {
            let s = &mut f.rt.state;
            s.scale = scale;
            if f.dt > 0.0 {
                s.stats.intervals_ms.push(f.dt * 1e3);
            }
            (s.tone, s.view, s.rect_px)
        };

        if self.hist_tone != Some(tone) {
            self.hist_tone = Some(tone);
            // Only the tone matters to the histogram; the image slot rewrites the rest below.
            let p = Params::new([0.0; 4], (1.0, 1.0), img_size, View { center: [0.0; 2], zoom: 1.0 }, true, &tone);
            f.queue.write_buffer(&gpu.view_params, 0, bytemuck::bytes_of(&p));
            f.encoder.clear_buffer(&gpu.bins, 0, None);
            let mut pass = f.encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&gpu.hist_pipeline);
            pass.set_bind_group(0, &gpu.hist_group, &[]);
            let (gx, gy) = Params::hist_groups(img_size);
            pass.dispatch_workgroups(gx, gy, 1);
        }

        let (device, queue, clear) = (f.device, f.queue, f.rt.clear_color());
        f.ui.set_fade_stops(f.rt.fade_stops());
        let tp = Instant::now();
        f.ui.prepare(device, queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
        let prepare_ms = tp.elapsed().as_secs_f64() * 1e3;
        let td = Instant::now();
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            let [x, y, w, h] = site.instance.rect;
            let rect = [x - site.origin[0], y - site.origin[1], w, h];
            let target = (site.size[0] as f32, site.size[1] as f32);
            match site.mark {
                IMAGE_SLOT => {
                    rect_px = (w, h);
                    if view.zoom == 0.0 {
                        view = View::fit(img_size, rect_px);
                    }
                    let p = Params::new(rect, target, img_size, view, site.srgb_blend, &tone);
                    queue.write_buffer(&gpu.view_params, 0, bytemuck::bytes_of(&p));
                    pass.set_pipeline(pipeline(&mut gpu.view_pipelines, device, &gpu.view_module, &gpu.view_layout, site.format));
                    pass.set_bind_group(0, &gpu.view_group, &[]);
                    pass.draw(0..4, 0..1);
                }
                HIST_SLOT => {
                    let p = Params::new(rect, target, img_size, view, site.srgb_blend, &tone);
                    queue.write_buffer(&gpu.hist_draw_params, 0, bytemuck::bytes_of(&p));
                    pass.set_pipeline(pipeline(&mut gpu.draw_pipelines, device, &gpu.draw_module, &gpu.draw_layout, site.format));
                    pass.set_bind_group(0, &gpu.hist_draw_group, &[]);
                    pass.draw(0..4, 0..1);
                }
                _ => {}
            }
        });

        let draw_ms = td.elapsed().as_secs_f64() * 1e3;
        let s = &mut f.rt.state;
        s.prep_sum += prepare_ms;
        s.draw_sum += draw_ms;
        s.view = view;
        s.rect_px = rect_px;
        let render_ms = t0.elapsed().as_secs_f64() * 1e3;
        s.update_sum += f.update_ms;
        s.render_sum += render_ms;
        s.stats.work_ms.push(f.update_ms + render_ms);
        let phases = rune::take_frame_phases();
        let shown = s.show_options;
        s.rec.push(Rec {
            update: f.update_ms,
            render: render_ms,
            phases,
            view_app: VIEW_MS.with(|c| c.replace(0.0)),
            panel: PANEL_MS.with(|c| c.replace(0.0)),
            shown,
        });
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            scan_core::cpu_mark();
            eprintln!("[rune] first frame drawn {:.0} ms after start", STARTED.get().unwrap().elapsed().as_secs_f64() * 1e3);
        }
    }

    fn release_gpu(&mut self) {
        self.gpu = None;
    }

    fn animating(&self) -> bool {
        self.bench
    }
}

fn main() {
    STARTED.set(Instant::now()).ok();
    IMAGE.set(Arc::new(scan_core::load_from_env())).ok();
    let bench = scan_core::bench_seconds().is_some();
    App::new(AppSpec { poll: Some(poll), ..AppSpec::new("SCAN-LAB spike — rune", (1600.0, 1000.0), init, view) })
        .gpu_limits(|adapter, limits| {
            limits.max_texture_dimension_2d = adapter.max_texture_dimension_2d;
        })
        .vsync(!bench)
        .compositor(Scan { bench, ..Scan::default() })
        .run();
}
