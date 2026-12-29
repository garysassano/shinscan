//! Single source of truth for per-page edits, selection, active canvas tool,
//! and overlays. Every edit mutates the owning page synchronously — there is no
//! shadow `SettingsPanel`, no `State::tone` mirror, and no deferred commit step.

use crate::{Sampler, State, brush, crop, doc, hidden, identify, redact, tone_for, workspace};
use shinscan_devices::Source;
use shinscan_image::{Curve, Filters, ItemProfile, Levels, PageOptions, PdfSheet, SheetAlign, SheetMode, SheetOrientation, Strength};

/// Smallest allowed gap between black and white points (shared by markers and sliders).
pub(crate) const LEVELS_GAP: f32 = 0.02;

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
    Page(u64),
}

/// Active canvas interaction mode. Exactly one mode can be active at a time.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CanvasTool {
    Move,
    Text,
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

/// Whether the sheet can lie either way around the page, and whether the page can go anywhere
/// else on it. Neither is worth asking about otherwise.
pub(crate) fn sheet_choices(page: &doc::Page) -> [bool; 2] {
    use shinscan_image::{Placement, fits_sheet};
    let o = page.effective_opts();
    let (Some(paper), Some((_, placed))) = (o.paper, page.placement) else { return [o.paper.is_some(); 2] };
    let Some(needs) = placed.needs_mm() else { return [false; 2] };
    let sheet = shinscan_image::resolve_sheet_mm(paper, o.sheet_orientation, needs);
    let turns = (sheet.0 - sheet.1).abs() > 1.0 && fits_sheet(sheet, needs) && fits_sheet((sheet.1, sheet.0), needs);
    let room = matches!(placed, Placement::Placed { .. }) && fits_sheet(sheet, needs) && (sheet.0 - needs.0 > 2.0 || sheet.1 - needs.1 > 2.0);
    [turns, room]
}

/// Active modal dialog. At most one dialog can be open at a time.
pub(crate) enum ActiveModal {
    None,
    TypePicker(identify::Picker),
    SizeGallery { group: usize },
    CustomSize([rune_kit::NumberFieldState; 2]),

    ExportDialog,
    ExportHidden(hidden::Check),
    PrintDialog,
    Settings(SettingsPage),
    /// Earlier scans, to open again.
    Earlier,
    /// Quick Command Palette (`Ctrl+K`).
    Palette(crate::palette::Palette),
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
}

/// Typed identifier for every page-level setting that can override a document-type default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize)]
pub(crate) enum PageField {
    #[serde(rename = "page.paper")]
    Paper,
    #[serde(rename = "page.sheet_mode")]
    SheetMode,
    /// No control sets it any more; pages kept before can have it.
    #[serde(rename = "page.upright")]
    Upright,
    #[serde(rename = "page.crop")]
    Crop,
    #[serde(rename = "page.straighten")]
    Straighten,
    #[serde(rename = "page.manual_angle")]
    ManualAngle,
    #[serde(rename = "page.center")]
    Center,
    #[serde(rename = "page.clean")]
    Clean,
    #[serde(rename = "page.darken")]
    Darken,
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
            Self::ManualAngle => "page.manual_angle",
            Self::Center => "page.center",
            Self::Clean => "page.clean",
            Self::Darken => "page.darken",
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
    ToggleCrop,
    ToggleStraighten,
    SetManualAngle(Option<f32>),
    ToggleClean,
    ToggleDarken,
    ToggleStains,
    ToggleDespeckle,
    SetColor(shinscan_image::OutputColor),
    ToggleDescreen,
    SetGrain(u8),
    SetSharpen(u8),
    ApplyKind(identify::Kind),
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
    FilmProfile(shinscan_image::FilmProfile),
    /// Switches the light and color settings off, or back on as they were.
    Toggle,
    SetLevels(Levels),
    SetFilmBase([f32; 3]),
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
        manual_angle_deg: None,
        upright: false,
        crop: false,
        stains: false,
        despeckle: false,
        clean: false,
        darken: false,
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
        PageField::ManualAngle => to.manual_angle_deg = from.manual_angle_deg,
        PageField::Center => to.center = from.center,
        PageField::Clean => to.clean = from.clean,
        PageField::Darken => to.darken = from.darken,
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

/// The page settings each section of the right panel owns. Light and color also has the page's tone.
fn section_fields(section: usize) -> &'static [PageField] {
    use PageField::*;
    match section {
        workspace::CROP => &[Crop, Straighten, ManualAngle, Center],
        workspace::CLEAN => &[Clean, Stains, Despeckle, Strength, Descreen, Grain, Sharpen],
        workspace::LIGHT => &[ColorMode, Darken],
        workspace::LAYOUT => &[Paper, SheetMode],
        _ => &[],
    }
}

