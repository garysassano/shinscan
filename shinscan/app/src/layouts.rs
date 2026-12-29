//! The ShinScan desktop shell: the next scan in the top bar, Pages on the left, the page with its
//! tools in the middle and the page's settings on the right. [`InspectorStyle`] picks how the
//! sections on the right are reached. It never changes where anything else is.

use rune::{El, ScrollSpec, col, row, text};
use rune_kit::{Button, Kit, glyphs};

use crate::chrome::{Size, Style, button, changed_dot, chevron, font, hline, icon_button, look, px, vline};
use crate::page_state::{reset_section, section_changed, use_on_all_pages};
use crate::panels::{pages_panel, panel_body};
use crate::ui::{canvas_stage, grip, select_workspace, status_bar, tool_bar};
use crate::{Busy, State, doc, icons, options, start_scan, workspace as ws};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorStyle {
    /// All sections in one list, each with a summary of what it is set to.
    Accordion,
    /// Tabs across the top of the right panel.
    Tabs,
    /// An icon bar along the window's right edge.
    Rail,
}

impl InspectorStyle {
    pub fn key(self) -> &'static str {
        match self {
            Self::Accordion => "accordion",
            Self::Tabs => "tabs",
            Self::Rail => "rail",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "tabs" | "workbench" | "dual" | "dual-workbench" | "workbench-dock" | "workbench-top" | "2" => Self::Tabs,
            "rail" | "studio" | "studio-rail" | "3" => Self::Rail,
            _ => Self::Accordion,
        }
    }

    /// Explicit CLI flag (`--inspector=...` or legacy `--layout=...`) or env override.
    pub fn from_env_override() -> Option<Self> {
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            if let Some(v) = arg.strip_prefix("--inspector=").or_else(|| arg.strip_prefix("--layout=")) {
                return Some(Self::from_name(v));
            }
            if arg == "--inspector" || arg == "--layout" {
                if let Some(v) = args.next() {
                    return Some(Self::from_name(&v));
                }
            }
        }
        if let Ok(v) = std::env::var("SHINSCAN_INSPECTOR").or_else(|_| std::env::var("SHINSCAN_LAYOUT")) {
            return Some(Self::from_name(&v));
        }
        None
    }

    pub fn from_env() -> Self {
        Self::from_env_override().unwrap_or(Self::Rail)
    }
}

/// Heights of the top and bottom bars at normal text size. Every style shares them, so
/// switching the panel in Settings never moves the canvas or the panels below.
pub(crate) const HEADER_H: f32 = 56.0;
pub(crate) const STATUS_H: f32 = 36.0;
/// The icon bar. The other two styles give its width to the panel instead.
const RAIL_W: f32 = 76.0;

/// Widths of the areas between the bars, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Columns {
    pub pages: f32,
    pub canvas: f32,
    pub panel: f32,
    pub rail: f32,
}

/// Shares the window's width: the page list and icon bar get narrower in a small window, then
/// the panel, before the canvas does. `unit` is a design point; `list` and `wanted` are the
/// widths of the page list and the panel as the user left them. The canvas is the same in
/// every style.
pub(crate) fn columns(width: f32, unit: f32, list: Option<f32>, wanted: f32) -> Columns {
    let small = width < 1080.0 * unit;
    // Large text in a small window: neither may take more than its share.
    let most = (132.0 * unit).min(width * 0.21) + (width - 720.0).max(0.0) * 0.25;
    let pages = list.unwrap_or(crate::PAGES_W * unit).min(most);
    let rail = (if small { 62.0 } else { RAIL_W } * unit).min(width * 0.1);
    // The two grips, and the line beside the icon bar.
    let lines = 11.0;
    let canvas = (width * 0.36).clamp(268.0, 520.0);
    let room = width - pages - rail - lines;
    let panel = wanted.max(300.0 * unit).min((room - canvas).max(244.0));
    Columns { pages, canvas: (room - panel).max(0.0), panel, rail }
}

