//! Spike: a 16-bit film-negative viewer in egui (eframe + wgpu paint callbacks).
//! The image never leaves the GPU: a fragment shader develops each screen pixel from the raw
//! 16-bit texture, and a compute pass builds the histogram that another shader draws.
//!
//! SCANLAB_IMAGE=<tiff> or SCANLAB_SIZE=WxH picks the image; SCANLAB_BENCH=<secs> benchmarks.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui;
use egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use scan_core::ui::{self, Kind, OptionSpec, Row, Value};
use scan_core::{Image16, Params, Stats, Tone, View};

/// GPU resources, kept in egui-wgpu's callback resources.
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
    img_size: (u32, u32),
    /// Tone the histogram was last built for. Kept GPU-side: egui can discard a frame's
    /// callbacks (multi-pass layout), so app-side bookkeeping would miss rebuilds.
    hist_tone: Option<Tone>,
}

fn uniform(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of::<Params>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl Gpu {
    fn new(rs: &egui_wgpu::RenderState, img: &Image16) -> Gpu {
        let device = &rs.device;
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
            rs.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes as u32), rows_per_image: Some(h) },
                wgpu::Extent3d { width: img.width, height: h, depth_or_array_layers: 1 },
            );
            y += h;
        }
        rs.queue.submit([]);
        eprintln!("[egui] texture upload queued in {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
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
                fragment: Some(wgpu::FragmentState { module: m, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(rs.target_format.into())] }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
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
        Gpu { view_pipeline, hist_draw_pipeline, hist_pipeline, view_params, hist_draw_params, bins, view_group, hist_group, hist_draw_group, img_size: (img.width, img.height), hist_tone: None }
    }
}

/// Paints the developed image; when `hist` is set, also rebuilds the histogram.
struct ViewCallback {
    params: Params,
    tone: Tone,
}

impl CallbackTrait for ViewCallback {
    fn prepare(&self, _: &wgpu::Device, queue: &wgpu::Queue, _: &ScreenDescriptor, encoder: &mut wgpu::CommandEncoder, res: &mut CallbackResources) -> Vec<wgpu::CommandBuffer> {
        let gpu: &mut Gpu = res.get_mut().unwrap();
        queue.write_buffer(&gpu.view_params, 0, bytemuck::bytes_of(&self.params));
        if gpu.hist_tone != Some(self.tone) {
            gpu.hist_tone = Some(self.tone);
            encoder.clear_buffer(&gpu.bins, 0, None);
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&gpu.hist_pipeline);
            pass.set_bind_group(0, &gpu.hist_group, &[]);
            let (gx, gy) = Params::hist_groups(gpu.img_size);
            pass.dispatch_workgroups(gx, gy, 1);
        }
        Vec::new()
    }

    fn paint(&self, _: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, res: &CallbackResources) {
        let gpu: &Gpu = res.get().unwrap();
        pass.set_pipeline(&gpu.view_pipeline);
        pass.set_bind_group(0, &gpu.view_group, &[]);
        pass.draw(0..4, 0..1);
    }
}

struct HistCallback {
    params: Params,
}

impl CallbackTrait for HistCallback {
    fn prepare(&self, _: &wgpu::Device, queue: &wgpu::Queue, _: &ScreenDescriptor, _: &mut wgpu::CommandEncoder, res: &mut CallbackResources) -> Vec<wgpu::CommandBuffer> {
        let gpu: &Gpu = res.get().unwrap();
        queue.write_buffer(&gpu.hist_draw_params, 0, bytemuck::bytes_of(&self.params));
        Vec::new()
    }

    fn paint(&self, _: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, res: &CallbackResources) {
        let gpu: &Gpu = res.get().unwrap();
        pass.set_pipeline(&gpu.hist_draw_pipeline);
        pass.set_bind_group(0, &gpu.hist_draw_group, &[]);
        pass.draw(0..4, 0..1);
    }
}

