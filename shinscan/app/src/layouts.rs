//! Unified ShinScan desktop shell parameterized by two orthogonal preferences:
//!   - [`InspectorStyle`]: `Accordion` (Unified), `Tabs` (Workbench), or `Rail` (Studio Rail)
//!   - [`CapturePlacement`]: `TopBar` (Top Capture + full-height left Pages) or `LeftDock` (Left Capture Dock + sticky Export)

use rune::{El, ScrollSpec, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, glyphs};

use crate::panels::{panel_body, pages_panel, recipe_panel};
use crate::ui::{
    canvas_stage, export_button, grip, label, logo, scan_body, scanner_picker,
    select_workspace, settings_menu, status_bar, sz, tool_strip,
};
use crate::{Busy, State, doc, icons, options, start_scan, workspace as ws};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorStyle {
    /// All sections stacked in one continuous accordion with live summary pills.
    Accordion,
    /// Compact horizontal pill tabs across the top of the right inspector.
    Tabs,
    /// Far-right vertical icon rail + floating bottom canvas tool pill.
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
        Self::from_env_override().unwrap_or(Self::Accordion)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapturePlacement {
    /// Scanner picker + Scan in the top bar; full-height vertical Pages strip on the left.
    TopBar,
    /// Collapsible left Input & Capture dock above Pages; sticky Export footer on the right.
    LeftDock,
}

impl CapturePlacement {
    pub fn key(self) -> &'static str {
        match self {
            Self::TopBar => "top",
            Self::LeftDock => "dock",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "dock" | "left" | "left-dock" | "unified-dock" | "workbench-dock" | "dual-workbench" => Self::LeftDock,
            _ => Self::TopBar,
        }
    }

    /// Explicit CLI flag (`--capture=...` or legacy `--layout=...-dock`) or env override.
    pub fn from_env_override() -> Option<Self> {
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            if let Some(v) = arg.strip_prefix("--capture=") {
                return Some(Self::from_name(v));
            }
            if arg == "--capture" {
                if let Some(v) = args.next() {
                    return Some(Self::from_name(&v));
                }
            }
            if let Some(v) = arg.strip_prefix("--layout=") {
                if v.contains("dock") || v == "dual-workbench" {
                    return Some(Self::LeftDock);
                }
                if v.contains("top") || v == "studio-rail" {
                    return Some(Self::TopBar);
                }
            }
        }
        if let Ok(v) = std::env::var("SHINSCAN_CAPTURE") {
            return Some(Self::from_name(&v));
        }
        if let Ok(v) = std::env::var("SHINSCAN_LAYOUT") {
            if v.contains("dock") || v == "dual-workbench" {
                return Some(Self::LeftDock);
            }
            if v.contains("top") || v == "studio-rail" {
                return Some(Self::TopBar);
            }
        }
        None
    }

    pub fn from_env() -> Self {
        Self::from_env_override().unwrap_or(Self::TopBar)
    }
}

/// Builds the single unified ShinScan desktop shell from `s.inspector_style` and `s.capture_place`.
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
    let is_dock = s.capture_place == CapturePlacement::LeftDock;
    let is_rail = s.inspector_style == InspectorStyle::Rail;
    let rail_w = if is_rail { sz(64.0) } else { 0.0 };
    let header_h = sz(if is_dock { 44.0 } else { 48.0 });
    let body_h = height - header_h - sz(34.0) - 2.0;

    let left_w = if is_dock {
        sz(260.0).min((width * 0.25).max(210.0))
    } else {
        sz(156.0)
    };
    let min_insp = if s.inspector_style == InspectorStyle::Accordion { sz(330.0) } else { 260.0 };
    let insp_w = recipe_w.max(min_insp).min((width - left_w - rail_w - 280.0).max(260.0));
    let stage_w = (width - left_w - insp_w - rail_w - 10.0).max(260.0);

    // Top bar: TopBar mode puts Scanner + Scan + Export in the header; LeftDock mode keeps
    // a slim header with centered tools while Scan sits in LeftDock and Export is sticky bottom-right.
    // Studio Rail floats its canvas tool pill over the bottom of the canvas instead of the header.
    let header = if is_dock {
        dock_top_bar(s, k, layer, !is_rail)
    } else {
        top_capture_bar(s, k, layer, width, dark, !is_rail)
    };

    // Left column: either full-height Pages (TopBar) or collapsible Capture + Pages (LeftDock).
    let left_col = if is_dock {
        left_capture_dock(s, k, layer, dark, left_w, stage_w, body_h)
    } else {
        pages_panel(s, k, Some(left_w), stage_w, body_h)
    };

    // Center canvas stage (+ floating tool pill when in Rail style).
    let mut center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w));
    if is_rail {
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
        center = center.child(floating_hud);
    }

    // Right inspector: Accordion, Tabs, or Rail drawer (+ sticky Export when LeftDock).
    let right_col = match s.inspector_style {
        InspectorStyle::Accordion => unified_accordion_panel(s, k, layer, insp_w, short, !is_dock, is_dock),
        InspectorStyle::Tabs => tabs_inspector_panel(s, k, layer, dark, insp_w, short, !is_dock, is_dock),
        InspectorStyle::Rail => {
            let mut panel = col()
                .w(insp_w)
                .h_full()
                .min_h(0.0)
                .child(col().w_full().grow(1.0).min_h(0.0).child(recipe_panel(s, k, layer, insp_w, short)));
            if is_dock {
                panel = panel.child(sticky_export_footer(s, k, layer));
            }
            panel
        }
    };

    let mut content = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(left_col)
        .child(col().w(1.0).h_full().fill(k.c.border_muted))
        .child(center)
        .child(grip(k, "recipe-grip", "Resize inspector", false, insp_w))
        .child(right_col);

    if is_rail {
        content = content
            .child(col().w(1.0).h_full().fill(k.c.border_muted))
            .child(vertical_icon_rail(s, k, dark, rail_w, !is_dock));
    }

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(header)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(content)
        .child(status_bar(s, k, layer, width))
}