/// Builds the desktop shell for `s.inspector_style`.
pub(crate) fn build(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32, dark: bool, short: bool, reduced: bool) -> El {
    let c = columns(width, px(1.0), s.pages_w, s.recipe_w);
    let rail = s.inspector_style == InspectorStyle::Rail;
    let panel_w = if rail { c.panel } else { c.panel + c.rail + 1.0 };
    let body_h = height - px(HEADER_H) - px(STATUS_H) - 2.0;

    let mut center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, layer, dark, c.canvas, short));
    if let Some(bar) = tool_bar(s, k, c.canvas, reduced) {
        center = center.child(row().pin(None, None, None, Some(px(if short { 10.0 } else { 16.0 }))).w_full().justify_center().child(bar));
    }
    let right = match s.inspector_style {
        InspectorStyle::Accordion => list_panel(s, k, layer, panel_w, short),
        InspectorStyle::Tabs => section_panel(s, k, layer, panel_w, short, true),
        InspectorStyle::Rail => section_panel(s, k, layer, panel_w, short, false),
    };
    // Its page is out of sight while a scan comes in: it stays readable, but changes nothing.
    let away = |e: El| if s.live_size.is_some() { e.opacity(0.45).inert() } else { e };
    let mut content = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(pages_panel(s, k, c.pages, body_h))
        .child(grip(k, "pages-grip", "Resize the page list", c.pages, false, |s, w| {
            s.pages_w = w.map(|w| w.clamp(crate::PAGES_W_RANGE.0, crate::PAGES_W_RANGE.1));
        }))
        .child(center)
        .child(grip(k, "recipe-grip", "Resize the settings panel", c.panel, true, |s, w| {
            s.recipe_w = w.map_or(crate::RECIPE_W, |w| w.clamp(crate::RECIPE_W_RANGE.0, crate::RECIPE_W_RANGE.1));
        }))
        .child(away(right));
    if rail {
        content = content.child(vline(k)).child(away(icon_bar(s, k, c.rail)));
    }
    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top_bar(s, k, layer, width))
        .child(hline(k))
        .child(content)
        .child(status_bar(s, k, width, reduced))
}

/// The one main button of the window. It turns into Stop while a scan runs, in the same place
/// and at the same width.
fn scan_button(s: &State, k: &Kit) -> El {
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    let waiting = s.busy == Busy::WaitingForPaper;
    let b = if scanning {
        Button::new("Stop")
            .icon(&glyphs::CLOSE)
            .shortcut("Esc")
            .help("Stop this scan")
            .on_press(|s: &mut State| s.cancel.store(true, std::sync::atomic::Ordering::Relaxed))
    } else if waiting {
        Button::new("Stop").icon(&glyphs::CLOSE).shortcut("Esc").help("Stop waiting for paper").on_press(|s: &mut State| crate::stop_waiting(s))
    } else {
        Button::new("Scan")
            .icon(&icons::SCAN)
            .shortcut(s.shortcuts.display_label(crate::keymap::CommandId::Scan))
            .help("Scan with the settings under the scanner's name")
            .disabled(s.caps.is_none() || s.busy != Busy::Idle)
            .on_press(|s: &mut State| start_scan(s))
    };
    button(k, b, if scanning || waiting { Style::Danger } else { Style::Primary }, Size::Bar).w(px(98.0)).key("primary-scan")
}

