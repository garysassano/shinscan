//! In-app Print Preview dialog: live paginated sheet preview (with redactions, crops, tone,
//! Embed/Blend sheet layout, orientation, scale, and grayscale preview) alongside printer
//! selection, page ranges, orientation, color, scale, duplex, and copies.
//!
//! On Windows, printers are enumerated via `winspool.drv` and jobs print directly to the chosen
//! printer without launching the legacy Win32 `PrintDlgW` dialog (which Windows 11 renders with
//! "This app doesn't support print preview"). A "System dialog…" link remains available whenever
//! OS-level print options are desired, and macOS/Linux hand off cleanly to `rune::PrintJob`.

use rune::{El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, Dialog, IconButton, IconButtonVariant, Kit, Select, SelectOption, TextInput, glyphs};
use shinscan_settings as settings;

use crate::chrome::{Size, Style, button, font, hline, look, px};
use crate::page_state::{ActiveModal, Selection};
use crate::print_win::{
    DirectPrintSpec, PrintColor, PrintDuplex, PrintOrientation, PrintScale, PrinterInfo,
    parse_page_range,
};
use crate::{State, doc, jobs, options};

/// High-DPI preview raster cap (longest edge in pixels).
const PREVIEW_PX: u32 = 840;

/// Which pages from the binder are included in the print job.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PrintScope {
    #[default]
    All,
    /// Specific page IDs (e.g. current page or multi-selection when Print was opened).
    Selected(Vec<u64>),
    /// Custom 1-based range parsed from `PrintFlow::range_input` (e.g. `"1-3, 5"`).
    Custom,
}

/// Complete transient UI state for the Print Preview modal.
pub(crate) struct PrintFlow {
    pub scope: PrintScope,
    /// Remembered selection IDs from when the dialog opened, so toggling All ↔ This page works.
    pub subset_ids: Vec<u64>,
    pub range_input: TextEdit,
    pub orientation: PrintOrientation,
    pub color: PrintColor,
    pub scale: PrintScale,
    pub duplex: PrintDuplex,
    pub copies: u32,
    /// 0-based index into the currently resolved target pages.
    pub preview_idx: usize,
    /// Cached high-DPI preview image `(page_id, page_rev, grayscale, pixels)`.
    pub preview_pic: Option<(u64, u64, bool, rune::Pixels)>,
    /// Installed printers discovered asynchronously on modal open.
    pub printers: Vec<PrinterInfo>,
    pub printers_loading: bool,
    pub selected_printer: Option<String>,
    pub printer_menu_open: bool,
    /// Optional driver-customized `DEVMODEW` returned by Windows `DocumentPropertiesW`.
    pub devmode_override: Option<(String, Vec<u8>)>,
    /// Monotonic request ID for async printer discovery.
    pub discover_seq: u64,
}

impl Default for PrintFlow {
    fn default() -> Self {
        Self {
            scope: PrintScope::All,
            subset_ids: Vec::new(),
            range_input: TextEdit::new(""),
            orientation: PrintOrientation::Auto,
            color: PrintColor::Color,
            scale: PrintScale::Fit,
            duplex: PrintDuplex::Off,
            copies: 1,
            preview_idx: 0,
            preview_pic: None,
            printers: Vec::new(),
            printers_loading: false,
            selected_printer: None,
            printer_menu_open: false,
            devmode_override: None,
            discover_seq: 0,
        }
    }
}

/// Initializes `s.print_flow` for `only_ids` (`None` = all pages, `Some(ids)` = selected pages)
/// and starts asynchronous OS printer enumeration.
pub(crate) fn begin(s: &mut State, only_ids: Option<Vec<u64>>) {
    let sel = doc::selected_ids(s);
    let current = match s.selection {
        Selection::Page(id) => Some(id),
        Selection::None => s.pages.first().map(|p| p.id),
    };
    let subset_ids = match &only_ids {
        Some(ids) if !ids.is_empty() => ids.clone(),
        _ if sel.len() > 1 => sel,
        _ => current.into_iter().collect(),
    };
    let scope = match only_ids {
        Some(ids) if !ids.is_empty() => PrintScope::Selected(ids),
        _ => PrintScope::All,
    };
    let total = s.pages.len();
    let default_range = if total <= 1 {
        "1".to_owned()
    } else {
        format!("1-{total}")
    };
    let seq = s.print_flow.discover_seq.wrapping_add(1);
    let prev_printer = s.print_flow.selected_printer.clone();
    let prev_color = s.print_flow.color;
    let prev_scale = s.print_flow.scale;
    s.print_flow = PrintFlow {
        scope,
        subset_ids,
        range_input: TextEdit::new(default_range),
        orientation: PrintOrientation::Auto,
        color: prev_color,
        scale: prev_scale,
        duplex: PrintDuplex::Off,
        copies: 1,
        preview_idx: 0,
        preview_pic: None,
        printers: Vec::new(),
        printers_loading: cfg!(target_os = "windows")
            || crate::window_frame::headless()
            || std::env::var_os("SHINSCAN_DEMO").is_some(),
        selected_printer: prev_printer,
        printer_menu_open: false,
        devmode_override: None,
        discover_seq: seq,
    };
    // Start preview on the currently selected page when it is part of the target list.
    if let Some(cur_id) = current {
        if let Ok(targets) = resolved_targets(s) {
            if let Some(pos) = targets.iter().position(|p| p.id == cur_id) {
                s.print_flow.preview_idx = pos;
            }
        }
    }
    refresh_preview_pic(s);
    if s.print_flow.printers_loading {
        jobs::list_printers(seq);
    }
}

