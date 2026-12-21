//! The document being built (DESIGN §7b): pages, each an untouched original plus its own recipe
//! (page step, quarter turns, tone). The panels edit the shown page's recipe; Export develops
//! every page from its original.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune::Tx;
use shinscan_devices::{ScanRequest, Source};
use shinscan_image::{Image16, PageOptions, Tone, View};

use crate::page_state::{CanvasTool, CompareMode, PageField, Selection};
use crate::{Busy, State, jobs, tone_for};

/// One page of the document (or the preview, which is shown like a page but never exported).
pub struct Page {
    pub(crate) id: u64,
    /// Stable across duplication, reordering and splitting a single scan.
    pub(crate) capture_id: u64,
    pub(crate) original: Arc<Image16>,
    /// Trustworthy source facts (DPI + provenance, native depth, color model, route); shared across duplicates/splits.
    pub(crate) source_meta: Arc<shinscan_image::SourceFacts>,
    pub(crate) req: ScanRequest,
    /// Where it came from, for the status line: a file name, or empty for a scan.
    pub(crate) name: String,
    /// One item of a scan of several (multi-crop): cut from `original` before the page step.
    pub(crate) region: Option<shinscan_image::Item>,
    /// Page step (crop, clean, place on paper…); `None` for film or when everything is off.
    pub(crate) opts: Option<PageOptions>,
    pub(crate) kind: crate::identify::Kind,
    /// Settings deliberately changed by the user, independent of type defaults.
    pub(crate) manual: std::collections::BTreeSet<PageField>,
    pub(crate) pending: bool,
    pub(crate) outline_uncertain: bool,
    /// Quarter turns clockwise.
    pub(crate) turns: u8,
    /// Crop by hand, as fractions of the rendered page (after the turns); `None`: the whole page.
    pub(crate) crop: Option<shinscan_image::CropRect>,
    /// Marks removed by hand (brush strokes, page fractions), and `rendered` with them healed.
    pub(crate) marks: Vec<shinscan_image::Mark>,
    pub(crate) marked: Option<Arc<Image16>>,
    /// Areas blacked out (page fractions), burned into `marked` after the marks.
    pub(crate) redactions: Vec<shinscan_image::CropRect>,
    pub(crate) tone: Tone,
    /// The page step's result, developed live on the GPU with `tone`.
    pub(crate) rendered: Option<Arc<Image16>>,
    /// A reduced copy of `rendered` and the thumbnail made from it with the tone it shows.
    pub(crate) small: Option<Arc<Image16>>,
    pub(crate) thumb: Option<(Tone, rune::Pixels)>,
    /// What the page step did, for the status line.
    pub(crate) note: String,
    /// Quarter turns the last render added to make the text upright (0 when none).
    pub(crate) auto_turns: u8,
    /// Measurements belong to the displayed render until its replacement arrives.
    pub(crate) placement: Option<((f32, f32), shinscan_image::Placement)>,
    pub(crate) angle: Option<f32>,
    /// Detected document boundary on the full flatbed glass (fractions `[l, t, r, b]`).
    pub(crate) detected_rect: Option<[f32; 4]>,
    /// Fast heuristic suggestion for document type (shown in Identify / auto-applied on live scans).
    pub(crate) suggested_kind: Option<crate::identify::Kind>,
    /// Live scanner captures auto-apply `suggested_kind` once on first render.
    pub(crate) auto_identify: bool,
    /// True when the active `kind` was chosen automatically (cleared on any manual type choice).
    pub(crate) auto_detected: bool,
    /// Which connection failed over, if any.
    pub(crate) failover: String,
    /// The saved original, when kept.
    pub(crate) original_file: Option<PathBuf>,
    /// The render this page waits for; older results are dropped.
    pub(crate) rev: u64,
}

impl Page {
    pub fn rendered_dpi(&self) -> (f32, f32) {
        let (x, y) = (self.source_meta.dpi_x, self.source_meta.dpi_y);
        if (self.turns + self.auto_turns) % 2 == 1 { (y, x) } else { (x, y) }
    }

    pub fn dpi(&self) -> f32 {
        self.source_meta.dpi()
    }
    pub(crate) fn update_measurements(&mut self, result: &jobs::PageResult) {
        self.pending = false;
        self.placement = self.opts.and_then(|o| o.paper).zip(result.placed);
        self.angle = result.fit.map(|fit| fit.angle_deg);
        self.detected_rect = result.detected_rect;
        self.suggested_kind = result.suggested_kind;
        self.outline_uncertain = result.matched_profile == Some(false);
        self.note = crate::fit_note(result).unwrap_or_default();
        self.auto_turns = result.upright;
    }

    pub fn film(&self) -> bool {
        self.req.source == Source::Film
    }

    /// The page's active processing options, or an all-off baseline for its source/type.
    pub fn effective_opts(&self) -> PageOptions {
        self.opts.unwrap_or_else(|| crate::page_state::blank_options(self.req.source, self.kind.profile()))
    }
}

/// The original buffer is shared across item pages and never edited.
impl Page {
    /// The page as it shows and exports (before its crop): rendered, with removed marks healed.
    pub fn image(&self) -> Option<Arc<Image16>> {
        self.marked.clone().or_else(|| self.rendered.clone())
    }

