//! The Export dialog: pages, file type, three quality choices and where the file goes, beside a
//! picture of the first page. Advanced holds every setting the three choices stand for.

use rune::{Drag, El, Phase, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, Dialog, Kit, Slider};
use shinscan_image::{ExportDpi, ExportEncoding, ExportFormat, ExportOptions, OutputColor, SourceColorModel};
use shinscan_settings as settings;

use crate::chrome::{Size, Style, button, disclosure, font, hline, look, px};
use crate::page_state::{ActiveModal, Selection};
use crate::{State, doc, jobs, options};

/// Debounce delay before spawning an off-thread trial byte-size / 1:1 loupe render.
const PREVIEW_DEBOUNCE_SECS: f64 = 0.14;

/// What the open dialog knows besides the export options.
pub(crate) struct Flow {
    /// The next free name in the folder for scans.
    pub stem: String,
    /// The file picked with Change…, and whether it exists and may be replaced.
    pub picked: Option<(std::path::PathBuf, bool)>,
    /// Advanced is open.
    exact: bool,
    /// It was just opened: a small window scrolls to it.
    pub reveal: bool,
    /// The first page, in color or gray as it will be stored.
    picture: Option<(u64, bool, rune::Pixels)>,
    /// Whether the left preview shows the 1:1 actual-pixel output loupe instead of the sheet stack.
    pub loupe: bool,
    /// Normalized `[0..1, 0..1]` center of the 1:1 loupe on the target page.
    pub loupe_center: [f32; 2],
    loupe_drag_start: [f32; 2],
    /// Monotonic sequence number for off-thread size + 1:1 loupe estimation.
    preview_seq: u64,
    /// Fingerprint of the last queued preview inputs.
    preview_fp: Option<u64>,
    /// Fingerprint currently waiting for debounce to expire before dispatching.
    pending_fp: Option<u64>,
    /// Clock deadline when the pending debounced estimate should dispatch.
    preview_due: Option<f64>,
    /// True while a background preview estimate for `preview_seq` is in flight.
    preview_busy: bool,
    /// Last completed trial estimate: `(page_count, exact_bytes_for_first_page)`.
    estimate: Option<(usize, u64)>,
    /// Last completed 1:1 actual-pixel output patch rendered through the target encoder.
    loupe_pixels: Option<rune::Pixels>,
}

impl Default for Flow {
    fn default() -> Self {
        Self {
            stem: String::new(),
            picked: None,
            exact: false,
            reveal: false,
            picture: None,
            loupe: false,
            loupe_center: [0.5, 0.5],
            loupe_drag_start: [0.5, 0.5],
            preview_seq: 0,
            preview_fp: None,
            pending_fp: None,
            preview_due: None,
            preview_busy: false,
            estimate: None,
            loupe_pixels: None,
        }
    }
}

/// Human-readable file size (`"842 B"`, `"142 KB"`, `"1.4 MB"`).
pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn preview_fingerprint(s: &State) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let targets = doc::export_targets(s);
    let first = *targets.first()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    first.id.hash(&mut h);
    first.rev.hash(&mut h);
    targets.len().hash(&mut h);
    first.crop.map(|c| c.map(f32::to_bits)).hash(&mut h);
    first.redactions.len().hash(&mut h);
    first.tone.exposure.to_bits().hash(&mut h);
    first.tone.black.to_bits().hash(&mut h);
    first.tone.white.to_bits().hash(&mut h);
    first.tone.gamma.to_bits().hash(&mut h);
    s.export_opts.format.key().hash(&mut h);
    s.export_opts.dpi.hash(&mut h);
    s.export_opts.encoding.key().hash(&mut h);
    s.export_opts.pdf_jpeg.hash(&mut h);
    s.export_opts.jpeg_quality.hash(&mut h);
    s.export_opts.bw_threshold.to_bits().hash(&mut h);
    s.export_flow.loupe.hash(&mut h);
    if s.export_flow.loupe {
        ((s.export_flow.loupe_center[0] * 100.0).round() as i32).hash(&mut h);
        ((s.export_flow.loupe_center[1] * 100.0).round() as i32).hash(&mut h);
    }
    Some(h.finish())
}

/// Schedules or dispatches the debounced background file-size & 1:1 loupe worker while the
/// Export dialog is open. Zero work runs when the dialog is closed.
pub(crate) fn sync_preview(s: &mut State, now: f64, tx: &mut Tx) {
    if !matches!(s.modal, ActiveModal::ExportDialog) {
        s.export_flow.preview_due = None;
        s.export_flow.pending_fp = None;
        return;
    }
    if s.export_opts.validate().is_err() {
        return;
    }
    let Some(fp) = preview_fingerprint(s) else { return };
    if s.export_flow.preview_fp == Some(fp) {
        return;
    }
    if s.export_flow.pending_fp != Some(fp) {
        s.export_flow.pending_fp = Some(fp);
        // First estimate on open starts immediately; subsequent slider drags debounce cleanly.
        let delay = if s.export_flow.estimate.is_none() && !s.export_flow.loupe {
            0.0
        } else {
            PREVIEW_DEBOUNCE_SECS
        };
        let due = now + delay;
        s.export_flow.preview_due = Some(due);
        if delay > 0.0 {
            tx.wake_at(due);
            return;
        }
    }
    if let Some(due) = s.export_flow.preview_due {
        if now + 1e-4 < due {
            tx.wake_at(due);
            return;
        }
    }
    s.export_flow.preview_due = None;
    s.export_flow.pending_fp = None;
    let targets = doc::export_targets(s);
    let page_count = targets.len();
    let Some(first) = targets.first().copied() else { return };
    let Some(export_page) = doc::build_export_page(s, first) else { return };
    s.export_flow.preview_fp = Some(fp);
    s.export_flow.preview_seq = s.export_flow.preview_seq.wrapping_add(1);
    s.export_flow.preview_busy = true;
    jobs::estimate_export_preview(
        s.export_flow.preview_seq,
        export_page,
        page_count,
        s.export_opts,
        s.export_flow.loupe,
        s.export_flow.loupe_center,
    );
}