/// Compact Undo / Redo icon buttons for the top bar.
fn history_buttons(s: &State, k: &Kit) -> El {
    let undo_help = match s.history.undo_label() {
        Some(what) => format!("Undo {what}"),
        None => "Nothing to undo".into(),
    };
    let redo_help = match s.history.redo_label() {
        Some(what) => format!("Redo {what}"),
        None => "Nothing to redo".into(),
    };
    let undo = icon_button(k, &icons::UNDO, "Undo", 32.0, 32.0)
        .shortcut(s.shortcuts.display_label(crate::keymap::CommandId::Undo))
        .help(undo_help)
        .disabled(!s.history.can_undo() || s.busy != Busy::Idle)
        .on_press(|s: &mut State| {
            crate::history::undo(s);
        })
        .build(k)
        .radius(px(8.0))
        .key("undo-btn");
    let redo = icon_button(k, &icons::REDO, "Redo", 32.0, 32.0)
        .shortcut(s.shortcuts.display_label(crate::keymap::CommandId::Redo))
        .help(redo_help)
        .disabled(!s.history.can_redo() || s.busy != Busy::Idle)
        .on_press(|s: &mut State| {
            crate::history::redo(s);
        })
        .build(k)
        .radius(px(8.0))
        .key("redo-btn");
    row().gap(px(2.0)).center_y().child(undo).child(redo)
}

/// Prints the document (or the current multi-selection) through the native OS print dialog.
fn print_button(s: &State, k: &Kit, compact: bool) -> El {
    let n = s.pages.len();
    let sel = doc::selected_count(s);
    let help = if sel > 1 {
        format!("Print {sel} selected pages")
    } else if n > 1 {
        "Print all pages".into()
    } else {
        "Print this page".into()
    };
    let disabled = n == 0 || s.busy != Busy::Idle;
    let print_key = s.shortcuts.display_label(crate::keymap::CommandId::Print);
    if compact {
        icon_button(k, &icons::PRINT, "Print", 36.0, 36.0)
            .shortcut(print_key)
            .help(help)
            .disabled(disabled)
            .on_press(|s: &mut State| doc::print_all(s))
            .build(k)
            .radius(px(8.0))
            .key("print")
    } else {
        let b = Button::new("Print")
            .icon(&icons::PRINT)
            .shortcut(print_key)
            .help(help)
            .disabled(disabled)
            .on_press(|s: &mut State| doc::print_all(s));
        button(k, b, Style::Quiet, Size::Bar).key("print")
    }
}

/// Exports every page; dragging out drops a clean PDF/image into another app.
fn export_button(s: &State, k: &Kit) -> El {
    let n = s.pages.len();
    let b = Button::new(if n > 1 { "Export all" } else { "Export" })
        .icon(&icons::EXPORT)
        .shortcut(s.shortcuts.display_label(crate::keymap::CommandId::Export))
        .help("Save as PDF, PNG, JPEG or TIFF, or drag out to another app")
        .disabled(n == 0 || s.busy != Busy::Idle)
        .on_press(|s: &mut State, tx: &mut rune::Tx| doc::export(s, tx));
    let el = button(k, b, Style::Bordered, Size::Bar).key("export");
    if n > 0 && s.busy == Busy::Idle {
        el.drag_out(|s: &State| doc::drag_out_item(s, None))
    } else {
        el
    }
}

fn top_bar(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32) -> El {
    let compact_print = width < px(860.0);
    // Buttons, gaps and padding take about this much beside the scanner button.
    let reserve = if compact_print { 446.0 } else { 496.0 };
    let scanner_w = (width - px(reserve)).clamp(px(150.0), px(300.0));
    row()
        .key("top-header")
        .w_full()
        .h(px(HEADER_H))
        .px(px(12.0))
        .gap(px(8.0))
        .center_y()
        .fill(k.c.bg_base)
        .child(crate::scan_ui::scanner_button(s, k, layer, scanner_w))
        .child(scan_button(s, k))
        .child(col().grow(1.0))
        .child(history_buttons(s, k))
        .child(print_button(s, k, compact_print))
        .child(export_button(s, k))
}

// ---------------------------------------------------------------------------------------------
// The right panel
// ---------------------------------------------------------------------------------------------

pub(crate) fn section_icon(i: usize) -> &'static rune::Icon {
    match i {
        ws::IDENTIFY => &icons::DOCUMENT,
        ws::CROP => &icons::CROP,
        ws::CLEAN => &icons::BRUSH,
        ws::LIGHT => &icons::SUN,
        _ => &icons::SHEET,
    }
}

