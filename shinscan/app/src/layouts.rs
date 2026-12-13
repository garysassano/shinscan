//! Five alternative ShinScan desktop layout prototypes sharing 100% of the live scanning,
//! GPU, PDF, white-on-white edge detection, and single-source-of-truth page engine.
//!
//! Selected via `SHINSCAN_LAYOUT` env var or compiled-in `SHINSCAN_DEFAULT_LAYOUT`.

use rune::{El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, IconButton, Kit, glyphs};

use crate::panels::{panel_body, pages_panel, recipe_panel};
use crate::ui::{
    appearance, canvas_grey, canvas_stage, export_button, grip, hint, label, logo,
    scan_actions, scan_body, scanner_picker, select_workspace, settings_menu, status_bar,
    step_page, sz, tool_strip, zoom_controls,
};
use crate::{Busy, State, doc, icons, options, start_scan, workspace as ws};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutStyle {
    Classic,
    StudioRail,
    UnifiedInspector,
    DualWorkbench,
    FloatingCanvas,
    WorkflowStepper,
}

impl LayoutStyle {
    pub fn key(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::StudioRail => "studio-rail",
            Self::UnifiedInspector => "unified-inspector",
            Self::DualWorkbench => "dual-workbench",
            Self::FloatingCanvas => "floating-canvas",
            Self::WorkflowStepper => "workflow-stepper",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "studio" | "studio-rail" | "1" => Self::StudioRail,
            "unified" | "unified-inspector" | "accordion" | "2" => Self::UnifiedInspector,
            "dual" | "dual-workbench" | "workbench" | "3" => Self::DualWorkbench,
            "floating" | "floating-canvas" | "zen" | "4" => Self::FloatingCanvas,
            "stepper" | "workflow-stepper" | "pipeline" | "5" => Self::WorkflowStepper,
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
        LayoutStyle::StudioRail => studio_rail(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::UnifiedInspector => unified_inspector(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::DualWorkbench => dual_workbench(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::FloatingCanvas => floating_canvas(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::WorkflowStepper => workflow_stepper(s, k, layer, width, height, dark, recipe_w, short),
        LayoutStyle::Classic => unreachable!(),
    }
}

fn quick_scan_button(s: &State, k: &Kit) -> El {
    let ready = s.caps.is_some() && s.busy == Busy::Idle;
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    if scanning {
        Button::new("Cancel")
            .variant(ButtonVariant::Danger)
            .on_press(|s: &mut State| s.cancel.store(true, std::sync::atomic::Ordering::Relaxed))
            .build(k)
            .h(sz(30.0))
    } else {
        Button::new("Scan")
            .variant(ButtonVariant::Submit)
            .icon(&icons::SCAN)
            .shortcut("Ctrl+Enter")
            .on_press(|s: &mut State| start_scan(s, false))
            .build(k)
            .h(sz(30.0))
            .disabled(!ready)
            .opacity(if ready { 1.0 } else { 0.5 })
    }
}

fn page_badge(s: &State) -> String {
    let Some(p) = doc::shown(s) else {
        return "No document open".into();
    };
    let idx = doc::selected_index(s).map_or(1, |i| i + 1);
    let kind = p.kind.title();
    let sheet = match p.effective_opts().paper {
        Some(mm) => {
            let name = options::PAPERS[options::paper_index(Some(mm))];
            let mode = match p.effective_opts().sheet_mode {
                shinscan_image::SheetMode::Embed => "Embed",
                shinscan_image::SheetMode::Blend => "Blend",
            };
            format!("{name} · {mode}")
        }
        None => "No frame".into(),
    };
    format!("Page {idx} of {}  ·  {kind}  ·  {sheet}", s.pages.len().max(1))
}

// =============================================================================================
// Prototype 1: Studio Rail (Lightroom / Capture One inspired)
// Slim top bar + left vertical filmstrip + full-height canvas with floating bottom HUD +
// right inspector + far-right vertical icon+label workspace rail.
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
    let left_w = sz(152.0);
    let rail_w = sz(74.0);
    let insp_w = recipe_w.min((width - left_w - rail_w - 320.0).max(260.0));
    let stage_w = (width - left_w - insp_w - rail_w - 10.0).max(240.0);
    let body_h = height - sz(48.0 + 35.0) - 2.0;
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();

    let header = row()
        .key("top-header")
        .w_full()
        .h(sz(48.0))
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
                .child(text("Studio Rail").font(k.caption()).color(k.c.text_muted)),
        )
        .child(col().grow(1.0).center().child(text(page_badge(s)).font(k.ty.text_small).color(k.c.text_muted).truncate()))
        .child(quick_scan_button(s, k))
        .child(
            Button::new("Open")
                .variant(ButtonVariant::Ghost)
                .icon(&glyphs::FOLDER_OPEN)
                .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx))
                .build(k)
                .h(sz(30.0)),
        )
        .child(export_button(s, k))
        .child(settings_menu(s, k, layer));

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

// =============================================================================================
// Prototype 2: Unified Accordion Inspector (No Workspace Tabs!)
// Top Capture Command Bar + single continuous right accordion with all sections on one screen.
// =============================================================================================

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

fn unified_inspector(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let insp_w = (recipe_w + 26.0).min((width - 340.0).max(290.0));
    let stage_w = (width - insp_w - 6.0).max(280.0);
    let body_h = height - sz(52.0 + 35.0) - 2.0;

    let top = row()
        .w_full()
        .h(sz(52.0))
        .px(14.0)
        .gap(10.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(el().pixels(&logo()).w(sz(26.0)).h(sz(26.0)))
                .child(text("ShinScan").font(rune::TextStyle::new(sz(15.0), 650.0)).color(k.c.text_base)),
        )
        .child(col().w(1.0).h(sz(20.0)).fill(k.c.border_muted))
        .child(col().w(sz(210.0)).child(scanner_picker(s, k, layer)))
        .child(quick_scan_button(s, k))
        .child(
            Button::new("Open")
                .variant(ButtonVariant::Ghost)
                .icon(&glyphs::FOLDER_OPEN)
                .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx))
                .build(k)
                .h(sz(30.0)),
        )
        .child(col().grow(1.0))
        .child(export_button(s, k))
        .child(settings_menu(s, k, layer));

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
            .child(accordion_section(k, 4, ws::LAYOUT, "Page layout", layout_sum, s.accordion[4], panel_body(s, k, layer, ws::LAYOUT, insp_w, short)))
            .child(col().w_full().h(1.0).fill(k.c.border_muted))
            .child(
                col()
                    .w_full()
                    .gap(8.0)
                    .child(label(k, "Next scan capture"))
                    .child(scan_body(s, k, layer)),
            );
    }

    let inspector = col()
        .key("recipe-panel")
        .w(insp_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(
            row()
                .w_full()
                .px(16.0)
                .pt(14.0)
                .pb(8.0)
                .center_y()
                .child(text("Inspector").font(rune::TextStyle::new(sz(16.0), 630.0)).color(k.c.text_base))
                .child(col().grow(1.0))
                .child(text("All controls").font(k.caption()).color(k.c.text_muted)),
        )
        .child(col().w_full().grow(1.0).min_h(0.0).px(14.0).pb(16.0).scroll(ScrollSpec::default()).child(sections));

    let stage = col()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .child(canvas_stage(s, k, dark, stage_w, true))
        .child(pages_panel(s, k, None, stage_w, body_h));

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(top)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(row().w_full().grow(1.0).min_h(0.0).child(stage).child(grip(k, "recipe-grip", "Resize inspector", false, insp_w)).child(inspector))
        .child(status_bar(s, k, layer, width))
}

