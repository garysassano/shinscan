//! Focused desktop layout contenders sharing 100% of ShinScan's live scanning, GPU,
//! PDF, white-on-white detection, and single-source-of-truth page engine.
//!
//! Top 3 directions with Option A (Top-bar Capture + full-height left Pages) and
//! Option B (Left Capture dock + sticky bottom Export) variants:
//!   1A. UnifiedInspector (`unified-top` / `unified-inspector`) — Top Capture + Unified Accordion Inspector
//!   1B. UnifiedDock      (`unified-dock`)                      — Left Capture Dock + Unified Accordion Inspector
//!   2B. DualWorkbench    (`dual-workbench` / `workbench-dock`) — Left Capture Dock + 5-Tab Right Inspector
//!   2A. WorkbenchTop     (`workbench-top`)                     — Top Capture + Full-Height Left Pages + 6-Tab Inspector
//!   3.  StudioRail       (`studio-rail`)                       — Top Capture + Floating Canvas Pill + Far-Right Icon Rail

use rune::{El, ScrollSpec, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, glyphs};

use crate::panels::{panel_body, pages_panel, recipe_panel};
use crate::ui::{
    canvas_stage, export_button, grip, label, logo, scan_body, scanner_picker,
    select_workspace, settings_menu, status_bar, sz, tool_strip,
};
use crate::{Busy, State, doc, icons, options, start_scan, workspace as ws};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutStyle {
    Classic,
    UnifiedInspector,
    UnifiedDock,
    DualWorkbench,
    WorkbenchTop,
    StudioRail,
}

impl LayoutStyle {
    pub fn key(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::UnifiedInspector => "unified-top",
            Self::UnifiedDock => "unified-dock",
            Self::DualWorkbench => "workbench-dock",
            Self::WorkbenchTop => "workbench-top",
            Self::StudioRail => "studio-rail",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "unified" | "unified-inspector" | "unified-top" | "accordion" | "1" | "1a" => Self::UnifiedInspector,
            "unified-dock" | "1b" => Self::UnifiedDock,
            "dual" | "dual-workbench" | "workbench" | "workbench-dock" | "2" | "2b" => Self::DualWorkbench,
            "workbench-top" | "2a" => Self::WorkbenchTop,
            "studio" | "studio-rail" | "3" => Self::StudioRail,
            _ => Self::Classic,
        }
    }

    /// Explicit CLI flag (`--layout=...`) or `SHINSCAN_LAYOUT` env override, if set.
    pub fn from_env_override() -> Option<Self> {
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            if let Some(v) = arg.strip_prefix("--layout=") {
                return Some(Self::from_name(v));
            }
            if arg == "--layout" {
                if let Some(v) = args.next() {
                    return Some(Self::from_name(&v));
                }
            }
        }
        if let Ok(v) = std::env::var("SHINSCAN_LAYOUT") {
            return Some(Self::from_name(&v));
        }
        None
    }

    pub fn from_env() -> Self {
        if let Some(l) = Self::from_env_override() {
            return l;
        }
        if let Some(v) = option_env!("SHINSCAN_DEFAULT_LAYOUT") {
            return Self::from_name(v);
        }
        Self::Classic
    }
}