struct App {
    img: Arc<Image16>,
    tone: Tone,
    view: View,
    picking: bool,
    started: Instant,
    last_frame: Option<Instant>,
    stats: Stats,
    bench: Option<f64>,
    first_frame_logged: bool,
    frames: u64,
    specs: Vec<OptionSpec>,
    values: Vec<Value>,
    rows: Vec<Row>,
    file_name: String,
    selected_row: Option<usize>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, img: Arc<Image16>, started: Instant) -> App {
        let rs = cc.wgpu_render_state.as_ref().expect("wgpu renderer");
        let info = rs.adapter.get_info();
        eprintln!("[egui] adapter {} via {:?}", info.name, info.backend);
        let gpu = Gpu::new(rs, &img);
        rs.renderer.write().callback_resources.insert(gpu);
        let specs = ui::option_specs();
        let values = ui::default_values(&specs);
        App {
            img,
            tone: Tone::default(),
            view: View::default(),
            picking: false,
            started,
            last_frame: None,
            stats: Stats::default(),
            bench: scan_core::bench_seconds(),
            first_frame_logged: false,
            frames: 0,
            specs,
            values,
            rows: ui::rows(),
            file_name: "scan####.tif".into(),
            selected_row: None,
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.heading("Develop");
        ui.checkbox(&mut self.tone.invert, "Negative (invert)");
        ui.add(egui::Slider::new(&mut self.tone.dmax, 1.0..=8.0).text("Density range (stops)"));
        ui.add(egui::Slider::new(&mut self.tone.exposure, -2.0..=2.0).text("Exposure (stops)"));
        ui.add(egui::Slider::new(&mut self.tone.black, 0.0..=0.5).text("Black point"));
        ui.add(egui::Slider::new(&mut self.tone.white, 0.5..=1.0).text("White point"));
        ui.add(egui::Slider::new(&mut self.tone.gamma, 0.3..=3.0).text("Gamma"));
        ui.horizontal(|ui| {
            ui.label("Film base");
            for c in 0..3 {
                ui.add(egui::DragValue::new(&mut self.tone.base[c]).speed(0.002).range(0.01..=1.0).max_decimals(3));
            }
        });
        ui.horizontal(|ui| {
            if ui.selectable_label(self.picking, "Pick film base").clicked() {
                self.picking = !self.picking;
            }
            if ui.button("Reset").clicked() {
                self.tone = Tone::default();
                self.view.zoom = 0.0;
            }
        });
        let n = self.stats.intervals_ms.len();
        let frame = if n > 0 {
            let recent = &self.stats.intervals_ms[n.saturating_sub(60)..];
            recent.iter().sum::<f64>() / recent.len() as f64
        } else {
            0.0
        };
        let (ws, _) = scan_core::memory_mb();
        ui.label(format!("Zoom {:.1}%  ·  frame {frame:.2} ms  ·  {ws:.0} MB", self.view.zoom * 100.0));
    }

    /// All ~200 options in one scrolling list, grouped. Not virtualised: egui lays out every row.
    fn options(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("File name");
            ui.text_edit_singleline(&mut self.file_name);
        });
        egui::ScrollArea::vertical().id_salt("options").show(ui, |ui| {
            for group in ui::GROUPS {
                egui::CollapsingHeader::new(group).default_open(true).show(ui, |ui| {
                    egui::Grid::new(group).num_columns(2).striped(true).show(ui, |ui| {
                        for (spec, value) in self.specs.iter().zip(self.values.iter_mut()).filter(|(s, _)| s.group == group) {
                            ui.label(&spec.label);
                            match (&spec.kind, value) {
                                (Kind::Bool, Value::Bool(b)) => {
                                    ui.checkbox(b, "");
                                }
                                (Kind::Int { min, max }, Value::Int(v)) => {
                                    ui.add(egui::DragValue::new(v).range(*min..=*max));
                                }
                                (Kind::Float { min, max }, Value::Float(v)) => {
                                    ui.add(egui::Slider::new(v, *min..=*max));
                                }
                                (Kind::Choice(choices), Value::Choice(i)) => {
                                    egui::ComboBox::from_id_salt(&spec.key).selected_text(choices[*i]).show_index(ui, i, choices.len(), |j| choices[j]);
                                }
                                (Kind::Text, Value::Text(t)) => {
                                    ui.text_edit_singleline(t);
                                }
                                _ => {
                                    ui.label("?");
                                }
                            }
                            ui.end_row();
                        }
                    });
                });
            }
        });
    }

    /// The scan queue: 1,000 rows, virtualised by egui_extras.
    fn table(&mut self, ui: &mut egui::Ui) {
        use egui_extras::{Column, TableBuilder};
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .column(Column::exact(50.0))
            .column(Column::initial(160.0))
            .column(Column::initial(110.0))
            .column(Column::initial(60.0))
            .column(Column::remainder())
            .header(22.0, |mut h| {
                for c in ui::TABLE_COLUMNS {
                    h.col(|ui| {
                        ui.strong(c);
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, self.rows.len(), |mut row| {
                    let i = row.index();
                    row.set_selected(self.selected_row == Some(i));
                    for c in 0..5 {
                        row.col(|ui| {
                            ui.label(self.rows[i].cell(c));
                        });
                    }
                    if row.response().clicked() {
                        self.selected_row = Some(i);
                    }
                });
            });
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let work = Instant::now();
        if let Some(last) = self.last_frame.replace(work) {
            self.stats.intervals_ms.push(last.elapsed().as_secs_f64() * 1e3);
        }
        let ppp = ctx.pixels_per_point();
        self.frames += 1;
        if self.bench.is_some() {
            ui::bench_option_step(self.frames, &self.specs, &mut self.values);
        }

        egui::Panel::top("menu").show(root, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                for (menu, items) in ui::MENUS {
                    ui.menu_button(menu, |ui| {
                        for item in items {
                            if ui.button(*item).clicked() {
                                ui.close();
                            }
                        }
                    });
                }
            });
        });

        egui::Panel::left("controls").exact_size(360.0).show(root, |ui| {
            self.controls(ui);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 100.0), egui::Sense::hover());
            let px = (rect.width() * ppp, rect.height() * ppp);
            let params = Params::new([0.0, 0.0, px.0, px.1], px, (self.img.width, self.img.height), self.view, true, &self.tone);
            ui.painter().add(egui_wgpu::Callback::new_paint_callback(rect, HistCallback { params }));
            ui.separator();
            self.options(ui);
        });

        egui::Panel::bottom("queue").exact_size(220.0).show(root, |ui| self.table(ui));

        egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
            let rect = ui.available_rect_before_wrap();
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            let px = (rect.width() * ppp, rect.height() * ppp);
            let img_size = (self.img.width, self.img.height);
            let fit = View::fit(img_size, px);
            if self.view.zoom == 0.0 || resp.double_clicked() {
                self.view = fit;
            }
            if let Some(b) = self.bench {
                let t = self.started.elapsed().as_secs_f64();
                if scan_core::bench_animates_image() {
                    scan_core::bench_step(t, fit, &mut self.tone, &mut self.view);
                }
                if t > b {
                    eprintln!("{}", self.stats.report("egui"));
                    let (ws, peak) = scan_core::memory_mb();
                    eprintln!("[egui] memory working set {ws:.0} MB, peak {peak:.0} MB");
                    self.bench = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            if resp.dragged() && !self.picking {
                let d = resp.drag_delta() * ppp;
                self.view.pan(d.x, d.y);
            }
            if let Some(pos) = resp.hover_pos() {
                let p = [(pos.x - rect.left()) * ppp, (pos.y - rect.top()) * ppp];
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    self.view.zoom_at(p, px, (scroll * 0.004).exp());
                }
                if self.picking && resp.clicked() {
                    let ip = self.view.to_image(p, px);
                    self.tone.base = self.img.sample(ip[0] as i64, ip[1] as i64, 4);
                    self.picking = false;
                }
            }
            let params = Params::new([0.0, 0.0, px.0, px.1], px, img_size, self.view, true, &self.tone);
            ui.painter().add(egui_wgpu::Callback::new_paint_callback(rect, ViewCallback { params, tone: self.tone }));
        });

        self.stats.work_ms.push(work.elapsed().as_secs_f64() * 1e3);
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            scan_core::cpu_mark();
            eprintln!("[egui] first frame built {:.0} ms after start", self.started.elapsed().as_secs_f64() * 1e3);
        }
        if self.bench.is_some() {
            ctx.request_repaint();
        }
        // SCANLAB_SNAP=<png>: save a screenshot of the 5th frame and exit.
        if let Ok(path) = std::env::var("SCANLAB_SNAP") {
            ctx.request_repaint();
            if self.frames == 5 {
                ctx.request_screenshot(move |img| {
                    save_png(&path, &img);
                    std::process::exit(0);
                });
            }
        }
    }
}

fn save_png(path: &str, img: &egui::ColorImage) {
    let file = std::fs::File::create(path).expect("snapshot file");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width() as u32, img.height() as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().expect("png header");
    w.write_image_data(bytemuck::cast_slice(img.pixels())).expect("png data");
    eprintln!("[egui] snapshot saved to {path}");
}

fn main() -> eframe::Result {
    let started = Instant::now();
    let img = Arc::new(scan_core::load_from_env());
    let bench = scan_core::bench_seconds().is_some();
    let mut wgpu_options = egui_wgpu::WgpuConfiguration::default();
    if bench {
        wgpu_options.surface.present_mode = wgpu::PresentMode::AutoNoVsync;
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default().with_inner_size([1600.0, 1000.0]).with_title("SCAN-LAB spike — egui"),
        wgpu_options,
        ..Default::default()
    };
    eframe::run_native("scanlab-egui", options, Box::new(move |cc| Ok(Box::new(App::new(cc, img, started)))))
}