// =============================================================================================
// Prototype 3: Dual Workbench (Input Left, Canvas Center, Edit + Export Right)
// Always-visible left Capture + Pages dock; top canvas tool strip; right 5-tab Edit + sticky Export.
// =============================================================================================

fn dual_workbench(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let left_w = sz(264.0).min((width * 0.25).max(210.0));
    let right_w = recipe_w.min((width - left_w - 300.0).max(260.0));
    let stage_w = (width - left_w - right_w - 10.0).max(260.0);
    let body_h = height - sz(44.0 + 35.0) - 2.0;

    let top = row()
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
                .child(text("Workbench").font(k.caption()).color(k.c.text_muted)),
        )
        .child(col().grow(1.0).center().child(tool_strip(s, k)))
        .child(settings_menu(s, k, layer));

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
                .build(k),
        );

    let mut left_dock = col().key("left-dock").w(left_w).h_full().min_h(0.0).fill(k.c.bg_base).child(capture_header);
    if s.capture_open {
        let cap_h = (body_h * 0.56).min(380.0).max(200.0);
        left_dock = left_dock
            .child(
                col()
                    .w_full()
                    .h(cap_h)
                    .px(12.0)
                    .pb(8.0)
                    .scroll(ScrollSpec::default())
                    .child(col().w_full().gap(10.0).child(scanner_picker(s, k, layer)).child(scan_body(s, k, layer))),
            )
            .child(col().w_full().px(12.0).pb(10.0).child(scan_actions(s, k)))
            .child(col().w_full().h(1.0).fill(k.c.border_muted));
    }
    left_dock = left_dock.child(col().w_full().grow(1.0).min_h(0.0).child(pages_panel(s, k, Some(left_w), stage_w, body_h * 0.44)));

    // Right dock: 5 edit tabs (Identify, Crop, Clean, Color, Layout) + sticky bottom Export.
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
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            col()
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(6.0)
                .child(hint(k, page_badge(s)))
                .child(export_button(s, k).w_full()),
        );

    let center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w, false));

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
                .child(left_dock)
                .child(col().w(1.0).h_full().fill(k.c.border_muted))
                .child(center)
                .child(grip(k, "recipe-grip", "Resize inspector", false, right_w))
                .child(right_dock),
        )
        .child(status_bar(s, k, layer, width))
}