/// Applies a completed background size / 1:1 loupe result if its sequence number is still current.
pub(crate) fn preview_ready(
    s: &mut State,
    seq: u64,
    page_count: usize,
    bytes_first_page: Option<u64>,
    loupe: Option<(u32, u32, Vec<u8>)>,
) {
    if seq != s.export_flow.preview_seq {
        return;
    }
    s.export_flow.preview_busy = false;
    s.export_flow.estimate = bytes_first_page.map(|b| (page_count, b));
    if let Some((w, h, rgba)) = loupe {
        s.export_flow.loupe_pixels = Some(rune::Pixels::from_rgba(w, h, rgba));
    }
}

/// The choices that set resolution and color together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quality {
    Original,
    Small,
    Smallest,
}

impl Quality {
    const ALL: [Quality; 3] = [Self::Original, Self::Small, Self::Smallest];

    /// Only a PDF is sure to get smaller at 300 dpi, because its images become JPEG too.
    fn name(self, format: ExportFormat) -> &'static str {
        match self {
            Self::Original => "Full quality",
            Self::Small if format == ExportFormat::Pdf => "Small file",
            Self::Small => "Up to 300 dpi",
            Self::Smallest => "Smallest file",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Original => "export-quality-original",
            Self::Small => "export-quality-small",
            Self::Smallest => "export-quality-smallest",
        }
    }

    fn note(self, format: ExportFormat) -> &'static str {
        match self {
            Self::Original if format == ExportFormat::Jpeg => "Full scan resolution",
            Self::Original => "Lossless, full scan resolution",
            Self::Small if format == ExportFormat::Pdf => "JPEG at up to 300 dpi, good for email",
            Self::Small => "Shrinks scans above 300 dpi",
            Self::Smallest if format.check_encoding(ExportEncoding::Bw1).is_ok() => "200 dpi, black and white",
            Self::Smallest => "200 dpi, gray",
        }
    }

    fn apply(self, o: ExportOptions) -> ExportOptions {
        let (dpi, encoding, pdf_jpeg) = match self {
            Self::Original => (ExportDpi::Original, ExportEncoding::MatchPage, false),
            Self::Small => (ExportDpi::Max(300), ExportEncoding::MatchPage, true),
            Self::Smallest if o.format.check_encoding(ExportEncoding::Bw1).is_ok() => (ExportDpi::Max(200), ExportEncoding::Bw1, true),
            Self::Smallest => (ExportDpi::Max(200), ExportEncoding::Gray8, true),
        };
        ExportOptions { dpi, encoding, pdf_jpeg, jpeg_quality: o.format.jpeg_quality(), bw_threshold: ExportOptions::BW_THRESHOLD, ..o }
    }

    /// The choice these options amount to. A setting matters only where it is used.
    fn of(o: ExportOptions) -> Option<Self> {
        Self::ALL.into_iter().find(|q| {
            let want = q.apply(o);
            want.dpi == o.dpi && want.encoding == o.encoding
                && (!has_pdf_images(o) || want.pdf_jpeg == o.pdf_jpeg)
                && (!makes_jpeg(o) || want.jpeg_quality == o.jpeg_quality)
                && (o.encoding != ExportEncoding::Bw1 || want.bw_threshold == o.bw_threshold)
        })
    }
}

/// Which pages go out, and whether together.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Together,
    Separate,
    Page,
}

impl Scope {
    fn key(self) -> &'static str {
        match self {
            Self::Together => "export-scope-all",
            Self::Separate => "export-scope-separate",
            Self::Page => "export-scope-page",
        }
    }
}

/// Whether the images of a PDF can be lossless or JPEG: black and white has its own small form.
fn has_pdf_images(o: ExportOptions) -> bool {
    o.format == ExportFormat::Pdf && o.encoding != ExportEncoding::Bw1
}

/// Whether the JPEG quality matters.
fn makes_jpeg(o: ExportOptions) -> bool {
    o.format == ExportFormat::Jpeg || has_pdf_images(o) && o.pdf_jpeg
}

/// The settings in a few words, beside Advanced.
fn in_short(o: ExportOptions) -> String {
    let dpi = match o.dpi {
        ExportDpi::Original => "Full resolution".to_owned(),
        ExportDpi::Max(d) => format!("Up to {d} dpi"),
    };
    let mut parts = vec![dpi, color_name(o.encoding).0.to_owned()];
    if makes_jpeg(o) {
        parts.push(format!("JPEG {}", o.jpeg_quality));
    } else if o.encoding != ExportEncoding::Bw1 {
        parts.push("Lossless".into());
    } else if o.bw_threshold != ExportOptions::BW_THRESHOLD {
        parts.push(format!("Darkness {:.0}%", o.bw_threshold * 100.0));
    }
    parts.join(" · ")
}

fn set_format(s: &mut State, format: ExportFormat) {
    let quality = Quality::of(s.export_opts);
    s.export_opts.format = format;
    if let Some(q) = quality {
        s.export_opts = q.apply(s.export_opts);
    } else if format.check_encoding(s.export_opts.encoding).is_err() {
        s.export_opts.encoding = ExportEncoding::MatchPage;
    }
}