/// Applies the asynchronously discovered printer list when `seq` is still current.
pub(crate) fn printers_ready(s: &mut State, seq: u64, printers: Vec<PrinterInfo>) {
    if seq != s.print_flow.discover_seq {
        return;
    }
    s.print_flow.printers_loading = false;
    let keep = s
        .print_flow
        .selected_printer
        .as_deref()
        .filter(|name| printers.iter().any(|p| p.name.eq_ignore_ascii_case(name)))
        .map(str::to_owned);
    s.print_flow.selected_printer = keep.or_else(|| {
        printers
            .iter()
            .find(|p| p.is_default)
            .or_else(|| printers.first())
            .map(|p| p.name.clone())
    });
    if !selected_printer_info(&s.print_flow).is_some_and(|p| p.supports_duplex) {
        s.print_flow.duplex = PrintDuplex::Off;
    }
    s.print_flow.printers = printers;
}

fn selected_printer_info(flow: &PrintFlow) -> Option<&PrinterInfo> {
    let name = flow.selected_printer.as_deref()?;
    flow.printers.iter().find(|p| p.name.eq_ignore_ascii_case(name))
}

/// Resolves the ordered pages currently targeted by `s.print_flow` (or a validation error when
/// Custom page range is malformed/out-of-bounds).
pub(crate) fn resolved_targets<'a>(s: &'a State) -> Result<Vec<&'a doc::Page>, String> {
    match &s.print_flow.scope {
        PrintScope::All => Ok(s.pages.iter().collect()),
        PrintScope::Selected(ids) => Ok(s.pages.iter().filter(|p| ids.contains(&p.id)).collect()),
        PrintScope::Custom => {
            let indices = parse_page_range(&s.print_flow.range_input.text, s.pages.len())?;
            Ok(indices.into_iter().filter_map(|i| s.pages.get(i)).collect())
        }
    }
}

fn clamp_preview_idx(s: &mut State) {
    let len = resolved_targets(s).map_or(0, |v| v.len());
    if len == 0 {
        s.print_flow.preview_idx = 0;
    } else if s.print_flow.preview_idx >= len {
        s.print_flow.preview_idx = len - 1;
    }
}

fn refresh_preview_pic(s: &mut State) {
    clamp_preview_idx(s);
    let gray = s.print_flow.color == PrintColor::Grayscale;
    let target = resolved_targets(s)
        .ok()
        .and_then(|v| v.get(s.print_flow.preview_idx).copied())
        .map(|p| (p.id, p.rev));
    let Some((pid, rev)) = target else {
        s.print_flow.preview_pic = None;
        return;
    };
    if s.print_flow
        .preview_pic
        .as_ref()
        .is_some_and(|(id, r, g, _)| (*id, *r, *g) == (pid, rev, gray))
    {
        return;
    }
    let pic = doc::find(s, pid)
        .and_then(|p| doc::picture(p, PREVIEW_PX, gray))
        .map(|px| (pid, rev, gray, px));
    s.print_flow.preview_pic = pic;
}

pub(crate) fn step_preview(s: &mut State, delta: i32) {
    let len = resolved_targets(s).map_or(0, |v| v.len());
    if len <= 1 {
        return;
    }
    let next = (s.print_flow.preview_idx as i32 + delta).clamp(0, len as i32 - 1) as usize;
    if next != s.print_flow.preview_idx {
        s.print_flow.preview_idx = next;
        refresh_preview_pic(s);
    }
}

pub(crate) fn handle_key(s: &mut State, e: &KeyEvent, tx: &mut Tx) -> bool {
    if e.key == Key::Escape && s.print_flow.printer_menu_open {
        s.print_flow.printer_menu_open = false;
        return true;
    }
    if e.key == Key::Enter && !(e.mods.ctrl || e.mods.alt) && !s.print_flow.printer_menu_open {
        proceed(s);
        return true;
    }
    if !tx.text_focused() && !s.print_flow.printer_menu_open {
        match e.key {
            Key::Left | Key::PageUp => {
                step_preview(s, -1);
                return true;
            }
            Key::Right | Key::PageDown => {
                step_preview(s, 1);
                return true;
            }
            _ => {}
        }
    }
    false
}

fn cancel(s: &mut State) {
    s.print_flow.printer_menu_open = false;
    s.modal = ActiveModal::None;
}