/// Whether the user changed something in this section on this page.
pub(crate) fn section_changed(p: &doc::Page, section: usize) -> bool {
    let o = p.effective_opts();
    section_fields(section).iter().any(|f| p.manual.contains(f))
        || match section {
            workspace::CROP => p.crop.or(p.crop_aside).is_some(),
            workspace::LIGHT => p.tone != tone_for(Some(p.req.source)) || p.tone_aside.is_some(),
            workspace::LAYOUT => o.sheet_orientation != SheetOrientation::Auto || o.sheet_align != SheetAlign::Center,
            _ => false,
        }
}

pub(crate) fn reset_section(s: &mut State, section: usize) {
    let label = format!("reset {}", workspace::get(section).name.to_lowercase());
    crate::history::transaction(s, label, |s| {
        if section == workspace::LIGHT {
            edit_tone(s, ToneEdit::ResetAll);
        }
        edit_page(s, PageEdit::ResetSection(section));
    });
}

pub(crate) fn use_on_all_pages(s: &mut State, section: usize) {
    let label = if doc::selected_count(s) > 1 {
        format!("apply {} to selected pages", workspace::get(section).name.to_lowercase())
    } else {
        format!("apply {} to all pages", workspace::get(section).name.to_lowercase())
    };
    crate::history::transaction(s, label, |s| {
        if section == workspace::LIGHT {
            edit_tone(s, ToneEdit::CopyToAll);
        }
        edit_page(s, PageEdit::CopySection(section));
    });
}

/// Gives other target pages (selected pages when multi-selecting, else every page) this page's
/// settings of one section. A crop drawn by hand stays on its own page, and each page keeps its
/// way of filling the sheet unless it was chosen here.
fn copy_section(s: &mut State, section: usize) -> bool {
    let Some((id, film, from, manual)) = doc::shown(s).map(|p| (p.id, p.film(), p.effective_opts(), p.manual.clone())) else {
        return false;
    };
    let multi = doc::selected_count(s) > 1;
    let selected: std::collections::BTreeSet<u64> = doc::selected_ids(s).into_iter().collect();
    let target_count = if multi { selected.len() } else { s.pages.len() };
    let mut changed = Vec::new();
    for p in s.pages.iter_mut().filter(|p| p.id != id && p.film() == film && (!multi || selected.contains(&p.id))) {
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
    s.status = if multi {
        format!("{} applied to {} selected pages.", workspace::get(section).name, target_count)
    } else {
        format!("{} is now the same on all {} pages.", workspace::get(section).name, s.pages.len())
    };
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
            crop::finish(s, !e.item);
        }
        CanvasTool::Brush(b) => {
            s.brush_size = b.size;
        }
        CanvasTool::Move | CanvasTool::Text | CanvasTool::Redact(_) | CanvasTool::Sample(_) => {}
    }
    if !matches!(next, CanvasTool::Move) {
        crate::before::off(s);
    }
    s.tool = next;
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
    crate::multi::put_away(s);
    if matches!(
        s.modal,
        ActiveModal::TypePicker(_) | ActiveModal::SizeGallery { .. } | ActiveModal::CustomSize(_)
    ) {
        s.modal = ActiveModal::None;
    }
}