/// Prepares the dialog for the pages chosen.
pub(crate) fn begin(s: &mut State) {
    let plan = crate::save_plan(s);
    s.export_flow = Flow {
        stem: jobs::next_stem(&plan.folder, &plan.pattern),
        exact: Quality::of(s.export_opts).is_none(),
        ..Default::default()
    };
    refresh_picture(s);
}

/// Longest side of the picture, in pixels: twice its size in the design.
const PICTURE_PX: u32 = 640;

fn refresh_picture(s: &mut State) {
    let gray = s.export_opts.encoding.is_monochrome();
    let targets = doc::export_targets(s);
    let Some(p) = targets.first() else { return };
    if s.export_flow.picture.as_ref().is_some_and(|(id, g, _)| (*id, *g) == (p.id, gray)) {
        return;
    }
    let picture = doc::picture(p, PICTURE_PX, gray).map(|px| (p.id, gray, px));
    s.export_flow.picture = picture;
}

/// What the file will hold: pages, sheet, resolution and colors.
pub(crate) fn export_summary(targets: &[&doc::Page], opts: ExportOptions) -> String {
    let Some(first) = targets.first() else { return "No pages selected".into() };
    // Per page: resolution before and after, pixels after, and the paper it lies on.
    let facts = |p: &doc::Page| {
        let (sw, sh) = p.output_pixels().unwrap_or(p.original_size);
        let (sx, sy) = p.rendered_dpi();
        let blended = crate::page_state::blended_sheet_mm_for(p);
        let (size, mm, (ox, _)) = opts.dpi.target_geometry(sw, sh, sx, sy, blended);
        let sheet = crate::page_state::pdf_sheet_for(p).filter(|_| opts.format == ExportFormat::Pdf).map(|s| s.size_mm).or(blended);
        let paper = match sheet.map(|mm| (mm, options::PAPERS[options::paper_index(Some(mm))])) {
            Some((_, name)) if name != "Custom" => name.to_owned(),
            Some((mm, _)) => format!("{:.0} × {:.0} mm", mm.0, mm.1),
            None => format!("{:.0} × {:.0} mm", mm.0, mm.1),
        };
        (sx, ox, size, paper)
    };
    let (sx, ox, size, paper) = facts(first);
    let mut parts = vec![format!("{} page{}", targets.len(), if targets.len() == 1 { "" } else { "s" })];
    if targets.iter().all(|p| facts(p).3 == paper) {
        parts.push(paper);
    }
    if targets.len() == 1 {
        parts.push(if (ox - sx).abs() >= 0.5 { format!("{sx:.0} → {ox:.0} dpi") } else { format!("{ox:.0} dpi") });
        parts.push(format!("{} × {} pixels", size.0, size.1));
    } else {
        let all: Vec<f32> = targets.iter().map(|p| facts(p).1).collect();
        let (lo, hi) = all.iter().fold((f32::MAX, 0.0f32), |(lo, hi), &d| (lo.min(d), hi.max(d)));
        parts.push(if hi - lo < 0.5 { format!("{lo:.0} dpi") } else { format!("{lo:.0}–{hi:.0} dpi") });
    }
    match color_name(opts.encoding) {
        ("As edited", _) => {}
        (_, long) => parts.push(long.to_lowercase()),
    }
    parts.join(", ")
}

/// Short and full name of a way to store color.
fn color_name(e: ExportEncoding) -> (&'static str, &'static str) {
    match e {
        ExportEncoding::MatchPage => ("As edited", "Color or gray, as each page looks now"),
        ExportEncoding::Gray8 => ("Gray", "Gray"),
        ExportEncoding::Gray16 => ("Gray 16", "Gray, 16 bits"),
        ExportEncoding::Bw1 => ("B&W", "Black and white"),
        ExportEncoding::Rgb8 => ("Color", "Color"),
        ExportEncoding::Rgb16 => ("Color 16", "Color, 16 bits"),
    }
}

fn color_discard_warning(targets: &[&doc::Page], opts: ExportOptions) -> Option<&'static str> {
    let has_color = targets.iter().any(|p| {
        p.effective_opts().color == OutputColor::Color && p.source_meta.color_model == SourceColorModel::Rgb
    });
    match opts.encoding {
        ExportEncoding::Bw1 if has_color => Some("Colors and shades become pure black or white. Your pages keep them."),
        e if e.is_monochrome() && has_color => Some("Colors become gray in the file. Your pages keep them."),
        _ => None,
    }
}

fn cancel(s: &mut State) {
    s.modal = ActiveModal::None;
    doc::end_export(s);
}

pub(crate) fn proceed(s: &mut State) {
    if let Err(err) = s.export_opts.validate() {
        s.status = err;
        return;
    }
    s.modal = ActiveModal::None;
    // What a PDF held besides its look matters only when exporting to PDF.
    if s.export_opts.format == ExportFormat::Pdf && crate::hidden::start(s) {
        return;
    }
    doc::export_now(s);
}

/// Pannable 1:1 actual-pixel output loupe rendered through the real export encoder.
fn loupe_view(s: &State, k: &Kit) -> El {
    let l = look(k);
    let side = px(224.0);
    let frame = match &s.export_flow.loupe_pixels {
        Some(pixels) => el().pixels(pixels).w(side).h(side),
        None => col()
            .w(side)
            .h(side)
            .center()
            .fill(k.c.bg_deep)
            .child(text("Rendering 1:1…").font(font(13.0, 400.0)).color(k.c.text_muted)),
    };
    let box_el = el()
        .key("export-loupe")
        .w(side)
        .h(side)
        .radius(px(8.0))
        .clip_corners([px(8.0); 4])
        .border(1.0, l.edge_strong)
        .cursor(rune::Cursor::Grab)
        .role("img")
        .label("1:1 output preview loupe, drag to pan")
        .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| match d.phase {
            Phase::Down => s.export_flow.loupe_drag_start = s.export_flow.loupe_center,
            Phase::Move => {
                let scale = 1.0 / 320.0;
                s.export_flow.loupe_center = [
                    (s.export_flow.loupe_drag_start[0] - d.dx * scale).clamp(0.0, 1.0),
                    (s.export_flow.loupe_drag_start[1] - d.dy * scale).clamp(0.0, 1.0),
                ];
            }
            _ => {}
        })
        .child(frame);
    col()
        .items_center()
        .gap(px(8.0))
        .child(box_el)
        .child(text("1:1 output pixels · drag to pan").font(font(12.0, 400.0)).color(k.c.text_muted))
}