pub(crate) fn build(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    match s.layout_style {
        LayoutStyle::Classic => unreachable!("Classic layout is rendered by ui::view"),
        LayoutStyle::UnifiedInspector => unified_top(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::UnifiedDock => unified_dock(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::DualWorkbench => workbench_dock(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::WorkbenchTop => workbench_top(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::StudioRail => studio_rail(s, k, layer, width, height, dark, recipe_w, short),
    }
}

// ---------------------------------------------------------------------------------------------
// Shared building blocks with disciplined visual hierarchy:
//   - Scan: crisp blue accent (acquire action — distinct from white Export finish button)
//   - Open files: quiet icon button (Ctrl+O) beside Scan or in the Pages header
//   - Canvas tools: unified strip (Move, Brush, Redact, Crop | Bounds, Compare)
//   - Settings (⚙): single consolidated configuration home
// ---------------------------------------------------------------------------------------------

fn scan_accent_button(s: &State, k: &Kit, dark: bool, full_width: bool) -> El {
    let busy = !matches!(s.busy, Busy::Idle);
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    let disabled = !scanning && (busy || s.caps.is_none());
    let accent = rune::color::hex(if dark { "#2563eb" } else { "#1d4ed8" }).unwrap();
    let accent_hover = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let cancel_red = rune::color::hex("#dc2626").unwrap();
    let fill = if scanning {
        cancel_red
    } else if disabled {
        k.c.surface_raised
    } else {
        accent
    };
    let label_txt = if scanning {
        "Stop"
    } else if full_width {
        "Scan page"
    } else {
        "Scan"
    };
    let mut b = row()
        .key("primary-scan")
        .h(sz(32.0))
        .px(12.0)
        .gap(6.0)
        .center()
        .radius(8.0)
        .fill(fill)
        .hover_fill(if scanning { cancel_red } else if disabled { fill } else { accent_hover })
        .opacity(if disabled { 0.45 } else { 1.0 })
        .focusable(!disabled)
        .role("button")
        .label(label_txt)
        .help(if scanning { "Stop the current scan" } else { "Scan a page (Ctrl+Enter)" })
        .on_press(move |s: &mut State| {
            if scanning {
                s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            } else if !disabled {
                start_scan(s, false);
            }
        })
        .child(rune::icon(&icons::SCAN, sz(15.0)).color(if disabled { k.c.text_muted } else { rune::Color::WHITE }))
        .child(text(label_txt).font(k.ty.text_small_medium).color(if disabled { k.c.text_muted } else { rune::Color::WHITE }));
    if full_width {
        b = b.w_full();
    }
    b
}

fn page_badge(s: &State) -> String {
    let Some(p) = doc::shown(s) else { return "No page selected".into() };
    let idx = doc::selected_index(s).map_or(1, |i| i + 1);
    let o = p.effective_opts();
    let kind = p.kind.title();
    let paper = match o.paper {
        Some(mm) => {
            let mode = if o.sheet_mode == shinscan_image::SheetMode::Embed { "Embed" } else { "Blend" };
            format!("{} · {mode}", options::PAPERS[options::paper_index(Some(mm))])
        }
        None => "No frame".into(),
    };
    format!("Page {idx} of {} · {kind} · {paper}", s.pages.len().max(1))
}

/// Option A top command bar: Scanner + blue Scan + quiet Open on the left,
/// optional centered Canvas Tool Strip (Move/Brush/Redact/Crop | Bounds/Compare),
/// and Export + Settings on the right.
fn top_capture_bar(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    dark: bool,
    show_tools: bool,
) -> El {
    let mut bar = row()
        .key("top-header")
        .w_full()
        .h(sz(48.0))
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(el().pixels(&logo()).w(sz(24.0)).h(sz(24.0)))
        .child(col().w(sz(210.0)).child(scanner_picker(s, k, layer)))
        .child(scan_accent_button(s, k, dark, false));
    if show_tools {
        bar = bar.child(col().grow(1.0).center().child(tool_strip(s, k)));
    } else {
        bar = bar.child(col().grow(1.0));
    }
    bar.child(export_button(s, k)).child(settings_menu(s, k, layer))
}

/// Option B top bar: calm branding left, centered Canvas Tool Strip, Settings right.
/// (Scan is anchored inside the left Capture dock; Export is anchored bottom-right.)
fn dock_top_bar(s: &State, k: &Kit, layer: &mut Vec<El>, subtitle: &'static str) -> El {
    row()
        .key("top-header")
        .w_full()
        .h(sz(44.0))
        .px(14.0)
        .gap(12.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(el().pixels(&logo()).w(sz(24.0)).h(sz(24.0)))
                .child(text("ShinScan").font(rune::TextStyle::new(sz(14.5), 650.0)).color(k.c.text_base))
                .child(text(subtitle).font(k.caption()).color(k.c.text_muted)),
        )
        .child(col().grow(1.0).center().child(tool_strip(s, k)))
        .child(settings_menu(s, k, layer))
}

/// Option B left dock: collapsible Input & Capture (with single blue Scan button,
/// NO competing Open files button) + vertical Pages stack (which has its own quiet Open icon).
fn left_capture_dock(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    dark: bool,
    left_w: f32,
    stage_w: f32,
    body_h: f32,
) -> El {
    let capture_header = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .center_y()
        .child(label(k, "Input & Capture"))
        .child(col().grow(1.0))
        .child(
            Button::new(if s.capture_open { "Hide" } else { "Show" })
                .control_size(rune_kit::ControlSize::Small)
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut State| s.capture_open = !s.capture_open)
                .build(k)
                .key("capture-toggle"),
        );

    let mut dock = col()
        .key("left-dock")
        .w(left_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(capture_header);
    if s.capture_open {
        let cap_h = (body_h * 0.54).min(360.0).max(190.0);
        dock = dock
            .child(
                col()
                    .w_full()
                    .h(cap_h)
                    .px(12.0)
                    .pb(8.0)
                    .scroll(ScrollSpec::default())
                    .child(col().w_full().gap(10.0).child(scanner_picker(s, k, layer)).child(scan_body(s, k, layer))),
            )
            .child(col().w_full().px(12.0).pb(10.0).child(scan_accent_button(s, k, dark, true)))
            .child(col().w_full().h(1.0).fill(k.c.border_muted));
    }
    dock.child(col().w_full().grow(1.0).min_h(0.0).child(pages_panel(s, k, Some(left_w), stage_w, body_h * 0.46)))
}

/// Sticky bottom Export footer used by Option B (Dock) layouts.
fn sticky_export_footer(s: &State, k: &Kit) -> El {
    col()
        .w_full()
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            col()
                .w_full()
                .px(14.0)
                .py(10.0)
                .gap(6.0)
                .child(text(page_badge(s)).font(k.caption()).color(k.c.text_muted).truncate())
                .child(export_button(s, k).w_full()),
        )
}

// ---------------------------------------------------------------------------------------------
// Unified Accordion Inspector shared by 1A (Top Capture) and 1B (Left Dock)
// ---------------------------------------------------------------------------------------------

fn accordion_section(
    k: &Kit,
    idx: usize,
    tab: usize,
    title: &'static str,
    summary: String,
    open: bool,
    body: El,
) -> El {
    let chev = if open { "▾" } else { "▸" };
    let header = row()
        .key(ws::get(tab).key)
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(if open { k.c.surface_raised } else { k.c.bg_deep })
        .border(1.0, k.c.border_muted)
        .hover_border(k.c.border_strong)
        .focusable(true)
        .role("button")
        .label(title)
        .on_press(move |s: &mut State| {
            s.accordion[idx] = !s.accordion[idx];
            if s.accordion[idx] {
                select_workspace(s, tab);
            }
        })
        .child(text(chev).font(k.ty.ui_medium).color(k.c.text_muted))
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
        .child(col().grow(1.0))
        .child(text(summary).font(k.caption()).color(k.c.text_muted).truncate());
    let mut card = col().w_full().gap(10.0).child(header);
    if open {
        card = card.child(col().w_full().px(4.0).pb(6.0).child(body));
    }
    card
}

fn unified_accordion_panel(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    insp_w: f32,
    short: bool,
    include_capture_drawer: bool,
    sticky_export: bool,
) -> El {
    let p = doc::shown(s);
    let id_sum = p.map_or("—".into(), |p| p.kind.title().to_owned());
    let crop_sum = p.map_or("—".into(), |p| {
        let o = p.effective_opts();
        if o.crop { "Auto-crop".into() } else { "Full glass".into() }
    });
    let clean_sum = p.map_or("—".into(), |p| {
        let o = p.effective_opts();
        if o.clean { "Paper clean".into() } else { "Raw".into() }
    });
    let light_sum = p.map_or("—".into(), |p| {
        if p.tone.levels.is_identity() && p.tone.exposure.abs() < 0.05 { "Default".into() } else { "Adjusted".into() }
    });
    let layout_sum = p.map_or("—".into(), |p| {
        let o = p.effective_opts();
        match o.paper {
            Some(mm) => format!(
                "{} · {}",
                options::PAPERS[options::paper_index(Some(mm))],
                if o.sheet_mode == shinscan_image::SheetMode::Embed { "Embed" } else { "Blend" }
            ),
            None => "No frame".into(),
        }
    });

    let mut sections = col().w_full().gap(10.0);
    if p.is_none() {
        sections = sections
            .child(label(k, "Capture settings"))
            .child(scan_body(s, k, layer));
    } else {
        sections = sections
            .child(accordion_section(k, 0, ws::IDENTIFY, "Identify", id_sum, s.accordion[0], panel_body(s, k, layer, ws::IDENTIFY, insp_w, short)))
            .child(accordion_section(k, 1, ws::CROP, "Crop & rotate", crop_sum, s.accordion[1], panel_body(s, k, layer, ws::CROP, insp_w, short)))
            .child(accordion_section(k, 2, ws::CLEAN, "Clean up", clean_sum, s.accordion[2], panel_body(s, k, layer, ws::CLEAN, insp_w, short)))
            .child(accordion_section(k, 3, ws::LIGHT, "Light & color", light_sum, s.accordion[3], panel_body(s, k, layer, ws::LIGHT, insp_w, short)))
            .child(accordion_section(k, 4, ws::LAYOUT, "Page layout", layout_sum, s.accordion[4], panel_body(s, k, layer, ws::LAYOUT, insp_w, short)));
        if include_capture_drawer {
            let cap_chev = if s.capture_open { "▾" } else { "▸" };
            let cap_hdr = row()
                .key("ws-scan")
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(if s.capture_open { k.c.surface_raised } else { k.c.bg_deep })
                .border(1.0, k.c.border_muted)
                .hover_border(k.c.border_strong)
                .focusable(true)
                .role("button")
                .label("Scanner & capture")
                .on_press(|s: &mut State| s.capture_open = !s.capture_open)
                .child(text(cap_chev).font(k.ty.ui_medium).color(k.c.text_muted))
                .child(text("Scanner & capture").font(k.ty.ui_medium).color(k.c.text_base))
                .child(col().grow(1.0))
                .child(text("Next scan").font(k.caption()).color(k.c.text_muted));
            let mut cap_card = col().w_full().gap(10.0).child(cap_hdr);
            if s.capture_open {
                cap_card = cap_card.child(col().w_full().px(4.0).pb(6.0).child(scan_body(s, k, layer)));
            }
            sections = sections
                .child(col().w_full().h(1.0).fill(k.c.border_muted))
                .child(cap_card);
        }
    }

    let mut inspector = col()
        .key("recipe-panel")
        .w(insp_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(
            row()
                .w_full()
                .px(16.0)
                .pt(12.0)
                .pb(8.0)
                .center_y()
                .child(text("Inspector").font(rune::TextStyle::new(sz(15.5), 630.0)).color(k.c.text_base))
                .child(col().grow(1.0))
                .child(text("All sections").font(k.caption()).color(k.c.text_muted)),
        )
        .child(col().w_full().grow(1.0).min_h(0.0).px(14.0).pb(14.0).scroll(ScrollSpec::default()).child(sections));
    if sticky_export {
        inspector = inspector.child(sticky_export_footer(s, k));
    }
    inspector
}

// =============================================================================================
// 1A. Unified Inspector · Top Capture (Option A)
// Top capture bar + centered tool strip + full-height left Pages + Unified Accordion right.
// =============================================================================================

fn unified_top(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let left_w = sz(156.0);
    let insp_w = recipe_w.max(sz(340.0)).min((width - left_w - 280.0).max(270.0));
    let stage_w = (width - left_w - insp_w - 8.0).max(260.0);
    let body_h = height - sz(48.0 + 34.0) - 2.0;

    let top = top_capture_bar(s, k, layer, dark, true);
    let center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w, false));
    let inspector = unified_accordion_panel(s, k, layer, insp_w, short, true, false);

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(pages_panel(s, k, Some(left_w), stage_w, body_h))
                .child(col().w(1.0).h_full().fill(k.c.border_muted))
                .child(center)
                .child(grip(k, "recipe-grip", "Resize inspector", false, insp_w))
                .child(inspector),
        )
        .child(status_bar(s, k, layer, width))
}

// =============================================================================================
// 1B. Unified Inspector · Left Capture Dock (Option B)
// Left Input & Capture + Pages dock, centered tool strip, Unified Accordion + sticky Export right.
// =============================================================================================

fn unified_dock(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let left_w = sz(260.0).min((width * 0.25).max(210.0));
    let insp_w = recipe_w.max(sz(330.0)).min((width - left_w - 290.0).max(260.0));
    let stage_w = (width - left_w - insp_w - 10.0).max(260.0);
    let body_h = height - sz(44.0 + 34.0) - 2.0;

    let top = dock_top_bar(s, k, layer, "Unified");
    let left = left_capture_dock(s, k, layer, dark, left_w, stage_w, body_h);
    let center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w, false));
    let inspector = unified_accordion_panel(s, k, layer, insp_w, short, false, true);

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(left)
                .child(col().w(1.0).h_full().fill(k.c.border_muted))
                .child(center)
                .child(grip(k, "recipe-grip", "Resize inspector", false, insp_w))
                .child(inspector),
        )
        .child(status_bar(s, k, layer, width))
}