fn changed(s: &State, i: usize) -> bool {
    doc::shown(s).is_some_and(|p| section_changed(p, i))
}

fn panel(k: &Kit, width: f32, name: &str) -> El {
    col().key("recipe-panel").w(width).h_full().min_h(0.0).fill(k.c.bg_base).role("region").label(name.to_owned())
}

fn heading(k: &Kit, title: &str, note: &str, short: bool) -> El {
    col()
        .w_full()
        .px(px(20.0))
        .pt(px(if short { 9.0 } else { 14.0 }))
        .pb(px(if short { 6.0 } else { 12.0 }))
        .child(text(title.to_owned()).font(font(17.0, 600.0)).color(k.c.text_base).role("heading").truncate())
        .child(text(note.to_owned()).font(font(13.0, 400.0)).color(k.c.text_muted).truncate())
        .instant_changes()
}

/// Reset and copy for one section. The type has neither: choosing a type is its own reset.
fn section_actions(s: &State, k: &Kit, i: usize) -> Option<El> {
    if i == ws::IDENTIFY || doc::shown(s).is_none() {
        return None;
    }
    let reset = Button::new("Reset")
        .disabled(!changed(s, i))
        .help("Back to what this type of page starts with")
        .on_press(move |s: &mut State| reset_section(s, i));
    let sel = doc::selected_count(s);
    let copy_label = if sel > 1 { format!("Use on {sel} selected") } else { "Use on all pages".into() };
    let copy_help = if sel > 1 {
        "Give the selected pages the settings of this section. Crops drawn by hand stay on their own page."
    } else {
        "Give every page the settings of this section. Crops drawn by hand stay on their own page."
    };
    let copy = Button::new(copy_label)
        .disabled(s.pages.len() < 2)
        .help(copy_help)
        .on_press(move |s: &mut State| use_on_all_pages(s, i));
    Some(
        row()
            .w_full()
            .gap(px(8.0))
            .center_y()
            .child(button(k, reset, Style::Text, Size::Normal).key(format!("reset-{}", ws::get(i).key)))
            .child(col().grow(1.0))
            .child(button(k, copy, Style::Bordered, Size::Normal).key(format!("all-{}", ws::get(i).key))),
    )
}

/// What the panel says before there is a page to work on.
fn no_page(k: &Kit) -> El {
    col()
        .w_full()
        .grow(1.0)
        .center()
        .gap(px(4.0))
        .px(px(28.0))
        .child(text("No page yet").font(font(14.0, 500.0)).color(k.c.text_base))
        .child(
            text("Crop, clean-up, color and layout open here after the first scan.")
                .font(font(13.0, 400.0))
                .color(k.c.text_muted)
                .align(rune::Align::Center)
                .wrap()
                .w_full(),
        )
}

/// One section at a time: under the tabs, or chosen in the icon bar.
fn section_panel(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, short: bool, tabs: bool) -> El {
    let i = ws::index(s.panel_tab);
    let w = ws::get(i);
    let mut p = panel(k, width, w.name);
    if tabs {
        p = p.child(tab_bar(s, k)).child(hline(k));
    }
    if doc::shown(s).is_none() {
        return p.child(no_page(k));
    }
    let inset = px(20.0);
    p = p.child(heading(k, w.name, w.subtitle, short)).child(crate::ui::reveal_form(
        col()
            .key(w.scroll)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(inset)
            .pt(px(4.0))
            .pb(px(20.0))
            .scroll(ScrollSpec::default())
            .child(panel_body(s, k, layer, i, width - 2.0 * inset)),
    ));
    if let Some(actions) = section_actions(s, k, i) {
        p = p.child(hline(k)).child(row().w_full().h(px(if short { 48.0 } else { 60.0 })).px(inset).center_y().child(actions));
    }
    p
}

