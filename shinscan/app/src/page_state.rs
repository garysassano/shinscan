//! Single source of truth for per-page edits, selection, active canvas tool,
//! and overlays. Every edit mutates the owning page synchronously — there is no
//! shadow `SettingsPanel`, no `State::tone` mirror, and no deferred commit step.

use crate::{Sampler, State, brush, crop, doc, hidden, identify, redact, tone_for, workspace};
use shinscan_devices::Source;
use shinscan_image::{Curve, Filters, ItemProfile, Levels, PageOptions, PdfSheet, SheetAlign, SheetMode, SheetOrientation, Strength};

/// Smallest allowed gap between black and white points (shared by markers and sliders).
pub(crate) const LEVELS_GAP: f32 = 0.02;

/// Canvas A/B comparison mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CompareMode {
    #[default]
    Off,
    /// Single-canvas A/B blink showing the untouched Original.
    Flip,
    /// Single-canvas A/B blink showing the Edited result while keeping the compare pill open.
    Edited,
    Split,
    SideBySide,
}

/// Geometry for live `SheetMode::Embed` preview (in pixels at the page's DPI, plus mm).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EmbedSheetPx {
    pub(crate) sheet_px: (f32, f32),
    pub(crate) item_px: (f32, f32),
    pub(crate) offset_px: (f32, f32),
    pub(crate) sheet_mm: (f32, f32),
    pub(crate) item_mm: (f32, f32),
}

/// Returns live sheet geometry when a page uses `SheetMode::Embed` with a chosen output sheet
/// and the cropped item fits on that sheet.
pub(crate) fn embed_sheet_px(page: &doc::Page) -> Option<EmbedSheetPx> {
    let o = page.opts?;
    if o.sheet_mode != SheetMode::Embed {
        return None;
    }
    let paper = o.paper?;
    let (iw, ih) = page.output_pixels()?;
    let (dx, dy) = page.rendered_dpi();
    let (ppm_x, ppm_y) = (dx.max(1.0) / 25.4, dy.max(1.0) / 25.4);
    let item_mm = (iw as f32 / ppm_x, ih as f32 / ppm_y);
    let sheet_mm = shinscan_image::resolve_sheet_mm(paper, o.sheet_orientation, item_mm);
    if item_mm.0 > sheet_mm.0 + 0.5 || item_mm.1 > sheet_mm.1 + 0.5 {
        return None;
    }
    let offset_mm = shinscan_image::sheet_offset_mm(sheet_mm, item_mm, o.sheet_align);
    Some(EmbedSheetPx {
        sheet_px: ((sheet_mm.0 * ppm_x).round(), (sheet_mm.1 * ppm_y).round()),
        item_px: (iw as f32, ih as f32),
        offset_px: ((offset_mm.0 * ppm_x).round(), (offset_mm.1 * ppm_y).round()),
        sheet_mm,
        item_mm,
    })
}

/// Returns the PDF `/MediaBox` + placement transform for a page in `SheetMode::Embed`.
pub(crate) fn pdf_sheet_for(page: &doc::Page) -> Option<PdfSheet> {
    let sh = embed_sheet_px(page)?;
    let offset_mm = shinscan_image::sheet_offset_mm(sh.sheet_mm, sh.item_mm, page.effective_opts().sheet_align);
    Some(PdfSheet { size_mm: sh.sheet_mm, offset_mm })
}

/// Which page is currently shown, addressed by stable page ID rather than vector index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Selection {
    #[default]
    None,
    Preview,
    Page(u64),
}

/// Active canvas interaction mode. Exactly one mode can be active at a time.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CanvasTool {
    Move,
    Crop(crop::CropEdit),
    Brush(brush::Brush),
    Redact(redact::Redact),
    Sample(Sampler),
}

impl Default for CanvasTool {
    fn default() -> Self {
        Self::Move
    }
}

/// Returns the exact oriented sheet size in mm when a page was successfully blended onto a sheet
/// without a manual crop (so 600 → 300 dpi A4 rounds directly to 2480 × 3508).
pub(crate) fn blended_sheet_mm_for(page: &doc::Page) -> Option<(f32, f32)> {
    if page.crop.is_some() {
        return None;
    }
    let o = page.opts?;
    if o.sheet_mode != SheetMode::Blend {
        return None;
    }
    let (paper, placed) = page.placement?;
    if !matches!(placed, shinscan_image::Placement::Placed { .. } | shinscan_image::Placement::Framed { .. }) {
        return None;
    }
    let (rw, rh) = page.rendered.as_ref().map(|r| r.size()).or(page.rendered_size)?;
    let (short, long) = (paper.0.min(paper.1), paper.0.max(paper.1));
    let (dx, dy) = page.rendered_dpi();
    Some(if rw as f32 / dx > rh as f32 / dy { (long, short) } else { (short, long) })
}