    /// Dimensions after the same final hand crop used by the canvas and export.
    pub fn output_pixels(&self) -> Option<(u32, u32)> {
        let (w, h) = self.rendered.as_ref()?.size();
        Some(match self.crop {
            None => (w, h),
            Some(crop) => {
                let [l, t, r, b] = shinscan_image::crop_pixels(crop, w, h);
                (r - l, b - t)
            }
        })
    }
}

/// Heals a page's marks and burns its redactions onto a copy of the rendered page.
fn finish(p: &Page, img: &mut Image16) {
    shinscan_image::apply_marks(img, &p.marks);
    // The sample that develops to black: full scale for an inverted negative.
    shinscan_image::burn_boxes(img, &p.redactions, if p.tone.invert { u16::MAX } else { 0 });
}

/// Rebuilds the page as it shows and exports from its rendered page (after a re-render, a new
/// stroke or box, or an undo).
pub fn remark(p: &mut Page) {
    p.thumb = None;
    p.marked = match (&p.rendered, p.marks.is_empty() && p.redactions.is_empty()) {
        (Some(r), false) => {
            let mut img = (**r).clone();
            finish(p, &mut img);
            Some(Arc::new(img))
        }
        _ => None,
    };
}

fn default_meta_for(req: &ScanRequest) -> shinscan_image::SourceFacts {
    let color = match req.color_mode {
        shinscan_devices::ColorMode::Color => shinscan_image::SourceColorModel::Rgb,
        shinscan_devices::ColorMode::Gray => shinscan_image::SourceColorModel::Gray,
        shinscan_devices::ColorMode::BlackWhite => shinscan_image::SourceColorModel::BlackWhite,
    };
    let bits = if req.color_mode == shinscan_devices::ColorMode::BlackWhite { 1 } else { req.bit_depth };
    shinscan_image::SourceFacts::from_request(req.resolution, bits, color, "")
}

pub fn new_page(s: &mut State, original: Image16, req: ScanRequest, name: String) -> Page {
    let meta = Arc::new(default_meta_for(&req));
    new_page_shared_with_meta(s, Arc::new(original), req, meta, name)
}

pub fn new_page_with_meta(s: &mut State, original: Image16, req: ScanRequest, source_meta: shinscan_image::SourceFacts, name: String) -> Page {
    new_page_shared_with_meta(s, Arc::new(original), req, Arc::new(source_meta), name)
}

/// A page on an original other pages may share (the items of one scan).
pub fn new_page_shared(s: &mut State, original: Arc<Image16>, req: ScanRequest, name: String) -> Page {
    let meta = Arc::new(default_meta_for(&req));
    new_page_shared_with_meta(s, original, req, meta, name)
}

/// A page on a shared original and shared source facts (the items of one scan or duplicate).
pub fn new_page_shared_with_meta(
    s: &mut State,
    original: Arc<Image16>,
    req: ScanRequest,
    source_meta: Arc<shinscan_image::SourceFacts>,
    name: String,
) -> Page {
    s.next_id += 1;
    let opts = s.default_recipe.as_ref().and_then(|d| d.to_page_options());
    let mut tone = tone_for(Some(req.source));
    if let Some(d) = s.default_recipe.as_ref() {
        d.apply_tone(&mut tone);
    }
    Page {
        id: s.next_id,
        capture_id: s.next_id,
        original,
        source_meta,
        region: None,
        opts,
        kind: crate::identify::Kind::Raw,
        manual: Default::default(),
        pending: false,
        outline_uncertain: false,
        tone,
        req,
        name,
        turns: 0,
        crop: None,
        marks: Vec::new(),
        marked: None,
        redactions: Vec::new(),
        rendered: None,
        small: None,
        thumb: None,
        note: String::new(),
        auto_turns: 0,
        placement: None,
        angle: None,
        detected_rect: None,
        suggested_kind: None,
        auto_identify: false,
        auto_detected: false,
        failover: String::new(),
        original_file: None,
        rev: 0,
    }
}

pub fn on_preview(s: &State) -> bool {
    s.selection == Selection::Preview && s.preview.is_some()
}

pub fn selected_index(s: &State) -> Option<usize> {
    match s.selection {
        Selection::Page(id) => s.pages.iter().position(|p| p.id == id),
        Selection::None | Selection::Preview => None,
    }
}

pub fn shown(s: &State) -> Option<&Page> {
    match s.selection {
        Selection::Preview => s.preview.as_ref(),
        Selection::Page(id) => s.pages.iter().find(|p| p.id == id),
        Selection::None => None,
    }
}

pub fn shown_mut(s: &mut State) -> Option<&mut Page> {
    match s.selection {
        Selection::Preview => s.preview.as_mut(),
        Selection::Page(id) => s.pages.iter_mut().find(|p| p.id == id),
        Selection::None => None,
    }
}

pub fn find_mut(s: &mut State, id: u64) -> Option<&mut Page> {
    if s.preview.as_ref().is_some_and(|p| p.id == id) {
        return s.preview.as_mut();
    }
    s.pages.iter_mut().find(|p| p.id == id)
}