/// Compact estimated file-size readout rendered outside `export-summary`.
fn size_readout(s: &State, k: &Kit, targets_len: usize) -> El {
    let label = match (s.export_flow.estimate, s.export_flow.preview_busy) {
        (Some((n, bytes)), busy) if n == targets_len && bytes > 0 => {
            let total = bytes.saturating_mul(n.max(1) as u64);
            let approx = if n > 1 { "~" } else { "" };
            let suffix = if busy { " …" } else { "" };
            format!("Est. size: {approx}{}{suffix}", format_bytes(total))
        }
        (_, true) => "Estimating size…".into(),
        _ => String::new(),
    };
    text(label)
        .key("export-size-estimate")
        .font(font(12.0, 500.0))
        .color(k.c.text_muted)
        .align(rune::Align::Center)
        .w_full()
        .h(px(18.0))
}

/// Compact preview mode switcher (`Sheet` / `1:1 Loupe`) above the Export dialog preview pane.
fn preview_toggle(s: &State, k: &Kit) -> El {
    let ids = ["export-preview-sheet".to_owned(), "export-preview-loupe".to_owned()];
    let names = ["Sheet", "1:1 Loupe"];
    let tips = [
        Some("Whole-page sheet preview"),
        Some("Inspect actual encoded output pixels at 1:1 (JPEG quality & B&W threshold)"),
    ];
    settings::segments_with_ids(
        k,
        "Preview mode",
        &ids,
        &names,
        Some(usize::from(s.export_flow.loupe)),
        &tips,
        |s: &mut State, i| {
            s.export_flow.loupe = i == 1;
        },
    )
}

/// The first page on its sheet, with the edges of the pages behind it.
fn stack(s: &State, p: &doc::Page, count: usize) -> El {
    let sheet = crate::page_state::embed_sheet_px(p).filter(|_| s.export_opts.format == ExportFormat::Pdf);
    let aspect = sheet.map_or_else(|| crate::panels::aspect(p), |g| g.sheet_mm.0 / g.sheet_mm.1).max(0.02);
    let w = px(224.0).min(px(283.0) * aspect);
    let h = w / aspect;
    let image = |w: f32, h: f32| match (&s.export_flow.picture, &p.thumb) {
        (Some((id, _, px)), _) if *id == p.id => el().pixels(px).w(w).h(h),
        (_, Some((_, px))) => el().pixels(px).w(w).h(h),
        _ => el().w(w).h(h),
    };
    let front = match sheet {
        Some(g) => {
            let f = w / g.sheet_px.0;
            el().w(w).h(h).fill(rune::Color::WHITE)
                .child(image(g.item_px.0 * f, g.item_px.1 * f).absolute(g.offset_px.0 * f, g.offset_px.1 * f))
        }
        None => image(w, h),
    };
    let behind = count.saturating_sub(1).min(2);
    let step = px(7.0);
    let mut all = el().w(w + step * behind as f32).h(h + step * behind as f32);
    for i in (1..=behind).rev() {
        let shade = rune::color::hex(if i == 1 { "#d4d4d8" } else { "#a1a1aa" }).unwrap();
        all = all.child(el().w(w).h(h).fill(shade).absolute(step * i as f32, step * i as f32));
    }
    all.child(front.absolute(0.0, 0.0)).role("img").label("First page of the export")
}

fn group(k: &Kit, name: &str, control: El) -> El {
    col().w_full().gap(px(8.0)).child(text(name.to_owned()).font(font(14.0, 500.0)).color(k.c.text_base)).child(control)
}

/// A name with its choices beside it.
fn exact_row(k: &Kit, name: &str, control: El) -> El {
    row().w_full().gap(px(12.0)).center_y()
        .child(text(name.to_owned()).font(font(13.0, 400.0)).color(look(k).soft).w(px(84.0)))
        .child(col().w(0.0).grow(1.0).child(control))
}

fn quality_card(k: &Kit, q: Quality, format: ExportFormat, on: bool) -> El {
    let l = look(k);
    let card = col().key(q.key()).w(0.0).grow(1.0).padding(px(13.0)).gap(px(2.0)).radius(px(11.0))
        .border(1.5, if on { k.c.text_base } else { l.edge_strong })
        .fill(if on { l.raised } else { rune::Color::TRANSPARENT })
        .hover_fill(l.raised)
        .focusable(true)
        .role("radio")
        .checked(on)
        .label(format!("{}: {}", q.name(format), q.note(format)))
        .on_press(move |s: &mut State| {
            s.export_opts = q.apply(s.export_opts);
            refresh_picture(s);
        })
        .child(text(q.name(format)).font(font(14.0, 600.0)).color(k.c.text_base).a11y_hidden())
        .child(text(q.note(format)).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full().a11y_hidden());
    k.focus_ring(k.apply_interaction_motion(card), 2.0, 2.0)
}