// =============================================================================================
// Prototype 4: Floating Canvas (Edge-to-Edge Zen Stage + Floating Pills & Collapsible Card)
// Document fills 100% of the viewport; top pill, collapsible floating inspector, bottom dock.
// =============================================================================================

fn floating_canvas(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let grey = canvas_grey(dark);
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let cur = ws::index(s.panel_tab);

    let mut tabs = row().gap(2.0).center_y();
    let short_names = ["Scan", "Identify", "Crop", "Clean", "Color", "Layout"];
    for (idx, name) in short_names.iter().enumerate() {
        let on = cur == idx;
        tabs = tabs.child(
            row()
                .key(ws::get(idx).key)
                .h(sz(28.0))
                .px(10.0)
                .center()
                .radius(14.0)
                .fill(if on { accent } else { rune::Color::TRANSPARENT })
                .hover_fill(if on { accent } else { k.c.surface_raised })
                .focusable(true)
                .role("tab")
                .checked(on)
                .label(ws::get(idx).name)
                .on_press(move |s: &mut State| {
                    select_workspace(s, idx);
                    s.inspector_open = true;
                })
                .child(text(*name).font(k.ty.text_small_medium).color(if on { rune::Color::WHITE } else { k.c.text_muted })),
        );
    }

    let top_island = row()
        .pin(None, Some(12.0), None, None)
        .w_full()
        .justify_center()
        .child(
            row()
                .gap(8.0)
                .px(10.0)
                .py(5.0)
                .center_y()
                .radius(20.0)
                .fill(k.c.bg_base.alpha(0.95))
                .border(1.0, k.c.border_base)
                .child(el().pixels(&logo()).w(sz(24.0)).h(sz(24.0)))
                .child(tabs)
                .child(col().w(1.0).h(sz(18.0)).fill(k.c.border_muted))
                .child(export_button(s, k))
                .child(
                    Button::new(if s.inspector_open { "Hide panel" } else { "Show panel" })
                        .control_size(rune_kit::ControlSize::Small)
                        .variant(ButtonVariant::Ghost)
                        .on_press(|s: &mut State| s.inspector_open = !s.inspector_open)
                        .build(k),
                )
                .child(settings_menu(s, k, layer)),
        );

    let page_nav = if s.pages.is_empty() {
        text("No pages").font(k.caption()).color(k.c.text_muted).px(6.0)
    } else {
        let idx = doc::selected_index(s).map_or(0, |i| i + 1);
        row()
            .gap(4.0)
            .center_y()
            .child(IconButton::new(&icons::LEFT).label("Previous page").on_press(|s: &mut State| step_page(s, -1)).build(k).disabled(idx <= 1))
            .child(text(format!("{idx} / {}", s.pages.len())).font(k.ty.text_small_medium).color(k.c.text_base).px(4.0))
            .child(IconButton::new(&icons::RIGHT).label("Next page").on_press(|s: &mut State| step_page(s, 1)).build(k).disabled(idx >= s.pages.len()))
            .child(IconButton::new(&icons::ROTATE_LEFT).label("Turn left").on_press(|s: &mut State| doc::rotate(s, -1)).build(k))
            .child(IconButton::new(&icons::ROTATE_RIGHT).label("Turn right").on_press(|s: &mut State| doc::rotate(s, 1)).build(k))
    };

    let bottom_island = row()
        .pin(None, None, None, Some(14.0))
        .w_full()
        .justify_center()
        .child(
            row()
                .gap(10.0)
                .px(12.0)
                .py(5.0)
                .center_y()
                .radius(16.0)
                .fill(k.c.bg_base.alpha(0.95))
                .border(1.0, k.c.border_base)
                .child(page_nav)
                .child(col().w(1.0).h(sz(18.0)).fill(k.c.border_muted))
                .child(tool_strip(s, k))
                .child(col().w(1.0).h(sz(18.0)).fill(k.c.border_muted))
                .child(zoom_controls(s, k))
                .child(col().w(1.0).h(sz(18.0)).fill(k.c.border_muted))
                .child(appearance(s, k, layer)),
        );

    let stage_pad_right = if s.inspector_open { recipe_w + 20.0 } else { 0.0 };
    let mut root_box = col()
        .w_full()
        .h_full()
        .fill(grey)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .pt(56.0)
                .pb(56.0)
                .pr(stage_pad_right)
                .child(canvas_stage(s, k, dark, (width - stage_pad_right).max(280.0), false)),
        )
        .child(top_island)
        .child(bottom_island);

    if s.inspector_open {
        let card_w = recipe_w.min((width * 0.36).max(270.0));
        let card_h = (height - 136.0).max(260.0);
        let card = col()
            .pin(None, Some(68.0), Some(14.0), None)
            .w(card_w)
            .h(card_h)
            .radius(14.0)
            .fill(k.c.bg_base.alpha(0.97))
            .border(1.0, k.c.border_base)
            .clip_x()
            .clip_y()
            .child(recipe_panel(s, k, layer, card_w, short));
        root_box = root_box.child(card);
    }
    root_box
}