/// Active modal dialog. At most one dialog can be open at a time.
pub(crate) enum ActiveModal {
    None,
    TypePicker(identify::Picker),
    SizeGallery { group: usize },
    CustomSize([rune::TextEdit; 2]),
    SavePreset(rune::TextEdit),
    ExportDialog,
    ExportHidden(hidden::Check),
    Settings(SettingsPage),
    /// Earlier scans, to open again.
    Earlier,
}

/// A page of the Settings dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    Appearance,
    Saving,
    Originals,
    NewPages,
    Shortcuts,
    About,
}

impl Default for ActiveModal {
    fn default() -> Self {
        Self::None
    }
}

/// Active lightweight popover or dropdown menu. At most one can be open at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OpenMenu {
    #[default]
    None,
    /// The scanner button's settings, and the lists that open from inside it.
    Scan,
    Device,
    Purpose,
}

/// Typed identifier for every page-level setting that can override a document-type default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize)]
pub(crate) enum PageField {
    #[serde(rename = "page.paper")]
    Paper,
    #[serde(rename = "page.sheet_mode")]
    SheetMode,
    #[serde(rename = "page.upright")]
    Upright,
    #[serde(rename = "page.crop")]
    Crop,
    #[serde(rename = "page.straighten")]
    Straighten,
    #[serde(rename = "page.center")]
    Center,
    #[serde(rename = "page.clean")]
    Clean,
    #[serde(rename = "page.stains")]
    Stains,
    #[serde(rename = "page.specks")]
    Despeckle,
    #[serde(rename = "page.strength")]
    Strength,
    #[serde(rename = "page.color")]
    ColorMode,
    #[serde(rename = "page.descreen")]
    Descreen,
    #[serde(rename = "page.grain")]
    Grain,
    #[serde(rename = "page.sharpen")]
    Sharpen,
}

impl PageField {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Paper => "page.paper",
            Self::SheetMode => "page.sheet_mode",
            Self::Upright => "page.upright",
            Self::Crop => "page.crop",
            Self::Straighten => "page.straighten",
            Self::Center => "page.center",
            Self::Clean => "page.clean",
            Self::Stains => "page.stains",
            Self::Despeckle => "page.specks",
            Self::Strength => "page.strength",
            Self::ColorMode => "page.color",
            Self::Descreen => "page.descreen",
            Self::Grain => "page.grain",
            Self::Sharpen => "page.sharpen",
        }
    }
}

impl serde::Serialize for PageField {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.key())
    }
}

/// Synchronous edits to a page's non-destructive processing recipe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PageEdit {
    SetPaper(Option<(f32, f32)>),
    /// Back to what the page's type sets, for one section of the right panel.
    ResetSection(usize),
    /// This page's settings of one section, on every page.
    CopySection(usize),
    SetSheetMode(SheetMode),
    SetSheetOrientation(SheetOrientation),
    SetSheetAlign(SheetAlign),
    ToggleUpright,
    ToggleCrop,
    ToggleStraighten,
    ToggleCenter,
    ToggleClean,
    ToggleStains,
    ToggleDespeckle,
    SetStrength(Strength),
    SetColor(shinscan_image::OutputColor),
    ToggleDescreen,
    SetGrain(u8),
    SetSharpen(u8),
    ApplyKind(identify::Kind),
    RestoreTypeDefaults,
}

/// Synchronous edits to a page's live GPU tone parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ToneEdit {
    Exposure(f32),
    Black(f32),
    White(f32),
    Gamma(f32),
    Dmax(f32),
    ToggleInvert,
    ResetLevels,
    ResetAll,
    CopyToAll,
    SetCurve { channel: usize, curve: Curve },
    ResetCurve { channel: usize },
}

/// Baseline page options when a page has no active processing steps yet (all switches off).
pub(crate) fn blank_options(source: Source, profile: ItemProfile) -> PageOptions {
    PageOptions {
        profile,
        color: shinscan_image::OutputColor::Color,
        straighten: false,
        upright: false,
        crop: false,
        stains: false,
        despeckle: false,
        clean: false,
        strength: Strength::Normal,
        center: false,
        fed: matches!(source, Source::Adf | Source::AdfDuplex),
        paper: None,
        sheet_mode: SheetMode::Embed,
        sheet_orientation: SheetOrientation::Auto,
        sheet_align: SheetAlign::Center,
        filters: Filters {
            descreen: false,
            grain: 0,
            sharpen: 0,
            negative: source == Source::Film,
        },
    }
}