fn page_edit_label(edit: PageEdit) -> &'static str {
    match edit {
        PageEdit::SetPaper(_) => "output size",
        PageEdit::ResetSection(_) => "reset section",
        PageEdit::CopySection(_) => "apply settings",
        PageEdit::SetSheetMode(_) => "sheet mode",
        PageEdit::SetSheetOrientation(_) => "sheet orientation",
        PageEdit::SetSheetAlign(_) => "item position",
        PageEdit::ToggleCrop => "crop to page edges",
        PageEdit::ToggleStraighten => "straighten",
        PageEdit::SetManualAngle(_) => "manual tilt",
        PageEdit::ToggleClean => "whiten paper",
        PageEdit::ToggleDarken => "darken text",
        PageEdit::ToggleStains => "remove stains",
        PageEdit::ToggleDespeckle => "remove dust",
        PageEdit::SetColor(_) => "color mode",
        PageEdit::ToggleDescreen => "descreen",
        PageEdit::SetGrain(_) => "reduce grain",
        PageEdit::SetSharpen(_) => "sharpen",
        PageEdit::ApplyKind(_) => "page type",
    }
}

/// Applies a page recipe edit synchronously to the currently shown page and triggers
/// a background re-render if its processing options changed.
pub(crate) fn edit_page(s: &mut State, edit: PageEdit) -> bool {
    crate::history::transaction(s, page_edit_label(edit), |s| edit_page_inner(s, edit))
}

fn edit_page_inner(s: &mut State, edit: PageEdit) -> bool {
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
            let before = page.opts;
            // Without a type a scan is as it came: the type's sheet goes with it.
            if kind == identify::Kind::Raw && page.region.is_none() && !page.manual.contains(&PageField::Paper) {
                page.opts = page.opts.map(|o| PageOptions { paper: None, ..o });
            }
            let next = kind.recipe_in(page, binder_paper);
            let diff = page.kind != kind || before != next;
            page.kind = kind;
            page.auto_detected = false;
            page.opts = next;
            if diff {
                page.type_changed();
            }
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
            let hand_crop = section == workspace::CROP && page.crop.take().or(page.crop_aside.take()).is_some();
            if hand_crop {
                page.stale_thumb();
            }
            page.opts = normalize_opts(next, page.kind, film);
            page.opts != before || hand_crop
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
                PageEdit::ToggleCrop => {
                    o.crop = !o.crop;
                    // Without a type, what was recognized tells which edges to cut at.
                    if page.kind == identify::Kind::Raw {
                        o.profile = page.suggested_kind.filter(|_| o.crop).map_or(ItemProfile::Automatic, identify::Kind::profile);
                    }
                    Some(PageField::Crop)
                }
                PageEdit::ToggleStraighten => {
                    o.straighten = !o.straighten;
                    o.manual_angle_deg = None;
                    Some(PageField::Straighten)
                }
                PageEdit::SetManualAngle(deg) => {
                    o.manual_angle_deg = deg.map(|d| (d.clamp(-15.0, 15.0) * 100.0).round() / 100.0);
                    Some(PageField::ManualAngle)
                }
                PageEdit::ToggleClean => {
                    o.clean = !o.clean;
                    Some(PageField::Clean)
                }
                PageEdit::ToggleDarken => {
                    o.darken = !o.darken;
                    Some(PageField::Darken)
                }
                PageEdit::ToggleStains => {
                    o.stains = !o.stains;
                    Some(PageField::Stains)
                }
                PageEdit::ToggleDespeckle => {
                    o.despeckle = !o.despeckle;
                    Some(PageField::Despeckle)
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
                PageEdit::ApplyKind(_) | PageEdit::ResetSection(_) | PageEdit::CopySection(_) => unreachable!(),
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
    crate::before::edited(s);
    if changed {
        doc::render(s, id);
    }
    changed
}

fn tone_edit_label(edit: ToneEdit) -> &'static str {
    match edit {
        ToneEdit::Exposure(_) => "brightness",
        ToneEdit::Black(_) => "black point",
        ToneEdit::White(_) => "white point",
        ToneEdit::Gamma(_) => "midtones",
        ToneEdit::Dmax(_) => "density range",
        ToneEdit::ToggleInvert => "negative inversion",
        ToneEdit::FilmProfile(_) => "film profile",
        ToneEdit::Toggle => "brightness and tint",
        ToneEdit::SetLevels(_) => "color levels",
        ToneEdit::SetFilmBase(_) => "film base",
        ToneEdit::ResetLevels => "clear picked colors",
        ToneEdit::ResetAll => "reset light and color",
        ToneEdit::CopyToAll => "apply light and color",
        ToneEdit::SetCurve { .. } => "tone curve",
        ToneEdit::ResetCurve { .. } => "reset tone curve",
    }
}