// ---------------------------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------------------------

fn scan_accent_button(s: &State, k: &Kit, dark: bool, full_width: bool) -> El {
    let connecting = matches!(s.busy, Busy::Discovering | Busy::Opening) && s.caps.is_none();
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    let busy = !matches!(s.busy, Busy::Idle);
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
    } else if connecting {
        "Connecting…"
    } else if full_width {
        "Scan page"
    } else {
        "Scan"
    };
    let leading = if connecting {
        rune_kit::Loader::new().size(sz(14.0)).essential(true).build(k)
    } else {
        rune::icon(&icons::SCAN, sz(15.0)).color(if disabled { k.c.text_muted } else { rune::Color::WHITE })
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
        .opacity(if disabled && !connecting { 0.45 } else { 1.0 })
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
        .child(leading)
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

fn top_capture_bar(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, dark: bool, show_tools: bool) -> El {
    let picker_w = if width < sz(800.0) { sz(140.0) } else { sz(210.0) };
    let mut bar = row()
        .key("top-header")
        .w_full()
        .h(sz(48.0))
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(el().pixels(&logo()).w(sz(24.0)).h(sz(24.0)))
        .child(col().w(picker_w).child(scanner_picker(s, k, layer)))
        .child(scan_accent_button(s, k, dark, false));
    if show_tools {
        bar = bar.child(col().grow(1.0).center().child(tool_strip(s, k)));
    } else {
        bar = bar.child(col().grow(1.0));
    }
    bar.child(export_button(s, k, layer)).child(settings_menu(s, k, layer))
}

fn dock_top_bar(s: &State, k: &Kit, layer: &mut Vec<El>, show_tools: bool) -> El {
    let mut bar = row()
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
                .child(text("ShinScan").font(rune::TextStyle::new(sz(14.5), 650.0)).color(k.c.text_base)),
        );
    if show_tools {
        bar = bar.child(col().grow(1.0).center().child(tool_strip(s, k)));
    } else {
        bar = bar.child(col().grow(1.0));
    }
    bar.child(settings_menu(s, k, layer))
}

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

fn sticky_export_footer(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let buttons = if s.pages.len() > 1 {
        let page_num = doc::selected_index(s).map(|i| i + 1);
        row()
            .w_full()
            .gap(6.0)
            .child(
                Button::new(format!("Export all ({})", s.pages.len()))
                    .variant(ButtonVariant::Contrast)
                    .trailing_with(|c| rune::icon(&icons::EXPORT, sz(14.0)).color(c))
                    .shortcut("Ctrl+E")
                    .help("Export every page as one binder PDF (or one image per page)")
                    .on_press(|s: &mut State, tx: &mut rune::Tx| doc::export(s, tx))
                    .build(k)
                    .key("export")
                    .h(sz(32.0))
                    .radius(sz(9.0))
                    .grow(1.0),
            )
            .child(
                Button::new(match page_num {
                    Some(n) => format!("Page {n}"),
                    None => "This page".into(),
                })
                .variant(ButtonVariant::Neutral)
                .shortcut("Ctrl+Shift+E")
                .help("Export only the selected page")
                .disabled(page_num.is_none())
                .on_press(|s: &mut State, tx: &mut rune::Tx| doc::export_selected(s, tx))
                .build(k)
                .key("export-single-footer")
                .h(sz(32.0))
                .radius(sz(9.0)),
            )
    } else {
        export_button(s, k, layer).w_full()
    };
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
                .child(buttons),
        )
}