/// Primary Print action: dispatches directly to the selected Windows printer when available, or
/// falls back to the OS print dialog on macOS/Linux.
pub(crate) fn proceed(s: &mut State) {
    let direct = cfg!(target_os = "windows") && s.print_flow.selected_printer.is_some();
    dispatch(s, direct);
}

/// Explicit "System dialog…" handoff through `rune::PrintJob::print()`.
pub(crate) fn proceed_system_dialog(s: &mut State) {
    dispatch(s, false);
}

fn dispatch(s: &mut State, direct_windows: bool) {
    if s.workers.closing || s.busy != crate::Busy::Idle {
        return;
    }
    let targets = match resolved_targets(s) {
        Ok(t) if !t.is_empty() => t,
        Ok(_) => {
            s.status = "No pages selected to print.".into();
            return;
        }
        Err(err) => {
            s.status = err;
            return;
        }
    };
    if let Some(p) = targets.iter().find(|p| !p.exportable(s)) {
        let num = s.pages.iter().position(|q| q.id == p.id).map_or(1, |i| i + 1);
        s.status = format!("Page {num} is still being prepared; print in a moment.");
        return;
    }
    let Some(pages): Option<Vec<jobs::ExportPage>> =
        targets.iter().map(|p| doc::build_export_page(s, p)).collect()
    else {
        s.status = "A page's source pixels are unavailable for printing.".into();
        return;
    };
    let count = pages.len();
    let title = if count == 1 {
        let num = s.pages.iter().position(|p| p.id == targets[0].id).map_or(1, |i| i + 1);
        format!("ShinScan - Page {num}")
    } else {
        format!("ShinScan - {count} pages")
    };
    let (paper, orientation) = resolved_job_paper(&targets, s.print_flow.orientation);
    let color = s.print_flow.color;
    let scale = s.print_flow.scale;
    let duplex = if selected_printer_info(&s.print_flow).is_some_and(|p| p.supports_duplex) {
        s.print_flow.duplex
    } else {
        PrintDuplex::Off
    };
    let copies = s.print_flow.copies.clamp(1, 99);
    let printer_name = s.print_flow.selected_printer.clone();
    let devmode_override = s
        .print_flow
        .devmode_override
        .as_ref()
        .filter(|(p, _)| printer_name.as_deref().is_some_and(|sel| sel.eq_ignore_ascii_case(p)))
        .map(|(_, bytes)| bytes.clone());

    s.print_flow.printer_menu_open = false;
    s.modal = ActiveModal::None;
    s.busy = crate::Busy::Printing;
    s.cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    if direct_windows {
        let Some(printer) = printer_name else {
            s.busy = crate::Busy::Idle;
            return;
        };
        s.status = format!(
            "Printing {count} page{} on {printer}…",
            if count == 1 { "" } else { "s" }
        );
        let spec = DirectPrintSpec {
            printer_name: printer,
            job_name: title,
            paper,
            orientation,
            color,
            scale,
            duplex,
            copies,
            devmode_override,
        };
        s.workers.export = Some(jobs::run_direct_print(pages, spec, s.cancel.clone()));
    } else {
        s.status = format!(
            "Preparing {count} page{} for the system print dialog…",
            if count == 1 { "" } else { "s" }
        );
        s.workers.export = Some(jobs::prepare_print_configured(
            pages,
            title,
            paper,
            orientation,
            color,
            copies,
            s.cancel.clone(),
        ));
    }
}

fn page_sheet_mm(p: &doc::Page) -> (f32, f32) {
    if let Some(sh) = crate::page_state::embed_sheet_px(p) {
        return sh.sheet_mm;
    }
    if let Some(mm) = crate::page_state::blended_sheet_mm_for(p) {
        return mm;
    }
    let (w, h) = p.output_pixels().unwrap_or(p.original_size);
    let (dx, dy) = p.rendered_dpi();
    (w as f32 * 25.4 / dx.max(1.0), h as f32 * 25.4 / dy.max(1.0))
}

fn apply_orientation((w, h): (f32, f32), orient: PrintOrientation) -> (f32, f32) {
    let (short, long) = (w.min(h), w.max(h));
    match orient {
        PrintOrientation::Auto => (w, h),
        PrintOrientation::Portrait => (short, long),
        PrintOrientation::Landscape => (long, short),
    }
}

fn resolved_job_paper(targets: &[&doc::Page], orient: PrintOrientation) -> (rune::PaperSize, rune::PageOrientation) {
    let first = targets.first().map(|p| page_sheet_mm(p)).unwrap_or((210.0, 297.0));
    let (w_mm, h_mm) = apply_orientation(first, orient);
    jobs::infer_print_paper(w_mm, h_mm)
}

fn sheet_label(mm: (f32, f32)) -> String {
    let idx = options::paper_index(Some((mm.0.min(mm.1), mm.0.max(mm.1))));
    let name = options::PAPERS[idx];
    let orient = if mm.0 > mm.1 + 1.0 { "Landscape" } else { "Portrait" };
    if name != "Custom" && name != "Item size" {
        format!("{name} · {:.0} × {:.0} mm · {orient}", mm.0, mm.1)
    } else {
        format!("{:.0} × {:.0} mm · {orient}", mm.0, mm.1)
    }
}