fn tone_coalesce_key(page_id: u64, edit: ToneEdit) -> Option<crate::history::CoalesceKey> {
    use crate::history::CoalesceKey;
    match edit {
        ToneEdit::Exposure(_) => Some(CoalesceKey::Exposure(page_id)),
        ToneEdit::Black(_) => Some(CoalesceKey::Black(page_id)),
        ToneEdit::White(_) => Some(CoalesceKey::White(page_id)),
        ToneEdit::Gamma(_) => Some(CoalesceKey::Gamma(page_id)),
        ToneEdit::Dmax(_) => Some(CoalesceKey::Dmax(page_id)),
        ToneEdit::SetCurve { channel, .. } => Some(CoalesceKey::Curve(page_id, channel)),
        _ => None,
    }
}

/// Applies a live GPU tone edit synchronously to the currently shown page as one undo step.
pub(crate) fn edit_tone(s: &mut State, edit: ToneEdit) -> bool {
    crate::history::transaction(s, tone_edit_label(edit), |s| edit_tone_inner(s, edit))
}

/// Applies a continuous live GPU tone edit (slider, levels strip, or curve drag) coalescing
/// intermediate drag updates into a single undo entry until `done` is `true`.
pub(crate) fn edit_tone_coalesced(s: &mut State, edit: ToneEdit, done: bool) -> bool {
    let Some(page_id) = doc::shown(s).map(|p| p.id) else {
        return false;
    };
    match tone_coalesce_key(page_id, edit) {
        Some(key) => crate::history::coalesced(s, tone_edit_label(edit), key, done, |s| edit_tone_inner(s, edit)),
        None => edit_tone(s, edit),
    }
}