// =============================================================================================
// 2B. Dual Workbench · Left Capture Dock (Option B)
// Left Input & Capture + Pages dock, centered tool strip, 5-tab right Inspector + sticky Export.
// =============================================================================================

fn workbench_dock(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let left_w = sz(260.0).min((width * 0.25).max(210.0));
    let right_w = recipe_w.min((width - left_w - 290.0).max(260.0));
    let stage_w = (width - left_w - right_w - 10.0).max(260.0);
    let body_h = height - sz(44.0 + 34.0) - 2.0;

    let top = dock_top_bar(s, k, layer, "Workbench");
    let left = left_capture_dock(s, k, layer, dark, left_w, stage_w, body_h);
    let center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w, false));

    let edit_tab = if s.panel_tab == ws::SCAN { ws::IDENTIFY } else { ws::index(s.panel_tab) };
    let edit_tabs: [(usize, &'static str); 5] = [
        (ws::IDENTIFY, "ID"),
        (ws::CROP, "Crop"),
        (ws::CLEAN, "Clean"),
        (ws::LIGHT, "Color"),
        (ws::LAYOUT, "Layout"),
    ];
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let mut tab_row = row().w_full().gap(3.0).padding(4.0).radius(9.0).fill(k.c.bg_deep).border(1.0, k.c.border_muted);
    for (idx, short_name) in edit_tabs {
        let on = edit_tab == idx;
        tab_row = tab_row.child(
            row()
                .key(ws::get(idx).key)
                .w(0.0)
                .grow(1.0)
                .h(sz(28.0))
                .center()
                .radius(6.0)
                .fill(if on { accent } else { rune::Color::TRANSPARENT })
                .hover_fill(if on { accent } else { k.c.surface_raised })
                .focusable(true)
                .role("tab")
                .checked(on)
                .label(ws::get(idx).name)
                .on_press(move |s: &mut State| select_workspace(s, idx))
                .child(text(short_name).font(k.ty.text_xsmall_medium).color(if on { rune::Color::WHITE } else { k.c.text_muted })),
        );
    }
    let w_info = ws::get(edit_tab);
    let right_dock = col()
        .key("recipe-panel")
        .w(right_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(col().w_full().px(14.0).pt(12.0).gap(8.0).child(tab_row).child(text(w_info.name).font(rune::TextStyle::new(sz(15.5), 620.0)).color(k.c.text_base)))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(16.0)
                .py(12.0)
                .scroll(ScrollSpec::default())
                .child(panel_body(s, k, layer, edit_tab, right_w, short)),
        )
        .child(sticky_export_footer(s, k));

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(left)
                .child(col().w(1.0).h_full().fill(k.c.border_muted))
                .child(center)
                .child(grip(k, "recipe-grip", "Resize inspector", false, right_w))
                .child(right_dock),
        )
        .child(status_bar(s, k, layer, width))
}