/// Renders the live paginated paper sheet preview for `page`.
fn preview_sheet(s: &State, k: &Kit, page: &doc::Page, page_num: usize, total_shown: usize) -> El {
    let raw_sheet = page_sheet_mm(page);
    let sheet_mm = apply_orientation(raw_sheet, s.print_flow.orientation);
    let sheet_aspect = (sheet_mm.0 / sheet_mm.1.max(1.0)).clamp(0.25, 4.0);
    // Fit the white sheet comfortably inside a 286 × 386 stage while preserving true proportions.
    let max_w = px(286.0);
    let max_h = px(386.0);
    let (sw, sh) = if max_w / sheet_aspect <= max_h {
        (max_w, max_w / sheet_aspect)
    } else {
        (max_h * sheet_aspect, max_h)
    };

    let gray = s.print_flow.color == PrintColor::Grayscale;
    let pic_el = |w: f32, h: f32| match (&s.print_flow.preview_pic, &page.thumb) {
        (Some((id, _, g, pixels)), _) if *id == page.id && *g == gray => {
            el().pixels(pixels).w(w).h(h).a11y_hidden()
        }
        (_, Some((_, pixels))) => el().pixels(pixels).w(w).h(h).a11y_hidden(),
        _ => el().w(w).h(h).a11y_hidden(),
    };

    let inset = if s.print_flow.scale == PrintScale::Fit { 0.03 } else { 0.0 };
    let inner_x = sw * inset;
    let inner_y = sh * inset;
    let inner_w = sw - 2.0 * inner_x;
    let inner_h = sh - 2.0 * inner_y;

    let same_orient = (raw_sheet.0 > raw_sheet.1) == (sheet_mm.0 > sheet_mm.1);
    let sheet_border = if k.dark {
        rune::Color::WHITE.alpha(0.14)
    } else {
        rune::Color::BLACK.alpha(0.20)
    };

    let paper = if let Some(em) = crate::page_state::embed_sheet_px(page).filter(|_| same_orient) {
        let sx = inner_w / em.sheet_px.0.max(1.0);
        let sy = inner_h / em.sheet_px.1.max(1.0);
        let iw = em.item_px.0 * sx;
        let ih = em.item_px.1 * sy;
        let ox = inner_x + em.offset_px.0 * sx;
        let oy = inner_y + em.offset_px.1 * sy;
        el()
            .w(sw)
            .h(sh)
            .fill(rune::Color::WHITE)
            .border(1.0, sheet_border)
            .clip_x()
            .clip_y()
            .child(pic_el(iw, ih).absolute(ox, oy))
    } else {
        let (pw, ph) = page.output_pixels().unwrap_or(page.original_size);
        let (dx, dy) = page.rendered_dpi();
        let item_mm = (pw as f32 * 25.4 / dx.max(1.0), ph as f32 * 25.4 / dy.max(1.0));
        let (iw, ih) = if s.print_flow.scale == PrintScale::ActualSize
            && item_mm.0 <= sheet_mm.0 * 1.02
            && item_mm.1 <= sheet_mm.1 * 1.02
        {
            (
                (item_mm.0 / sheet_mm.0.max(1.0) * sw).min(sw),
                (item_mm.1 / sheet_mm.1.max(1.0) * sh).min(sh),
            )
        } else {
            let item_aspect = (item_mm.0 / item_mm.1.max(1.0)).clamp(0.05, 20.0);
            if inner_w / item_aspect <= inner_h {
                (inner_w, inner_w / item_aspect)
            } else {
                (inner_h * item_aspect, inner_h)
            }
        };
        let ox = (sw - iw) / 2.0;
        let oy = (sh - ih) / 2.0;
        el()
            .w(sw)
            .h(sh)
            .fill(rune::Color::WHITE)
            .border(1.0, sheet_border)
            .clip_x()
            .clip_y()
            .child(pic_el(iw, ih).absolute(ox, oy))
    };

    paper
        .key("print-preview-sheet")
        .role("img")
        .label(format!("Print preview of page {page_num} of {total_shown}"))
}

fn group(k: &Kit, name: &str, control: El) -> El {
    col()
        .w_full()
        .gap(px(8.0))
        .child(text(name.to_owned()).font(font(14.0, 500.0)).color(k.c.text_base))
        .child(control)
}