fn copy_field(field: PageField, from: &PageOptions, to: &mut PageOptions) {
    match field {
        PageField::Paper => to.paper = from.paper,
        PageField::SheetMode => to.sheet_mode = from.sheet_mode,
        PageField::Upright => to.upright = from.upright,
        PageField::Crop => to.crop = from.crop,
        PageField::Straighten => to.straighten = from.straighten,
        PageField::Center => to.center = from.center,
        PageField::Clean => to.clean = from.clean,
        PageField::Stains => to.stains = from.stains,
        PageField::Despeckle => to.despeckle = from.despeckle,
        PageField::Strength => to.strength = from.strength,
        PageField::ColorMode => to.color = from.color,
        PageField::Grain => to.filters.grain = from.filters.grain,
        PageField::Sharpen => to.filters.sharpen = from.filters.sharpen,
        PageField::Descreen => to.filters.descreen = from.filters.descreen,
    }
}

pub(crate) fn preserve_manual(p: &doc::Page, next: &mut PageOptions) {
    let old = p.effective_opts();
    for &field in &p.manual {
        copy_field(field, &old, next);
    }
}

/// The page settings each section of the right panel owns. Light and color is the page's tone.
fn section_fields(section: usize) -> &'static [PageField] {
    use PageField::*;
    match section {
        workspace::CROP => &[Upright, Crop, Straighten, Center],
        workspace::CLEAN => &[Clean, Stains, Despeckle, Strength, ColorMode, Descreen, Grain, Sharpen],
        workspace::LAYOUT => &[Paper, SheetMode],
        _ => &[],
    }
}

/// Whether the user changed something in this section on this page.
pub(crate) fn section_changed(p: &doc::Page, section: usize) -> bool {
    let o = p.effective_opts();
    section_fields(section).iter().any(|f| p.manual.contains(f))
        || match section {
            workspace::CROP => p.crop.is_some(),
            workspace::LIGHT => p.tone != tone_for(Some(p.req.source)),
            workspace::LAYOUT => o.sheet_orientation != SheetOrientation::Auto || o.sheet_align != SheetAlign::Center,
            _ => false,
        }
}

pub(crate) fn reset_section(s: &mut State, section: usize) {
    if section == workspace::LIGHT {
        edit_tone(s, ToneEdit::ResetAll);
    } else {
        edit_page(s, PageEdit::ResetSection(section));
    }
}

pub(crate) fn use_on_all_pages(s: &mut State, section: usize) {
    if section == workspace::LIGHT {
        edit_tone(s, ToneEdit::CopyToAll);
    } else {
        edit_page(s, PageEdit::CopySection(section));
    }
}

/// Gives every other page this page's settings of one section. A crop drawn by hand stays on
/// its own page, and each page keeps its way of filling the sheet unless it was chosen here.
fn copy_section(s: &mut State, section: usize) -> bool {
    let Some((id, film, from, manual)) = doc::shown(s).map(|p| (p.id, p.film(), p.effective_opts(), p.manual.clone())) else {
        return false;
    };
    let mut changed = Vec::new();
    for p in s.pages.iter_mut().filter(|p| p.id != id && p.film() == film) {
        let mut o = p.effective_opts();
        for &f in section_fields(section) {
            if f != PageField::SheetMode || manual.contains(&f) {
                copy_field(f, &from, &mut o);
                p.manual.insert(f);
            }
        }
        if section == workspace::LAYOUT {
            o.sheet_orientation = from.sheet_orientation;
            o.sheet_align = from.sheet_align;
        }
        let next = normalize_opts(o, p.kind, film);
        if p.opts != next {
            p.opts = next;
            changed.push(p.id);
        }
    }
    for id in &changed {
        doc::render(s, *id);
    }
    s.status = format!("{} is now the same on all {} pages.", workspace::get(section).name, s.pages.len());
    !changed.is_empty()
}

fn normalize_opts(o: PageOptions, kind: identify::Kind, film: bool) -> Option<PageOptions> {
    if film {
        return o.filters.any().then(|| PageOptions { filters: o.filters, ..blank_options(Source::Film, ItemProfile::Automatic) });
    }
    let active = o.fixes() || o.filters.any() || o.strength != Strength::Normal || kind != identify::Kind::Raw;
    active.then_some(o)
}

/// Cleanly leaves the current canvas tool (committing any open crop, saving brush size)
/// and switches to `next`.
pub(crate) fn set_tool(s: &mut State, next: CanvasTool) {
    let prev = std::mem::replace(&mut s.tool, CanvasTool::Move);
    match prev {
        CanvasTool::Crop(e) => {
            s.tool = CanvasTool::Crop(e);
            crop::finish(s, true);
        }
        CanvasTool::Brush(b) => {
            s.brush_size = b.size;
        }
        CanvasTool::Move | CanvasTool::Redact(_) | CanvasTool::Sample(_) => {}
    }
    if !matches!(next, CanvasTool::Move) && s.compare != CompareMode::Off {
        s.compare = CompareMode::Off;
        doc::refresh_image(s, false);
    }
    s.tool = next;
}

