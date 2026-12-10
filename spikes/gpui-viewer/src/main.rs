//! Spike 2: the 16-bit film-negative viewer plus the heavy-UI test, in gpui. The same source
//! builds against Zed's gpui (gpui-viewer) and the gpui-ce fork (gpuice-viewer, feature `ce`).
//!
//! On Windows both render with Direct3D 11 and expose no way to run our own GPU code (gpui-ce's
//! `surface` texture variant is compiled for Linux/macOS/web only), so the image is developed on
//! the CPU (rayon, scan_core::ui::develop_viewport) and uploaded as a new `RenderImage` whenever
//! it changes. Neither ships form widgets; the checkbox, slider, dropdown and text field below
//! are minimal hand-written ones (no IME, no selection, no keyboard navigation).
//!
//! SCANLAB_BENCH=<secs> benchmarks (SCANLAB_BENCH_MODE=ui keeps the image still).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, Corners, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderImage, ScrollWheelEvent, SharedString, Window, WindowBounds, WindowOptions,
    anchored, canvas, deferred, div, prelude::*, px, rgb, size, uniform_list,
};
use scan_core::ui::{self, Kind, OptionSpec, Row, Value};
use scan_core::{Image16, Stats, Tone, View};

const NAME: &str = if cfg!(feature = "ce") { "gpui-ce" } else { "gpui" };
const BG: u32 = 0x1e1e1e;
const PANEL: u32 = 0x252526;
const TEXT: u32 = 0xdddddd;
const MUTED: u32 = 0x9a9a9a;
const ACCENT: u32 = 0x3b82f6;
const ROW_H: f32 = 28.0;
const SLIDER_W: f32 = 140.0;

/// CPU-developed image and histogram, shared with the canvas closures.
#[derive(Default)]
struct Raster {
    image: Option<Arc<RenderImage>>,
    image_key: Option<(Tone, [f32; 3], (u32, u32))>,
    hist: Option<Arc<RenderImage>>,
    hist_tone: Option<Tone>,
    /// Image canvas bounds in window coordinates (logical px), and scale.
    bounds: Option<Bounds<Pixels>>,
    scale: f32,
    develop_ms: f64,
    develop_sum: f64,
    /// Timing probes: when render() started, and render→paint latency sum.
    render_at: Option<Instant>,
    to_paint_sum: f64,
    paints: u64,
    stale: Vec<Arc<RenderImage>>,
    bgra: Vec<u8>,
}

fn render_image(bgra: &[u8], w: u32, h: u32) -> Arc<RenderImage> {
    let buf = image::RgbaImage::from_raw(w, h, bgra.to_vec()).expect("buffer size");
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]))
}

#[derive(Clone, Copy, PartialEq)]
enum DragTarget {
    Tone(usize),
    Opt(usize),
    Pan,
}

struct Drag {
    target: DragTarget,
    start_x: f32,
    start_v: f32,
    range: (f32, f32),
    last: [f32; 2],
}

/// One row of the options list: a group header or an option index.
#[derive(Clone, Copy)]
enum OptLine {
    Header(usize),
    Opt(usize),
}

struct Viewer {
    img: Arc<Image16>,
    tone: Tone,
    view: View,
    picking: bool,
    raster: Rc<RefCell<Raster>>,
    specs: Vec<OptionSpec>,
    values: Vec<Value>,
    texts: HashMap<usize, String>,
    focus: HashMap<usize, FocusHandle>,
    groups_open: [bool; 6],
    lines: Vec<OptLine>,
    rows: Rc<Vec<Row>>,
    selected_row: Option<usize>,
    open_select: Option<usize>,
    open_menu: Option<usize>,
    drag: Option<Drag>,
    stats: Stats,
    last_frame: Option<Instant>,
    frames: u64,
    bench: Option<f64>,
    started: Instant,
    render_sum: f64,
    first_logged: bool,
}

const FILE_NAME: usize = usize::MAX;

fn tone_get(t: &Tone, i: usize) -> f32 {
    [t.dmax, t.exposure, t.black, t.white, t.gamma][i]
}
fn tone_set(t: &mut Tone, i: usize, v: f32) {
    *[&mut t.dmax, &mut t.exposure, &mut t.black, &mut t.white, &mut t.gamma][i] = v;
}
const TONE: [(&str, f32, f32); 5] = [("Density range (stops)", 1.0, 8.0), ("Exposure (stops)", -2.0, 2.0), ("Black point", 0.0, 0.5), ("White point", 0.5, 1.0), ("Gamma", 0.3, 3.0)];