// =============================================================================================
// Prototype 5: Guided Workflow Stepper
// Numbered 1→2→3→4→5→6 pipeline bar + live Output Summary card + Back/Next step footer.
// =============================================================================================

fn workflow_stepper(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    width: f32,
    height: f32,
    dark: bool,
    recipe_w: f32,
    short: bool,
) -> El {
    let left_w = sz(150.0);
    let insp_w = recipe_w.min((width - left_w - 300.0).max(270.0));
    let stage_w = (width - left_w - insp_w - 8.0).max(260.0);
    let body_h = height - sz(56.0 + 35.0) - 2.0;
    let cur = ws::index(s.panel_tab);
    let accent = rune::color::hex(if dark { "#3b82f6" } else { "#2563eb" }).unwrap();
    let done_green = rune::color::hex("#16a34a").unwrap();

    let steps = ["Scan", "Identify", "Crop", "Clean", "Color", "Layout"];
    let mut stepper = row().gap(4.0).center_y();
    for (idx, name) in steps.iter().enumerate() {
        let on = cur == idx;
        let passed = idx < cur && !s.pages.is_empty();
        let badge_fill = if on {
            accent
        } else if passed {
            done_green
        } else {
            k.c.bg_deep
        };
        let badge_txt = if passed { "✓".to_owned() } else { format!("{}", idx + 1) };
        let step_btn = row()
            .key(ws::get(idx).key)
            .gap(6.0)
            .px(8.0)
            .py(5.0)
            .center_y()
            .radius(9.0)
            .fill(if on { accent.alpha(0.16) } else { rune::Color::TRANSPARENT })
            .border(1.0, if on { accent.alpha(0.75) } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { accent.alpha(0.20) } else { k.c.surface_raised })
            .focusable(true)
            .role("tab")
            .checked(on)
            .label(ws::get(idx).name)
            .on_press(move |s: &mut State| select_workspace(s, idx))
            .child(
                row()
                    .w(sz(20.0))
                    .h(sz(20.0))
                    .center()
                    .radius(10.0)
                    .fill(badge_fill)
                    .child(text(badge_txt).font(k.ty.text_xsmall_medium).color(if on || passed { rune::Color::WHITE } else { k.c.text_muted })),
            )
            .child(text(*name).font(k.ty.text_small_medium).color(if on { k.c.text_base } else { k.c.text_muted }));
        stepper = stepper.child(step_btn);
        if idx + 1 < steps.len() {
            stepper = stepper.child(text("→").font(k.caption()).color(k.c.border_strong).a11y_hidden());
        }
    }

    let header = row()
        .key("top-header")
        .w_full()
        .h(sz(56.0))
        .px(14.0)
        .gap(10.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(el().pixels(&logo()).w(sz(26.0)).h(sz(26.0)))
        .child(col().grow(1.0).center().child(stepper))
        .child(export_button(s, k))
        .child(settings_menu(s, k, layer));

    // Live Output Summary Card pinned at top of the right panel.
    let summary_card = col()
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(9.0)
        .fill(k.c.bg_deep)
        .border(1.0, k.c.border_muted)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("Live output").font(k.ty.text_xsmall_medium).color(k.c.text_muted))
                .child(col().grow(1.0))
                .child(text(format!("Step {} of 6", cur + 1)).font(k.ty.text_xsmall_medium).color(accent)),
        )
        .child(text(page_badge(s)).font(k.ty.text_small_medium).color(k.c.text_base).wrap().w_full());

    let prev_btn = Button::new("← Back")
        .variant(ButtonVariant::Ghost)
        .disabled(cur == 0)
        .on_press(move |s: &mut State| {
            if cur > 0 {
                select_workspace(s, cur - 1);
            }
        })
        .build(k);
    let next_btn = if cur < ws::LAYOUT {
        let next_name = steps[cur + 1];
        Button::new(format!("Next: {next_name} →"))
            .variant(ButtonVariant::Submit)
            .on_press(move |s: &mut State| select_workspace(s, cur + 1))
            .build(k)
    } else {
        export_button(s, k)
    };
    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .child(prev_btn)
        .child(col().grow(1.0))
        .child(next_btn);

    let w_info = ws::get(cur);
    let mut right_panel = col()
        .key("recipe-panel")
        .w(insp_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(
            col()
                .w_full()
                .px(16.0)
                .pt(14.0)
                .gap(10.0)
                .child(summary_card)
                .child(text(w_info.name).font(rune::TextStyle::new(sz(16.0), 630.0)).color(k.c.text_base)),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(16.0)
                .py(12.0)
                .scroll(ScrollSpec::default())
                .child(panel_body(s, k, layer, cur, insp_w, short)),
        );
    if cur == ws::SCAN {
        right_panel = right_panel.child(col().w_full().px(16.0).pb(8.0).child(scan_actions(s, k)));
    }
    right_panel = right_panel
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(footer);

    let center = col().grow(1.0).h_full().min_w(0.0).child(canvas_stage(s, k, dark, stage_w, true));

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(header)
        .child(col().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(pages_panel(s, k, Some(left_w), stage_w, body_h))
                .child(col().w(1.0).h_full().fill(k.c.border_muted))
                .child(center)
                .child(grip(k, "recipe-grip", "Resize step panel", false, insp_w))
                .child(right_panel),
        )
        .child(status_bar(s, k, layer, width))
}