/// Switches Compare mode cleanly (closing any active canvas editing tool).
pub(crate) fn set_compare(s: &mut State, mode: CompareMode) {
    if matches!(mode, CompareMode::Split | CompareMode::SideBySide) {
        s.last_compare = mode;
    }
    if mode != CompareMode::Off {
        set_tool(s, CanvasTool::Move);
    }
    if s.compare != mode {
        s.compare = mode;
        doc::refresh_image(s, true);
    }
}

/// Toggles Compare mode on/off (restoring the last used mode, default Split).
pub(crate) fn toggle_compare(s: &mut State) {
    let next = if s.compare == CompareMode::Off { s.last_compare } else { CompareMode::Off };
    set_compare(s, next);
}

/// Toggles an eyedropper sampler through the single `CanvasTool` state machine.
pub(crate) fn toggle_sampler(s: &mut State, which: Sampler) {
    if matches!(s.tool, CanvasTool::Sample(w) if w == which) {
        set_tool(s, CanvasTool::Move);
    } else {
        set_tool(s, CanvasTool::Sample(which));
    }
}

/// Opens a modal, closing any open dropdown menu first.
pub(crate) fn open_modal(s: &mut State, modal: ActiveModal) {
    s.menu = OpenMenu::None;
    s.modal = modal;
}

/// Closes page-scoped transient UI when changing selection.
pub(crate) fn close_page_overlays(s: &mut State) {
    s.multi_items = None;
    if matches!(
        s.modal,
        ActiveModal::TypePicker(_) | ActiveModal::SizeGallery { .. } | ActiveModal::CustomSize(_)
    ) {
        s.modal = ActiveModal::None;
    }
}

/// Applies a page recipe edit synchronously to the currently shown page and triggers
/// a background re-render if its processing options changed.
pub(crate) fn edit_page(s: &mut State, edit: PageEdit) -> bool {
    if let PageEdit::CopySection(section) = edit {
        return copy_section(s, section);
    }
    let shown_id = doc::shown(s).map(|p| p.id);
    let binder_paper = shown_id.and_then(|id| doc::binder_paper(s, id));
    let Some(page) = doc::shown_mut(s) else {
        return false;
    };
    let id = page.id;
    let film = page.film();
    let changed = match edit {
        PageEdit::ApplyKind(kind) => {
            let next = kind.recipe_in(page, binder_paper);
            let diff = page.kind != kind || page.opts != next;
            page.kind = kind;
            page.auto_detected = false;
            page.opts = next;
            diff
        }
        PageEdit::ResetSection(section) => {
            let fields = section_fields(section);
            page.manual.retain(|f| !fields.contains(f));
            let (before, old) = (page.opts, page.effective_opts());
            if section == workspace::LAYOUT {
                // The type keeps a chosen sheet, so take it away before asking for its own.
                page.opts = Some(PageOptions {
                    paper: None,
                    sheet_mode: SheetMode::Embed,
                    sheet_orientation: SheetOrientation::Auto,
                    sheet_align: SheetAlign::Center,
                    ..old
                });
            }
            let defaults = page.kind.recipe_in(page, binder_paper).unwrap_or_else(|| blank_options(page.req.source, old.profile));
            let mut next = old;
            for &f in fields {
                copy_field(f, &defaults, &mut next);
            }
            if section == workspace::LAYOUT {
                next.sheet_orientation = SheetOrientation::Auto;
                next.sheet_align = SheetAlign::Center;
            }
            let hand_crop = section == workspace::CROP && page.crop.take().is_some();
            if hand_crop {
                page.thumb = None;
            }
            page.opts = normalize_opts(next, page.kind, film);
            page.opts != before || hand_crop
        }
        PageEdit::RestoreTypeDefaults => {
            page.manual.retain(|&f| f == PageField::Paper);
            let kind = page.kind;
            let next = kind.recipe_in(page, None);
            let diff = page.opts != next;
            page.opts = next;
            diff
        }
        other => {
            let mut o = page.effective_opts();
            let manual = match other {
                PageEdit::SetPaper(sheet) => {
                    o.paper = sheet;
                    Some(PageField::Paper)
                }
                PageEdit::SetSheetMode(mode) => {
                    o.sheet_mode = mode;
                    Some(PageField::SheetMode)
                }
                PageEdit::SetSheetOrientation(orient) => {
                    o.sheet_orientation = orient;
                    None
                }
                PageEdit::SetSheetAlign(align) => {
                    o.sheet_align = align;
                    None
                }
                PageEdit::ToggleUpright => {
                    o.upright = !o.upright;
                    Some(PageField::Upright)
                }
                PageEdit::ToggleCrop => {
                    o.crop = !o.crop;
                    Some(PageField::Crop)
                }
                PageEdit::ToggleStraighten => {
                    o.straighten = !o.straighten;
                    Some(PageField::Straighten)
                }
                PageEdit::ToggleCenter => {
                    o.center = !o.center;
                    Some(PageField::Center)
                }
                PageEdit::ToggleClean => {
                    o.clean = !o.clean;
                    Some(PageField::Clean)
                }
                PageEdit::ToggleStains => {
                    o.stains = !o.stains;
                    Some(PageField::Stains)
                }
                PageEdit::ToggleDespeckle => {
                    o.despeckle = !o.despeckle;
                    Some(PageField::Despeckle)
                }
                PageEdit::SetStrength(st) => {
                    o.strength = st;
                    Some(PageField::Strength)
                }
                PageEdit::SetColor(color) => {
                    o.color = color;
                    Some(PageField::ColorMode)
                }
                PageEdit::ToggleDescreen => {
                    o.filters.descreen = !o.filters.descreen;
                    Some(PageField::Descreen)
                }
                PageEdit::SetGrain(v) => {
                    o.filters.grain = v.min(3);
                    Some(PageField::Grain)
                }
                PageEdit::SetSharpen(v) => {
                    o.filters.sharpen = v.min(3);
                    Some(PageField::Sharpen)
                }
                PageEdit::ApplyKind(_) | PageEdit::RestoreTypeDefaults | PageEdit::ResetSection(_) | PageEdit::CopySection(_) => unreachable!(),
            };
            if let Some(field) = manual {
                page.manual.insert(field);
            }
            let next = normalize_opts(o, page.kind, film);
            let diff = page.opts != next;
            page.opts = next;
            diff
        }
    };
    if s.compare == CompareMode::Flip {
        s.compare = CompareMode::Off;
        doc::refresh_image(s, false);
    }
    if changed {
        doc::render(s, id);
    }
    changed
}