// ---------------------------------------------------------------------------------------------
// Inspector styles: Accordion, Tabs, and Vertical Icon Rail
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
        if p.effective_opts().crop { "Auto-crop".into() } else { "Full glass".into() }
    });
    let clean_sum = p.map_or("—".into(), |p| {
        let o = p.effective_opts();
        let mode = match o.color {
            shinscan_image::OutputColor::Color => "Color",
            shinscan_image::OutputColor::Gray => "Gray",
            shinscan_image::OutputColor::BlackAndWhite => "B&W",
        };
        if o.clean { format!("{mode} · Clean") } else { mode.into() }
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
        if include_capture_drawer {
            sections = sections
                .child(label(k, "Capture settings"))
                .child(scan_body(s, k, layer));
        } else {
            sections = sections.child(
                col()
                    .w_full()
                    .padding(12.0)
                    .gap(6.0)
                    .radius(8.0)
                    .fill(k.c.bg_deep)
                    .border(1.0, k.c.border_muted)
                    .child(text("No page yet").font(k.ty.ui_medium).color(k.c.text_base))
                    .child(text("Scan a page from the left panel or drop images and PDFs onto the canvas to inspect and adjust them here.").font(k.caption()).color(k.c.text_muted).wrap().w_full()),
            );
        }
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
        inspector = inspector.child(sticky_export_footer(s, k, layer));
    }
    inspector
}

fn tabs_inspector_panel(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    dark: bool,
    right_w: f32,
    short: bool,
    include_capture_tab: bool,
    sticky_export: bool,
) -> El {
    let cur = if !include_capture_tab && s.panel_tab == ws::SCAN {
        ws::IDENTIFY
    } else {
        ws::index(s.panel_tab)
    };
    let tabs: &[(usize, &str)] = if include_capture_tab {
        &[
            (ws::SCAN, "Cap"),
            (ws::IDENTIFY, "ID"),
            (ws::CROP, "Crop"),
            (ws::CLEAN, "Clean"),
            (ws::LIGHT, "Color"),
            (ws::LAYOUT, "Layout"),
        ]
    } else {
        &[
            (ws::IDENTIFY, "ID"),
            (ws::CROP, "Crop"),
            (ws::CLEAN, "Clean"),
            (ws::LIGHT, "Color"),
            (ws::LAYOUT, "Layout"),
        ]
    };
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let mut tab_row = row().w_full().gap(2.0).padding(3.0).radius(9.0).fill(k.c.bg_deep).border(1.0, k.c.border_muted);
    for &(idx, short_name) in tabs {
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
    let mut panel = col()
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
    if sticky_export {
        panel = panel.child(sticky_export_footer(s, k, layer));
    }
    panel
}

fn vertical_icon_rail(s: &State, k: &Kit, dark: bool, rail_w: f32, include_scan: bool) -> El {
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let all: [(usize, &'static str, &'static rune::Icon); 6] = [
        (ws::SCAN, "Scan", &icons::SCAN),
        (ws::IDENTIFY, "Identify", &glyphs::FILE),
        (ws::CROP, "Crop", &icons::CROP),
        (ws::CLEAN, "Clean", &icons::BRUSH),
        (ws::LIGHT, "Color", &icons::SUN),
        (ws::LAYOUT, "Layout", &icons::RECTANGLE),
    ];
    let items: &[_] = if include_scan { &all } else { &all[1..] };
    let cur = if !include_scan && s.panel_tab == ws::SCAN { ws::IDENTIFY } else { ws::index(s.panel_tab) };
    let mut vrail = col()
        .w(rail_w)
        .h_full()
        .py(10.0)
        .px(6.0)
        .gap(4.0)
        .fill(k.c.bg_deep)
        .role("tablist")
        .label("Workspaces");
    for &(idx, name, ic) in items {
        let on = cur == idx;
        vrail = vrail.child(
            col()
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
                .child(text(name).font(k.ty.text_xsmall_medium).color(if on { k.c.text_base } else { k.c.text_muted })),
        );
    }
    vrail
}