/// Returns the output sheet size already in use by other pages in the binder, if any.
/// Lets newly scanned or typed items (such as a receipt added to an A4 document binder)
/// inherit the binder's sheet size automatically without modifying existing pages.
pub(crate) fn binder_paper(s: &State, exclude_id: u64) -> Option<(f32, f32)> {
    s.pages
        .iter()
        .rev()
        .filter(|p| p.id != exclude_id)
        .find_map(|p| p.effective_opts().paper)
}

/// Queues a render of page `id` from its original with its recipe.
pub fn render(s: &mut State, id: u64) {
    s.render_rev += 1;
    let rev = s.render_rev;
    let Some(p) = find_mut(s, id) else { return };
    p.rev = rev;
    p.pending = true;
    jobs::process(jobs::RenderJob { id, rev, original: p.original.clone(), region: p.region, opts: p.opts, turns: p.turns, dpi: p.dpi(), axes: (p.source_meta.dpi_x, p.source_meta.dpi_y) });
}

/// Renders on this thread (headless demos, so a `--snap` shows the finished page).
pub fn render_now(s: &mut State, id: u64) {
    let Some(p) = find_mut(s, id) else { return };
    let (img, result) = jobs::render_page_axes(&p.original, p.region, p.opts, p.turns, p.dpi(), (p.source_meta.dpi_x, p.source_meta.dpi_y));
    p.small = Some(Arc::new(shinscan_image::reduce(&img, jobs::THUMB_MAX)));
    p.rendered = Some(Arc::new(img));
    p.update_measurements(&result);
    remark(p);
}

/// Shows page `i` of the document.
pub fn select(s: &mut State, i: usize) {
    let Some(id) = s.pages.get(i).map(|p| p.id) else {
        return;
    };
    select_id(s, id);
}

/// Shows page `id` of the document.
pub fn select_id(s: &mut State, id: u64) {
    if !s.pages.iter().any(|p| p.id == id) {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Move);
    crate::page_state::close_page_overlays(s);
    s.selection = Selection::Page(id);
    s.compare = CompareMode::Off;
    s.reveal_page = true;
    refresh_image(s, true);
}

/// Shows the preview.
pub fn show_preview(s: &mut State) {
    if s.preview.is_none() {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Move);
    crate::page_state::close_page_overlays(s);
    s.selection = Selection::Preview;
    s.compare = CompareMode::Off;
    s.reveal_page = true;
    refresh_image(s, true);
}

/// Puts the shown page on the canvas (its rendered copy, or the original for Before);
/// `refit` fits it to the window.
pub fn refresh_image(s: &mut State, refit: bool) {
    crate::area_hint::prepare(s);
    let count = s.pages.len();
    let index = selected_index(s);
    let on_preview = on_preview(s);
    let compare = s.compare;
    let flip_before = compare == CompareMode::Flip;
    let cropping = matches!(s.tool, CanvasTool::Crop(_));
    let Some(p) = shown(s) else {
        crate::page_state::set_tool(s, CanvasTool::Move);
        crate::page_state::close_page_overlays(s);
        s.selection = Selection::None;
        s.compare = CompareMode::Off;
        s.image = None;
        s.image_rev += 1;
        s.before_image = None;
        s.before_rev += 1;
        s.embed_sheet = None;
        return;
    };
    let area = if on_preview { crate::crop::area_for(s, p.req.source) } else { None };
    let items = crate::multi::reviewing(s);
    let hinted = on_preview && area.is_none() && s.area_hint.is_some_and(|(id, h)| id == p.id && h.is_some());
    let glass = items || hinted;
    let raw_img = if p.region.is_some() {
        Arc::new(shinscan_image::cut_item(&p.original, p.region.as_ref().unwrap()))
    } else {
        p.original.clone()
    };
    let img = if flip_before {
        Some(raw_img.clone())
    } else if glass || (on_preview && cropping) {
        Some(p.original.clone())
    } else if let Some(a) = area {
        Some(Arc::new(shinscan_image::crop_fraction(&p.original, a.frac)))
    } else if let (Some(c), false, Some(r)) = (p.crop, cropping, p.image()) {
        Some(Arc::new(shinscan_image::crop_fraction(&r, c)))
    } else {
        p.image()
    };
    let found = s.multi_items.as_ref().filter(|(id, _)| items && *id == p.id).map(|(_, v)| v.len());

    let cropped = match area {
        Some(a) => format!(" · scan area {:.0} × {:.0} mm", a.mm[2], a.mm[3]),
        None if p.crop.is_some() => " · cropped by hand".into(),
        None if found.is_some() => match found.unwrap_or(0) {
            0 => " · no separate items found on the glass".into(),
            1 => " · 1 item on the glass".into(),
            n => format!(" · {n} items on the glass: each will be its own page"),
        },
        None => String::new(),
    };
    let what = if on_preview { "Preview".to_owned() } else { format!("Page {} of {count}", index.map_or(0, |i| i + 1)) };
    let src = if p.name.is_empty() { String::new() } else { format!(" · {}", p.name) };
    let compare_note = match compare {
        CompareMode::Flip => " · Original",
        CompareMode::Edited => " · Edited",
        CompareMode::Split => " · Split",
        CompareMode::SideBySide => " · Side by side",
        CompareMode::Off => "",
    };
    // Embed-sheet live canvas layout is active whenever not flipping to raw, cropping, or reviewing items.
    let next_embed = if !flip_before && !cropping && !glass && !on_preview {
        crate::page_state::embed_sheet_px(p)
    } else {
        None
    };
    let (dx, dy) = if flip_before || glass { (p.source_meta.dpi_x, p.source_meta.dpi_y) } else { p.rendered_dpi() };
    let (status, detail) = match &img {
        Some(i) => {
            let mm_w = i.width as f32 * 25.4 / dx;
            let mm_h = i.height as f32 * 25.4 / dy;
            let dims = match next_embed {
                Some(_) => {
                    let sheet = crate::options::PAPERS[crate::options::paper_index(p.effective_opts().paper)];
                    format!("{sheet} ({mm_w:.0} × {mm_h:.0} mm)")
                }
                None => format!("{mm_w:.0} × {mm_h:.0} mm"),
            };
            let warn = if p.outline_uncertain {
                " · check crop"
            } else if matches!(p.placement, Some((_, shinscan_image::Placement::TooLarge { .. }))) {
                " · larger than sheet"
            } else {
                ""
            };
            let dpi_text = p.source_meta.dpi_label();
            let compact = if !compare_note.is_empty() {
                format!("{what} · {dims}{compare_note}")
            } else if !cropped.is_empty() {
                format!("{what} · {dims}{cropped}")
            } else {
                format!("{what} · {dims} · {dpi_text}{warn}")
            };
            let full = format!(
                "{what} · {}×{} px · {} ({:.1} MP){src}{}{}{cropped}",
                i.width,
                i.height,
                p.source_meta.detail_label(),
                i.megapixels(),
                p.failover,
                if glass { "" } else { &p.note },
            );
            (compact, full)
        }
        None => (format!("{what} · preparing…"), format!("{what} · preparing…")),
    };
    s.status = status;
    s.status_detail = detail;
    let same_extent = s.image.as_ref().zip(img.as_ref()).is_some_and(|(a, b)| a.size() == b.size()) && s.embed_sheet == next_embed;
    s.embed_sheet = next_embed;
    s.live_size = None;
    s.image = img;
    s.image_rev += 1;
    if matches!(compare, CompareMode::Split | CompareMode::SideBySide) {
        let same_before = s.before_image.as_ref().is_some_and(|b| Arc::ptr_eq(b, &raw_img));
        if !same_before {
            s.before_image = Some(raw_img);
            s.before_rev += 1;
        }
    } else if s.before_image.is_some() {
        s.before_image = None;
        s.before_rev += 1;
    }
    if refit || !same_extent {
        s.view = View::default();
    }
}