/// Applies a live GPU tone edit synchronously to the currently shown page.
/// Enforces consistent clamping (`black <= white - LEVELS_GAP`) across both markers and sliders.
pub(crate) fn edit_tone(s: &mut State, edit: ToneEdit) -> bool {
    if let ToneEdit::CopyToAll = edit {
        let Some(t) = doc::shown(s).map(|p| p.tone) else {
            return false;
        };
        for p in &mut s.pages {
            p.tone = t;
        }
        s.status = "Color and tone copied to every page.".into();
        return true;
    }
    let Some(page) = doc::shown_mut(s) else {
        return false;
    };
    let prev = page.tone;
    let source = page.req.source;
    let t = &mut page.tone;
    match edit {
        ToneEdit::Exposure(v) => t.exposure = v.clamp(-2.0, 2.0),
        ToneEdit::Black(v) => t.black = v.clamp(0.0, 0.5_f32.min(t.white - LEVELS_GAP)),
        ToneEdit::White(v) => t.white = v.clamp(0.5_f32.max(t.black + LEVELS_GAP), 1.0),
        ToneEdit::Gamma(v) => t.gamma = v.clamp(0.3, 3.0),
        ToneEdit::Dmax(v) => t.dmax = v.clamp(1.0, 8.0),
        ToneEdit::ToggleInvert => t.invert = !t.invert,
        ToneEdit::ResetLevels => t.levels = Levels::default(),
        ToneEdit::ResetAll => *t = tone_for(Some(source)),
        ToneEdit::SetCurve { channel, curve } => {
            if channel == 0 {
                t.curve = curve;
            } else if let Some(slot) = t.channel_curves.get_mut(channel - 1) {
                *slot = curve;
            }
        }
        ToneEdit::ResetCurve { channel } => {
            if channel == 0 {
                t.curve = Curve::default();
            } else if let Some(slot) = t.channel_curves.get_mut(channel - 1) {
                *slot = Curve::default();
            }
        }
        ToneEdit::CopyToAll => unreachable!(),
    }
    let changed = page.tone != prev;
    if changed && s.compare == CompareMode::Flip {
        s.compare = CompareMode::Off;
        doc::refresh_image(s, false);
    }
    changed
}