fn tab_bar(s: &State, k: &Kit) -> El {
    let l = look(k);
    let cur = ws::index(s.panel_tab);
    let mut bar = row().w_full().h(px(56.0)).px(px(12.0)).gap(px(2.0)).center_y().role("tablist").label("Page settings").equal_columns(ws::ALL.len());
    for (i, w) in ws::ALL.iter().enumerate() {
        let on = i == cur;
        let tab = row()
            .key(w.key)
            .h(px(40.0))
            .gap(px(5.0))
            .center()
            .radius(px(9.0))
            .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { l.selected } else { l.raised })
            .focusable(true)
            .role("tab")
            .checked(on)
            .label(w.name)
            .on_press(move |s: &mut State| select_workspace(s, i))
            .child(text(w.short).font(font(13.0, 500.0)).color(if on { k.c.text_base } else { k.c.text_muted }).a11y_hidden());
        let tab = if changed(s, i) { tab.child(changed_dot(k, true)) } else { tab };
        bar = bar.child(k.focus_ring(k.apply_interaction_motion(tab), 2.0, -2.0));
    }
    bar
}

fn icon_bar(s: &State, k: &Kit, width: f32) -> El {
    let l = look(k);
    let cur = ws::index(s.panel_tab);
    let mut bar = col().w(width).h_full().py(px(10.0)).px(px(6.0)).gap(px(4.0)).fill(k.c.bg_base).role("tablist").label("Page settings");
    for (i, w) in ws::ALL.iter().enumerate() {
        let on = i == cur;
        let ink = if on { k.c.text_base } else { k.c.text_muted };
        let item = col()
            .key(w.key)
            .w_full()
            .h(px(62.0))
            .gap(px(5.0))
            .center()
            .radius(px(10.0))
            .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { l.selected } else { l.raised })
            .focusable(true)
            .role("tab")
            .checked(on)
            .label(w.name)
            .help(w.name)
            .on_press(move |s: &mut State| select_workspace(s, i))
            .child(rune::icon(section_icon(i), px(19.0)).color(ink).a11y_hidden())
            .child(text(w.short).font(font(12.0, 500.0)).color(ink).a11y_hidden())
            .child(changed_dot(k, changed(s, i)).pin(None, Some(px(10.0)), Some(px(12.0)), None));
        bar = bar.child(k.focus_ring(k.apply_interaction_motion(item), 2.0, -2.0));
    }
    bar
}

/// What a section is set to, in a few words, for the list.
fn summary(p: &doc::Page, i: usize) -> String {
    use shinscan_image::{OutputColor, SheetMode};
    let o = p.effective_opts();
    match i {
        ws::IDENTIFY => p.kind.title().into(),
        ws::CROP if p.crop.is_some() => "Cropped by hand".into(),
        ws::CROP => match (o.crop, o.straighten) {
            (true, true) => "Page edges, straight",
            (true, false) => "Page edges",
            (false, true) => "Straight",
            _ if !p.sides.is_empty() => "Two items",
            _ if p.region.is_some() => "Cut from the scan",
            _ => "Whole scan",
        }
        .into(),
        ws::CLEAN => {
            let on = o.clean || o.despeckle || o.stains || o.filters.any() || !p.marks.is_empty() || !p.redactions.is_empty();
            if on { "On" } else { "Off" }.into()
        }
        ws::LIGHT => match (p.tone != p.plain_tone(), o.darken, o.color == OutputColor::Color) {
            (true, _, true) => "Adjusted",
            (true, _, false) => "Adjusted, grayscale",
            (false, true, true) => "Darker text",
            (false, true, false) => "Darker text, grayscale",
            (false, false, true) => "Unchanged",
            (false, false, false) => "Grayscale",
        }
        .into(),
        _ => match o.paper {
            Some(mm) => {
                let name = options::PAPERS[options::paper_index(Some(mm))];
                if o.sheet_mode == SheetMode::Embed { name.into() } else { format!("{name}, one image") }
            }
            None => "Item size".into(),
        },
    }
}