// =============================================================================================
// 2A. Dual Workbench · Top Capture (Option A)
// Top capture bar + centered tool strip + full-height left Pages + compact 6-tab right Inspector.
// =============================================================================================

fn workbench_top(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let left_w = sz(156.0);
    let right_w = recipe_w.min((width - left_w - 280.0).max(270.0));
    let stage_w = (width - left_w - right_w - 8.0).max(260.0);
    let body_h = height - sz(48.0 + 34.0) - 2.0;

    let top = top_capture_bar(s, k, layer, dark, true);
    let center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w, false));

    let cur = ws::index(s.panel_tab);
    let tabs: [(usize, &'static str); 6] = [
        (ws::SCAN, "Cap"),
        (ws::IDENTIFY, "ID"),
        (ws::CROP, "Crop"),
        (ws::CLEAN, "Clean"),
        (ws::LIGHT, "Color"),
        (ws::LAYOUT, "Layout"),
    ];
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let mut tab_row = row().w_full().gap(2.0).padding(3.0).radius(9.0).fill(k.c.bg_deep).border(1.0, k.c.border_muted);
    for (idx, short_name) in tabs {
        let on = cur == idx;
        tab_row = tab_row.child(
            row()
                .key(ws::get(idx).key)
                .w(0.0)
                .grow(1.0)
                .h(sz(28.0))
                .center()
                .radius(6.0)
                .fill(if on { accent } else { rune::Color::TRANSPARENT })
                .hover_fill(if on { accent } else { k.c.surface_raised })
                .focusable(true)
                .role("tab")
                .checked(on)
                .label(ws::get(idx).name)
                .on_press(move |s: &mut State| select_workspace(s, idx))
                .child(text(short_name).font(k.ty.text_xsmall_medium).color(if on { rune::Color::WHITE } else { k.c.text_muted })),
        );
    }
    let w_info = ws::get(cur);
    let right_dock = col()
        .key("recipe-panel")
        .w(right_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(col().w_full().px(14.0).pt(12.0).gap(8.0).child(tab_row).child(text(w_info.name).font(rune::TextStyle::new(sz(15.5), 620.0)).color(k.c.text_base)))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(16.0)
                .py(12.0)
                .scroll(ScrollSpec::default())
                .child(panel_body(s, k, layer, cur, right_w, short)),
        );

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(pages_panel(s, k, Some(left_w), stage_w, body_h))
                .child(col().w(1.0).h_full().fill(k.c.border_muted))
                .child(center)
                .child(grip(k, "recipe-grip", "Resize inspector", false, right_w))
                .child(right_dock),
        )
        .child(status_bar(s, k, layer, width))
}