/// Opt-in JSON Lines for scripted checks. No file names or image data.
#[cfg(feature = "dev-tools")]
pub(crate) fn record(s: &State) {
    use serde_json::json;
    use std::{
        fs::File,
        io::Write,
        sync::{Mutex, OnceLock},
    };
    static LOG: OnceLock<Option<Mutex<(File, Vec<u8>)>>> = OnceLock::new();
    let Some(log) = LOG.get_or_init(|| {
        let path = std::env::var_os("SHINSCAN_STATE_LOG")?;
        let file = File::create_new(path)
            .map_err(|e| eprintln!("State log: {e}"))
            .ok()?;
        Some(Mutex::new((file, vec![])))
    }) else {
        return;
    };
    let pages: Vec<_> = s
        .pages
        .iter()
        .chain(s.preview.iter())
        .map(|p| {
            json!({
                "id": p.id, "capture": p.capture_id, "input_px": p.original_size, "dpi": p.req.resolution,
                "output_px": p.output_pixels(),
                "source": p.req.source.label(), "revision": p.rev, "pending": p.pending,
                "edits": {
                    "type": p.kind, "manual": p.manual, "settings": p.opts, "tone": p.tone,
                    "region": p.region, "turns": p.turns, "crop": p.crop, "marks": p.marks,
                    "redactions": p.redactions
                }
            })
        })
        .collect();
    let selected = doc::shown(s).map(|p| p.id);
    let row = json!({
        "tab": crate::workspace::get(s.panel_tab).name, "before": s.compare != CompareMode::Off,
        "selected": selected, "owner": selected,
        "pages": pages
    });
    let mut data = serde_json::to_vec(&row).unwrap();
    data.push(b'\n');
    if let Ok(mut log) = log.lock() {
        let (file, last) = &mut *log;
        if *last != data && file.write_all(&data).is_ok() {
            *last = data;
        }
    }
}

#[cfg(test)]
mod state_machine_tests {
    use super::*;
    use crate::identify::Kind;
    use shinscan_devices::{ColorMode, ScanRequest};
    use shinscan_image::Image16;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn range(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
        fn f32(&mut self, lo: f32, hi: f32) -> f32 {
            let u = (self.next() >> 40) as f32 / ((1u64 << 24) as f32);
            lo + u * (hi - lo)
        }
    }

    fn make_page(s: &mut State, seed: u16) -> doc::Page {
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 150,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let img = Image16 { width: 4, height: 4, data: vec![seed; 4 * 4 * 4], srgb: true };
        doc::new_page(s, img, req, format!("p{seed}.png"))
    }

    type Snapshot = (Kind, Option<PageOptions>, std::collections::BTreeSet<PageField>, shinscan_image::Tone, u8, Option<[f32; 4]>);

    fn snap_all(s: &State) -> BTreeMap<u64, Snapshot> {
        s.pages
            .iter()
            .chain(s.preview.iter())
            .map(|p| (p.id, (p.kind, p.opts, p.manual.clone(), p.tone, p.turns, p.crop)))
            .collect()
    }

    fn assert_invariants(s: &State, originals: &BTreeMap<u64, Arc<crate::capture::ResidentCapture>>) {
        // Selection is never dangling.
        match s.selection {
            Selection::None => assert!(doc::shown(s).is_none()),
            Selection::Preview => assert!(s.preview.is_some()),
            Selection::Page(id) => assert!(s.pages.iter().any(|p| p.id == id), "dangling page selection {id}"),
        }
        // Every page has unique ID, immutable original, and valid tone bounds.
        let mut seen = std::collections::BTreeSet::new();
        for p in s.pages.iter().chain(s.preview.iter()) {
            assert!(seen.insert(p.id), "duplicate page id {}", p.id);
            if let Some(orig) = originals.get(&p.capture_id) {
                let res = s.captures.get(p.capture_id).and_then(|c| c.resident.as_ref()).expect("capture resident");
                assert!(Arc::ptr_eq(res, orig), "capture {} original mutated", p.capture_id);
            }
            let t = p.tone;
            assert!((0.0..=0.5).contains(&t.black), "black out of range: {}", t.black);
            assert!((0.5..=1.0).contains(&t.white), "white out of range: {}", t.white);
            assert!(t.black <= t.white - LEVELS_GAP + 1e-6, "black {} crossed white {}", t.black, t.white);
            assert!((-2.0..=2.0).contains(&t.exposure));
            assert!((0.3..=3.0).contains(&t.gamma));
            assert!((1.0..=8.0).contains(&t.dmax));
        }
    }