/// All sections in one list. Any number of them can be open.
fn list_panel(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, short: bool) -> El {
    let Some(p) = doc::shown(s) else {
        return panel(k, width, "Adjustments").child(no_page(k));
    };
    let l = look(k);
    let which = match doc::selected_index(s) {
        Some(i) if p.kind == crate::identify::Kind::Raw => format!("Page {}", i + 1),
        Some(i) => format!("Page {}, {}", i + 1, p.kind.title()),
        None => String::new(),
    };
    let inset = px(16.0);
    let mut list = col().w_full().gap(px(8.0));
    for (i, w) in ws::ALL.iter().enumerate() {
        let open = s.accordion[i];
        let head = row()
            .key(w.key)
            .w_full()
            .h(px(48.0))
            .px(px(14.0))
            .gap(px(10.0))
            .center_y()
            .radius(px(10.0))
            .fill(if open { l.selected } else { rune::Color::TRANSPARENT })
            .border(1.0, l.edge)
            .hover_fill(if open { l.selected } else { l.raised })
            .hover_border(l.edge_strong)
            .focusable(true)
            .role("button")
            .expanded(open)
            .label(w.name)
            .on_press(move |s: &mut State| {
                s.accordion[i] = !s.accordion[i];
                if s.accordion[i] {
                    select_workspace(s, i);
                }
            })
            .child(chevron(k, open))
            .child(text(w.name).font(font(14.0, 500.0)).color(k.c.text_base).a11y_hidden())
            .child(changed_dot(k, changed(s, i)))
            .child(text(summary(p, i)).font(font(13.0, 400.0)).color(k.c.text_muted).align(rune::Align::End).truncate().w(0.0).grow(1.0).a11y_hidden());
        let mut section = col().w_full().child(k.focus_ring(k.apply_interaction_motion(head), 2.0, 2.0));
        if open {
            let pad = px(6.0);
            let mut body = col().w_full().px(pad).pt(px(12.0)).pb(px(10.0)).gap(px(14.0))
                .child(panel_body(s, k, layer, i, width - 2.0 * (inset + pad)));
            if let Some(a) = section_actions(s, k, i) {
                body = body.child(a);
            }
            section = section.child(crate::ui::reveal_form(body));
        }
        list = list.child(section);
    }
    panel(k, width, "Adjustments").child(heading(k, "Adjustments", &which, short)).child(
        col().key("adjustments-scroll").w_full().grow(1.0).min_h(0.0).px(inset).pt(px(2.0)).pb(px(16.0)).scroll(ScrollSpec::default()).child(list),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canvas_stays_usable_at_every_window_size() {
        for (unit, list) in [0.9, 1.0, 1.15, 1.22].into_iter().flat_map(|u| [None, Some(crate::PAGES_W_RANGE.0), Some(crate::PAGES_W_RANGE.1)].map(|l| (u, l))) {
            for width in [720.0, 800.0, 900.0, 1100.0, 1366.0, 1920.0, 3840.0] {
                for wanted in [crate::RECIPE_W_RANGE.0, crate::RECIPE_W, crate::RECIPE_W_RANGE.1] {
                    let c = columns(width, unit, list, wanted);
                    let used = c.pages + c.canvas + c.panel + c.rail + 11.0;
                    assert!((used - width).abs() < 0.01, "{width} x{unit}: {c:?}");
                    assert!(c.panel >= 244.0 && c.canvas >= 236.0 && c.pages >= 118.0, "{width} x{unit}: {c:?}");
                }
            }
        }
        // A normal window has the default sizes, or the ones chosen.
        let c = columns(1440.0, 1.0, None, crate::RECIPE_W);
        assert_eq!((c.pages, c.panel, c.rail), (216.0, 328.0, 76.0));
        assert_eq!(columns(1440.0, 1.0, Some(180.0), crate::RECIPE_W).pages, 180.0);
    }
}