pub fn delete_selected(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    let fallback_index = match s.selection {
        Selection::Preview => {
            s.preview = None;
            s.selection = Selection::None;
            (!s.pages.is_empty()).then_some(0)
        }
        Selection::Page(id) => {
            if let Some(i) = s.pages.iter().position(|p| p.id == id) {
                s.pages.remove(i);
                s.selection = Selection::None;
                s.pages.len().checked_sub(1).map(|last| i.min(last))
            } else {
                s.selection = Selection::None;
                (!s.pages.is_empty()).then_some(0)
            }
        }
        Selection::None => return,
    };
    match (fallback_index, s.preview.is_some()) {
        (Some(i), _) => select(s, i),
        (None, true) => show_preview(s),
        (None, false) => refresh_image(s, true),
    }
}

/// Takes page `id` out of the document (its original file, if kept, stays on disk), keeping
/// the shown page shown where it can.
pub fn remove_page(s: &mut State, id: u64) {
    let Some(i) = s.pages.iter().position(|p| p.id == id) else { return };
    let was_shown = s.selection == Selection::Page(id);
    s.pages.remove(i);
    if was_shown {
        s.selection = Selection::None;
        match ((!s.pages.is_empty()).then_some(i.min(s.pages.len().saturating_sub(1))), s.preview.is_some()) {
            (Some(j), _) => select(s, j),
            (None, true) => show_preview(s),
            (None, false) => refresh_image(s, true),
        }
    }
}

/// Moves the selected page `delta` places (−1 up, +1 down).
pub fn move_selected(s: &mut State, delta: i32) {
    let Some(i) = selected_index(s) else { return };
    let j = i as i32 + delta;
    if j < 0 || j as usize >= s.pages.len() {
        return;
    }
    s.pages.swap(i, j as usize);
    s.reveal_page = true;
    refresh_image(s, false);
}