    #[test]
    fn a_section_resets_and_copies_only_its_own_settings() {
        let mut s = crate::initial_state();
        for n in 1..=2 {
            let p = make_page(&mut s, n * 257);
            s.pages.push(p);
            doc::select(&mut s, usize::from(n) - 1);
            edit_page(&mut s, PageEdit::ApplyKind(Kind::Document));
        }
        doc::select(&mut s, 0);
        let fresh = s.pages[0].effective_opts();
        edit_page(&mut s, PageEdit::ToggleClean);
        edit_page(&mut s, PageEdit::ToggleStraighten);
        edit_page(&mut s, PageEdit::SetPaper(Some((148.0, 210.0))));
        edit_page(&mut s, PageEdit::SetSheetAlign(SheetAlign::TopLeft));
        for section in [workspace::CROP, workspace::CLEAN, workspace::LAYOUT] {
            assert!(section_changed(&s.pages[0], section) && !section_changed(&s.pages[1], section));
        }
        assert!(!section_changed(&s.pages[0], workspace::LIGHT));

        // Copying the clean-up leaves the other page's crop and sheet alone.
        use_on_all_pages(&mut s, workspace::CLEAN);
        let other = s.pages[1].effective_opts();
        assert_eq!((other.clean, other.straighten, other.paper), (!fresh.clean, fresh.straighten, fresh.paper));

        // Resetting the clean-up leaves this page's crop and sheet alone.
        reset_section(&mut s, workspace::CLEAN);
        let o = s.pages[0].effective_opts();
        assert_eq!((o.clean, o.straighten, o.paper), (fresh.clean, !fresh.straighten, Some((148.0, 210.0))));
        assert!(!section_changed(&s.pages[0], workspace::CLEAN) && section_changed(&s.pages[0], workspace::CROP));

        s.pages[0].crop = Some([0.1, 0.1, 0.9, 0.9]);
        for section in [workspace::CROP, workspace::LAYOUT] {
            reset_section(&mut s, section);
            assert!(!section_changed(&s.pages[0], section));
        }
        assert_eq!(s.pages[0].effective_opts(), fresh);
        assert_eq!(s.pages[0].crop, None);

        edit_tone(&mut s, ToneEdit::Exposure(1.0));
        assert!(section_changed(&s.pages[0], workspace::LIGHT));
        reset_section(&mut s, workspace::LIGHT);
        assert!(!section_changed(&s.pages[0], workspace::LIGHT));
    }