impl Viewer {
    fn new(started: Instant, img: Arc<Image16>) -> Viewer {
        let specs = ui::option_specs();
        let values = ui::default_values(&specs);
        let mut texts = HashMap::new();
        texts.insert(FILE_NAME, "scan####.tif".to_string());
        for (i, v) in values.iter().enumerate() {
            match v {
                Value::Int(x) => {
                    texts.insert(i, x.to_string());
                }
                Value::Text(t) => {
                    texts.insert(i, t.clone());
                }
                _ => {}
            }
        }
        let mut v = Viewer {
            img,
            tone: Tone::default(),
            view: View::default(),
            picking: false,
            raster: Default::default(),
            specs,
            values,
            texts,
            focus: HashMap::new(),
            groups_open: [true; 6],
            lines: Vec::new(),
            rows: Rc::new(ui::rows()),
            selected_row: None,
            open_select: None,
            open_menu: None,
            drag: None,
            stats: Stats::default(),
            last_frame: None,
            frames: 0,
            bench: scan_core::bench_seconds(),
            started,
            render_sum: 0.0,
            first_logged: false,
        };
        v.rebuild_lines();
        v
    }

    fn rebuild_lines(&mut self) {
        self.lines.clear();
        for (g, group) in ui::GROUPS.iter().enumerate() {
            self.lines.push(OptLine::Header(g));
            if self.groups_open[g] {
                self.lines.extend((0..self.specs.len()).filter(|&i| self.specs[i].group == *group).map(OptLine::Opt));
            }
        }
    }

    fn image_px(&self) -> (f32, f32) {
        let r = self.raster.borrow();
        r.bounds.map(|b| (b.size.width.as_f32() * r.scale, b.size.height.as_f32() * r.scale)).unwrap_or((0.0, 0.0))
    }

    /// Position of a window point inside the image, in physical px.
    fn local(&self, p: gpui::Point<Pixels>) -> Option<[f32; 2]> {
        let r = self.raster.borrow();
        let b = r.bounds?;
        b.contains(&p).then(|| [(p.x - b.origin.x).as_f32() * r.scale, (p.y - b.origin.y).as_f32() * r.scale])
    }

    // ---- minimal widgets -------------------------------------------------------------------