fn open_driver_properties(s: &mut State) {
    let Some(name) = s.print_flow.selected_printer.clone() else {
        return;
    };
    let existing = s
        .print_flow
        .devmode_override
        .as_ref()
        .filter(|(p, _)| p.eq_ignore_ascii_case(&name))
        .map(|(_, bytes)| bytes.as_slice());
    match crate::print_win::open_printer_properties(&name, existing) {
        Ok(Some(bytes)) => {
            s.print_flow.devmode_override = Some((name.clone(), bytes));
            s.status = format!("Updated driver preferences for {name}.");
        }
        Ok(None) => {}
        Err(err) => s.status = err,
    }
}

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    if !matches!(s.modal, ActiveModal::PrintDialog) {
        return;
    }
    let l = look(k);
    let w = px(900.0).min(width - 32.0);
    let h = px(660.0).min(height - 32.0);
    let narrow = w < px(760.0);

    let targets_res = resolved_targets(s);
    let (targets, range_err) = match &targets_res {
        Ok(v) => (v.as_slice(), None),
        Err(e) => (&[][..], Some(e.as_str())),
    };
    let shown_idx = if targets.is_empty() {
        0
    } else {
        s.print_flow.preview_idx.min(targets.len() - 1)
    };
    let shown_page = targets.get(shown_idx).copied();

    let mut above = Vec::new();
    let mut body = col()
        .w_full()
        .gap(px(18.0))
        .child(text("Print").font(font(19.0, 600.0)).color(k.c.text_base).role("heading"));

    // Printer selector (Windows native enumeration + demo mode).
    let show_printer_section = cfg!(target_os = "windows")
        || !s.print_flow.printers.is_empty()
        || s.print_flow.printers_loading;
    if show_printer_section {
        let picker = if s.print_flow.printers_loading {
            row()
                .w_full()
                .h(px(settings::CONTROL_H))
                .px(px(settings::FIELD_PAD))
                .center_y()
                .radius(px(settings::CONTROL_RADIUS))
                .fill(k.c.bg_base)
                .border(1.0, l.edge)
                .child(
                    text("Finding printers…")
                        .font(font(14.0, 400.0))
                        .color(k.c.text_muted)
                        .truncate(),
                )
        } else if s.print_flow.printers.is_empty() {
            row()
                .w_full()
                .h(px(settings::CONTROL_H))
                .px(px(settings::FIELD_PAD))
                .center_y()
                .radius(px(settings::CONTROL_RADIUS))
                .fill(k.c.bg_base)
                .border(1.0, l.edge)
                .child(
                    text("No printers found — use System dialog…")
                        .font(font(14.0, 400.0))
                        .color(k.c.text_muted)
                        .truncate(),
                )
        } else {
            let opts = s.print_flow.printers.iter().map(|p| {
                let label = if p.offline {
                    format!("{} (Offline)", p.name)
                } else {
                    p.name.clone()
                };
                SelectOption::new(p.name.clone(), label)
            });
            let select = Select::options("print-printer", opts)
                .label("Printer")
                .current(s.print_flow.selected_printer.as_deref())
                .open(s.print_flow.printer_menu_open)
                .on_toggle(|s: &mut State| {
                    s.print_flow.printer_menu_open = !s.print_flow.printer_menu_open;
                })
                .on_close(|s: &mut State| {
                    s.print_flow.printer_menu_open = false;
                })
                .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                    s.print_flow.printer_menu_open = false;
                    s.print_flow.selected_printer = Some(picked.to_owned());
                    if !selected_printer_info(&s.print_flow).is_some_and(|p| p.supports_duplex) {
                        s.print_flow.duplex = PrintDuplex::Off;
                    }
                });
            settings::dropdown(select, &settings::fields(k), &mut above)
        };
        let mut printer_row = row().w_full().gap(px(8.0)).center_y().child(col().w(0.0).grow(1.0).child(picker));
        if cfg!(target_os = "windows") && s.print_flow.selected_printer.is_some() {
            printer_row = printer_row.child(
                button(
                    k,
                    Button::new("Properties…")
                        .help("Open this printer driver's paper tray, media type, and quality preferences")
                        .on_press(open_driver_properties),
                    Style::Bordered,
                    Size::Normal,
                )
                .key("print-properties"),
            );
        }
        let mut printer_col = col().w_full().gap(px(6.0)).child(printer_row);
        if s.print_flow
            .devmode_override
            .as_ref()
            .is_some_and(|(p, _)| s.print_flow.selected_printer.as_deref().is_some_and(|sel| sel.eq_ignore_ascii_case(p)))
        {
            printer_col = printer_col.child(
                text("Custom printer driver preferences applied.")
                    .font(font(12.0, 400.0))
                    .color(k.c.text_muted),
            );
        }
        body = body.child(group(k, "Printer", printer_col));
    }

    // Pages scope selector (when binder has 2+ pages).
    if s.pages.len() > 1 {
        let total = s.pages.len();
        let subset_ids = s.print_flow.subset_ids.clone();
        let subset_label = if subset_ids.len() > 1 {
            format!("{} selected", subset_ids.len())
        } else {
            let num = subset_ids
                .first()
                .and_then(|id| s.pages.iter().position(|p| p.id == *id))
                .map_or(1, |i| i + 1);
            format!("Page {num} only")
        };
        let active = match s.print_flow.scope {
            PrintScope::All => 0,
            PrintScope::Selected(_) => 1,
            PrintScope::Custom => 2,
        };
        let ids = [
            "print-scope-all".to_owned(),
            "print-scope-selected".to_owned(),
            "print-scope-custom".to_owned(),
        ];
        let names = [format!("All ({total})"), subset_label, "Custom".to_owned()];
        let seg = settings::segments_with_ids(
            k,
            "Pages to print",
            &ids,
            &names,
            Some(active),
            &[],
            move |s: &mut State, i| {
                s.print_flow.scope = match i {
                    0 => PrintScope::All,
                    1 => PrintScope::Selected(subset_ids.clone()),
                    _ => PrintScope::Custom,
                };
                s.print_flow.preview_idx = 0;
                refresh_preview_pic(s);
            },
        );
        let mut pages_block = col().w_full().gap(px(8.0)).child(seg);
        if s.print_flow.scope == PrintScope::Custom {
            let fk = settings::fields(k);
            let input = TextInput::new(&s.print_flow.range_input)
                .label("Custom page range")
                .placeholder(format!("e.g. 1-{total} or 1, 3-{total}"))
                .width(None)
                .on_edit(|s: &mut State| &mut s.print_flow.range_input)
                .on_change(|s: &mut State, _: &mut Tx| {
                    refresh_preview_pic(s);
                })
                .build(&fk)
                .key("print-range-input");
            pages_block = pages_block.child(input);
            if let Some(err) = range_err {
                pages_block = pages_block.child(
                    text(err.to_owned())
                        .key("print-range-error")
                        .font(font(12.0, 400.0))
                        .color(k.c.danger.fg),
                );
            }
        }
        body = body.child(group(k, "Pages", pages_block));
    }

    // Orientation + Color in a crisp 2-column or stacked rhythm.
    let orient_idx = match s.print_flow.orientation {
        PrintOrientation::Auto => 0,
        PrintOrientation::Portrait => 1,
        PrintOrientation::Landscape => 2,
    };
    let orient_ctl = settings::segments_with_ids(
        k,
        "Orientation",
        &[
            "print-orient-auto".to_owned(),
            "print-orient-portrait".to_owned(),
            "print-orient-landscape".to_owned(),
        ],
        &["Auto", "Portrait", "Landscape"],
        Some(orient_idx),
        &[],
        |s: &mut State, i| {
            s.print_flow.orientation = match i {
                1 => PrintOrientation::Portrait,
                2 => PrintOrientation::Landscape,
                _ => PrintOrientation::Auto,
            };
        },
    );
    body = body.child(group(k, "Orientation", orient_ctl));

    let color_idx = match s.print_flow.color {
        PrintColor::Color => 0,
        PrintColor::Grayscale => 1,
    };
    let color_ctl = settings::segments_with_ids(
        k,
        "Color",
        &["print-color-color".to_owned(), "print-color-gray".to_owned()],
        &["Color", "Grayscale"],
        Some(color_idx),
        &[
            Some("Print in color (as edited)"),
            Some("Convert pages to neutral grayscale and print in monochrome"),
        ],
        |s: &mut State, i| {
            s.print_flow.color = if i == 1 { PrintColor::Grayscale } else { PrintColor::Color };
            refresh_preview_pic(s);
        },
    );

    let scale_idx = match s.print_flow.scale {
        PrintScale::Fit => 0,
        PrintScale::ActualSize => 1,
    };
    let scale_ctl = settings::segments_with_ids(
        k,
        "Scale",
        &["print-scale-fit".to_owned(), "print-scale-actual".to_owned()],
        &["Fit to page", "Actual size"],
        Some(scale_idx),
        &[
            Some("Fits neatly inside the printer's printable area so nothing near the edges clips"),
            Some("Prints at exact 1:1 physical millimetres (ideal for ID cards, receipts, and forms)"),
        ],
        |s: &mut State, i| {
            s.print_flow.scale = if i == 1 { PrintScale::ActualSize } else { PrintScale::Fit };
        },
    );
    body = body.child(
        row()
            .w_full()
            .gap(px(14.0))
            .child(col().w(0.0).grow(1.0).child(group(k, "Color", color_ctl)))
            .child(col().w(0.0).grow(1.0).child(group(k, "Scale", scale_ctl))),
    );

    // Two-sided printing (only when selected printer supports duplex).
    if selected_printer_info(&s.print_flow).is_some_and(|p| p.supports_duplex) {
        let dup_idx = match s.print_flow.duplex {
            PrintDuplex::Off => 0,
            PrintDuplex::LongEdge => 1,
            PrintDuplex::ShortEdge => 2,
        };
        let dup_ctl = settings::segments_with_ids(
            k,
            "Two-sided",
            &[
                "print-duplex-off".to_owned(),
                "print-duplex-long".to_owned(),
                "print-duplex-short".to_owned(),
            ],
            &["One-sided", "Flip long edge", "Flip short edge"],
            Some(dup_idx),
            &[],
            |s: &mut State, i| {
                s.print_flow.duplex = match i {
                    1 => PrintDuplex::LongEdge,
                    2 => PrintDuplex::ShortEdge,
                    _ => PrintDuplex::Off,
                };
            },
        );
        body = body.child(group(k, "Two-sided", dup_ctl));
    }

    // Copies stepper row.
    let copies = s.print_flow.copies;
    let dec = IconButton::new(&glyphs::MINUS)
        .variant(IconButtonVariant::Ghost)
        .label("Decrease copies")
        .disabled(copies <= 1)
        .size_px(px(32.0), px(32.0))
        .on_press(|s: &mut State| {
            s.print_flow.copies = s.print_flow.copies.saturating_sub(1).max(1);
        })
        .build(k)
        .key("print-copies-dec");
    let inc = IconButton::new(&glyphs::PLUS)
        .variant(IconButtonVariant::Ghost)
        .label("Increase copies")
        .disabled(copies >= 99)
        .size_px(px(32.0), px(32.0))
        .on_press(|s: &mut State| {
            s.print_flow.copies = (s.print_flow.copies + 1).min(99);
        })
        .build(k)
        .key("print-copies-inc");
    let copies_box = row()
        .h(px(settings::CONTROL_H))
        .px(px(4.0))
        .gap(px(4.0))
        .center_y()
        .radius(px(settings::CONTROL_RADIUS))
        .fill(k.c.layer_01)
        .border(1.0, l.edge)
        .child(dec)
        .child(
            text(copies.to_string())
                .key("print-copies-value")
                .font(font(14.0, 500.0))
                .color(k.c.text_base)
                .w(px(34.0))
                .align(rune::Align::Center),
        )
        .child(inc);
    let copies_row = row()
        .w_full()
        .center_y()
        .gap(px(12.0))
        .child(text("Copies").font(font(14.0, 500.0)).color(k.c.text_base))
        .child(col().w(0.0).grow(1.0))
        .child(copies_box);
    body = body.child(copies_row);

    // Summary caption (used under left preview pane, or inline on narrow windows).
    let sheet_line = shown_page
        .map(|p| sheet_label(apply_orientation(page_sheet_mm(p), s.print_flow.orientation)))
        .unwrap_or_else(|| "No pages selected".into());
    let detail_line = {
        let n = targets.len();
        let pages_word = if n == 1 { "1 page".to_owned() } else { format!("{n} pages") };
        let color_word = if s.print_flow.color == PrintColor::Grayscale { "Grayscale" } else { "Color" };
        let copy_word = if copies == 1 { "1 copy".to_owned() } else { format!("{copies} copies") };
        format!("{pages_word} · {color_word} · {copy_word}")
    };
    if narrow {
        body = body.child(
            col()
                .w_full()
                .gap(px(2.0))
                .child(text(sheet_line.clone()).font(font(13.0, 600.0)).color(k.c.text_base))
                .child(text(detail_line.clone()).font(font(12.0, 400.0)).color(l.soft)),
        );
    }

    // Footer bar.
    let n_targets = targets.len();
    let print_label = if n_targets <= 1 {
        "Print".to_owned()
    } else {
        format!("Print {n_targets} pages")
    };
    let can_print = !targets.is_empty()
        && range_err.is_none()
        && (!cfg!(target_os = "windows") || s.print_flow.selected_printer.is_some());
    let mut footer = row().w_full().h(px(64.0)).px(px(28.0)).gap(px(8.0)).center_y();
    if cfg!(target_os = "windows") {
        footer = footer.child(
            button(
                k,
                Button::new("System dialog…")
                    .disabled(targets.is_empty() || range_err.is_some())
                    .help("Open the Windows system print dialog instead")
                    .on_press(proceed_system_dialog),
                Style::Text,
                Size::Normal,
            )
            .key("print-system-dialog"),
        );
    }
    footer = footer
        .child(col().w(0.0).grow(1.0))
        .child(button(k, Button::new("Cancel").on_press(cancel), Style::Quiet, Size::Normal).key("print-cancel"))
        .child(
            button(
                k,
                Button::new(print_label).disabled(!can_print).on_press(proceed),
                Style::Primary,
                Size::Normal,
            )
            .key("print-continue"),
        );

    let main = col()
        .w(0.0)
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .child(
            col()
                .key("print-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(px(28.0))
                .pt(px(24.0))
                .pb(px(16.0))
                .scroll(ScrollSpec::default())
                .child(body),
        )
        .child(hline(k))
        .child(footer);

    let mut content = row().w_full().h(h).min_h(0.0).clip_corners([15.0; 4]).fill(l.popover);
    if !narrow {
        let mut left = col()
            .w(px(356.0))
            .h_full()
            .padding(px(24.0))
            .gap(px(14.0))
            .fill(crate::ui::canvas_grey(k.dark));
        let stage = if let Some(p) = shown_page {
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .child(preview_sheet(s, k, p, shown_idx + 1, targets.len()))
        } else {
            col().w_full().grow(1.0).min_h(0.0).center().child(
                text(range_err.unwrap_or("No pages to preview").to_owned())
                    .font(font(13.0, 400.0))
                    .color(k.c.text_muted),
            )
        };
        left = left.child(stage);

        if targets.len() > 1 {
            let prev_btn = IconButton::new(&glyphs::CHEVRON_LEFT)
                .variant(IconButtonVariant::Ghost)
                .label("Previous preview page")
                .disabled(shown_idx == 0)
                .size_px(px(28.0), px(28.0))
                .on_press(|s: &mut State| step_preview(s, -1))
                .build(k)
                .key("print-prev-page");
            let next_btn = IconButton::new(&glyphs::CHEVRON_RIGHT)
                .variant(IconButtonVariant::Ghost)
                .label("Next preview page")
                .disabled(shown_idx + 1 >= targets.len())
                .size_px(px(28.0), px(28.0))
                .on_press(|s: &mut State| step_preview(s, 1))
                .build(k)
                .key("print-next-page");
            let nav = row()
                .w_full()
                .center()
                .gap(px(10.0))
                .child(prev_btn)
                .child(
                    text(format!("Page {} of {}", shown_idx + 1, targets.len()))
                        .key("print-page-counter")
                        .font(font(13.0, 500.0))
                        .color(k.c.text_base),
                )
                .child(next_btn);
            left = left.child(nav);
        }

        left = left.child(
            col()
                .key("print-summary")
                .w_full()
                .gap(px(2.0))
                .child(
                    text(sheet_line)
                        .font(font(13.0, 600.0))
                        .color(k.c.text_base)
                        .align(rune::Align::Center)
                        .w_full(),
                )
                .child(
                    text(detail_line)
                        .font(font(12.0, 400.0))
                        .color(l.soft)
                        .align(rune::Align::Center)
                        .w_full(),
                ),
        );
        content = content.child(left);
    }

    Dialog::new("print-dialog", "Print")
        .open(true)
        .header(false)
        .body_padded(false)
        .body_scrollable(false)
        .width(w)
        .height(h)
        .child(content.child(main))
        .on_close(cancel)
        .build(k, layer);
    layer.append(&mut above);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{ColorMode, ScanRequest, Source};
    use shinscan_image::{Image16, NativeImage};
    use std::sync::Arc;

    fn add_colored_page(s: &mut State, r: u16, g: u16, b: u16, name: &str) -> u64 {
        let mut data = vec![65_535u16; 120 * 160 * 4];
        for px in data.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 65_535;
        }
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 150,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let meta = Arc::new(shinscan_image::SourceFacts::confirmed(
            150.0,
            8,
            shinscan_image::SourceColorModel::Rgb,
            "test",
        ));
        let p = doc::new_page_of(
            s,
            NativeImage::from_rgba16_with_facts(
                &Image16 { width: 120, height: 160, data, srgb: true },
                &meta,
            ),
            req,
            meta,
            name.into(),
        );
        let id = p.id;
        s.pages.push(p);
        doc::render_now(s, id);
        id
    }

    #[test]
    fn print_preview_paginates_filters_ranges_and_grayscale_rasterizes_cleanly() {
        let mut s = crate::initial_state();
        let p1 = add_colored_page(&mut s, 60_000, 10_000, 10_000, "p1");
        let p2 = add_colored_page(&mut s, 10_000, 60_000, 10_000, "p2");
        let p3 = add_colored_page(&mut s, 10_000, 10_000, 60_000, "p3");
        doc::select_id(&mut s, p2);

        // Opening Print Preview for all pages starts preview on currently selected page (Page 2).
        begin(&mut s, None);
        assert_eq!(s.print_flow.preview_idx, 1);
        assert_eq!(resolved_targets(&s).unwrap().len(), 3);
        assert!(s.print_flow.preview_pic.is_some());

        // Stepping preview navigates smoothly and clamps cleanly at ends.
        step_preview(&mut s, 1);
        assert_eq!(s.print_flow.preview_idx, 2);
        step_preview(&mut s, 1);
        assert_eq!(s.print_flow.preview_idx, 2);
        step_preview(&mut s, -5);
        assert_eq!(s.print_flow.preview_idx, 0);

        // Custom page range filters cleanly and catches out-of-range errors.
        s.print_flow.scope = PrintScope::Custom;
        s.print_flow.range_input = TextEdit::new("1, 3");
        let custom: Vec<u64> = resolved_targets(&s).unwrap().iter().map(|p| p.id).collect();
        assert_eq!(custom, vec![p1, p3]);
        s.print_flow.range_input = TextEdit::new("1-9");
        assert!(resolved_targets(&s).is_err());

        // Grayscale rasterization produces neutral R == G == B pixels for colored input pages.
        let ep = doc::build_export_page(&s, doc::find(&s, p1).unwrap()).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let (pages, _) = jobs::rasterize_print_pages(&[ep], PrintColor::Grayscale, &cancel).unwrap();
        assert_eq!(pages.len(), 1);
        assert!(
            pages[0].rgba.chunks_exact(4).all(|px| px[0] == px[1] && px[1] == px[2] && px[3] == 255),
            "grayscale print mode must rasterize to neutral R==G==B"
        );
    }
}