// =============================================================================================
// 3. Studio Rail (Option A + Floating Bottom Canvas Pill + Far-Right Vertical Icon Rail)
// =============================================================================================

fn studio_rail(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let rail_w = sz(64.0);
    let left_w = sz(156.0);
    let insp_w = recipe_w.min((width - rail_w - left_w - 280.0).max(260.0));
    let stage_w = (width - rail_w - left_w - insp_w - 8.0).max(260.0);
    let body_h = height - sz(48.0 + 34.0) - 2.0;
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();

    let header = top_capture_bar(s, k, layer, dark, false);

    let floating_hud = row()
        .pin(None, None, None, Some(14.0))
        .w_full()
        .justify_center()
        .child(
            row()
                .gap(6.0)
                .px(8.0)
                .py(5.0)
                .center_y()
                .radius(12.0)
                .fill(k.c.bg_base.alpha(0.95))
                .border(1.0, k.c.border_base)
                .child(tool_strip(s, k)),
        );

    let center = col()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .child(canvas_stage(s, k, dark, stage_w, false))
        .child(floating_hud);

    let rail_items: [(usize, &'static str, &'static rune::Icon); 6] = [
        (ws::SCAN, "Scan", &icons::SCAN),
        (ws::IDENTIFY, "Identify", &glyphs::FILE),
        (ws::CROP, "Crop", &icons::CROP),
        (ws::CLEAN, "Clean", &icons::BRUSH),
        (ws::LIGHT, "Color", &icons::SUN),
        (ws::LAYOUT, "Layout", &icons::RECTANGLE),
    ];
    let cur = ws::index(s.panel_tab);
    let mut vrail = col()
        .w(rail_w)
        .h_full()
        .py(10.0)
        .px(6.0)
        .gap(4.0)
        .fill(k.c.bg_deep)
        .role("tablist")
        .label("Workspaces");
    for (idx, name, ic) in rail_items {
        let on = cur == idx;
        let btn = col()
            .key(ws::get(idx).key)
            .w_full()
            .py(9.0)
            .gap(4.0)
            .center()
            .radius(9.0)
            .fill(if on { accent.alpha(0.18) } else { rune::Color::TRANSPARENT })
            .border(1.0, if on { accent.alpha(0.7) } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { accent.alpha(0.22) } else { k.c.surface_raised })
            .focusable(true)
            .role("tab")
            .checked(on)
            .label(name)
            .on_press(move |s: &mut State| select_workspace(s, idx))
            .child(rune::icon(ic, sz(16.0)).color(if on { accent } else { k.c.text_muted }))
            .child(text(name).font(k.ty.text_xsmall_medium).color(if on { k.c.text_base } else { k.c.text_muted }));
        vrail = vrail.child(btn);
    }

    let content = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(pages_panel(s, k, Some(left_w), stage_w, body_h))
        .child(col().w(1.0).h_full().fill(k.c.border_muted))
        .child(center)
        .child(grip(k, "recipe-grip", "Resize inspector", false, insp_w))
        .child(recipe_panel(s, k, layer, insp_w, short))
        .child(col().w(1.0).h_full().fill(k.c.border_muted))
        .child(vrail);

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(header)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(content)
        .child(status_bar(s, k, layer, width))
}