/// Applies a live GPU tone edit synchronously to the currently shown page.
/// Enforces consistent clamping (`black <= white - LEVELS_GAP`) across both markers and sliders.
fn edit_tone_inner(s: &mut State, edit: ToneEdit) -> bool {
    if let ToneEdit::CopyToAll = edit {
        let Some(t) = doc::shown(s).map(|p| (p.tone, p.tone_aside)) else {
            return false;
        };
        let multi = doc::selected_count(s) > 1;
        let selected: std::collections::BTreeSet<u64> = doc::selected_ids(s).into_iter().collect();
        for p in s.pages.iter_mut().filter(|p| !multi || selected.contains(&p.id)) {
            (p.tone, p.tone_aside) = t;
            p.stale_thumb();
        }
        s.status = if multi {
            format!("Color and tone copied to {} selected pages.", selected.len())
        } else {
            "Color and tone copied to every page.".into()
        };
        return true;
    }
    let Some(page) = doc::shown_mut(s) else {
        return false;
    };
    let prev = (page.tone, page.tone_aside);
    let source = page.req.source;
    match page.tone_aside.take() {
        // Any other change works on the settings, so it brings them back.
        Some(t) => page.tone = t,
        None if edit == ToneEdit::Toggle => {
            let plain = page.plain_tone();
            page.tone_aside = Some(std::mem::replace(&mut page.tone, plain)).filter(|t| *t != plain);
        }
        None => {}
    }
    let t = &mut page.tone;
    match edit {
        ToneEdit::Toggle => {}
        ToneEdit::Exposure(v) => t.exposure = v.clamp(-2.0, 2.0),
        ToneEdit::Black(v) => t.black = v.clamp(0.0, 0.5_f32.min(t.white - LEVELS_GAP)),
        ToneEdit::White(v) => t.white = v.clamp(0.5_f32.max(t.black + LEVELS_GAP), 1.0),
        ToneEdit::Gamma(v) => t.gamma = v.clamp(0.3, 3.0),
        ToneEdit::Dmax(v) => t.dmax = v.clamp(1.0, 8.0),
        ToneEdit::ToggleInvert => t.invert = !t.invert,
        ToneEdit::FilmProfile(profile) => profile.apply(t),
        ToneEdit::SetLevels(l) => t.levels = l,
        ToneEdit::SetFilmBase(base) => t.base = base,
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
    let changed = (page.tone, page.tone_aside) != prev;
    if changed {
        page.stale_thumb();
        crate::before::edited(s);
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
        "tab": crate::workspace::get(s.panel_tab).name, "before": s.compare == crate::before::Look::Before,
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
    use crate::before::Look;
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
            .map(|p| (p.id, (p.kind, p.opts, p.manual.clone(), p.tone, p.turns, p.crop)))
            .collect()
    }

    fn assert_invariants(s: &State, originals: &BTreeMap<u64, Arc<crate::capture::ResidentCapture>>) {
        // Selection is never dangling.
        match s.selection {
            Selection::None => assert!(doc::shown(s).is_none()),
            Selection::Page(id) => assert!(s.pages.iter().any(|p| p.id == id), "dangling page selection {id}"),
        }
        // Every page has unique ID, immutable original, and valid tone bounds.
        let mut seen = std::collections::BTreeSet::new();
        for p in s.pages.iter() {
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
    fn the_sheet_is_asked_about_only_where_there_is_a_choice() {
        use shinscan_image::Placement::{Empty, Framed, Placed, TooLarge};
        let mut s = crate::initial_state();
        let mut p = make_page(&mut s, 257);
        let a4 = (210.0, 297.0);
        p.opts = Some(PageOptions { paper: Some(a4), ..Default::default() });
        let page = |content_mm| Framed { offset_mm: (0.0, 0.0), content_mm };
        for (placed, turns, moves) in [
            (Placed { item_mm: (80.0, 150.0) }, true, true),    // a receipt
            (Placed { item_mm: (100.0, 250.0) }, false, true),  // a long one
            (Placed { item_mm: (210.0, 297.0) }, false, false), // cut out at its edges
            (page((180.0, 270.0)), false, false),
            (page((190.0, 120.0)), true, false), // half a page of print
            (TooLarge { item_mm: (300.0, 420.0) }, false, false),
            (Empty, false, false),
        ] {
            p.placement = Some((a4, placed));
            assert_eq!(sheet_choices(&p), [turns, moves], "{placed:?}");
        }
        p.opts = Some(PageOptions::default());
        assert_eq!(sheet_choices(&p), [false, false], "no sheet");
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
                    let edit = match rng.range(14) {
                        0 => PageEdit::SetPaper(papers[rng.range(papers.len())]),
                        2 => PageEdit::ToggleCrop,
                        3 => PageEdit::ToggleStraighten,
                        4 => PageEdit::ToggleDescreen,
                        5 => PageEdit::ToggleClean,
                        6 => PageEdit::ToggleStains,
                        7 => PageEdit::ToggleDespeckle,
                        9 => PageEdit::SetColor([
                            shinscan_image::OutputColor::Color,
                            shinscan_image::OutputColor::Gray,
                            shinscan_image::OutputColor::BlackAndWhite,
                        ][rng.range(3)]),
                        10 => PageEdit::ApplyKind(kinds[rng.range(kinds.len())]),
                        11 => PageEdit::SetGrain(rng.range(4) as u8),
                        12 => PageEdit::SetSharpen(rng.range(4) as u8),
                        _ => PageEdit::ResetSection(rng.range(workspace::ALL.len())),
                    };
                    s.compare = [Look::After, Look::Split, Look::Before][rng.range(3)];
                    let changed = edit_page(&mut s, edit);
                    let after = snap_all(&s);
                    for (id, prev) in &before {
                        if Some(*id) != shown_before {
                            assert_eq!(after.get(id), Some(prev), "step {step}: PageEdit leaked onto page {id}");
                        }
                    }
                    if changed {
                        assert_ne!(s.compare, Look::Before, "step {step}: an edit must be seen");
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
                // Delete selected page.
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
