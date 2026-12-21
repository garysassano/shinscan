//! The ShinScan desktop shell: scanner bar on top, Pages on the left, canvas in the middle and the
//! inspector on the right. [`InspectorStyle`] picks how the inspector's sections are reached:
//! `Accordion` (List), `Tabs` or `Rail` (Icon bar).

use rune::{El, ScrollSpec, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, glyphs};

use crate::panels::{panel_body, pages_panel, recipe_panel};
use crate::ui::{
    canvas_stage, export_button, grip, label, logo, scan_body, scanner_picker,
    select_workspace, status_bar, sz, tool_strip,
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

/// Height of the top bar before text scaling. Every inspector style shares it, so switching
/// the tools panel in Settings never moves the canvas or the panels below.
pub(crate) const HEADER_H: f32 = 48.0;

/// Builds the desktop shell for `s.inspector_style`.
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
    let is_rail = s.inspector_style == InspectorStyle::Rail;
    let rail_w = if is_rail { sz(64.0) } else { 0.0 };
    let header_h = sz(HEADER_H);
    let body_h = height - header_h - sz(34.0) - 2.0;

    let left_w = sz(156.0);
    let min_insp = if s.inspector_style == InspectorStyle::Accordion { sz(330.0) } else { 260.0 };
    let insp_w = recipe_w.max(min_insp).min((width - left_w - rail_w - 280.0).max(260.0));
    let stage_w = (width - left_w - insp_w - rail_w - 10.0).max(260.0);

    // The rail floats its canvas tools over the bottom of the canvas instead of the top bar.
    let header = top_capture_bar(s, k, layer, width, !is_rail);
    let left_col = pages_panel(s, k, left_w, body_h);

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

    let right_col = match s.inspector_style {
        InspectorStyle::Accordion => unified_accordion_panel(s, k, layer, insp_w, short),
        InspectorStyle::Tabs => tabs_inspector_panel(s, k, layer, insp_w, short),
        InspectorStyle::Rail => col()
            .w(insp_w)
            .h_full()
            .min_h(0.0)
            .child(col().w_full().grow(1.0).min_h(0.0).child(recipe_panel(s, k, layer, insp_w, short))),
    };

    let mut content = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(left_col)
        .child(col().w(1.0).h_full().fill(k.c.border_muted))
        .child(center)
        .child(grip(k, "recipe-grip", "Resize inspector", insp_w))
        .child(right_col);

    if is_rail {
        content = content
            .child(col().w(1.0).h_full().fill(k.c.border_muted))
            .child(vertical_icon_rail(s, k, rail_w));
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

/// The single Primary CTA of the main window: native `ButtonVariant::Contrast` (solid white on
/// dark, solid black on light), switching to a clear Danger `Stop scan` button while scanning.
fn scan_primary_button(s: &State, k: &Kit) -> El {
    let connecting = matches!(s.busy, Busy::Discovering | Busy::Opening) && s.caps.is_none();
    let scanning = matches!(s.busy, Busy::Scanning { .. });
    let busy = !matches!(s.busy, Busy::Idle);
    let disabled = !scanning && (busy || s.caps.is_none());
    let btn = if scanning {
        let skin = rune_kit::ButtonSkin::for_variant(k, ButtonVariant::Danger)
            .fill(k.c.danger.bg)
            .ring(Some((1.0, k.c.danger.border)))
            .sheen(None);
        Button::new("Stop scan")
            .skin(skin)
            .icon(&glyphs::CLOSE)
            .shortcut("Esc")
            .help("Stop the current scan")
            .on_press(|s: &mut State| s.cancel.store(true, std::sync::atomic::Ordering::Relaxed))
            .build(k)
    } else if connecting {
        let loader = rune_kit::Loader::new().size(sz(14.0)).essential(true).build(k);
        Button::new("Connecting…")
            .variant(ButtonVariant::Loading)
            .leading(loader)
            .disabled(true)
            .build(k)
    } else {
        Button::new("Scan")
            .variant(ButtonVariant::Contrast)
            .icon(&icons::SCAN)
            .shortcut("Ctrl+Enter")
            .help("Scan a page (Ctrl+Enter)")
            .disabled(disabled)
            .on_press(|s: &mut State| start_scan(s, false))
            .build(k)
    };
    btn.key("primary-scan").h(sz(32.0)).radius(sz(8.0))
}

fn top_capture_bar(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, show_tools: bool) -> El {
    let picker_w = if width < sz(800.0) { sz(140.0) } else { sz(210.0) };
    let mut bar = row()
        .key("top-header")
        .w_full()
        .h(sz(HEADER_H))
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(logo(sz(24.0)))
        .child(col().w(picker_w).child(scanner_picker(s, k, layer)))
        .child(scan_primary_button(s, k));
    if show_tools {
        bar = bar.child(col().grow(1.0).center().child(tool_strip(s, k)));
    } else {
        bar = bar.child(col().grow(1.0));
    }
    bar.child(export_button(s, k, layer))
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
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).truncate().min_w(0.0))
        .child(col().grow(1.0).min_w(0.0))
        .child(text(summary).font(k.caption()).color(k.c.text_muted).truncate().min_w(0.0));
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
            shinscan_image::OutputColor::Gray | shinscan_image::OutputColor::BlackAndWhite => "Grayscale",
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
            .child(text("Scanner & capture").font(k.ty.ui_medium).color(k.c.text_base).truncate().min_w(0.0))
            .child(col().grow(1.0).min_w(0.0))
            .child(text("Next scan").font(k.caption()).color(k.c.text_muted).truncate().min_w(0.0));
        let mut cap_card = col().w_full().gap(10.0).child(cap_hdr);
        if s.capture_open {
            cap_card = cap_card.child(col().w_full().px(4.0).pb(6.0).child(scan_body(s, k, layer)));
        }
        sections = sections
            .child(col().w_full().h(1.0).fill(k.c.border_muted))
            .child(cap_card);
    }

    col()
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
        .child(col().w_full().grow(1.0).min_h(0.0).px(14.0).pb(14.0).scroll(ScrollSpec::default()).child(sections))
}