    fn checkbox(&self, id: SharedString, on: bool, cx: &mut Context<Self>, toggle: impl Fn(&mut Self) + 'static) -> impl IntoElement {
        div()
            .id(id)
            .size(px(16.0))
            .rounded(px(3.0))
            .border_1()
            .border_color(rgb(MUTED))
            .when(on, |d| d.bg(rgb(ACCENT)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                toggle(this);
                cx.notify();
            }))
    }

    fn slider(&self, id: SharedString, target: DragTarget, v: f32, range: (f32, f32), cx: &mut Context<Self>) -> impl IntoElement {
        let frac = ((v - range.0) / (range.1 - range.0)).clamp(0.0, 1.0);
        div()
            .id(id)
            .w(px(SLIDER_W))
            .h(px(14.0))
            .flex()
            .items_center()
            .child(div().relative().w_full().h(px(4.0)).rounded(px(2.0)).bg(rgb(0x444444)).child(div().absolute().h_full().w(px(SLIDER_W * frac)).rounded(px(2.0)).bg(rgb(ACCENT))))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, _| {
                this.drag = Some(Drag { target, start_x: e.position.x.as_f32(), start_v: v, range, last: [0.0; 2] });
            }))
    }

    fn text_field(&mut self, key: usize, width: f32, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = self.focus.entry(key).or_insert_with(|| cx.focus_handle()).clone();
        let focused = handle.is_focused(window);
        let text = self.texts.get(&key).cloned().unwrap_or_default();
        div()
            .id(SharedString::from(format!("tf{key}")))
            .track_focus(&handle)
            .w(px(width))
            .h(px(22.0))
            .px(px(6.0))
            .flex()
            .items_center()
            .rounded(px(3.0))
            .bg(rgb(0x111111))
            .border_1()
            .border_color(rgb(if focused { ACCENT } else { 0x3a3a3a }))
            .text_size(px(12.0))
            .child(if focused { format!("{text}|") } else { text })
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                if let Some(h) = this.focus.get(&key) {
                    window.focus(h, cx);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                let t = this.texts.entry(key).or_default();
                if e.keystroke.key == "backspace" {
                    t.pop();
                } else if let Some(c) = &e.keystroke.key_char {
                    t.push_str(c);
                } else {
                    return;
                }
                let t = t.clone();
                if key != FILE_NAME {
                    match &this.specs[key].kind {
                        Kind::Int { min, max } => {
                            if let Ok(v) = t.parse::<i64>() {
                                this.values[key] = Value::Int(v.clamp(*min, *max));
                            }
                        }
                        _ => this.values[key] = Value::Text(t),
                    }
                }
                cx.notify();
            }))
    }

    fn dropdown(&self, i: usize, choices: &[&'static str], sel: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.open_select == Some(i);
        let mut d = div()
            .id(SharedString::from(format!("dd{i}")))
            .w(px(140.0))
            .h(px(22.0))
            .px(px(6.0))
            .flex()
            .items_center()
            .rounded(px(3.0))
            .bg(rgb(0x333333))
            .text_size(px(12.0))
            .child(format!("{}  v", choices[sel]))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.open_select = if this.open_select == Some(i) { None } else { Some(i) };
                cx.notify();
            }));
        if open {
            let mut list = div().w(px(140.0)).bg(rgb(0x2d2d2d)).border_1().border_color(rgb(0x555555)).rounded(px(3.0)).py(px(2.0));
            for (j, c) in choices.iter().enumerate() {
                list = list.child(
                    div()
                        .id(SharedString::from(format!("dd{i}-{j}")))
                        .px(px(6.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .hover(|s| s.bg(rgb(ACCENT)))
                        .child(*c)
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.values[i] = Value::Choice(j);
                            this.open_select = None;
                            cx.stop_propagation();
                            cx.notify();
                        })),
                );
            }
            d = d.child(deferred(anchored().child(div().mt(px(24.0)).child(list))).popup());
        }
        d
    }

    fn option_line(&mut self, line: OptLine, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let row = div().h(px(ROW_H)).w_full().flex().items_center().gap(px(8.0)).text_size(px(12.0));
        match line {
            OptLine::Header(g) => row
                .id(SharedString::from(format!("grp{g}")))
                .text_color(rgb(TEXT))
                .child(format!("{} {}", if self.groups_open[g] { "-" } else { "+" }, ui::GROUPS[g]))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.groups_open[g] = !this.groups_open[g];
                    this.rebuild_lines();
                    cx.notify();
                }))
                .into_any_element(),
            OptLine::Opt(i) => {
                let label = div().w(px(150.0)).text_color(rgb(MUTED)).child(self.specs[i].label.clone());
                let control = match (self.specs[i].kind.clone(), self.values[i].clone()) {
                    (Kind::Bool, Value::Bool(b)) => self
                        .checkbox(SharedString::from(format!("cb{i}")), b, cx, move |this| {
                            if let Value::Bool(b) = &mut this.values[i] {
                                *b = !*b;
                            }
                        })
                        .into_any_element(),
                    (Kind::Float { min, max }, Value::Float(v)) => div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(self.slider(SharedString::from(format!("sl{i}")), DragTarget::Opt(i), v, (min, max), cx))
                        .child(format!("{v:.2}"))
                        .into_any_element(),
                    (Kind::Int { .. }, _) | (Kind::Text, _) => self.text_field(i, 140.0, window, cx).into_any_element(),
                    (Kind::Choice(c), Value::Choice(s)) => self.dropdown(i, &c, s, cx).into_any_element(),
                    _ => div().child("?").into_any_element(),
                };
                row.child(label).child(control).into_any_element()
            }
        }
    }

    fn menu_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().h(px(28.0)).w_full().flex().items_center().gap(px(2.0)).px(px(4.0)).bg(rgb(PANEL)).text_size(px(13.0));
        for (m, (name, items)) in ui::MENUS.iter().enumerate() {
            let open = self.open_menu == Some(m);
            let mut b = div()
                .id(SharedString::from(format!("menu{m}")))
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(3.0))
                .when(open, |d| d.bg(rgb(ACCENT)))
                .hover(|s| s.bg(rgb(0x3a3a3a)))
                .child(*name)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.open_menu = if this.open_menu == Some(m) { None } else { Some(m) };
                    cx.notify();
                }));
            if open {
                let mut list = div().w(px(170.0)).bg(rgb(0x2d2d2d)).border_1().border_color(rgb(0x555555)).rounded(px(3.0)).py(px(2.0));
                for (j, it) in items.iter().enumerate() {
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("menu{m}-{j}")))
                            .px(px(10.0))
                            .h(px(24.0))
                            .flex()
                            .items_center()
                            .hover(|s| s.bg(rgb(ACCENT)))
                            .child(*it)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.open_menu = None;
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    );
                }
                b = b.child(deferred(anchored().child(div().mt(px(26.0)).child(list))).popup());
            }
            bar = bar.child(b);
        }
        bar
    }

    fn bench_step(&mut self) {
        let Some(b) = self.bench else { return };
        let i = (self.frames as usize * 7) % self.specs.len();
        ui::bench_option_step(self.frames, &self.specs, &mut self.values);
        match &self.values[i] {
            Value::Int(v) => {
                self.texts.insert(i, v.to_string());
            }
            Value::Text(t) => {
                self.texts.insert(i, t.clone());
            }
            _ => {}
        }
        let t = self.started.elapsed().as_secs_f64();
        let px = self.image_px();
        if scan_core::bench_animates_image() && px.0 > 0.0 {
            let fit = View::fit((self.img.width, self.img.height), px);
            scan_core::bench_step(t, fit, &mut self.tone, &mut self.view);
        }
        if t > b {
            eprintln!("{}", self.stats.report(NAME));
            let n = self.stats.intervals_ms.len().max(1) as f64;
            let r = self.raster.borrow();
            eprintln!("[{NAME}] mean render() {:.3} ms, mean CPU develop+upload prep {:.3} ms, render→image prepaint {:.3} ms over {} paints", self.render_sum / n, r.develop_sum / n, r.to_paint_sum / r.paints.max(1) as f64, r.paints);
            let (ws, peak) = scan_core::memory_mb();
            eprintln!("[{NAME}] memory working set {ws:.0} MB, peak {peak:.0} MB");
            std::process::exit(0);
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t0 = Instant::now();
        let now = Instant::now();
        self.raster.borrow_mut().render_at = Some(now);
        if let Some(last) = self.last_frame.replace(now) {
            self.stats.intervals_ms.push((now - last).as_secs_f64() * 1e3);
        }
        if !self.first_logged {
            self.first_logged = true;
            scan_core::cpu_mark();
            eprintln!("[{NAME}] first render {:.0} ms after start", self.started.elapsed().as_secs_f64() * 1e3);
        }
        self.frames += 1;
        self.bench_step();
        if self.bench.is_some() || std::env::var("SCANLAB_SNAP").is_ok() {
            window.request_animation_frame();
        }
        // Free images from previous frames.
        for old in std::mem::take(&mut self.raster.borrow_mut().stale) {
            let _ = window.drop_image(old);
        }

        let t = self.tone;
        let n = self.stats.intervals_ms.len();
        let recent = &self.stats.intervals_ms[n.saturating_sub(60)..];
        let frame = if recent.is_empty() { 0.0 } else { recent.iter().sum::<f64>() / recent.len() as f64 };
        let (ws, _) = scan_core::memory_mb();

        let mut controls = div().w(px(360.0)).h_full().flex().flex_col().gap(px(6.0)).p(px(12.0)).bg(rgb(BG)).text_color(rgb(TEXT)).text_size(px(12.0));
        controls = controls.child(
            div()
                .flex()
                .gap(px(8.0))
                .items_center()
                .child(self.checkbox("invert".into(), t.invert, cx, |this| this.tone.invert = !this.tone.invert))
                .child("Negative (invert)"),
        );
        for (k, (name, lo, hi)) in TONE.iter().enumerate() {
            let v = tone_get(&t, k);
            controls = controls.child(format!("{name}: {v:.2}")).child(self.slider(SharedString::from(format!("tone{k}")), DragTarget::Tone(k), v, (*lo, *hi), cx));
        }
        let button = |id: &'static str, label: String| div().id(id).px(px(10.0)).py(px(4.0)).rounded(px(4.0)).bg(rgb(0x3a3a3a)).hover(|s| s.bg(rgb(0x4a4a4a))).child(label);
        controls = controls
            .child(div().text_color(rgb(MUTED)).child(format!("Film base {:.3} {:.3} {:.3}", t.base[0], t.base[1], t.base[2])))
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(button("pick", if self.picking { "Click the image…".into() } else { "Pick film base".into() }).on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.picking = !this.picking;
                        cx.notify();
                    })))
                    .child(button("reset", "Reset".into()).on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.tone = Tone::default();
                        this.view.zoom = 0.0;
                        cx.notify();
                    }))),
            )
            .child(div().text_color(rgb(MUTED)).child(format!("Zoom {:.1}%  ·  frame {frame:.2} ms  ·  {ws:.0} MB", self.view.zoom * 100.0)));

        // Histogram: CPU bins + CPU drawing, rebuilt when the tone changes.
        let (raster, img) = (self.raster.clone(), self.img.clone());
        controls = controls.child(
            canvas(
                move |b, window, _| {
                    let mut r = raster.borrow_mut();
                    if r.hist_tone != Some(t) {
                        let t0 = Instant::now();
                        let s = window.scale_factor();
                        let (w, h) = ((b.size.width.as_f32() * s) as u32, (b.size.height.as_f32() * s) as u32);
                        let bins = ui::histogram(&img, &t);
                        let mut buf = Vec::new();
                        ui::draw_histogram(&bins, w.max(1), h.max(1), &mut buf);
                        if let Some(old) = r.hist.replace(render_image(&buf, w.max(1), h.max(1))) {
                            r.stale.push(old);
                        }
                        r.hist_tone = Some(t);
                        r.develop_sum += t0.elapsed().as_secs_f64() * 1e3;
                    }
                    r.hist.clone()
                },
                |b, hist, window, _| {
                    if let Some(h) = hist {
                        paint(window, b, h);
                    }
                },
            )
            .w_full()
            .h(px(100.0)),
        );
        controls = controls.child(div().flex().items_center().gap(px(8.0)).child("File name").child(self.text_field(FILE_NAME, 260.0, window, cx)));
        let lines = self.lines.len();
        controls = controls.child(
            uniform_list(
                "options",
                lines,
                cx.processor(|this, range: Range<usize>, window, cx| range.map(|k| this.option_line(this.lines[k], window, cx)).collect::<Vec<_>>()),
            )
            .flex_1()
            .w_full(),
        );

        // Image: developed on the CPU into a RenderImage when tone, view or size change.
        let (raster, img, view) = (self.raster.clone(), self.img.clone(), self.view);
        let image = canvas(
            move |b, window, _| {
                let mut r = raster.borrow_mut();
                if let Some(at) = r.render_at.take() {
                    r.to_paint_sum += at.elapsed().as_secs_f64() * 1e3;
                    r.paints += 1;
                }
                let s = window.scale_factor();
                r.bounds = Some(b);
                r.scale = s;
                let (w, h) = ((b.size.width.as_f32() * s) as u32, (b.size.height.as_f32() * s) as u32);
                if w == 0 || h == 0 {
                    return None;
                }
                let v = if view.zoom == 0.0 { View::fit((img.width, img.height), (w as f32, h as f32)) } else { view };
                let key = (t, [v.center[0], v.center[1], v.zoom], (w, h));
                if r.image_key != Some(key) {
                    let t0 = Instant::now();
                    let mut buf = std::mem::take(&mut r.bgra);
                    ui::develop_viewport(&img, v, &t, w, h, &mut buf);
                    let new = render_image(&buf, w, h);
                    r.bgra = buf;
                    if let Some(old) = r.image.replace(new) {
                        r.stale.push(old);
                    }
                    r.image_key = Some(key);
                    r.develop_ms = t0.elapsed().as_secs_f64() * 1e3;
                    let d = r.develop_ms;
                    r.develop_sum += d;
                }
                r.image.clone()
            },
            |b, image, window, _| {
                if let Some(r) = image.as_ref().and(Some(())) {
                    let _ = r;
                }
                if let Some(i) = image {
                    paint(window, b, i);
                }
            },
        )
        .size_full();
        let image = div()
            .id("image")
            .flex_1()
            .w_full()
            .bg(rgb(0x1c1c1c))
            .child(image)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                let Some(p) = this.local(e.position) else { return };
                if e.click_count == 2 {
                    this.view.zoom = 0.0;
                } else if this.picking {
                    let ip = this.view.to_image(p, this.image_px());
                    this.tone.base = this.img.sample(ip[0] as i64, ip[1] as i64, 4);
                    this.picking = false;
                } else {
                    this.drag = Some(Drag { target: DragTarget::Pan, start_x: 0.0, start_v: 0.0, range: (0.0, 0.0), last: p });
                }
                cx.notify();
            }))
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, _, cx| {
                let Some(p) = this.local(e.position) else { return };
                let dy = e.delta.pixel_delta(px(20.0)).y.as_f32();
                let size = this.image_px();
                if this.view.zoom == 0.0 {
                    this.view = View::fit((this.img.width, this.img.height), size);
                }
                this.view.zoom_at(p, size, (dy * 0.004).exp());
                cx.notify();
            }));

        let rows = self.rows.clone();
        let selected = self.selected_row;
        let header = div().h(px(24.0)).flex().text_color(rgb(MUTED)).children(ui::TABLE_COLUMNS.iter().enumerate().map(|(c, n)| div().when(c == 0, |d| d.w(px(50.0))).when(c > 0, |d| d.flex_1()).child(*n)));
        let table = div().h(px(220.0)).w_full().flex().flex_col().px(px(8.0)).text_size(px(12.0)).text_color(rgb(TEXT)).bg(rgb(BG)).child(header).child(
            uniform_list(
                "queue",
                rows.len(),
                cx.processor(move |_, range: Range<usize>, _, cx| {
                    range
                        .map(|i| {
                            div()
                                .id(i)
                                .h(px(22.0))
                                .w_full()
                                .flex()
                                .items_center()
                                .when(i % 2 == 1, |d| d.bg(rgb(0x232323)))
                                .when(selected == Some(i), |d| d.bg(rgb(ACCENT)))
                                .children((0..5).map(|c| div().when(c == 0, |d| d.w(px(50.0))).when(c > 0, |d| d.flex_1()).child(rows[i].cell(c))))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    this.selected_row = Some(i);
                                    cx.notify();
                                }))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1(),
        );

        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family(".SystemUIFont")
            .child(self.menu_bar(cx))
            .child(div().flex().flex_1().min_h(px(0.0)).child(controls).child(div().flex().flex_col().flex_1().h_full().child(image).child(table)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let Some(d) = &mut this.drag else { return };
                match d.target {
                    DragTarget::Pan => {
                        let r = this.raster.borrow();
                        let Some(b) = r.bounds else { return };
                        let p = [(e.position.x - b.origin.x).as_f32() * r.scale, (e.position.y - b.origin.y).as_f32() * r.scale];
                        drop(r);
                        let (dx, dy) = (p[0] - d.last[0], p[1] - d.last[1]);
                        d.last = p;
                        if this.view.zoom == 0.0 {
                            let size = this.image_px();
                            this.view = View::fit((this.img.width, this.img.height), size);
                        }
                        this.view.pan(dx, dy);
                    }
                    target => {
                        let v = (d.start_v + (e.position.x.as_f32() - d.start_x) / SLIDER_W * (d.range.1 - d.range.0)).clamp(d.range.0, d.range.1);
                        match target {
                            DragTarget::Tone(k) => tone_set(&mut this.tone, k, v),
                            DragTarget::Opt(i) => this.values[i] = Value::Float(v),
                            DragTarget::Pan => {}
                        }
                    }
                }
                cx.notify();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None));
        self.render_sum += t0.elapsed().as_secs_f64() * 1e3;
        root
    }
}