/// A slider with its value at the right.
fn level(k: &Kit, key: &'static str, name: &str, v: f32, range: std::ops::RangeInclusive<f32>, shown: String, set: fn(&mut State, f32)) -> El {
    let s = Slider::new(key, v).range(range).label(name.to_owned()).hide_label().value_text(shown.clone()).fill().on_change(move |s: &mut State, v, _| set(s, v)).build(k);
    row().w_full().h(px(35.0)).gap(px(12.0)).center_y()
        .child(col().w(0.0).grow(1.0).child(s))
        .child(text(shown).font(font(13.0, 400.0)).color(k.c.text_muted).a11y_hidden())
}

fn jpeg_level(k: &Kit, opts: ExportOptions, shown: String) -> El {
    let range = ExportOptions::JPEG_QUALITIES;
    level(k, "export-jpeg-quality", "JPEG quality", f32::from(opts.jpeg_quality), f32::from(*range.start())..=f32::from(*range.end()), shown, |s, v| {
        s.export_opts.jpeg_quality = v.round() as u8;
    })
    .help("Higher looks better, lower makes a smaller file")
}

/// Resolution, color and how it is stored, one row each.
fn exact(k: &Kit, opts: ExportOptions) -> El {
    let ids: Vec<String> = ExportDpi::PRESETS.iter().map(|d| format!("export-dpi-{}", d.key())).collect();
    let names: Vec<String> = ExportDpi::PRESETS.iter().map(|d| match d {
        ExportDpi::Original => "Full".to_owned(),
        ExportDpi::Max(d) => d.to_string(),
    }).collect();
    let dpi = settings::segments_with_ids(k, "Highest resolution in dpi", &ids, &names, ExportDpi::PRESETS.iter().position(|d| *d == opts.dpi), &[], |s: &mut State, i| {
        s.export_opts.dpi = ExportDpi::PRESETS[i];
    });
    let colors: Vec<ExportEncoding> = ExportEncoding::ALL.into_iter().filter(|e| opts.format.check_encoding(*e).is_ok()).collect();
    let ids: Vec<String> = colors.iter().map(|e| format!("export-enc-{}", e.key())).collect();
    let names: Vec<&str> = colors.iter().map(|e| color_name(*e).0).collect();
    let tips: Vec<Option<&str>> = colors.iter().map(|e| Some(color_name(*e).1)).collect();
    let at = colors.iter().position(|e| *e == opts.encoding);
    let color = settings::segments_with_ids(k, "Color", &ids, &names, at, &tips, move |s: &mut State, i| {
        s.export_opts.encoding = colors[i];
        refresh_picture(s);
    });
    let mut rows = col().key("export-exact").w_full().gap(px(8.0))
        .child(exact_row(k, "Up to dpi", dpi))
        .child(exact_row(k, "Color", color));
    if has_pdf_images(opts) {
        let ids = ["export-pdf-lossless".to_owned(), "export-pdf-jpeg".to_owned()];
        let tips = [Some("Every pixel exactly as you see it"), Some("Often about a quarter of the size")];
        let kind = settings::segments_with_ids(k, "Images in the PDF", &ids, &["Lossless", "JPEG"], Some(usize::from(opts.pdf_jpeg)), &tips, |s: &mut State, i| {
            s.export_opts.pdf_jpeg = i == 1;
        });
        let mut images = row().w_full().gap(px(16.0)).center_y().child(col().w(0.0).grow(1.0).child(kind));
        // The place stays taken, so the two buttons keep their size.
        let mut quality = col().w(0.0).grow(1.0);
        if opts.pdf_jpeg {
            quality = quality.child(jpeg_level(k, opts, format!("Quality {}", opts.jpeg_quality)));
        }
        images = images.child(quality);
        rows = rows.child(exact_row(k, "Images", images));
    }
    if opts.format == ExportFormat::Jpeg {
        rows = rows.child(exact_row(k, "Quality", jpeg_level(k, opts, opts.jpeg_quality.to_string())));
    }
    if opts.encoding == ExportEncoding::Bw1 {
        let dark = level(k, "export-bw-darkness", "Darkness", opts.bw_threshold * 100.0, 40.0..=85.0, format!("{:.0}%", opts.bw_threshold * 100.0), |s, v| {
            s.export_opts.bw_threshold = v.round() / 100.0;
        });
        rows = rows.child(exact_row(k, "Darkness", dark.help("Higher keeps faint print, lower drops smudges and shadows")));
    }
    rows
}

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    if !matches!(s.modal, ActiveModal::ExportDialog) {
        return;
    }
    let l = look(k);
    let targets = doc::export_targets(s);
    let opts = s.export_opts;
    let w = px(900.0).min(width - 32.0);
    // Tall enough for Advanced to open without anything else moving.
    let h = px(736.0).min(height - 32.0);
    let pinned = h >= px(600.0);
    let narrow = w < px(780.0);

    // The file, or the files when every page gets its own.
    let dest = doc::export_dest(s);
    let files = opts.files(targets.len());
    let name = dest.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let name = match (files, name.rsplit_once('.')) {
        (2.., Some((stem, ext))) => format!("{stem}-1.{ext} to {stem}-{files}.{ext}"),
        _ => name,
    };
    let folder = dest.parent().map(|d| d.display().to_string()).unwrap_or_default();
    let summary = |center: bool| {
        let words = |t: String, weight: f32, size: f32, c| {
            let t = text(t).font(font(size, weight)).color(c).wrap().w_full();
            if center { t.align(rune::Align::Center) } else { t }
        };
        // Numbers stay with their units, and two lines have room, so the picture keeps its place.
        let facts = export_summary(&targets, opts).replace(" × ", "\u{a0}×\u{a0}").replace(" mm", "\u{a0}mm").replace(" dpi", "\u{a0}dpi").replace(" pixels", "\u{a0}pixels");
        col().key("export-summary").w_full().gap(px(2.0)).min_h(px(if center { 58.0 } else { 0.0 }))
            .child(words(name.clone(), 600.0, 14.0, k.c.text_base))
            .child(words(facts, 400.0, 13.0, l.soft))
    };

    let mut body = col().w_full().gap(px(20.0))
        .child(text("Export").font(font(19.0, 600.0)).color(k.c.text_base).role("heading"));
    if s.pages.len() > 1 {
        let sel = doc::selected_ids(s);
        let one = match s.selection {
            Selection::Page(id) => Some(id),
            _ => s.export_page_ids.as_deref().and_then(|v| v.first().copied()),
        }
        .or(s.pages.first().map(|p| p.id));
        let number = s.pages.iter().position(|p| Some(p.id) == one).map_or(1, |i| i + 1);
        let subset_ids: Vec<u64> = if sel.len() > 1 {
            sel
        } else {
            one.into_iter().collect()
        };
        let subset_label = if subset_ids.len() > 1 {
            format!("{} selected pages", subset_ids.len())
        } else {
            format!("Page {number} only")
        };
        let n = s.pages.len();
        // Only a PDF can hold several pages; the other types make a file for each anyway.
        let scopes = if opts.format == ExportFormat::Pdf {
            vec![(Scope::Together, "All in one PDF".to_owned()), (Scope::Separate, format!("{n} separate PDFs")), (Scope::Page, subset_label)]
        } else {
            vec![(Scope::Together, format!("All {n} pages")), (Scope::Page, subset_label)]
        };
        let now = match s.export_page_ids {
            Some(_) => Scope::Page,
            None if opts.format == ExportFormat::Pdf && opts.separate => Scope::Separate,
            None => Scope::Together,
        };
        let ids: Vec<String> = scopes.iter().map(|(c, _)| c.key().to_owned()).collect();
        let names: Vec<String> = scopes.iter().map(|(_, name)| name.clone()).collect();
        let at = scopes.iter().position(|(c, _)| *c == now);
        body = body.child(group(k, "Pages", settings::segments_with_ids(k, "Pages", &ids, &names, at, &[], move |s: &mut State, i| {
            let scope = scopes[i].0;
            s.export_page_ids = if scope == Scope::Page { Some(subset_ids.clone()) } else { None };
            if s.export_opts.format == ExportFormat::Pdf && scope != Scope::Page {
                s.export_opts.separate = scope == Scope::Separate;
            }
            refresh_picture(s);
        })));
    }
    let ids: Vec<String> = ExportFormat::ALL.iter().map(|f| format!("export-fmt-{}", f.key())).collect();
    let names: Vec<&str> = ExportFormat::ALL.iter().map(|f| f.label()).collect();
    body = body.child(group(k, "File type", settings::segments_with_ids(k, "File type", &ids, &names, ExportFormat::ALL.iter().position(|f| *f == opts.format), &[], |s: &mut State, i| {
        set_format(s, ExportFormat::ALL[i]);
        refresh_picture(s);
    })));

    let quality = Quality::of(opts);
    let mut cards = row().w_full().gap(px(10.0)).role("radiogroup").label("Quality");
    for q in Quality::ALL {
        cards = cards.child(quality_card(k, q, opts.format, quality == Some(q)));
    }
    let mut choices = col().w_full().gap(px(10.0)).child(cards);
    if let Some(warn) = color_discard_warning(&targets, opts) {
        choices = choices.child(text(warn).key("export-warning").font(font(13.0, 400.0)).color(l.soft).wrap().w_full());
    }
    let short = if quality.is_none() { format!("Custom: {}", in_short(opts)) } else { in_short(opts) };
    choices = choices.child(disclosure(k, "export-exact-open", "Advanced", short, s.export_flow.exact, |s| {
        s.export_flow.exact = !s.export_flow.exact;
        s.export_flow.reveal = s.export_flow.exact;
    }));
    if s.export_flow.exact {
        choices = choices.child(exact(k, opts));
    }
    body = body.child(group(k, "Quality", choices));

    let place = row().w_full().gap(px(8.0)).center_y()
        .child(
            row().key("export-folder").w(0.0).grow(1.0).h(px(settings::CONTROL_H)).px(px(settings::FIELD_PAD)).center_y().radius(px(settings::CONTROL_RADIUS)).fill(k.c.layer_01).border(1.0, l.edge)
                .child(text(folder.clone()).font(font(14.0, 400.0)).color(l.soft).truncate().w(0.0).grow(1.0))
                .help(folder),
        )
        .child(button(k, Button::new("Change…").help("Choose another folder or name for this export").on_press(|s: &mut State, tx: &mut Tx| doc::pick_export_dest(s, tx)), Style::Bordered, Size::Normal).key("export-change"));
    let place = group(k, "Save to", place);
    let mut pin = None;
    if pinned {
        pin = Some(col().w_full().px(px(28.0)).pt(px(4.0)).pb(px(20.0)).child(place));
    } else {
        body = body.child(place);
    }
    if narrow {
        body = body.child(summary(false));
    }

    let go = if files > 1 { format!("Export {files} {}", if opts.format == ExportFormat::Pdf { "PDFs" } else { "files" }) } else { format!("Export {}", opts.format.label()) };
    let footer = row().w_full().h(px(64.0)).px(px(28.0)).gap(px(8.0)).center_y().justify_end()
        .child(button(k, Button::new("Cancel").on_press(cancel), Style::Quiet, Size::Normal).key("export-cancel"))
        .child(button(k, Button::new(go).disabled(targets.is_empty() || opts.validate().is_err()).on_press(proceed), Style::Primary, Size::Normal).key("export-continue"));
    let mut main = col().w(0.0).grow(1.0).h_full().min_h(0.0)
        .child(col().key("export-body").w_full().grow(1.0).min_h(0.0).px(px(28.0)).pt(px(24.0)).pb(px(if pinned { 12.0 } else { 24.0 })).scroll(ScrollSpec::default()).child(body));
    if let Some(pin) = pin {
        main = main.child(pin);
    }
    let main = main.child(hline(k)).child(footer);
    let mut content = row().w_full().h(h).min_h(0.0).clip_corners([15.0; 4]).fill(l.popover);
    if let Some(p) = targets.first().filter(|_| !narrow) {
        let preview = if s.export_flow.loupe {
            loupe_view(s, k)
        } else {
            stack(s, p, targets.len())
        };
        content = content.child(
            col().w(px(320.0)).h_full().padding(px(24.0)).gap(px(12.0)).fill(crate::ui::canvas_grey(k.dark))
                .child(preview_toggle(s, k))
                .child(col().w_full().grow(1.0).min_h(0.0).center().child(preview))
                .child(col().w_full().gap(px(4.0)).child(summary(true)).child(size_readout(s, k, targets.len()))),
        );
    }
    Dialog::new("export-dialog", "Export")
        .open(true)
        .header(false)
        .body_padded(false)
        .body_scrollable(false)
        .width(w)
        .height(h)
        .child(content.child(main))
        .on_close(cancel)
        .build(k, layer);
}
#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{ColorMode, ScanRequest, Source};
    use shinscan_image::{Image16, PageOptions, SheetMode, SourceFacts};

    #[test]
    fn live_summary_reflects_600_to_300_a4_and_mixed_dpi_binder() {
        let mut s = crate::initial_state();
        let req600 = ScanRequest { source: Source::Flatbed, resolution: 600, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let req150 = ScanRequest { source: Source::Flatbed, resolution: 150, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let p1_orig = crate::packed(&Image16 { width: 4961, height: 7016, data: vec![65535; 4], srgb: true });
        let mut p1 = doc::new_page_with_meta(
            &mut s,
            Image16 { width: 4961, height: 7016, data: vec![65535; 4], srgb: true },
            req600,
            SourceFacts::confirmed(600.0, 8, SourceColorModel::Rgb, "eSCL"),
            "p1".into(),
        );
        p1.rendered = Some(p1_orig);
        p1.rendered_size = Some((4961, 7016));
        p1.opts = Some(PageOptions { paper: Some((210.0, 297.0)), sheet_mode: SheetMode::Blend, ..Default::default() });
        p1.placement = Some(((210.0, 297.0), shinscan_image::Placement::Placed { item_mm: (210.0, 297.0) }));

        let p2_orig = crate::packed(&Image16 { width: 1240, height: 1754, data: vec![65535; 4], srgb: true });
        let mut p2 = doc::new_page_with_meta(
            &mut s,
            Image16 { width: 1240, height: 1754, data: vec![65535; 4], srgb: true },
            req150,
            SourceFacts::confirmed(150.0, 8, SourceColorModel::Rgb, "eSCL"),
            "p2".into(),
        );
        p2.rendered = Some(p2_orig);
        p2.rendered_size = Some((1240, 1754));

        let opts = ExportOptions { format: ExportFormat::Pdf, dpi: ExportDpi::Max(300), encoding: ExportEncoding::MatchPage, ..Default::default() };
        let one = export_summary(&[&p1], opts);
        assert!(one.contains("600 → 300 dpi"), "got: {one}");
        assert!(one.contains("2480 × 3508 pixels"), "got: {one}");
        assert!(one.starts_with("1 page, A4, "), "got: {one}");
        assert!(export_summary(&[&p1], ExportOptions { encoding: ExportEncoding::Bw1, ..opts }).ends_with(", black and white"));

        let mixed = export_summary(&[&p1, &p2], opts);
        assert!(mixed.contains("2 pages"), "got: {mixed}");
        assert!(mixed.contains("150–300 dpi"), "got: {mixed}");
    }

    #[test]
    fn every_quality_fits_every_format_and_is_recognized_again() {
        for format in ExportFormat::ALL {
            for q in Quality::ALL {
                let o = q.apply(ExportOptions { format, ..Default::default() });
                assert_eq!(o.validate(), Ok(()), "{q:?} as {format:?}");
                assert_eq!(Quality::of(o), Some(q), "{q:?} as {format:?}");
            }
        }
        let own = ExportOptions { dpi: ExportDpi::Max(150), ..Default::default() };
        assert_eq!(Quality::of(own), None);
        assert_eq!(Quality::of(ExportOptions { pdf_jpeg: true, ..Default::default() }), None, "full resolution as JPEG is a choice of one's own");
        assert_eq!(Quality::of(ExportOptions { pdf_jpeg: true, format: ExportFormat::Png, ..Default::default() }), Some(Quality::Original), "a PNG has no such setting");
        assert_eq!(Quality::of(ExportOptions::default()), Some(Quality::Original), "lossless unless asked otherwise");
    }

    #[test]
    fn advanced_settings_make_a_choice_of_ones_own_only_where_they_are_used() {
        let small = Quality::Small.apply(ExportOptions::default());
        assert_eq!(in_short(small), "Up to 300 dpi · As edited · JPEG 90");
        let own = ExportOptions { jpeg_quality: 70, ..small };
        assert_eq!((Quality::of(own), in_short(own).as_str()), (None, "Up to 300 dpi · As edited · JPEG 70"));
        assert_eq!(Quality::of(ExportOptions { pdf_jpeg: false, dpi: ExportDpi::Original, ..own }), Some(Quality::Original), "a lossless file has no JPEG quality");
        let bw = Quality::Smallest.apply(ExportOptions::default());
        assert_eq!(in_short(bw), "Up to 200 dpi · B&W");
        let faint = ExportOptions { bw_threshold: 0.5, ..bw };
        assert_eq!((Quality::of(faint), in_short(faint).as_str()), (None, "Up to 200 dpi · B&W · Darkness 50%"));
        assert_eq!(Quality::of(ExportOptions { bw_threshold: 0.5, ..small }), Some(Quality::Small), "color has no darkness");

        // Another file type keeps the quality of one's own, and a choice takes the one that suits.
        let mut s = crate::initial_state();
        s.export_opts = own;
        set_format(&mut s, ExportFormat::Jpeg);
        assert_eq!(s.export_opts.jpeg_quality, 70);
        s.export_opts = small;
        set_format(&mut s, ExportFormat::Jpeg);
        assert_eq!((Quality::of(s.export_opts), s.export_opts.jpeg_quality), (Some(Quality::Small), 92));
    }

    #[test]
    fn another_file_type_keeps_the_quality_and_own_choices_it_can() {
        let mut s = crate::initial_state();
        s.export_opts = Quality::Smallest.apply(s.export_opts);
        set_format(&mut s, ExportFormat::Jpeg);
        assert_eq!((Quality::of(s.export_opts), s.export_opts.encoding), (Some(Quality::Smallest), ExportEncoding::Gray8));
        set_format(&mut s, ExportFormat::Pdf);
        assert_eq!(s.export_opts.encoding, ExportEncoding::Bw1);

        s.export_opts = ExportOptions { format: ExportFormat::Png, dpi: ExportDpi::Max(400), encoding: ExportEncoding::Gray16, ..s.export_opts };
        set_format(&mut s, ExportFormat::Tiff);
        assert_eq!((s.export_opts.dpi, s.export_opts.encoding), (ExportDpi::Max(400), ExportEncoding::Gray16));
        set_format(&mut s, ExportFormat::Pdf);
        assert_eq!((s.export_opts.dpi, s.export_opts.encoding), (ExportDpi::Max(400), ExportEncoding::MatchPage));
    }

    #[test]
    fn the_file_is_the_next_free_name_or_the_picked_one() {
        let mut s = crate::initial_state();
        s.export_flow.stem = "scan0007".into();
        let name = |s: &State| doc::export_dest(s).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(&s), "scan0007.pdf");
        assert_eq!(doc::export_dest(&s).parent().unwrap(), crate::save_plan(&s).folder);

        let picked = std::path::Path::new("elsewhere").join("invoice 3.2024.pdf");
        s.export_flow.picked = Some((picked.clone(), true));
        assert_eq!(doc::export_dest(&s), picked);
        s.export_opts.format = ExportFormat::Png;
        assert_eq!(name(&s), "invoice 3.2024.png");
        s.export_flow.picked = Some((std::path::Path::new("elsewhere").join("invoice 3.2024"), false));
        assert_eq!(name(&s), "invoice 3.2024.png", "the dot belongs to the name");
    }

    #[test]
    fn trial_size_estimator_and_loupe_match_real_encoders() {
        let mut s = crate::initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let (w, h) = (320u32, 320u32);
        let mut data = vec![65535u16; w as usize * h as usize * 4];
        // Textured dark bars on white paper so JPEG quality & B&W thresholding show real differences.
        for y in 40..280 {
            for x in 40..280 {
                if ((x + y) / 7) % 2 == 0 {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    data[i] = 4000;
                    data[i + 1] = 12000;
                    data[i + 2] = 28000;
                }
            }
        }
        let img = Image16 { width: w, height: h, data, srgb: true };
        let mut p = doc::new_page_with_meta(
            &mut s,
            img.clone(),
            req,
            SourceFacts::confirmed(300.0, 8, SourceColorModel::Rgb, "eSCL"),
            "p1".into(),
        );
        p.rendered = Some(crate::packed(&img));
        p.rendered_size = Some((w, h));
        let ep = doc::build_export_page(&s, &p).expect("export page");

        let hi_jpeg = ExportOptions { format: ExportFormat::Jpeg, jpeg_quality: 95, ..Default::default() };
        let lo_jpeg = ExportOptions { format: ExportFormat::Jpeg, jpeg_quality: 45, ..Default::default() };
        let (hi_bytes, hi_loupe) = jobs::compute_export_preview(&ep, hi_jpeg, true, [0.5, 0.5], 1).unwrap();
        let (lo_bytes, _) = jobs::compute_export_preview(&ep, lo_jpeg, false, [0.5, 0.5], 2).unwrap();
        assert!(hi_bytes > lo_bytes && lo_bytes > 500, "expected q95 ({hi_bytes}) > q45 ({lo_bytes})");
        let (lw, lh, rgba) = hi_loupe.expect("1:1 JPEG loupe rendered");
        assert_eq!((lw, lh), (224, 224));
        assert_eq!(rgba.len(), 224 * 224 * 4);

        let bw_pdf = ExportOptions { format: ExportFormat::Pdf, encoding: ExportEncoding::Bw1, ..Default::default() };
        let (bw_bytes, bw_loupe) = jobs::compute_export_preview(&ep, bw_pdf, true, [0.5, 0.5], 3).unwrap();
        assert!(bw_bytes > 200);
        let (bw_w, bw_h, bw_rgba) = bw_loupe.expect("1:1 B&W loupe rendered");
        assert_eq!((bw_w, bw_h), (224, 224));
        assert!(bw_rgba.chunks_exact(4).all(|px| (px[0] == 0 || px[0] == 255) && px[0] == px[1] && px[1] == px[2] && px[3] == 255));
        assert!(bw_rgba.chunks_exact(4).any(|px| px[0] == 0));
        assert!(bw_rgba.chunks_exact(4).any(|px| px[0] == 255));
    }
}