fn tabs_inspector_panel(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    right_w: f32,
    short: bool,
) -> El {
    let cur = ws::index(s.panel_tab);
    let tabs: [(usize, &str); 6] = [
        (ws::SCAN, "Cap"),
        (ws::IDENTIFY, "ID"),
        (ws::CROP, "Crop"),
        (ws::CLEAN, "Clean"),
        (ws::LIGHT, "Color"),
        (ws::LAYOUT, "Layout"),
    ];
    let mut tab_row = row().w_full().gap(2.0).padding(3.0).radius(9.0).fill(k.c.layer_01).border(1.0, k.c.border_muted);
    for (idx, short_name) in tabs {
        let on = cur == idx;
        let active_fill = if k.dark { k.c.layer_02 } else { k.c.bg_base };
        tab_row = tab_row.child(
            row()
                .key(ws::get(idx).key)
                .w(0.0)
                .grow(1.0)
                .h(sz(28.0))
                .center()
                .radius(6.0)
                .fill(if on { active_fill } else { rune::Color::TRANSPARENT })
                .border(1.0, if on { k.c.border_strong } else { rune::Color::TRANSPARENT })
                .hover_fill(if on { active_fill } else { k.c.hover })
                .focusable(true)
                .role("tab")
                .checked(on)
                .label(ws::get(idx).name)
                .on_press(move |s: &mut State| select_workspace(s, idx))
                .child(text(short_name).font(k.ty.text_xsmall_medium).color(if on { k.c.text_base } else { k.c.text_muted })),
        );
    }
    let w_info = ws::get(cur);
    col()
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
                .child(col().key(format!("ws-body-{}", w_info.key)).w_full().child(panel_body(s, k, layer, cur, right_w, short))),
        )
}

fn vertical_icon_rail(s: &State, k: &Kit, rail_w: f32) -> El {
    let items: [(usize, &'static str, &'static rune::Icon); 6] = [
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
    let active_fill = if k.dark { k.c.layer_02 } else { k.c.layer_01 };
    for (idx, name, ic) in items {
        let on = cur == idx;
        vrail = vrail.child(
            col()
                .key(ws::get(idx).key)
                .w_full()
                .py(9.0)
                .gap(4.0)
                .center()
                .radius(9.0)
                .fill(if on { active_fill } else { rune::Color::TRANSPARENT })
                .border(1.0, if on { k.c.border_strong } else { rune::Color::TRANSPARENT })
                .hover_fill(if on { active_fill } else { k.c.hover })
                .focusable(true)
                .role("tab")
                .checked(on)
                .label(name)
                .on_press(move |s: &mut State| select_workspace(s, idx))
                .child(rune::icon(ic, sz(16.0)).color(if on { k.c.text_base } else { k.c.text_muted }))
                .child(text(name).font(k.ty.text_xsmall_medium).color(if on { k.c.text_base } else { k.c.text_muted })),
        );
    }
    vrail
}