/// Raise a deferred popup above the rest (the forks renamed the method).
trait Popup {
    fn popup(self) -> Self;
}
impl Popup for gpui::Deferred {
    #[cfg(feature = "ce")]
    fn popup(self) -> Self {
        self.priority(1)
    }
    #[cfg(not(feature = "ce"))]
    fn popup(self) -> Self {
        self.with_priority(1)
    }
}

fn paint(window: &mut Window, b: Bounds<Pixels>, image: Arc<RenderImage>) {
    #[cfg(feature = "ce")]
    let _ = window.paint_image(b, b, Corners::default(), 0.0, image, 0, false);
    #[cfg(not(feature = "ce"))]
    let _ = window.paint_image(b, b, Corners::default(), image, 0, false);
}

fn main() {
    let started = Instant::now();
    // SCANLAB_TIMER1=1: 1 ms Windows timer resolution (tests whether gpui's vsync-thread
    // Sleep() fallback, at the default 15.6 ms granularity, is what stretches frames).
    if std::env::var("SCANLAB_TIMER1").is_ok() {
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn timeBeginPeriod(ms: u32) -> u32;
        }
        unsafe { timeBeginPeriod(1) };
    }
    let img = Arc::new(scan_core::load_from_env());
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1600.0), px(1000.0)), cx);
        let img = img.clone();
        let opened = cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() }, move |_, cx| cx.new(|_| Viewer::new(started, img)));
        // Zed's gpui returns a task (dropping it cancels the window); gpui-ce opens synchronously.
        #[cfg(not(feature = "ce"))]
        opened.detach();
        #[cfg(feature = "ce")]
        opened.expect("open window");
        cx.activate(true);
    });
}