    #[test]
    fn randomized_state_machine_preserves_all_page_invariants() {
        let kinds = [Kind::Raw, Kind::Document, Kind::Receipt, Kind::Photo, Kind::Text, Kind::Faded, Kind::Notes, Kind::Magazine];
        let papers = [None, Some((210.0, 297.0)), Some((148.0, 210.0)), Some((215.9, 279.4)), Some((123.4, 234.5))];
        let mut rng = Rng(0x5EED_CAFE_BABE_1234);

        let mut s = crate::initial_state();
        let mut originals: BTreeMap<u64, Arc<crate::capture::ResidentCapture>> = BTreeMap::new();

        for step in 0..2000 {
            let before = snap_all(&s);
            let shown_before = doc::shown(&s).map(|p| p.id);

            match rng.range(16) {
                // Add a new page (up to 6 pages).
                0 if s.pages.len() < 6 => {
                    let p = make_page(&mut s, (step as u16).wrapping_mul(257));
                    let res = s.captures.get(p.capture_id).unwrap().resident.clone().unwrap();
                    originals.insert(p.capture_id, res);
                    let id = p.id;
                    s.pages.push(p);
                    doc::select_id(&mut s, id);
                }
                // Add or replace preview.
                1 => {
                    let p = make_page(&mut s, (step as u16).wrapping_mul(131));
                    let res = s.captures.get(p.capture_id).unwrap().resident.clone().unwrap();
                    originals.insert(p.capture_id, res);
                    s.preview = Some(p);
                    doc::show_preview(&mut s);
                }
                // Select random page.
                2 if !s.pages.is_empty() => {
                    let i = rng.range(s.pages.len());
                    doc::select(&mut s, i);
                    assert_eq!(snap_all(&s), before, "selecting a page must never mutate any recipe");
                    assert_eq!(s.tool, CanvasTool::Move);
                }
                // Switch workspace tab.
                3 => {
                    s.panel_tab = rng.range(crate::workspace::ALL.len());
                    assert_eq!(snap_all(&s), before, "switching tabs must never mutate any recipe");
                }
                // Apply random PageEdit to selected page only.
                4 | 5 | 6 => {
                    let edit = match rng.range(16) {
                        0 => PageEdit::SetPaper(papers[rng.range(papers.len())]),
                        1 => PageEdit::ToggleUpright,
                        2 => PageEdit::ToggleCrop,
                        3 => PageEdit::ToggleStraighten,
                        4 => PageEdit::ToggleCenter,
                        5 => PageEdit::ToggleClean,
                        6 => PageEdit::ToggleStains,
                        7 => PageEdit::ToggleDespeckle,
                        8 => PageEdit::SetStrength([Strength::Gentle, Strength::Normal, Strength::Strong][rng.range(3)]),
                        9 => PageEdit::SetColor([
                            shinscan_image::OutputColor::Color,
                            shinscan_image::OutputColor::Gray,
                            shinscan_image::OutputColor::BlackAndWhite,
                        ][rng.range(3)]),
                        10 => PageEdit::ToggleDescreen,
                        11 => PageEdit::SetGrain(rng.range(4) as u8),
                        12 => PageEdit::SetSharpen(rng.range(4) as u8),
                        13 => PageEdit::ApplyKind(kinds[rng.range(kinds.len())]),
                        14 => PageEdit::ResetSection(rng.range(workspace::ALL.len())),
                        _ => PageEdit::RestoreTypeDefaults,
                    };
                    s.compare = if rng.range(2) == 0 { CompareMode::Flip } else { CompareMode::Off };
                    let changed = edit_page(&mut s, edit);
                    let after = snap_all(&s);
                    for (id, prev) in &before {
                        if Some(*id) != shown_before {
                            assert_eq!(after.get(id), Some(prev), "step {step}: PageEdit leaked onto page {id}");
                        }
                    }
                    if changed {
                        assert_ne!(s.compare, CompareMode::Flip, "step {step}: edit should leave flip-before mode");
                    }
                }
                // Apply random ToneEdit (including extreme out-of-range values to test clamping).
                7 | 8 | 9 => {
                    let edit = match rng.range(8) {
                        0 => ToneEdit::Exposure(rng.f32(-5.0, 5.0)),
                        1 => ToneEdit::Black(rng.f32(-0.5, 1.2)),
                        2 => ToneEdit::White(rng.f32(-0.2, 1.5)),
                        3 => ToneEdit::Gamma(rng.f32(-1.0, 6.0)),
                        4 => ToneEdit::Dmax(rng.f32(0.0, 12.0)),
                        5 => ToneEdit::ToggleInvert,
                        6 => ToneEdit::ResetLevels,
                        _ => ToneEdit::ResetAll,
                    };
                    edit_tone(&mut s, edit);
                    let after = snap_all(&s);
                    for (id, prev) in &before {
                        if Some(*id) != shown_before {
                            assert_eq!(after.get(id), Some(prev), "step {step}: ToneEdit leaked onto page {id}");
                        }
                    }
                }
                // Duplicate selected page.
                10 if s.pages.len() < 6 && doc::selected_index(&s).is_some() => {
                    let src_id = shown_before.unwrap();
                    doc::duplicate_selected(&mut s);
                    let new_id = doc::shown(&s).unwrap().id;
                    assert_ne!(new_id, src_id);
                    let after = snap_all(&s);
                    assert_eq!(after.get(&src_id), before.get(&src_id), "duplicate mutated source");
                    assert_eq!(after.get(&new_id), before.get(&src_id), "duplicate did not copy recipe");
                }
                // Reorder pages — selection must follow the same page ID.
                11 if s.pages.len() >= 2 => {
                    let from = rng.range(s.pages.len());
                    let to = rng.range(s.pages.len());
                    doc::move_page(&mut s, from, to);
                    assert_eq!(doc::shown(&s).map(|p| p.id), shown_before, "reorder changed selected page");
                }
                // Move selected page up/down.
                12 if s.pages.len() >= 2 => {
                    doc::move_selected(&mut s, if rng.range(2) == 0 { -1 } else { 1 });
                    assert_eq!(doc::shown(&s).map(|p| p.id), shown_before, "move_selected changed selected page");
                }
                // Delete selected page or preview.
                13 => {
                    doc::delete_selected(&mut s);
                    assert_eq!(s.tool, CanvasTool::Move);
                }
                // Toggle tools & samplers — mutually exclusive by construction.
                14 => {
                    match rng.range(4) {
                        0 => toggle_sampler(&mut s, Sampler::White),
                        1 => toggle_sampler(&mut s, Sampler::Black),
                        2 => crate::redact::toggle(&mut s),
                        _ => set_tool(&mut s, CanvasTool::Move),
                    }
                }
                // Copy tone to all pages.
                _ => {
                    if let Some(expected_tone) = doc::shown(&s).map(|p| p.tone) {
                        edit_tone(&mut s, ToneEdit::CopyToAll);
                        for p in &s.pages {
                            assert_eq!(p.tone, expected_tone);
                        }
                    }
                }
            }

            assert_invariants(&s, &originals);
        }
    }
}