/// Puts a copy of the selected page right after it and shows the copy. The copy shares the
/// original scan (never duplicated in memory or on disk) and starts with the same recipe, which
/// is then its own: e.g. one copy in colour, one in black and white, or a page twice in a PDF.
pub fn duplicate_selected(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    let Some(i) = selected_index(s) else { return };
    s.next_id += 1;
    let p = &s.pages[i];
    let copy = Page {
        id: s.next_id,
        capture_id: p.capture_id,
        original: p.original.clone(),
        source_meta: p.source_meta.clone(),
        region: p.region,
        req: p.req.clone(),
        name: p.name.clone(),
        opts: p.opts,
        kind: p.kind,
        manual: p.manual.clone(),
        pending: p.pending,
        outline_uncertain: p.outline_uncertain,
        turns: p.turns,
        crop: p.crop,
        marks: p.marks.clone(),
        marked: p.marked.clone(),
        redactions: p.redactions.clone(),
        tone: p.tone,
        rendered: p.rendered.clone(),
        small: p.small.clone(),
        thumb: None,
        note: p.note.clone(),
        auto_turns: p.auto_turns,
        placement: p.placement,
        angle: p.angle,
        detected_rect: p.detected_rect,
        suggested_kind: p.suggested_kind,
        auto_identify: false,
        auto_detected: p.auto_detected,
        failover: p.failover.clone(),
        original_file: p.original_file.clone(),
        rev: 0,
    };
    let id = copy.id;
    let ready = !copy.pending && copy.rendered.is_some();
    s.pages.insert(i + 1, copy);
    if !ready {
        render(s, id);
    }
    select_id(s, id);
    s.status = format!("Page {} copied as page {}.", i + 1, i + 2);
}

/// Moves page `from` to place `to` (drag and drop), keeping the selection on the same page.
pub fn move_page(s: &mut State, from: usize, to: usize) {
    if from >= s.pages.len() || to >= s.pages.len() || from == to {
        return;
    }
    let p = s.pages.remove(from);
    s.pages.insert(to, p);
    s.reveal_page = true;
    if !on_preview(s) {
        refresh_image(s, false);
    }
    s.status = format!("Page {} moved to place {}.", from + 1, to + 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::ColorMode;
    use shinscan_image::{Filters, Strength};

    fn sheet(s: &mut State) -> Page {
        let req = ScanRequest {
            source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color,
            bit_depth: 8, area_mm: None,
        };
        new_page(s, Image16 { width: 1, height: 1, data: vec![65535; 4], srgb: true }, req, String::new())
    }

    #[test]
    fn page_selection_preserves_independent_recipes_without_touching_capture_defaults() {
        let mut s = crate::initial_state();
        let original = sheet(&mut s);
        let mut copy = sheet(&mut s);
        let defaults = original.opts;
        copy.opts = Some(PageOptions {
            color: shinscan_image::OutputColor::Gray, clean: true, upright: false, paper: Some((215.9, 279.4)), strength: Strength::Strong,
            filters: Filters { descreen: true, sharpen: 2, grain: 3, negative: false },
            ..Default::default()
        });
        s.pages = vec![original, copy];
        for i in [0, 1, 0, 1] {
            select(&mut s, i);
            assert_eq!(shown(&s).unwrap().opts, s.pages[i].opts);
            assert_eq!(sheet(&mut s).opts, defaults);
        }
    }

    #[test]
    fn manual_cleanup_survives_render_and_undo_restores_the_original() {
        let mut s = crate::initial_state();
        let mut page = sheet(&mut s);
        let id = page.id;
        let mut data = vec![65535; 100 * 100 * 4];
        for x in 0..100 {
            let at = (98 * 100 + x) * 4;
            data[at..at + 3].fill(0);
        }
        let original = Arc::new(Image16 { width: 100, height: 100, data, srgb: true });
        page.original = original.clone();
        page.opts = None;
        page.marks.push(shinscan_image::Mark::WhiteArea([[0.0, 0.96], [1.0, 0.97], [1.0, 1.0], [0.0, 1.0]]));
        s.pages.push(page);
        render_now(&mut s, id);
        select(&mut s, 0);
        let export = shown(&s).unwrap().image().unwrap();
        assert_eq!(export.size(), original.size());
        assert!(export.data.iter().all(|&x| x == 65535));
        assert_eq!(original.data[98 * 100 * 4], 0);
        duplicate_selected(&mut s);
        assert!(crate::brush::undo(&mut s));
        assert_eq!(shown(&s).unwrap().image().unwrap().data, original.data);
        assert_eq!(s.pages[0].image().unwrap().data, export.data);
    }

    #[test]
    fn pending_render_retains_the_last_completed_measurement() {
        let mut s = crate::initial_state();
        let mut page = sheet(&mut s);
        let (id, paper) = (page.id, (30., 50.));
        let placement = shinscan_image::Placement::Placed { item_mm: (20., 38.) };
        page.opts = Some(PageOptions { paper: Some(paper), ..Default::default() });
        page.update_measurements(&jobs::PageResult { placed: Some(placement), ..Default::default() });
        s.pages.push(page);
        render(&mut s, id);
        assert!(s.pages[0].pending);
        assert_eq!(s.pages[0].placement, Some((paper, placement)));
    }

    #[test]
    fn a_new_scan_preset_does_not_change_the_selected_page() {
        let mut s = crate::initial_state();
        let original = sheet(&mut s);
        let opts = original.opts;
        s.pages.push(original);
        select(&mut s, 0);
        s.panel.set(crate::options::SKIP_BLANK, shinscan_settings::Value::Bool(true));
        crate::settle_settings(&mut s);
        assert_eq!(shown(&s).unwrap().opts, opts);
        assert!(sheet(&mut s).opts.is_none());
    }

    #[test]
    fn single_page_export_targets_only_selected_page_without_affecting_binder() {
        let mut s = crate::initial_state();
        let p1 = sheet(&mut s);
        let p2 = sheet(&mut s);
        let (id1, id2) = (p1.id, p2.id);
        s.pages = vec![p1, p2];
        render_now(&mut s, id1);
        render_now(&mut s, id2);
        select_id(&mut s, id2);

        // Whole-binder target includes both pages.
        s.export_page_id = None;
        assert_eq!(export_targets(&s).iter().map(|p| p.id).collect::<Vec<_>>(), vec![id1, id2]);

        // Single-page target selects ONLY page 2 and leaves the 2-page binder intact.
        s.export_page_id = Some(id2);
        let single = export_targets(&s);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].id, id2);
        assert_eq!(s.pages.len(), 2);

        // Writing single-page target produces a 1-page PDF; binder remains 2 pages.
        let dir = std::env::temp_dir().join(format!("shinscan-single-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("page2.pdf");
        let ep: Vec<jobs::ExportPage> = single
            .into_iter()
            .map(|p| jobs::ExportPage {
                image: p.image().unwrap(),
                crop: p.crop,
                tone: p.tone,
                dpi_x: p.rendered_dpi().0,
                dpi_y: p.rendered_dpi().1,
                blended_sheet_mm: crate::page_state::blended_sheet_mm_for(p),
                sheet: None,
                redactions: p.redactions.clone(),
                source_path: p.original_file.clone(),
            })
            .collect();
        let out = {
            let developed: Vec<Vec<u16>> = ep.iter().map(|p| shinscan_image::develop_rgb16(&p.image, &p.tone)).collect();
            let pdf_pages: Vec<shinscan_image::PdfPage> = ep
                .iter()
                .zip(&developed)
                .map(|(p, d)| shinscan_image::PdfPage { width: p.image.width, height: p.image.height, rgb16: d, dpi: p.dpi_x, sheet: p.sheet })
                .collect();
            shinscan_image::save_pdf_pages_with_info(&pdf_path, &pdf_pages, &[]).unwrap();
            std::fs::read(&pdf_path).unwrap()
        };
        assert!(String::from_utf8_lossy(&out).contains("/Count 1"), "single-page export must produce a 1-page PDF");
        assert_eq!(s.pages.len(), 2, "binder pages must remain untouched after single-page export");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opening_600_dpi_png_and_tiff_preserves_physical_dimensions_and_flags_assumed_dpi() {
        let dir = std::env::temp_dir().join(format!("shinscan-open-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 600 × 600 px at 600 dpi = 25.4 × 25.4 mm (1 × 1 inch)
        let rgb = vec![30_001u16; 600 * 600 * 3];
        let png600 = dir.join("page600.png");
        let tif600 = dir.join("page600.tif");
        let png_nodpi = dir.join("nodpi.png");
        shinscan_image::save_png16_dpi(&png600, 600, 600, &rgb, Some(600.0)).unwrap();
        shinscan_image::save_tiff16_dpi(&tif600, 600, 600, &rgb, Some(600.0)).unwrap();
        shinscan_image::save_png8(&png_nodpi, 300, 300, &rgb[..300 * 300 * 3]).unwrap();

        let mut s = crate::initial_state();
        open_file(&mut s, &png600, None, true).unwrap();
        assert!((s.pages[0].dpi() - 600.0).abs() < 0.5);
        assert_eq!(s.pages[0].source_meta.bits_per_sample, 16);
        assert_eq!(s.pages[0].source_meta.dpi_provenance, shinscan_image::DpiProvenance::Header);
        let ext = s.pages[0].source_meta.extent_mm(600, 600);
        assert!((ext.0 - 25.4).abs() < 0.1 && (ext.1 - 25.4).abs() < 0.1);

        open_file(&mut s, &tif600, None, true).unwrap();
        assert!((s.pages[1].dpi() - 600.0).abs() < 0.5);
        assert_eq!(s.pages[1].source_meta.bits_per_sample, 16);
        assert_eq!(s.pages[1].source_meta.dpi_provenance, shinscan_image::DpiProvenance::Header);

        open_file(&mut s, &png_nodpi, None, true).unwrap();
        assert_eq!(s.pages[2].dpi(), 300.0);
        assert_eq!(s.pages[2].source_meta.dpi_provenance, shinscan_image::DpiProvenance::Assumed);
        assert!(s.status.contains("assumed"), "missing DPI must be visibly assumed in status: {}", s.status);

        std::fs::remove_dir_all(&dir).ok();
    }
}

/// Turns the shown page by `quarters` × 90° (lossless; part of its recipe).
pub fn rotate(s: &mut State, quarters: i32) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    let Some(p) = shown_mut(s) else { return };
    p.turns = ((p.turns as i32 + quarters).rem_euclid(4)) as u8;
    p.crop = p.crop.map(|c| shinscan_image::turn_crop(c, quarters));
    p.marks = p.marks.iter().map(|m| m.turned(quarters)).collect();
    p.redactions = p.redactions.iter().map(|&b| shinscan_image::turn_crop(b, quarters)).collect();
    p.marked = None;
    let id = p.id;
    render(s, id);
}

/// Builds thumbnails that are missing or show an old tone (a few per frame: each is small).
/// Returns true when one changed.
pub fn update_thumbs(s: &mut State) -> bool {
    let mut built = 0;
    for p in s.pages.iter_mut().chain(s.preview.as_mut()) {
        if built >= 3 {
            break;
        }
        let Some(small) = &p.small else { continue };
        let needs_reload = p.thumb.as_ref().is_some_and(|(_, px)| px.take_reload_requested());
        if !needs_reload && p.thumb.as_ref().is_some_and(|(t, _)| *t == p.tone) {
            continue;
        }
        let healed;
        let small = if p.marks.is_empty() && p.redactions.is_empty() {
            small.as_ref()
        } else {
            let mut h = (**small).clone();
            finish(p, &mut h);
            healed = h;
            &healed
        };
        let cut;
        let small = match p.crop {
            Some(c) => {
                cut = shinscan_image::crop_fraction(small, c);
                &cut
            }
            None => small,
        };
        let rgb = shinscan_image::develop_rgb16(small, &p.tone);
        let rgba: Vec<u8> = rgb.chunks_exact(3).flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255]).collect();
        if let Some((tone, px)) = &mut p.thumb {
            *tone = p.tone;
            px.set_gpu_only(small.width, small.height, rgba);
        } else {
            let px = rune::Pixels::from_rgba_gpu_only(small.width, small.height, rgba);
            px.on_reload(|_| crate::jobs::wake());
            p.thumb = Some((p.tone, px));
        }
        built += 1;
    }
    built > 0
}

/// Pages targeted by the active export flow (`Some(id)` = that single page, `None` = entire binder).
pub(crate) fn export_targets(s: &State) -> Vec<&Page> {
    match s.export_page_id {
        Some(id) => s.pages.iter().filter(|p| p.id == id).collect(),
        None => s.pages.iter().collect(),
    }
}

/// Export: opens the Export dialog for every page (format, output resolution, color & depth).
pub fn export(s: &mut State, _tx: &mut Tx) {
    s.export_page_id = None;
    start_export(s);
}

/// Export only the currently selected document page (without affecting other pages in the binder).
pub fn export_selected(s: &mut State, _tx: &mut Tx) {
    let Some(id) = (match s.selection {
        Selection::Page(id) => Some(id),
        Selection::None | Selection::Preview => None,
    }) else {
        s.status = "Select a scanned page first to export it on its own.".into();
        return;
    };
    s.export_page_id = Some(id);
    start_export(s);
}

fn start_export(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    if s.busy != Busy::Idle {
        return;
    }
    let targets = export_targets(s);
    if targets.is_empty() {
        s.export_page_id = None;
        s.status = "Nothing to export yet: scan or open some pages first.".into();
        return;
    }
    if let Some(p) = targets.iter().find(|p| p.pending || p.rendered.is_none()) {
        let num = s.pages.iter().position(|q| q.id == p.id).map_or(1, |i| i + 1);
        s.status = format!("Page {num} is still being prepared; export in a moment.");
        return;
    }
    s.export_keep.clear();
    crate::page_state::open_modal(s, crate::page_state::ActiveModal::ExportDialog);
}

/// The export's save dialog (after the Export dialog and optional hidden-data dialog).
pub fn ask_where(s: &mut State, tx: &mut Tx) {
    let plan = crate::save_plan(s);
    let stem = jobs::next_stem(&plan.folder, &plan.pattern);
    let opts = s.export_opts;
    #[cfg(any(debug_assertions, feature = "dev-tools"))]
    if let Some(dest) = std::env::var_os("SHINSCAN_EXPORT_DEST").filter(|v| !v.is_empty()).map(std::path::PathBuf::from) {
        export_to(s, dest, opts);
        return;
    }
    let ext = opts.format.ext();
    let (title, file_name) = match s.export_page_id.filter(|_| s.pages.len() > 1) {
        Some(id) => {
            let num = s.pages.iter().position(|p| p.id == id).map_or(1, |i| i + 1);
            (format!("Export page {num}"), format!("{stem}-p{num}.{ext}"))
        }
        None => ("Export".into(), format!("{stem}.{ext}")),
    };
    let o = rune::FileDialogOptions { title, directory: Some(plan.folder.clone()), file_name: Some(file_name), ..Default::default() }
        .filter(opts.format.filter_label(), &[ext]);
    tx.save_file_with_filter(o, move |s: &mut State, r, _: &mut Tx| match r {
        Ok(Some(choice)) => {
            let confirmed = choice.path.is_file().then(|| choice.path.clone());
            export_with_consent(s, choice.path, opts, confirmed);
        }
        Ok(None) => {
            s.export_page_id = None;
            s.export_keep.clear();
        }
        Err(e) => {
            s.export_page_id = None;
            s.export_keep.clear();
            s.status = format!("Couldn't open the save dialog: {e}");
        }
    });
}

/// Exports targeted pages (all pages, or the single selected page when `s.export_page_id` is set)
/// to `path` using the validated [`shinscan_image::ExportOptions`].
pub fn export_to(s: &mut State, path: std::path::PathBuf, opts: shinscan_image::ExportOptions) {
    export_with_consent(s, path, opts, None);
}

fn export_with_consent(
    s: &mut State, path: std::path::PathBuf, opts: shinscan_image::ExportOptions,
    confirmed: Option<std::path::PathBuf>,
) {
    if s.workers.closing || s.workers.export.is_some() {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Move);
    if let Err(err) = opts.validate() {
        s.export_page_id = None;
        s.status = err;
        return;
    }
    let single_num = s.export_page_id.and_then(|id| s.pages.iter().position(|p| p.id == id).map(|i| i + 1));
    let targets = export_targets(s);
    if targets.is_empty() || targets.iter().any(|p| p.pending || p.rendered.is_none()) {
        s.export_page_id = None;
        s.status = "A page is still updating. Export when the preview is ready.".into();
        return;
    }
    let pages: Vec<jobs::ExportPage> = targets
        .into_iter()
        .map(|p| jobs::ExportPage {
            image: p.image().unwrap(),
            crop: p.crop,
            tone: p.tone,
            dpi_x: p.rendered_dpi().0,
            dpi_y: p.rendered_dpi().1,
            blended_sheet_mm: crate::page_state::blended_sheet_mm_for(p),
            sheet: crate::page_state::pdf_sheet_for(p),
            redactions: p.redactions.clone(),
            source_path: p.original_file.clone(),
        })
        .collect();
    let count = pages.len();
    s.export_page_id = None;
    s.busy = Busy::Saving;
    s.status = match single_num {
        Some(num) if s.pages.len() > 1 => format!("Exporting page {num}…"),
        _ => format!("Exporting {count} page{}…", if count == 1 { "" } else { "s" }),
    };
    let protected = s.pages.iter().chain(&s.skipped_blanks).chain(&s.preview)
        .filter_map(|p| p.original_file.clone())
        .chain(s.original_saves.values().filter_map(|state| match state {
            crate::OriginalSaveState::Verified(receipt) => Some(receipt.path.clone()),
            _ => None,
        })).collect();
    let policy = jobs::ExportPolicy { protected, confirmed };
    s.workers.export = Some(jobs::export(pages, path, opts, std::mem::take(&mut s.export_keep), policy));
}

/// Open: images become pages (files are never changed).
pub fn open_dialog(s: &mut State, tx: &mut Tx) {
    let o = rune::FileDialogOptions { title: "Open images or PDFs".into(), ..Default::default() }.filter("Images and PDFs", &OPENABLE).filter("PDF", &["pdf"]).filter("Images", &OPENABLE[1..]);
    let _ = s;
    tx.open_files(o, |s: &mut State, r, _: &mut Tx| match r {
        Ok(Some(paths)) => open_files(s, &paths),
        Ok(None) => {}
        Err(e) => s.status = format!("Couldn't open the file dialog: {e}"),
    });
}

/// Adds an image file (PNG, JPEG, BMP or TIFF) as a page, reading its header DPI, bit depth,
/// and color model. When `override_dpi` is `Some(d)`, it overrides the file header (used for
/// `SHINSCAN_DPI` test runs); otherwise missing/conflicting metadata falls back to 300 dpi
/// labeled as assumed. `now` renders on this thread (headless demos).
pub fn open_file(s: &mut State, path: &Path, override_dpi: Option<u32>, now: bool) -> Result<(), String> {
    if is_pdf(path) {
        s.status = format!("Opening {}…", path.file_name().unwrap_or_default().to_string_lossy());
        jobs::open_pdf(path.to_path_buf());
        return Ok(());
    }
    let is_tiff = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    let (original, mut meta) = if is_tiff {
        shinscan_image::load_tiff_with_meta(path)?
    } else {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        shinscan_devices::decode_with_meta(&bytes).map_err(|e| format!("{}: {}", path.display(), e.message))?
    };
    if let Some(d) = override_dpi.filter(|&d| d > 0) {
        meta.dpi_x = d as f32;
        meta.dpi_y = d as f32;
        meta.dpi_provenance = shinscan_image::DpiProvenance::Confirmed;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    add_opened_with_meta(s, original, meta, path, name, now);
    Ok(())
}

/// Files Open and dropping accept.
pub const OPENABLE: [&str; 7] = ["pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp"];

pub fn is_pdf(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Opens several files in order (Open, or files dropped on the window).
pub fn open_files(s: &mut State, paths: &[std::path::PathBuf]) {
    for p in paths {
        if let Err(e) = open_file(s, p, None, false) {
            s.status = e;
        }
    }
}

/// Adds an opened image (a file, or a rendered PDF page) with its trustworthy [`SourceFacts`].
pub fn add_opened_with_meta(s: &mut State, original: Image16, meta: shinscan_image::SourceFacts, path: &Path, name: String, now: bool) {
    let color_mode = match meta.color_model {
        shinscan_image::SourceColorModel::Rgb => shinscan_devices::ColorMode::Color,
        shinscan_image::SourceColorModel::Gray => shinscan_devices::ColorMode::Gray,
        shinscan_image::SourceColorModel::BlackWhite => shinscan_devices::ColorMode::BlackWhite,
    };
    let req = ScanRequest {
        source: Source::Flatbed,
        resolution: meta.dpi().round().max(1.0) as u32,
        color_mode,
        bit_depth: meta.bits_per_sample,
        area_mm: None,
    };
    let mut page = new_page_with_meta(s, original, req, meta, name);
    page.original_file = Some(path.to_path_buf());
    let id = page.id;
    s.pages.push(page);
    if now {
        render_now(s, id);
    } else {
        render(s, id);
    }
    select(s, s.pages.len() - 1);
    s.panel_tab = crate::workspace::IDENTIFY;
}
