//! The document being built (DESIGN §7b): pages, each an untouched original plus its own recipe
//! (page step, quarter turns, tone). The panels edit the shown page's recipe; Export develops
//! every page from its original.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune::Tx;
use shinscan_devices::{ScanRequest, Source};
use shinscan_image::{Image16, NativeImage, PageOptions, Tone, View};

use crate::before::Look;
use crate::page_state::{CanvasTool, PageField, Selection};
use crate::{Busy, State, jobs, tone_for};

/// One page of the document.
pub struct Page {
    pub(crate) id: u64,
    /// Stable across duplication, reordering and splitting a single scan.
    /// Indexes into `State.captures` for pixel residency, backing state, and save lifecycle.
    pub(crate) capture_id: u64,
    /// Full-resolution pixel dimensions of the underlying capture (available even when evicted).
    pub(crate) original_size: (u32, u32),
    /// Transfer function of the underlying capture (`true` = sRGB, `false` = linear).
    pub(crate) original_srgb: bool,
    /// Lightweight reduced overview shared with `CaptureRecord` (always resident).
    pub(crate) overview: Arc<Image16>,
    /// Trustworthy source facts (DPI + provenance, native depth, color model, route); shared across duplicates/splits.
    pub(crate) source_meta: Arc<shinscan_image::SourceFacts>,
    pub(crate) req: ScanRequest,
    /// Where it came from, for the status line: a file name, or empty for a scan.
    pub(crate) name: String,
    /// One item of a scan of several (multi-crop): cut from `original` before the page step.
    pub(crate) region: Option<shinscan_image::Item>,
    /// The two pages this one was joined from (see `sides`), otherwise empty.
    pub(crate) sides: Vec<Page>,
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
    pub(crate) marked: Option<Arc<NativeImage>>,
    pub(crate) marked_lease: Option<Arc<crate::capture::ResidentImage>>,
    /// Cache key for incremental mark reuse: `(capture_id, render_rev, marks_len, redactions_len, invert)`.
    /// Never reused when redactions change or on a different capture/render revision.
    pub(crate) marked_key: Option<(u64, u64, usize, usize, bool)>,
    /// Areas blacked out (page fractions), burned into `marked` after the marks.
    pub(crate) redactions: Vec<shinscan_image::CropRect>,
    pub(crate) tone: Tone,
    /// The light and color settings while they are switched off; `tone` is then the scan's own.
    pub(crate) tone_aside: Option<Tone>,
    /// The hand crop and the healed marks while they are switched off.
    pub(crate) crop_aside: Option<shinscan_image::CropRect>,
    pub(crate) marks_aside: Vec<shinscan_image::Mark>,
    /// The page step's result, developed live on the GPU with `tone`.
    pub(crate) rendered: Option<Arc<NativeImage>>,
    /// Dimensions of the last completed render (preserved even when `rendered` is evicted).
    pub(crate) rendered_size: Option<(u32, u32)>,
    pub(crate) rendered_lease: Option<Arc<crate::capture::ResidentImage>>,
    /// A reduced copy of `rendered` and the thumbnail made from it with the tone it shows.
    pub(crate) small: Option<Arc<Image16>>,
    /// Without a tone it is of an earlier look, shown until the new one is made.
    pub(crate) thumb: Option<(Option<Tone>, rune::Pixels)>,
    /// What the page step did, for the status line.
    pub(crate) note: String,
    /// Quarter turns that were found to make the page upright (0 when none). They stay, whatever
    /// else changes on the page.
    pub(crate) auto_turns: u8,
    /// The next render looks for the way up: once for a new scan and once for a type chosen
    /// before the user turned the page.
    pub(crate) look_up: bool,
    /// Measurements belong to the displayed render until its replacement arrives.
    pub(crate) placement: Option<((f32, f32), shinscan_image::Placement)>,
    pub(crate) angle: Option<f32>,
    /// Detected document boundary on the full flatbed glass (fractions `[l, t, r, b]`).
    pub(crate) detected_rect: Option<[f32; 4]>,
    /// Pre-sheet → rendered pixel frame for keeping redactions/marks/crop anchored across sheet-mode toggles.
    pub(crate) render_frame: Option<jobs::RenderFrame>,
    /// Fast heuristic suggestion for document type (shown in Identify / auto-applied on live scans).
    pub(crate) suggested_kind: Option<crate::identify::Kind>,
    /// New scans, and scans opened again, auto-apply their type once on first render.
    pub(crate) auto_identify: bool,
    /// The type an earlier scan had when it was last open. It is used instead of `suggested_kind`.
    pub(crate) known_kind: Option<crate::identify::Kind>,
    /// What lies on the glass when that is several things, until the scan is split or kept as one
    /// item. Empty while an opened scan waits to be looked at.
    pub(crate) offer: Option<crate::multi::Offer>,
    /// True when the active `kind` was chosen automatically (cleared on any manual type choice).
    pub(crate) auto_detected: bool,
    /// Which connection failed over, if any.
    pub(crate) failover: String,
    /// The saved original, when kept.
    pub(crate) original_file: Option<PathBuf>,
    /// The render this page waits for; older results are dropped.
    pub(crate) rev: u64,
    /// Monotonic LRU tick updated when this page is selected, edited, or rendered.
    pub(crate) last_used_tick: u64,
    /// Cached post-redacted OCR text and prebuilt `PositionedText` for canvas selection & search.
    pub(crate) ocr: crate::find::PageOcr,
}

impl Page {
    /// The small picture needs making again. Until then the old one stays, so nothing flashes.
    pub(crate) fn stale_thumb(&mut self) {
        if let Some((tone, _)) = &mut self.thumb {
            *tone = None;
        }
    }

    pub fn rendered_dpi(&self) -> (f32, f32) {
        let (x, y) = (self.source_meta.dpi_x, self.source_meta.dpi_y);
        if (self.turns + self.auto_turns) % 2 == 1 { (y, x) } else { (x, y) }
    }

    /// The page as it was scanned: no light and color settings. Turning a negative into a picture
    /// is not one of them.
    pub(crate) fn plain_tone(&self) -> Tone {
        Tone { invert: self.tone.invert, base: self.tone.base, dmax: self.tone.dmax, ..Tone::default() }
    }

    pub fn dpi(&self) -> f32 {
        self.source_meta.dpi()
    }
    /// Remaps normalized page annotations (`redactions`, `marks`, `crop`) from `old` to `next`
    /// so they stay locked to the exact same physical pixels across sheet-mode / layout changes.
    pub(crate) fn remap_annotations(&mut self, old: jobs::RenderFrame, next: jobs::RenderFrame) -> bool {
        if !old.can_remap_to(next) {
            return false;
        }
        self.redactions = self.redactions.iter().filter_map(|&r| old.remap_rect(next, r)).collect();
        self.marks = self.marks.iter().filter_map(|m| old.remap_mark(next, m)).collect();
        self.marks_aside = self.marks_aside.iter().filter_map(|m| old.remap_mark(next, m)).collect();
        self.crop = self.crop.and_then(|c| old.remap_rect(next, c));
        self.crop_aside = self.crop_aside.and_then(|c| old.remap_rect(next, c));
        self.marked_key = None;
        true
    }

    pub(crate) fn update_measurements(&mut self, result: &jobs::PageResult) {
        self.pending = false;
        if let (Some(old), Some(next)) = (self.render_frame, result.render_frame) {
            self.remap_annotations(old, next);
        }
        if result.render_frame.is_some() {
            self.render_frame = result.render_frame;
        }
        self.placement = self.opts.and_then(|o| o.paper).zip(result.placed);
        // Also measured with Straighten off, so turning it on again can say it at once.
        self.angle = result.fit.map(|fit| fit.measured_deg);
        self.detected_rect = result.detected_rect;
        self.suggested_kind = result.suggested_kind;
        self.outline_uncertain = result.matched_profile == Some(false);
        self.note = crate::fit_note(result).unwrap_or_default();
        self.auto_turns = result.upright;
        self.look_up = false;
    }

    /// How a render turns the page.
    pub(crate) fn turning(&self) -> jobs::Turns {
        jobs::Turns { found: (!self.look_up).then_some(self.auto_turns), own: self.turns }
    }

    /// Whether the page stays the way up it is: the user turned it or placed something on it by
    /// hand, or it is two items on a sheet. A page kept by an older version can also have the
    /// switch there was for this set by hand.
    pub(crate) fn way_up_is_settled(&self) -> bool {
        self.turns != 0 || !self.sides.is_empty() || self.hand_work() || self.manual.contains(&PageField::Upright)
    }

    /// The page got another type, which may tell better which way is up. Without a type it lies
    /// as it was scanned.
    pub(crate) fn type_changed(&mut self) {
        if self.way_up_is_settled() {
            return;
        }
        self.look_up = self.kind != crate::identify::Kind::Raw;
        if !self.look_up {
            self.auto_turns = 0;
        }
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
    // rune-a11y-allow(unnamed-image): non-UI method returning NativeImage pixels
    pub fn image(&self) -> Option<Arc<NativeImage>> {
        self.marked.clone().or_else(|| self.rendered.clone())
    }

    /// Dimensions after the same final hand crop used by the canvas and export.
    /// Works even when `rendered` has been evicted to save memory.
    pub fn output_pixels(&self) -> Option<(u32, u32)> {
        let (w, h) = self.rendered.as_ref().map(|r| r.size()).or(self.rendered_size)?;
        Some(match self.crop {
            None => (w, h),
            Some(crop) => {
                let [l, t, r, b] = shinscan_image::crop_pixels(crop, w, h);
                (r - l, b - t)
            }
        })
    }

    /// True if this page has ever been rendered or has a reloadable/resident capture for export.
    pub(crate) fn exportable(&self, s: &State) -> bool {
        if self.pending {
            return false;
        }
        if self.rendered.is_some() {
            return true;
        }
        s.captures
            .get(self.capture_id)
            .is_some_and(|c| c.is_resident() || c.backing.is_reloadable())
    }
}

impl Page {
    /// Whether something was cropped, healed or blacked out by hand, switched on or not.
    pub(crate) fn hand_work(&self) -> bool {
        self.crop.or(self.crop_aside).is_some() || !self.marks.is_empty() || !self.marks_aside.is_empty() || !self.redactions.is_empty()
    }
}

/// Heals a page's marks and burns its redactions onto a copy of the rendered page.
fn finish(p: &Page, img: &mut impl shinscan_image::Canvas) {
    shinscan_image::apply_marks(img, &p.marks);
    // The sample that develops to black: full scale for an inverted negative.
    shinscan_image::burn_boxes(img, &p.redactions, if p.tone.invert { u16::MAX } else { 0 });
}

/// Rebuilds the page as it shows and exports from its rendered page (after a re-render, a new
/// stroke or box, or an undo), accounting the marked copy under the CPU memory budget.
///
/// When only a new brush mark was appended (same capture, render revision, and unchanged
/// redaction list with no prior redactions to worry about), reuses the unaffected pixels of the
/// previous marked buffer by applying only the appended mark(s) in place via `Arc::make_mut`
/// (copy-on-write). Any undo, redaction edit, or render revision change rebuilds cleanly from
/// `rendered` so stale unredacted pixels are never reused.
pub fn remark_in(p: &mut Page, cpu: &Arc<crate::memory::CpuBudget>) {
    p.stale_thumb();
    if p.marks.is_empty() && p.redactions.is_empty() {
        p.marked = None;
        p.marked_lease = None;
        p.marked_key = None;
        return;
    }
    let Some(r) = p.rendered.as_ref() else {
        p.marked = None;
        p.marked_lease = None;
        p.marked_key = None;
        return;
    };
    let next_key = (p.capture_id, p.rev, p.marks.len(), p.redactions.len(), p.tone.invert);
    let can_append = p.marked_key.is_some_and(|(cid, rev, mlen, rlen, inv)| {
        cid == p.capture_id
            && rev == p.rev
            && rlen == p.redactions.len()
            && rlen == 0
            && inv == p.tone.invert
            && p.marks.len() > mlen
    });
    if can_append {
        if let Some(prev_arc) = p.marked.take() {
            let prev_len = p.marked_key.unwrap().2;
            let mut img = match Arc::try_unwrap(prev_arc) {
                Ok(owned) => owned,
                Err(shared) => (*shared).clone(),
            };
            p.marked_lease = None;
            shinscan_image::apply_marks(&mut img, &p.marks[prev_len..]);
            let bytes = img.capacity_bytes() as u64;
            let arc = Arc::new(img);
            let lease = cpu.account_existing(crate::memory::MemoryOwner::Marked, bytes);
            p.marked_lease = Some(crate::capture::ResidentImage::new(arc.clone(), lease));
            p.marked = Some(arc);
            p.marked_key = Some(next_key);
            return;
        }
    }
    p.marked_lease = None;
    let mut img = (**r).clone();
    finish(p, &mut img);
    let bytes = img.capacity_bytes() as u64;
    let arc = Arc::new(img);
    let lease = cpu.account_existing(crate::memory::MemoryOwner::Marked, bytes);
    p.marked_lease = Some(crate::capture::ResidentImage::new(arc.clone(), lease));
    p.marked = Some(arc);
    p.marked_key = Some(next_key);
}

pub fn remark(p: &mut Page) {
    p.stale_thumb();
    p.marked_lease = None;
    p.marked = match (&p.rendered, p.marks.is_empty() && p.redactions.is_empty()) {
        (Some(r), false) => {
            let mut img = (**r).clone();
            finish(p, &mut img);
            Some(Arc::new(img))
        }
        _ => None,
    };
}

#[cfg(test)]
fn default_meta_for(req: &ScanRequest) -> shinscan_image::SourceFacts {
    let color = match req.color_mode {
        shinscan_devices::ColorMode::Color => shinscan_image::SourceColorModel::Rgb,
        shinscan_devices::ColorMode::Gray => shinscan_image::SourceColorModel::Gray,
        shinscan_devices::ColorMode::BlackWhite => shinscan_image::SourceColorModel::BlackWhite,
    };
    let bits = if req.color_mode == shinscan_devices::ColorMode::BlackWhite { 1 } else { req.bit_depth };
    shinscan_image::SourceFacts::from_request(req.resolution, bits, color, "")
}

#[cfg(test)]
pub fn new_page(s: &mut State, original: Image16, req: ScanRequest, name: String) -> Page {
    let meta = default_meta_for(&req);
    new_page_with_meta(s, original, req, meta, name)
}

pub fn new_page_with_meta(
    s: &mut State,
    original: Image16,
    req: ScanRequest,
    source_meta: shinscan_image::SourceFacts,
    name: String,
) -> Page {
    let original = NativeImage::from_rgba16_with_facts(&original, &source_meta);
    new_page_of(s, original, req, Arc::new(source_meta), name)
}

/// Registers a capture in `s.captures` and builds a new [`Page`] referencing its stable
/// `capture_id`.
pub fn new_page_of(s: &mut State, original: NativeImage, req: ScanRequest, source_meta: Arc<shinscan_image::SourceFacts>, name: String) -> Page {
    let capture_id = s.alloc_id();
    let policy = s.capture_policy();
    s.captures.insert_native(
        capture_id,
        original,
        source_meta,
        crate::capture::BackingState::None,
        crate::OriginalSaveState::Disabled,
        policy,
        &s.budgets.cpu,
    );
    new_page_for_capture(s, capture_id, req, name, Some(capture_id))
}

/// Registers an incrementally delivered capture (already compacted on the scan worker) into
/// `s.captures` with zero extra pixel copy and creates its [`Page`].
pub fn new_page_from_delivered(
    s: &mut State,
    delivered: jobs::DeliveredCapture,
    req: ScanRequest,
) -> Page {
    let capture_id = delivered.capture_id;
    let save_state = if delivered.save_queued {
        crate::OriginalSaveState::Queued
    } else {
        crate::OriginalSaveState::Disabled
    };
    s.captures.insert_resident(
        capture_id,
        delivered.capture,
        delivered.overview,
        delivered.meta,
        crate::capture::BackingState::None,
        save_state,
        delivered.policy,
        &s.budgets.cpu,
    );
    new_page_for_capture(s, capture_id, req, String::new(), Some(capture_id))
}

/// Creates a [`Page`] referencing an existing [`crate::capture::CaptureRecord`] in `s.captures`
/// (used for multi-item splitting and duplicating without duplicating capture pixels).
pub fn new_page_for_capture(
    s: &mut State,
    capture_id: u64,
    req: ScanRequest,
    name: String,
    reuse_id: Option<u64>,
) -> Page {
    let id = match reuse_id {
        Some(id) => id,
        None => s.alloc_id(),
    };
    let tick = s.captures.next_tick();
    let rec = s.captures.get(capture_id).expect("capture record must exist");
    let (original_size, original_srgb, overview, source_meta) =
        (rec.size, rec.srgb, rec.overview.clone(), rec.source_meta.clone());
    let opts = s.default_recipe.as_ref().and_then(|d| d.to_page_options());
    let mut tone = tone_for(Some(req.source));
    if let Some(d) = s.default_recipe.as_ref() {
        d.apply_tone(&mut tone);
    }
    Page {
        id,
        capture_id,
        original_size,
        original_srgb,
        overview,
        source_meta,
        region: None,
        sides: Vec::new(),
        opts,
        kind: crate::identify::Kind::Raw,
        manual: Default::default(),
        pending: false,
        outline_uncertain: false,
        tone,
        tone_aside: None,
        crop_aside: None,
        marks_aside: Vec::new(),
        req,
        name,
        turns: 0,
        crop: None,
        marks: Vec::new(),
        marked: None,
        marked_lease: None,
        marked_key: None,
        redactions: Vec::new(),
        rendered: None,
        rendered_size: None,
        rendered_lease: None,
        small: None,
        thumb: None,
        note: String::new(),
        auto_turns: 0,
        look_up: opts.is_some_and(|o| o.upright),
        placement: None,
        angle: None,
        detected_rect: None,
        render_frame: None,
        suggested_kind: None,
        auto_identify: false,
        known_kind: None,
        offer: None,
        auto_detected: false,
        failover: String::new(),
        original_file: None,
        rev: 0,
        last_used_tick: tick,
        ocr: Default::default(),
    }
}

pub fn selected_index(s: &State) -> Option<usize> {
    match s.selection {
        Selection::Page(id) => s.pages.iter().position(|p| p.id == id),
        Selection::None => None,
    }
}

pub fn shown(s: &State) -> Option<&Page> {
    match s.selection {
        Selection::Page(id) => s.pages.iter().find(|p| p.id == id),
        Selection::None => None,
    }
}

pub fn shown_mut(s: &mut State) -> Option<&mut Page> {
    match s.selection {
        Selection::Page(id) => s.pages.iter_mut().find(|p| p.id == id),
        Selection::None => None,
    }
}

pub fn find(s: &State, id: u64) -> Option<&Page> {
    s.pages.iter().find(|p| p.id == id)
}

pub fn find_mut(s: &mut State, id: u64) -> Option<&mut Page> {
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

/// Requests an async reload of an evicted capture from its verified backing file.
/// Returns `true` if a reload is now in flight.
pub(crate) fn request_reload(s: &mut State, capture_id: u64) -> bool {
    let Some(rec) = s.captures.get_mut(capture_id) else {
        return false;
    };
    if rec.is_resident() {
        return false;
    }
    if rec.reloading {
        return true;
    }
    if !rec.backing.is_reloadable() {
        rec.backing_error = Some("Capture pixels are unavailable and have no backing file.".into());
        return false;
    }
    rec.reload_gen = rec.reload_gen.wrapping_add(1);
    rec.reloading = true;
    rec.backing_error = None;
    let reload_gen = rec.reload_gen;
    let backing = rec.backing.clone();
    let size = rec.size;
    let srgb = rec.srgb;
    jobs::reload_capture(capture_id, reload_gen, backing, size, srgb);
    true
}

/// Ensures `capture_id` is resident synchronously (used by headless demos and synchronous tests).
pub(crate) fn ensure_resident_sync(s: &mut State, capture_id: u64) -> Result<Arc<crate::capture::ResidentCapture>, String> {
    if let Some(cap) = s.captures.get(capture_id).and_then(|r| r.resident.clone()) {
        return Ok(cap);
    }
    let (backing, size, srgb) = {
        let rec = s.captures.get(capture_id).ok_or("capture record missing")?;
        (rec.backing.clone(), rec.size, rec.srgb)
    };
    let native = jobs::reload_backing_sync(&backing, size, srgb)?;
    let bytes = native.capacity_bytes() as u64;
    let lease = s.budgets.cpu.account_existing(crate::memory::MemoryOwner::DecodedCapture, bytes);
    let cap = crate::capture::ResidentCapture::new(native, lease);
    if let Some(rec) = s.captures.get_mut(capture_id) {
        rec.resident = Some(cap.clone());
        rec.reloading = false;
        rec.backing_error = None;
    }
    Ok(cap)
}

/// Target paper length (mm) for trimming blank trailing ADF padding on `page`, or `None` for
/// non-feeder scans.
pub(crate) fn fed_trim_mm_for(s: &State, page: &Page) -> Option<f32> {
    if !matches!(page.req.source, Source::Adf | Source::AdfDuplex) {
        return None;
    }
    jobs::feeder_trim_height_mm(
        page.original_size.0,
        page.source_meta.dpi_x,
        page.opts.and_then(|o| o.paper),
        binder_paper(s, page.id),
    )
}

/// Queues a render of page `id` from its capture with its recipe.
/// If the underlying capture was evicted, starts a verified background reload first.
pub fn render(s: &mut State, id: u64) {
    s.render_rev += 1;
    let rev = s.render_rev;
    let tick = s.captures.next_tick();
    let fed_trim_mm = find(s, id).and_then(|p| fed_trim_mm_for(s, p));
    let Some((capture_id, region, opts, turns, dpi, axes)) = find_mut(s, id).map(|p| {
        p.rev = rev;
        p.pending = true;
        p.last_used_tick = tick;
        (p.capture_id, p.region, p.opts, p.turning(), p.dpi(), (p.source_meta.dpi_x, p.source_meta.dpi_y))
    }) else {
        return;
    };
    s.captures.touch(capture_id);
    if let Some(cap) = s.captures.get(capture_id).and_then(|r| r.resident.clone()) {
        jobs::process(jobs::RenderJob { id, rev, capture: cap, region, opts, turns, dpi, axes, fed_trim_mm });
    } else if !request_reload(s, capture_id) {
        if let Some(p) = find_mut(s, id) {
            p.pending = false;
        }
        if let Some(err) = s.captures.get(capture_id).and_then(|r| r.backing_error.clone()) {
            s.status = err;
        }
    }
}

/// What a page's picture takes beside its scan: nothing while it is the scan itself.
pub(crate) fn own_bytes(s: &State, capture_id: u64, img: &Arc<NativeImage>) -> u64 {
    let shared = s.captures.get(capture_id).and_then(|c| c.resident.as_ref()).is_some_and(|c| Arc::ptr_eq(&c.native, img));
    if shared { 0 } else { img.capacity_bytes() as u64 }
}

/// Renders on this thread (headless demos, so a `--snap` shows the finished page).
pub fn render_now(s: &mut State, id: u64) {
    let fed_trim_mm = find(s, id).and_then(|p| fed_trim_mm_for(s, p));
    let Some((capture_id, region, opts, turns, dpi, axes)) = find_mut(s, id).map(|p| {
        (p.capture_id, p.region, p.opts, p.turning(), p.dpi(), (p.source_meta.dpi_x, p.source_meta.dpi_y))
    }) else {
        return;
    };
    let Ok(cap) = ensure_resident_sync(s, capture_id) else {
        return;
    };
    let (img, result) = jobs::render_page_axes_trimmed(&cap.native, region, opts, turns, dpi, axes, fed_trim_mm);
    let small = Arc::new(img.reduce(jobs::THUMB_MAX));
    let render_bytes = own_bytes(s, capture_id, &img);
    let rendered_arc = img;
    let lease = s.budgets.cpu.account_existing(crate::memory::MemoryOwner::Render, render_bytes);
    let res_img = crate::capture::ResidentImage::new(rendered_arc.clone(), lease);
    let tick = s.captures.next_tick();
    let cpu = s.budgets.cpu.clone();
    if let Some(p) = find_mut(s, id) {
        p.rev = p.rev.wrapping_add(1);
        p.small = Some(small);
        p.rendered_size = Some(rendered_arc.size());
        p.rendered = Some(rendered_arc);
        p.rendered_lease = Some(res_img);
        p.last_used_tick = tick;
        p.update_measurements(&result);
        remark_in(p, &cpu);
    }
    s.evict_to_budget(0);
}

/// Whether page `id` is currently selected (either primary or in multi-selection).
pub fn is_selected(s: &State, id: u64) -> bool {
    s.selection == Selection::Page(id) || s.selected_extra.contains(&id)
}

/// All currently selected page IDs in document order.
pub fn selected_ids(s: &State) -> Vec<u64> {
    s.pages.iter().filter(|p| is_selected(s, p.id)).map(|p| p.id).collect()
}

/// Number of currently selected pages.
pub fn selected_count(s: &State) -> usize {
    let primary = match s.selection {
        Selection::Page(id) if s.pages.iter().any(|p| p.id == id) => 1,
        _ => 0,
    };
    primary + s.selected_extra.iter().filter(|&&id| s.pages.iter().any(|p| p.id == id)).count()
}

/// Drops any stale IDs from `selected_extra` (never containing the primary or removed pages).
pub(crate) fn sanitize_selection(s: &mut State) {
    let primary = match s.selection {
        Selection::Page(id) => Some(id),
        Selection::None => None,
    };
    s.selected_extra.retain(|&id| Some(id) != primary && s.pages.iter().any(|p| p.id == id));
}

/// Clears multi-selection back to the primary shown page. Returns `true` if extra pages were cleared.
pub fn clear_multi_select(s: &mut State) -> bool {
    let had = !s.selected_extra.is_empty();
    s.selected_extra.clear();
    if let Selection::Page(id) = s.selection {
        s.selection_anchor = Some(id);
    }
    had
}

/// Selects every page in the document while keeping the current primary page on canvas.
pub fn select_all(s: &mut State) {
    if s.pages.is_empty() {
        return;
    }
    if s.selection == Selection::None {
        select(s, 0);
    }
    let Selection::Page(primary) = s.selection else { return };
    s.selected_extra = s.pages.iter().map(|p| p.id).filter(|&id| id != primary).collect();
    if s.pages.len() > 1 {
        s.status = format!("All {} pages selected.", s.pages.len());
    }
}

/// Toggles page `id` in the multi-selection (`Ctrl+Click` / `Cmd+Click`).
pub fn select_toggle(s: &mut State, id: u64) {
    if !s.pages.iter().any(|p| p.id == id) {
        return;
    }
    match s.selection {
        Selection::None => select_id(s, id),
        Selection::Page(primary) if primary == id => {
            if let Some(next) = s.pages.iter().map(|p| p.id).find(|x| s.selected_extra.contains(x)) {
                s.selected_extra.remove(&next);
                set_primary_keep_multi(s, next);
            }
        }
        Selection::Page(_) if s.selected_extra.remove(&id) => {
            s.selection_anchor = Some(id);
        }
        Selection::Page(primary) => {
            s.selected_extra.insert(primary);
            s.selection_anchor = Some(id);
            set_primary_keep_multi(s, id);
        }
    }
    let n = selected_count(s);
    if n > 1 {
        s.status = format!("{n} pages selected.");
    }
}

/// Selects a contiguous range from the anchor (or current primary) to `id` (`Shift+Click`).
pub fn select_range(s: &mut State, id: u64) {
    let Some(to) = s.pages.iter().position(|p| p.id == id) else { return };
    let anchor = s
        .selection_anchor
        .and_then(|aid| s.pages.iter().position(|p| p.id == aid))
        .or_else(|| selected_index(s))
        .unwrap_or(to);
    let (lo, hi) = (anchor.min(to), anchor.max(to));
    s.selected_extra.clear();
    for p in &s.pages[lo..=hi] {
        if p.id != id {
            s.selected_extra.insert(p.id);
        }
    }
    if s.selection_anchor.is_none() {
        s.selection_anchor = s.pages.get(anchor).map(|p| p.id);
    }
    set_primary_keep_multi(s, id);
    let n = selected_count(s);
    if n > 1 {
        s.status = format!("{n} pages selected.");
    }
}

fn set_primary_keep_multi(s: &mut State, id: u64) {
    if !s.pages.iter().any(|p| p.id == id) {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Move);
    crate::page_state::close_page_overlays(s);
    s.selected_extra.remove(&id);
    s.selection = Selection::Page(id);
    s.compare = Look::After;
    s.reveal_page = true;
    refresh_image(s, true);
    crate::multi::offer(s);
}

/// Shows page `i` of the document (clearing any multi-selection).
pub fn select(s: &mut State, i: usize) {
    let Some(id) = s.pages.get(i).map(|p| p.id) else {
        return;
    };
    select_id(s, id);
}

/// Shows page `id` of the document (clearing any multi-selection).
pub fn select_id(s: &mut State, id: u64) {
    if !s.pages.iter().any(|p| p.id == id) {
        return;
    }
    s.selected_extra.clear();
    s.selection_anchor = Some(id);
    set_primary_keep_multi(s, id);
}

/// Puts the shown page on the canvas (its rendered copy, or the original for Before);
/// `refit` fits it to the window.
pub fn refresh_image(s: &mut State, refit: bool) {
    // Touch active page/capture and reload if the shown page's previously completed render was evicted.
    if let Some((pid, cap_id, needs_render)) = shown(s).map(|p| {
        (p.id, p.capture_id, p.rendered.is_none() && p.rendered_size.is_some() && !p.pending)
    }) {
        let tick = s.captures.next_tick();
        s.captures.touch(cap_id);
        if let Some(pm) = find_mut(s, pid) {
            pm.last_used_tick = tick;
        }
        if needs_render {
            render(s, pid);
        }
    }
    let (number, count) = crate::earlier::place(s);
    if s.compare != Look::After {
        crate::before::prepare(s);
    }
    let before = crate::before::picture(s).cloned();
    let cropping = matches!(s.tool, CanvasTool::Crop(_));
    let Some(p) = shown(s) else {
        crate::page_state::set_tool(s, CanvasTool::Move);
        crate::page_state::close_page_overlays(s);
        s.selection = Selection::None;
        s.compare = Look::After;
        s.split = None;
        s.image = None;
        s.image_rev += 1;
        s.before = None;
        s.embed_sheet = None;
        return;
    };
    let glass = crate::multi::reviewing(s);
    let cap_id = p.capture_id;
    let raw = if glass {
        match s.captures.get(cap_id).and_then(|r| r.resident.as_ref()) {
            Some(res) => Some(res.native.clone()),
            None => {
                request_reload(s, cap_id);
                None
            }
        }
    } else {
        None
    };
    let p = shown(s).unwrap();
    let before = before.map(|mut img| {
        if !p.redactions.is_empty() {
            shinscan_image::burn_boxes(Arc::make_mut(&mut img), &p.redactions, if p.tone.invert { u16::MAX } else { 0 });
        }
        p.crop.map_or(img.clone(), |c| Arc::new(img.crop_fraction(c)))
    });
    let img = if let (Some(b), Look::Before) = (&before, s.compare) {
        Some(b.clone())
    } else if glass {
        Some(raw.unwrap_or_else(|| Arc::new(NativeImage::compact(&p.overview))))
    } else if let (Some(c), false, Some(r)) = (p.crop, cropping, p.image()) {
        Some(Arc::new(r.crop_fraction(c)))
    } else {
        p.image().or_else(|| p.small.as_ref().map(|i| Arc::new(NativeImage::compact(i))))
    };
    let found = s.multi_items.as_ref().filter(|(id, _)| glass && *id == p.id).map(|(_, v)| v.len());

    let cropped = match found {
        _ if p.crop.is_some() => " · cropped by hand".into(),
        Some(n) => match n {
            0 => " · no separate items found on the glass".into(),
            1 => " · 1 item on the glass".into(),
            n => format!(" · {n} items on the glass: each will be its own page"),
        },
        None => String::new(),
    };
    let what = format!("Page {number} of {count}");
    let src = if p.name.is_empty() { String::new() } else { format!(" · {}", p.name) };
    // Embed-sheet live canvas layout is active whenever not cropping or reviewing items.
    let next_embed = if !cropping && !glass {
        crate::page_state::embed_sheet_px(p)
    } else {
        None
    };
    let (dx, dy) = if glass { (p.source_meta.dpi_x, p.source_meta.dpi_y) } else { p.rendered_dpi() };
    let (status, detail) = match &img {
        Some(i) => {
            let mm_w = i.width as f32 * 25.4 / dx;
            let mm_h = i.height as f32 * 25.4 / dy;
            let dims = match next_embed {
                Some(_) => {
                    let sheet = crate::options::PAPERS[crate::options::paper_index(p.effective_opts().paper)];
                    format!("{mm_w:.0} × {mm_h:.0} mm on {sheet}")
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
            let compact = if !cropped.is_empty() {
                format!("{what} · {dims}{cropped}")
            } else {
                format!("{what} · {dims} · {dpi_text}{warn}")
            };
            let full = format!(
                "{what} · {}×{} px · {} ({:.1} MP){src}{}{}{cropped}",
                i.width,
                i.height,
                p.source_meta.detail_label(),
                i.width as f64 * i.height as f64 / 1e6,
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
    crate::before::keep_split(s, before);
    if refit || !same_extent {
        s.view = View::default();
    }
}

fn all_gone(s: &mut State) {
    refresh_image(s, true);
    s.status = "No pages. Scan one, or open files.".into();
    s.status_detail.clear();
}

pub fn delete_selected(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    let ids = selected_ids(s);
    if ids.is_empty() {
        return;
    }
    let label = if ids.len() == 1 { "remove page".to_owned() } else { format!("remove {} pages", ids.len()) };
    crate::history::transaction(s, label, |s| {
        let first_idx = s.pages.iter().position(|p| ids.contains(&p.id)).unwrap_or(0);
        let id_set: std::collections::BTreeSet<u64> = ids.iter().copied().collect();
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(s.pages.len().saturating_sub(ids.len()));
        for page in std::mem::take(&mut s.pages) {
            if id_set.contains(&page.id) {
                removed.push(page);
            } else {
                kept.push(page);
            }
        }
        s.pages = kept;
        for page in &removed {
            crate::earlier::put_aside(s, page);
        }
        s.selection = Selection::None;
        s.selected_extra.clear();
        s.selection_anchor = None;
        match s.pages.len().checked_sub(1).map(|last| first_idx.min(last)) {
            Some(i) => select(s, i),
            None => all_gone(s),
        }
        if removed.len() > 1 {
            s.status = format!("Removed {} pages. Ctrl+Z to undo.", removed.len());
        }
    });
    s.prune_unreferenced_captures();
}

/// Takes page `id` out of the document (its original file, if kept, stays on disk), keeping
/// the shown page shown where it can.
pub fn remove_page(s: &mut State, id: u64) {
    let Some(i) = s.pages.iter().position(|p| p.id == id) else { return };
    crate::history::transaction(s, "remove page", |s| {
        let was_shown = s.selection == Selection::Page(id);
        s.selected_extra.remove(&id);
        let page = s.pages.remove(i);
        crate::earlier::put_aside(s, &page);
        if was_shown {
            s.selection = Selection::None;
            match s.pages.len().checked_sub(1).map(|last| i.min(last)) {
                Some(j) => select(s, j),
                None => all_gone(s),
            }
        }
    });
    s.prune_unreferenced_captures();
}

/// Moves the selected page(s) `delta` places (−1 up, +1 down).
pub fn move_selected(s: &mut State, delta: i32) {
    let ids = selected_ids(s);
    if ids.is_empty() || delta == 0 {
        return;
    }
    if ids.len() == 1 {
        let Some(i) = selected_index(s) else { return };
        let j = i as i32 + delta;
        if j < 0 || j as usize >= s.pages.len() {
            return;
        }
        crate::history::transaction(s, "reorder page", |s| {
            s.pages.swap(i, j as usize);
            s.reveal_page = true;
            refresh_image(s, false);
        });
        return;
    }
    let indices: Vec<usize> = ids.iter().filter_map(|id| s.pages.iter().position(|p| p.id == *id)).collect();
    let Some(&first) = indices.first() else { return };
    let Some(&last) = indices.last() else { return };
    if (delta < 0 && first == 0) || (delta > 0 && last + 1 >= s.pages.len()) {
        return;
    }
    let to_index = if delta < 0 { first - 1 } else { first + 1 };
    let id_strings: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    reorder_pages(s, &id_strings, to_index);
}

/// Puts copies of the selected page(s) right after them and selects the copies. Each copy shares
/// its original scan (never duplicated in memory or on disk) and starts with the same recipe.
pub fn duplicate_selected(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    let ids = selected_ids(s);
    if ids.is_empty() {
        return;
    }
    let label = if ids.len() == 1 { "duplicate page".to_owned() } else { format!("duplicate {} pages", ids.len()) };
    crate::history::transaction(s, label, |s| {
        if ids.len() == 1 {
            let Some(i) = selected_index(s) else { return };
            let copy = {
                let p = s.pages[i].id;
                let idx = s.pages.iter().position(|x| x.id == p).unwrap();
                let snapshot_src = &s.pages[idx];
                // Borrow-split via helper fields
                let new_id = s.alloc_id();
                let tick = s.captures.next_tick();
                let mut c = clone_page_fields(snapshot_src, new_id, tick);
                c.last_used_tick = tick;
                c
            };
            let id = copy.id;
            let ready = !copy.pending && copy.rendered.is_some();
            s.pages.insert(i + 1, copy);
            if !ready {
                render(s, id);
            }
            select_id(s, id);
            s.status = format!("Page {} copied as page {}.", i + 1, i + 2);
            return;
        }
        let last_idx = s.pages.iter().rposition(|p| ids.contains(&p.id)).unwrap_or(0);
        let mut copies = Vec::with_capacity(ids.len());
        let mut to_render = Vec::new();
        for &src_id in &ids {
            let new_id = s.alloc_id();
            let tick = s.captures.next_tick();
            if let Some(src) = s.pages.iter().find(|p| p.id == src_id) {
                let copy = clone_page_fields(src, new_id, tick);
                if copy.pending || copy.rendered.is_none() {
                    to_render.push(copy.id);
                }
                copies.push(copy);
            }
        }
        let new_ids: Vec<u64> = copies.iter().map(|p| p.id).collect();
        let insert_at = last_idx + 1;
        s.pages.splice(insert_at..insert_at, copies);
        for id in to_render {
            render(s, id);
        }
        if let Some(&first_new) = new_ids.first() {
            s.selected_extra = new_ids.iter().skip(1).copied().collect();
            s.selection_anchor = Some(first_new);
            set_primary_keep_multi(s, first_new);
            s.status = format!("Duplicated {} pages.", new_ids.len());
        }
    });
}

fn clone_page_fields(p: &Page, new_id: u64, tick: u64) -> Page {
    Page {
        id: new_id,
        capture_id: p.capture_id,
        original_size: p.original_size,
        original_srgb: p.original_srgb,
        overview: p.overview.clone(),
        source_meta: p.source_meta.clone(),
        region: p.region,
        sides: Vec::new(),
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
        marked_lease: p.marked_lease.clone(),
        marked_key: p.marked_key,
        redactions: p.redactions.clone(),
        tone: p.tone,
        tone_aside: p.tone_aside,
        crop_aside: p.crop_aside,
        marks_aside: p.marks_aside.clone(),
        rendered: p.rendered.clone(),
        rendered_size: p.rendered_size,
        rendered_lease: p.rendered_lease.clone(),
        small: p.small.clone(),
        thumb: None,
        note: p.note.clone(),
        auto_turns: p.auto_turns,
        look_up: p.look_up,
        placement: p.placement,
        angle: p.angle,
        detected_rect: p.detected_rect,
        render_frame: p.render_frame,
        suggested_kind: p.suggested_kind,
        auto_identify: false,
        known_kind: None,
        offer: None,
        auto_detected: p.auto_detected,
        failover: p.failover.clone(),
        original_file: p.original_file.clone(),
        rev: 0,
        last_used_tick: tick,
        ocr: Default::default(),
    }
}

/// Moves page `from` to place `to` (drag and drop), keeping the selection on the same page.
pub fn move_page(s: &mut State, from: usize, to: usize) {
    if from >= s.pages.len() || to >= s.pages.len() || from == to {
        return;
    }
    crate::history::transaction(s, "reorder page", |s| {
        let p = s.pages.remove(from);
        s.pages.insert(to, p);
        s.reveal_page = true;
        refresh_image(s, false);
        s.status = format!("Page {} moved to place {}.", from + 1, to + 1);
    });
}

/// Reorders one or more pages (by stringified stable ID) to post-removal destination index
/// `to_index`, matching `rune_kit::SortableMultiMove`.
pub fn reorder_pages(s: &mut State, item_ids: &[String], to_index: usize) {
    let move_ids: Vec<u64> = item_ids.iter().filter_map(|id| id.parse::<u64>().ok()).collect();
    if move_ids.is_empty() {
        return;
    }
    let before_order: Vec<u64> = s.pages.iter().map(|p| p.id).collect();
    let move_set: std::collections::HashSet<u64> = move_ids.iter().copied().collect();
    let mut kept_order = Vec::with_capacity(before_order.len());
    let mut moving_order = Vec::with_capacity(move_ids.len());
    for id in &before_order {
        if move_set.contains(id) {
            moving_order.push(*id);
        } else {
            kept_order.push(*id);
        }
    }
    let at = to_index.min(kept_order.len());
    kept_order.splice(at..at, moving_order.iter().copied());
    if kept_order == before_order {
        return;
    }
    let label = if moving_order.len() == 1 {
        "reorder page".to_owned()
    } else {
        format!("reorder {} pages", moving_order.len())
    };
    crate::history::transaction(s, label, |s| {
        let mut moving = Vec::with_capacity(moving_order.len());
        let mut kept = Vec::with_capacity(s.pages.len());
        for page in std::mem::take(&mut s.pages) {
            if move_set.contains(&page.id) {
                moving.push(page);
            } else {
                kept.push(page);
            }
        }
        let at = to_index.min(kept.len());
        kept.splice(at..at, moving);
        s.pages = kept;
        s.reveal_page = true;
        refresh_image(s, false);
        s.status = if moving_order.len() == 1 {
            format!("Page moved to place {}.", at + 1)
        } else {
            format!("Moved {} pages to place {}.", moving_order.len(), at + 1)
        };
    });
}

/// Interleaves a front batch (`front_ids`) with a back batch (`back_ids`, reversed when
/// `reverse_backs` is true — the standard simplex-ADF flip order `[F1, F2, F3] + [B3, B2, B1] ->
/// [F1, B1, F2, B2, F3, B3]`). Undoable in a single `Ctrl+Z` step. Returns the number of
/// interleaved pages placed.
pub fn interleave_duplex_batches(s: &mut State, front_ids: &[u64], back_ids: &[u64], reverse_backs: bool) -> usize {
    let front_set: std::collections::HashSet<u64> = front_ids.iter().copied().collect();
    let back_set: std::collections::HashSet<u64> = back_ids.iter().copied().collect();
    let mut front_in_binder: Vec<u64> = Vec::new();
    let mut back_in_binder: Vec<u64> = Vec::new();
    let mut first_front_pos = None;
    for (idx, p) in s.pages.iter().enumerate() {
        if front_set.contains(&p.id) {
            if first_front_pos.is_none() {
                first_front_pos = Some(idx);
            }
            front_in_binder.push(p.id);
        } else if back_set.contains(&p.id) {
            back_in_binder.push(p.id);
        }
    }
    if front_in_binder.is_empty() || back_in_binder.is_empty() {
        return 0;
    }
    if reverse_backs {
        back_in_binder.reverse();
    }
    let mut interleaved_ids = Vec::with_capacity(front_in_binder.len() + back_in_binder.len());
    let pairs = front_in_binder.len().max(back_in_binder.len());
    for i in 0..pairs {
        if let Some(&fid) = front_in_binder.get(i) {
            interleaved_ids.push(fid);
        }
        if let Some(&bid) = back_in_binder.get(i) {
            interleaved_ids.push(bid);
        }
    }
    let involved: std::collections::HashSet<u64> = interleaved_ids.iter().copied().collect();
    let placed = interleaved_ids.len();
    let insert_at = first_front_pos.unwrap_or(0);
    let first_id = interleaved_ids[0];
    let nf = front_in_binder.len();
    let nb = back_in_binder.len();
    crate::history::transaction(s, "interleave duplex pages", |s| {
        let mut by_id = std::collections::HashMap::with_capacity(involved.len());
        let mut kept = Vec::with_capacity(s.pages.len().saturating_sub(involved.len()));
        let mut adjusted_insert = 0usize;
        for (idx, page) in std::mem::take(&mut s.pages).into_iter().enumerate() {
            if involved.contains(&page.id) {
                by_id.insert(page.id, page);
            } else {
                if idx < insert_at {
                    adjusted_insert += 1;
                }
                kept.push(page);
            }
        }
        let ordered: Vec<Page> = interleaved_ids.into_iter().filter_map(|id| by_id.remove(&id)).collect();
        kept.splice(adjusted_insert..adjusted_insert, ordered);
        s.pages = kept;
        select_id(s, first_id);
        s.reveal_page = true;
        refresh_image(s, false);
        s.status = if nf == nb {
            format!("Interleaved {nf} fronts and {nb} backs into {placed} pages.")
        } else {
            format!("Interleaved {nf} fronts and {nb} backs ({placed} pages; counts differed, extra pages kept at end).")
        };
    });
    placed
}

/// Interleaves the first half of the current binder (fronts) with the second half (backs,
/// reversed when `reverse_backs` is true). Undoable via `Ctrl+Z`.
pub fn interleave_binder_halves(s: &mut State, reverse_backs: bool) -> usize {
    if s.pages.len() < 2 {
        return 0;
    }
    let mid = s.pages.len().div_ceil(2);
    let fronts: Vec<u64> = s.pages[..mid].iter().map(|p| p.id).collect();
    let backs: Vec<u64> = s.pages[mid..].iter().map(|p| p.id).collect();
    interleave_duplex_batches(s, &fronts, &backs, reverse_backs)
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
        let mut data = vec![65535; 100 * 100 * 4];
        for x in 0..100 {
            let at = (98 * 100 + x) * 4;
            data[at..at + 3].fill(0);
        }
        let original = Image16 { width: 100, height: 100, data, srgb: true };
        let req = ScanRequest {
            source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color,
            bit_depth: 8, area_mm: None,
        };
        let mut page = new_page(&mut s, original.clone(), req, String::new());
        let id = page.id;
        page.opts = None;
        page.marks.push(shinscan_image::Mark::WhiteArea([[0.0, 0.96], [1.0, 0.97], [1.0, 1.0], [0.0, 1.0]]));
        s.pages.push(page);
        render_now(&mut s, id);
        select(&mut s, 0);
        let export = crate::wide(&shown(&s).unwrap().image().unwrap());
        assert_eq!(export.size(), original.size());
        assert!(export.data.iter().all(|&x| x == 65535));
        assert_eq!(original.data[98 * 100 * 4], 0);
        duplicate_selected(&mut s);
        assert!(crate::brush::undo(&mut s));
        assert_eq!(crate::wide(&shown(&s).unwrap().image().unwrap()).data, original.data);
        assert_eq!(crate::wide(&s.pages[0].image().unwrap()).data, export.data);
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
    fn a_scan_setting_does_not_change_the_selected_page() {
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
        s.export_page_ids = None;
        assert_eq!(export_targets(&s).iter().map(|p| p.id).collect::<Vec<_>>(), vec![id1, id2]);

        // Single-page target selects ONLY page 2 and leaves the 2-page binder intact.
        s.export_page_ids = Some(vec![id2]);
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
                source: jobs::ExportSource::Ready(p.image().unwrap()),
                crop: p.crop,
                tone: p.tone,
                dpi_x: p.rendered_dpi().0,
                dpi_y: p.rendered_dpi().1,
                blended_sheet_mm: crate::page_state::blended_sheet_mm_for(p),
                sheet: None,
                redactions: p.redactions.clone(),
                parts: Vec::new(),
                source_path: p.original_file.clone(),
            })
            .collect();
        let out = {
            let developed: Vec<Vec<u16>> = ep
                .iter()
                .map(|p| {
                    let jobs::ExportSource::Ready(img) = &p.source else { unreachable!() };
                    shinscan_image::develop_rgb16(img, &p.tone)
                })
                .collect();
            let pdf_pages: Vec<shinscan_image::PdfPage> = ep
                .iter()
                .zip(&developed)
                .map(|(p, d)| {
                    let jobs::ExportSource::Ready(img) = &p.source else { unreachable!() };
                    shinscan_image::PdfPage { width: img.width, height: img.height, rgb16: d, dpi: p.dpi_x, sheet: p.sheet }
                })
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

    #[test]
    fn multi_selection_batch_rotate_duplicate_delete_and_reorder_undo_cleanly() {
        let mut s = crate::initial_state();
        let ids: Vec<u64> = (0..4)
            .map(|_| {
                let p = sheet(&mut s);
                let id = p.id;
                s.pages.push(p);
                render_now(&mut s, id);
                id
            })
            .collect();
        select_id(&mut s, ids[0]);
        select_range(&mut s, ids[2]);
        assert_eq!(selected_ids(&s), vec![ids[0], ids[1], ids[2]]);
        assert_eq!(selected_count(&s), 3);

        // Toggle off middle page with Ctrl+Click semantics.
        select_toggle(&mut s, ids[1]);
        assert_eq!(selected_ids(&s), vec![ids[0], ids[2]]);

        // Batch rotate rotates both selected pages in one undoable step.
        rotate(&mut s, 1);
        assert_eq!(s.pages.iter().map(|p| p.turns).collect::<Vec<_>>(), vec![1, 0, 1, 0]);
        assert!(crate::history::undo(&mut s));
        assert_eq!(s.pages.iter().map(|p| p.turns).collect::<Vec<_>>(), vec![0, 0, 0, 0]);

        // Multi-item reorder moves selected non-contiguous pages together to end and undoes cleanly.
        let move_ids = vec![ids[0].to_string(), ids[2].to_string()];
        reorder_pages(&mut s, &move_ids, 2);
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), vec![ids[1], ids[3], ids[0], ids[2]]);
        assert!(crate::history::undo(&mut s));
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), ids);

        // Batch duplicate + undo.
        duplicate_selected(&mut s);
        assert_eq!(s.pages.len(), 6);
        assert!(crate::history::undo(&mut s));
        assert_eq!(s.pages.len(), 4);

        // Batch delete + undo restores all removed pages.
        delete_selected(&mut s);
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), vec![ids[1], ids[3]]);
        assert!(crate::history::undo(&mut s));
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), ids);

        // Select all & Esc clears back to primary.
        select_all(&mut s);
        assert_eq!(selected_count(&s), 4);
        assert!(clear_multi_select(&mut s));
        assert_eq!(selected_count(&s), 1);
    }

    #[test]
    fn print_preparation_composites_embed_sheet_preserves_redactions_and_drag_out_is_lazy() {
        let mut s = crate::initial_state();
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 100,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let img = Image16 { width: 200, height: 100, data: vec![50_000; 200 * 100 * 4], srgb: true };
        let mut p = new_page(&mut s, img, req, "card.png".into());
        let id = p.id;
        p.opts = Some(PageOptions {
            paper: Some((210.0, 297.0)),
            sheet_mode: shinscan_image::SheetMode::Embed,
            ..Default::default()
        });
        p.redactions.push([0.0, 0.0, 0.5, 0.5]);
        s.pages.push(p);
        render_now(&mut s, id);
        select_id(&mut s, id);

        let ep = build_export_page(&s, &s.pages[0]).unwrap();
        let prepared = jobs::prepare_print_pages(&[ep], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(prepared.pages.len(), 1);
        assert_eq!(prepared.paper, rune::PaperSize::A4);
        assert_eq!(prepared.orientation, rune::PageOrientation::Portrait);
        let page0 = &prepared.pages[0];
        // A4 at 100 dpi ≈ 827 × 1169 px; top-left corner of sheet is white paper (255).
        assert!(page0.width() >= 820 && page0.height() >= 1160);
        assert_eq!(&page0.rgba()[0..4], &[255, 255, 255, 255], "sheet background must be white paper");
        // Verify burned redaction appears inside the centered item on the sheet (black pixels exist).
        let black_px = page0
            .rgba()
            .chunks_exact(4)
            .filter(|px| px[0] < 8 && px[1] < 8 && px[2] < 8 && px[3] == 255)
            .count();
        assert!(black_px > 2000, "burned redaction must appear in prepared print raster (got {black_px})");

        // Validate PrintJob encoding through Rune's print pipeline without launching an OS dialog.
        let pdf_bytes = rune::PrintJob::raster_pages(prepared.pages)
            .job_name("ShinScan test")
            .paper_size(prepared.paper)
            .orientation(prepared.orientation)
            .margins(rune::PrintMargins::none())
            .to_pdf()
            .unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-"), "PrintJob::to_pdf must produce valid PDF bytes");

        // Lazy drag-out PromisedFile carries a sanitized PDF promise.
        s.busy = Busy::Idle;
        let item = drag_out_item(&s, Some(&[id])).expect("drag item must be built");
        assert_eq!(item.promises().len(), 1);
        assert!(item.promises()[0].name().ends_with(".pdf"));
    }
}

/// Turns the selected page(s) by `quarters` × 90° (lossless; part of their recipe).
pub fn rotate(s: &mut State, quarters: i32) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    let ids = selected_ids(s);
    if ids.is_empty() {
        return;
    }
    let dir = if quarters.rem_euclid(4) == 3 { "turn left" } else { "turn right" };
    let label = if ids.len() == 1 {
        dir.to_owned()
    } else {
        format!("{dir} ({} pages)", ids.len())
    };
    crate::history::transaction(s, label, |s| {
        for &id in &ids {
            if let Some(p) = find_mut(s, id) {
                // From how it is seen now, even while its way up is still looked for.
                p.look_up = false;
                turn(p, quarters);
            }
            render(s, id);
        }
    });
}

/// Turns a page with everything placed on it; it needs a new render.
pub(crate) fn turn(p: &mut Page, quarters: i32) {
    p.turns = ((p.turns as i32 + quarters).rem_euclid(4)) as u8;
    for c in [&mut p.crop, &mut p.crop_aside].into_iter().flatten() {
        *c = shinscan_image::turn_crop(*c, quarters);
    }
    for m in p.marks.iter_mut().chain(&mut p.marks_aside) {
        *m = m.turned(quarters);
    }
    p.redactions = p.redactions.iter().map(|&b| shinscan_image::turn_crop(b, quarters)).collect();
    p.render_frame = p.render_frame.map(|f| f.turned(quarters));
    p.marked = None;
    p.marked_lease = None;
    p.marked_key = None;
}

/// Builds thumbnails that are missing or show an old tone (a few per frame: each is small).
/// Returns true when one changed.
pub fn update_thumbs(s: &mut State) -> bool {
    let mut built = 0;
    for p in s.pages.iter_mut() {
        if built >= 3 {
            break;
        }
        let Some(small) = &p.small else { continue };
        if p.thumb.as_ref().is_some_and(|(t, _)| *t == Some(p.tone)) {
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
        let rgba = developed_rgba(small, &p.tone);
        if let Some((tone, px)) = &mut p.thumb {
            *tone = Some(p.tone);
            px.set(small.width, small.height, rgba);
        } else {
            // Not the GPU-only kind: Rune can ask for those again and again, and the list flickers.
            p.thumb = Some((Some(p.tone), rune::Pixels::from_rgba(small.width, small.height, rgba)));
        }
        built += 1;
    }
    built > 0
}

pub(crate) fn developed_rgba(img: &Image16, tone: &Tone) -> Vec<u8> {
    let rgb = shinscan_image::develop_rgb16(img, tone);
    rgb.chunks_exact(3).flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255]).collect()
}

/// A page as it exports, its longer side at most `max` pixels. None while its pixels are on disk.
pub(crate) fn picture(p: &Page, max: u32, gray: bool) -> Option<rune::Pixels> {
    let mut small = p.image()?.reduce(max);
    if let Some(c) = p.crop {
        small = shinscan_image::crop_fraction(&small, c);
    }
    let mut rgba = developed_rgba(&small, &p.tone);
    if gray {
        for c in rgba.as_chunks_mut::<4>().0 {
            let y = ((c[0] as u32 * 54 + c[1] as u32 * 183 + c[2] as u32 * 19) >> 8) as u8;
            *c = [y, y, y, 255];
        }
    }
    Some(rune::Pixels::from_rgba(small.width, small.height, rgba))
}

/// Pages targeted by the active export flow (`Some(ids)` = those pages in binder order,
/// `None` = entire binder).
pub(crate) fn export_targets(s: &State) -> Vec<&Page> {
    match &s.export_page_ids {
        Some(ids) => s.pages.iter().filter(|p| ids.contains(&p.id)).collect(),
        None => s.pages.iter().collect(),
    }
}

/// Export: opens the Export dialog for every page (format, output resolution, color & depth).
pub fn export(s: &mut State, _tx: &mut Tx) {
    s.export_page_ids = None;
    start_export(s);
}

/// Export only the currently selected page(s) (without affecting other pages in the binder).
pub fn export_selected(s: &mut State, _tx: &mut Tx) {
    let ids = selected_ids(s);
    if ids.is_empty() {
        s.status = "Select a scanned page first to export it on its own.".into();
        return;
    }
    s.export_page_ids = Some(ids);
    start_export(s);
}

/// Prints all pages (or all selected pages when multiple pages are selected) via the native OS
/// print dialog (`Ctrl+P`).
pub fn print_all(s: &mut State) {
    let ids = selected_ids(s);
    if ids.len() > 1 {
        start_print(s, Some(ids));
    } else {
        start_print(s, None);
    }
}

/// Prints only the currently selected page(s) via the native OS print dialog (`Ctrl+Shift+P`).
pub fn print_selected(s: &mut State) {
    let ids = selected_ids(s);
    if ids.is_empty() {
        s.status = "Select a scanned page first to print it.".into();
        return;
    }
    start_print(s, Some(ids));
}

fn start_print(s: &mut State, only_ids: Option<Vec<u64>>) {
    if s.workers.closing || s.busy != Busy::Idle {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Move);
    let targets: Vec<&Page> = match &only_ids {
        Some(ids) => s.pages.iter().filter(|p| ids.contains(&p.id)).collect(),
        None => s.pages.iter().collect(),
    };
    if targets.is_empty() {
        s.status = "Nothing to print yet: scan or open some pages first.".into();
        return;
    }
    if let Some(p) = targets.iter().find(|p| !p.exportable(s)) {
        let num = s.pages.iter().position(|q| q.id == p.id).map_or(1, |i| i + 1);
        s.status = format!("Page {num} is still being prepared; print in a moment.");
        return;
    }
    crate::print_ui::begin(s, only_ids);
    crate::page_state::open_modal(s, crate::page_state::ActiveModal::PrintDialog);
}

/// Builds a lazy OS drag-out [`rune::DragItem`] for `only_ids` (`None` = all pages in the binder).
/// Never renders pixels until the user drops onto an external application.
pub(crate) fn drag_out_item(s: &State, only_ids: Option<&[u64]>) -> Option<rune::DragItem> {
    if matches!(s.busy, Busy::Scanning { .. } | Busy::Saving | Busy::Printing) || s.pages.is_empty() {
        return None;
    }
    let targets: Vec<&Page> = match only_ids {
        Some(ids) => s.pages.iter().filter(|p| ids.contains(&p.id)).collect(),
        None => s.pages.iter().collect(),
    };
    if targets.is_empty() || targets.iter().any(|p| !p.exportable(s)) {
        return None;
    }
    let pages: Vec<jobs::ExportPage> = targets.iter().map(|p| build_export_page(s, p)).collect::<Option<Vec<_>>>()?;
    let stem = if pages.len() == 1 && s.pages.len() > 1 {
        let num = s.pages.iter().position(|p| p.id == targets[0].id).map_or(1, |i| i + 1);
        format!("shinscan-p{num}")
    } else {
        "shinscan".to_owned()
    };
    jobs::drag_out_promised_file(pages, s.export_opts, &stem)
}

fn start_export(s: &mut State) {
    crate::page_state::set_tool(s, CanvasTool::Move);
    if s.busy != Busy::Idle {
        return;
    }
    let targets = export_targets(s);
    if targets.is_empty() {
        s.export_page_ids = None;
        s.status = "Nothing to export yet: scan or open some pages first.".into();
        return;
    }
    if let Some(p) = targets.iter().find(|p| !p.exportable(s)) {
        let num = s.pages.iter().position(|q| q.id == p.id).map_or(1, |i| i + 1);
        s.status = format!("Page {num} is still being prepared; export in a moment.");
        return;
    }
    s.export_keep.clear();
    crate::export_ui::begin(s);
    crate::page_state::open_modal(s, crate::page_state::ActiveModal::ExportDialog);
}

/// Forgets everything that was for one export only.
pub(crate) fn end_export(s: &mut State) {
    s.export_page_ids = None;
    s.export_keep.clear();
    s.export_flow = Default::default();
}

/// `path` with the format's extension. A dot in the name that starts no known one belongs to the name.
fn named_for(path: &Path, format: shinscan_image::ExportFormat) -> std::path::PathBuf {
    let known = path.extension().and_then(|e| e.to_str()).and_then(|e| shinscan_image::ExportFormat::from_key(&e.to_ascii_lowercase()));
    if known == Some(format) {
        return path.to_owned();
    }
    if known.is_some() {
        return path.with_extension(format.ext());
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".");
    name.push(format.ext());
    path.with_file_name(name)
}

/// Where the open export goes: the file picked with Change…, else the next free name in the
/// folder for scans.
pub(crate) fn export_dest(s: &State) -> std::path::PathBuf {
    let format = s.export_opts.format;
    if let Some((path, _)) = &s.export_flow.picked {
        return named_for(path, format);
    }
    let stem = &s.export_flow.stem;
    let page = s
        .export_page_ids
        .as_deref()
        .and_then(|ids| (ids.len() == 1 && s.pages.len() > 1).then_some(ids[0]))
        .and_then(|id| s.pages.iter().position(|p| p.id == id));
    let name = match page {
        Some(i) => format!("{stem}-p{}.{}", i + 1, format.ext()),
        None => format!("{stem}.{}", format.ext()),
    };
    crate::save_plan(s).folder.join(name)
}

/// The system's save dialog, for another name or folder than the usual one.
pub(crate) fn pick_export_dest(s: &mut State, tx: &mut Tx) {
    let dest = export_dest(s);
    let format = s.export_opts.format;
    let o = rune::FileDialogOptions {
        title: "Export to".into(),
        directory: dest.parent().filter(|d| d.is_dir()).map(Path::to_owned),
        file_name: dest.file_name().map(|n| n.to_string_lossy().into_owned()),
        ..Default::default()
    }
    .filter(format.filter_label(), &[format.ext()]);
    tx.save_file_with_filter(o, |s: &mut State, r, _: &mut Tx| match r {
        Ok(Some(choice)) => {
            // The system has asked before it hands out the name of a file that exists.
            let replace = choice.path.is_file();
            s.export_flow.picked = Some((choice.path, replace));
        }
        Ok(None) => {}
        Err(e) => s.status = format!("Couldn't open the save dialog: {e}"),
    });
}

/// Starts the export the dialog describes.
pub(crate) fn export_now(s: &mut State) {
    let opts = s.export_opts;
    #[cfg(any(debug_assertions, feature = "dev-tools"))]
    if let Some(dest) = std::env::var_os("SHINSCAN_EXPORT_DEST").filter(|v| !v.is_empty()).map(std::path::PathBuf::from) {
        s.export_flow = Default::default();
        export_to(s, dest, opts);
        return;
    }
    // Something else may have taken the name since the dialog opened.
    let plan = crate::save_plan(s);
    s.export_flow.stem = jobs::next_stem(&plan.folder, &plan.pattern);
    let dest = export_dest(s);
    let confirmed = s.export_flow.picked.take().filter(|(path, replace)| *replace && *path == dest).map(|(path, _)| path);
    s.export_flow = Default::default();
    export_with_consent(s, dest, opts, confirmed);
}

/// Exports targeted pages (all pages, or the selected page(s) when `s.export_page_ids` is set)
/// to `path` using the validated [`shinscan_image::ExportOptions`].
pub fn export_to(s: &mut State, path: std::path::PathBuf, opts: shinscan_image::ExportOptions) {
    export_with_consent(s, path, opts, None);
}

/// Builds an [`jobs::ExportPage`] for `p`, using its resident rendered/marked buffer when
/// present or a deferred reload-and-render descriptor when evicted to verified backing.
pub(crate) fn build_export_page(s: &State, p: &Page) -> Option<jobs::ExportPage> {
    let source = if let Some(img) = p.image() {
        jobs::ExportSource::Ready(img)
    } else {
        let rec = s.captures.get(p.capture_id)?;
        if !rec.is_resident() && !rec.backing.is_reloadable() {
            return None;
        }
        jobs::ExportSource::Deferred {
            resident: rec.resident.clone(),
            backing: rec.backing.clone(),
            size: rec.size,
            srgb: rec.srgb,
            region: p.region,
            opts: p.opts,
            turns: p.turning(),
            dpi: p.dpi(),
            axes: (p.source_meta.dpi_x, p.source_meta.dpi_y),
            fed_trim_mm: fed_trim_mm_for(s, p),
            marks: p.marks.clone(),
            invert: p.tone.invert,
        }
    };
    Some(jobs::ExportPage {
        source,
        crop: p.crop,
        tone: p.tone,
        dpi_x: p.rendered_dpi().0,
        dpi_y: p.rendered_dpi().1,
        blended_sheet_mm: crate::page_state::blended_sheet_mm_for(p),
        sheet: crate::page_state::pdf_sheet_for(p),
        redactions: p.redactions.clone(),
        parts: crate::sides::parts(p),
        source_path: p.original_file.clone(),
    })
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
        s.export_page_ids = None;
        s.status = err;
        return;
    }
    let single_num = s
        .export_page_ids
        .as_deref()
        .and_then(|ids| (ids.len() == 1).then_some(ids[0]))
        .and_then(|id| s.pages.iter().position(|p| p.id == id).map(|i| i + 1));
    let targets = export_targets(s);
    if targets.is_empty() || targets.iter().any(|p| !p.exportable(s)) {
        s.export_page_ids = None;
        s.status = "A page is still updating. Export when the preview is ready.".into();
        return;
    }
    let icc_profiles: Vec<Option<Arc<[u8]>>> = targets.iter().map(|p| p.source_meta.icc_profile.clone()).collect();
    let Some(pages): Option<Vec<jobs::ExportPage>> = targets.into_iter().map(|p| build_export_page(s, p)).collect() else {
        s.export_page_ids = None;
        s.status = "A page's source pixels are unavailable for export.".into();
        return;
    };
    let count = pages.len();
    s.export_page_ids = None;
    s.busy = Busy::Saving;
    s.status = match single_num {
        Some(num) if s.pages.len() > 1 => format!("Exporting page {num}…"),
        _ => format!("Exporting {count} page{}…", if count == 1 { "" } else { "s" }),
    };
    let protected = s.pages.iter().chain(&s.skipped_blanks)
        .flat_map(|p| std::iter::once(p).chain(&p.sides))
        .filter_map(|p| p.original_file.clone())
        .chain(s.original_saves.values().filter_map(|state| match state {
            crate::OriginalSaveState::Verified(receipt) => Some(receipt.path.clone()),
            _ => None,
        }))
        .chain(s.opened_from.values().cloned())
        .collect();
    let policy = jobs::ExportPolicy { protected, confirmed, memory: Some(s.budgets.cpu.clone()), icc_profiles };
    s.cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    s.workers.export = Some(jobs::export(pages, path, opts, std::mem::take(&mut s.export_keep), policy, s.cancel.clone()));
}

/// Asks for files from anywhere: another program, person or computer. They become pages, and
/// are never changed themselves.
pub fn open_dialog(s: &mut State, tx: &mut Tx) {
    let o = rune::FileDialogOptions { title: "Open images or PDFs".into(), ..Default::default() }.filter("Images and PDFs", &OPENABLE).filter("PDF", &["pdf"]).filter("Images", &OPENABLE[1..]);
    let _ = s;
    tx.open_files(o, |s: &mut State, r, _: &mut Tx| match r {
        Ok(Some(paths)) if !paths.is_empty() => {
            crate::earlier::close(s);
            open_files(s, &paths);
        }
        Ok(_) => {}
        Err(e) => s.status = format!("Couldn't open the file dialog: {e}"),
    });
}

/// Adds an image file (PNG, JPEG, BMP, TIFF — single or multi-page — WebP, AVIF, HEIC, or JXL)
/// as page(s), reading header DPI, bit depth, color model, and embedded ICC profile.
pub fn open_file(s: &mut State, path: &Path, override_dpi: Option<u32>, now: bool) -> Result<(), String> {
    if is_pdf(path) {
        s.status = format!("Opening {}…", path.file_name().unwrap_or_default().to_string_lossy());
        jobs::open_files_ordered(vec![path.to_path_buf()], None);
        return Ok(());
    }
    if is_tiff(path) {
        let count = shinscan_image::tiff_page_count(path)?;
        if count > 1 {
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            for idx in 0..count {
                let (original, mut meta) = shinscan_image::load_tiff_native_page(path, idx)?;
                if let Some(d) = override_dpi.filter(|&d| d > 0) {
                    meta.dpi_x = d as f32;
                    meta.dpi_y = d as f32;
                    meta.dpi_provenance = shinscan_image::DpiProvenance::Confirmed;
                }
                let name = format!("{file} · page {} of {count}", idx + 1);
                add_opened_page_with_meta(s, original, meta, path, name, false, now, Some(idx));
            }
            return Ok(());
        }
    }
    let (original, mut meta) = jobs::load_image(path)?;
    if let Some(d) = override_dpi.filter(|&d| d > 0) {
        meta.dpi_x = d as f32;
        meta.dpi_y = d as f32;
        meta.dpi_provenance = shinscan_image::DpiProvenance::Confirmed;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    add_opened_with_meta(s, original, meta, path, name, false, now);
    Ok(())
}

/// Files Open and dropping accept.
pub const OPENABLE: [&str; 12] = [
    "pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "webp", "avif", "heic", "heif", "jxl",
];

pub fn is_pdf(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

pub fn is_tiff(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
}

/// Opens several files in exact drop order off the UI thread (images and PDFs mixed). A copy
/// goes to the originals when those are kept, so they can be found and edited again later.
pub fn open_files(s: &mut State, paths: &[std::path::PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let n = paths.len();
    s.status = if n == 1 {
        format!("Opening {}…", paths[0].file_name().unwrap_or_default().to_string_lossy())
    } else {
        format!("Opening {n} files…")
    };
    s.show_opened = true;
    let keep = s.panel.get::<bool>(crate::options::KEEP).unwrap_or(false);
    jobs::open_files_ordered(paths.to_vec(), keep.then(|| crate::options::resolved_originals_folder(&s.panel)));
}

/// Whether an image file is a raw scan, to be set up like a new one: an original ShinScan kept, or
/// a whole sheet or scanner glass at a resolution the file states. Photos, cut-out items and
/// pictures of unknown size open as they are.
pub(crate) fn is_scan(path: &Path, size: (u32, u32), meta: &shinscan_image::SourceFacts) -> bool {
    if path.file_stem().is_some_and(|n| n.to_string_lossy().ends_with("-original")) {
        return true;
    }
    let known = meta.dpi_provenance != shinscan_image::DpiProvenance::Assumed && meta.dpi() >= 100.0;
    let (w, h) = (size.0 as f32 / meta.dpi_x * 25.4, size.1 as f32 / meta.dpi_y * 25.4);
    let (short, long) = (w.min(h), w.max(h));
    // A4, Letter and Legal with the glass around them, then A3 and Tabloid.
    known && ((205.0..222.0).contains(&short) && (270.0..362.0).contains(&long) || (275.0..310.0).contains(&short) && (415.0..440.0).contains(&long))
}

/// Has `page` set up like a new scan by its first render, as the type it had before if that is known.
pub(crate) fn like_a_new_scan(page: &mut Page, known: Option<crate::identify::Kind>) {
    page.auto_identify = page.req.source != Source::Film;
    page.look_up = page.auto_identify;
    page.known_kind = known;
}

/// Adds an opened image (a file, or a rendered PDF page) with its trustworthy [`SourceFacts`].
/// `scan` sets it up like a new scan.
pub fn add_opened_with_meta(s: &mut State, original: NativeImage, meta: shinscan_image::SourceFacts, path: &Path, name: String, scan: bool, now: bool) {
    add_opened_page_with_meta(s, original, meta, path, name, scan, now, None);
}

/// Like [`add_opened_with_meta`], recording an optional multi-page TIFF IFD index for reload.
#[allow(clippy::too_many_arguments)]
pub fn add_opened_page_with_meta(
    s: &mut State,
    original: NativeImage,
    meta: shinscan_image::SourceFacts,
    path: &Path,
    name: String,
    scan: bool,
    now: bool,
    page_index: Option<usize>,
) {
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
    let mut page = new_page_of(s, original, req, Arc::new(meta), name);
    page.original_file = Some(path.to_path_buf());
    page.offer = Some(Default::default());
    if scan {
        like_a_new_scan(&mut page, None);
    }
    if !is_pdf(path) {
        if let Some(rec) = s.captures.get_mut(page.capture_id) {
            let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
            rec.backing = crate::capture::BackingState::OpenedFile {
                path: path.to_path_buf(),
                bytes,
                page_index,
            };
        }
    }
    let id = page.id;
    s.pages.push(page);
    if now {
        render_now(s, id);
    } else {
        render(s, id);
    }
    // Of several files the first is shown, as with several scans. The list would jump otherwise.
    if now || std::mem::take(&mut s.show_opened) {
        select(s, s.pages.len() - 1);
        s.panel_tab = crate::workspace::IDENTIFY;
    }
}

/// Detects an open two-page book spread on the shown page, splits it along its center gutter,
/// levels the binding spine shadow, gently flattens baseline curl, and replaces the spread with
/// Left and Right pages inside a single undoable transaction (`Ctrl+Z` restores the spread).
pub(crate) fn split_book_spread(s: &mut State) {
    let Some(i) = selected_index(s) else { return };
    let (cap_id, dpi, req, meta, name, orig_file, tone, opts) = {
        let p = &s.pages[i];
        (
            p.capture_id,
            p.dpi(),
            p.req.clone(),
            p.source_meta.clone(),
            p.name.clone(),
            p.original_file.clone(),
            p.tone,
            p.opts,
        )
    };
    let Ok(res) = ensure_resident_sync(s, cap_id) else {
        s.status = "Reloading page pixels before splitting…".into();
        return;
    };
    let Ok(full) = res.native.to_rgba16() else {
        s.status = "Not enough memory to split this spread.".into();
        return;
    };
    let Some(spread) = shinscan_image::detect_book_spread(&full, dpi) else {
        s.status = "No open book spine detected on this page.".into();
        return;
    };
    let (left, right) = shinscan_image::split_book_spread(&full, &spread, dpi);
    let left_native = NativeImage::from_rgba16_with_facts(&left, &meta);
    let right_native = NativeImage::from_rgba16_with_facts(&right, &meta);
    let left_name = if name.is_empty() { "Left page".to_owned() } else { format!("{name} (L)") };
    let right_name = if name.is_empty() { "Right page".to_owned() } else { format!("{name} (R)") };

    crate::history::transaction(s, "split book spread", |s| {
        let mut p_left = new_page_of(s, left_native, req.clone(), meta.clone(), left_name);
        let mut p_right = new_page_of(s, right_native, req.clone(), meta.clone(), right_name);
        for p in [&mut p_left, &mut p_right] {
            p.tone = tone;
            p.opts = opts;
            p.original_file = orig_file.clone();
            p.kind = crate::identify::Kind::Document;
        }
        let ids = [p_left.id, p_right.id];
        s.pages.splice(i..=i, [p_left, p_right]);
        for id in ids {
            render(s, id);
        }
        select(s, i);
        s.status = "Split open book spread into left and right pages (spine shadow leveled). Ctrl+Z to undo.".into();
    });
    s.prune_unreferenced_captures();
}

#[cfg(test)]
mod duplex_tests {
    use super::*;
    use shinscan_devices::ColorMode;

    fn add_dummy(s: &mut State, name: &str) -> u64 {
        let req = ScanRequest { source: Source::Adf, resolution: 300, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let img = Image16 { width: 4, height: 4, data: vec![65535; 64], srgb: true };
        let meta = Arc::new(shinscan_image::SourceFacts::confirmed(300.0, 8, shinscan_image::SourceColorModel::Rgb, "test"));
        let p = new_page_of(s, NativeImage::from_rgba16_with_facts(&img, &meta), req, meta, name.into());
        let id = p.id;
        s.pages.push(p);
        id
    }

    #[test]
    fn simplex_adf_duplex_interleave_reverses_backs_and_undoes_cleanly() {
        let mut s = crate::initial_state();
        let f1 = add_dummy(&mut s, "F1");
        let f2 = add_dummy(&mut s, "F2");
        let f3 = add_dummy(&mut s, "F3");
        let b3 = add_dummy(&mut s, "B3");
        let b2 = add_dummy(&mut s, "B2");
        let b1 = add_dummy(&mut s, "B1");

        let placed = interleave_duplex_batches(&mut s, &[f1, f2, f3], &[b3, b2, b1], true);
        assert_eq!(placed, 6);
        let names: Vec<&str> = s.pages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["F1", "B1", "F2", "B2", "F3", "B3"]);

        // Undo restores the exact pre-interleave page order; Redo re-interleaves.
        assert!(crate::history::undo(&mut s));
        let names_undo: Vec<&str> = s.pages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names_undo, vec!["F1", "F2", "F3", "B3", "B2", "B1"]);
        assert!(crate::history::redo(&mut s));
        let names_redo: Vec<&str> = s.pages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names_redo, vec!["F1", "B1", "F2", "B2", "F3", "B3"]);
    }

    #[test]
    fn duplex_interleave_handles_uneven_counts_and_binder_halves() {
        let mut s = crate::initial_state();
        add_dummy(&mut s, "F1");
        add_dummy(&mut s, "F2");
        add_dummy(&mut s, "F3");
        add_dummy(&mut s, "B2");
        add_dummy(&mut s, "B1");

        let placed = interleave_binder_halves(&mut s, true);
        assert_eq!(placed, 5);
        let names: Vec<&str> = s.pages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["F1", "B1", "F2", "B2", "F3"]);
    }

    fn count_red_pixels(img: &NativeImage) -> usize {
        let full = img.to_rgba16().unwrap();
        full.data
            .chunks_exact(4)
            .filter(|px| px[0] > 50_000 && px[1] < 10_000 && px[2] < 10_000)
            .count()
    }

    #[test]
    fn redactions_and_marks_stay_pixel_locked_across_embed_blend_position_rotation_and_undo() {
        // Scenario A: Fitted item (500 × 700 px at 75 dpi = 169.3 × 237.1 mm) centered on A4 (620 × 877 px).
        // `region: Some(...)` ensures `fitted = true` so Blend centers the item via `place_on_sheet_axes`.
        let (w, h) = (500u32, 700u32);
        let mut data = vec![65_535u16; w as usize * h as usize * 4];
        // Crisp dark border inside the item.
        for y in 20..680usize {
            for x in [20usize, 479usize] {
                let o = (y * w as usize + x) * 4;
                data[o] = 0; data[o + 1] = 0; data[o + 2] = 0;
            }
        }
        // Bright red "SECRET" stripe strictly inside item rows 220..240, cols 50..420.
        for y in 220..240usize {
            for x in 50..420usize {
                let o = (y * w as usize + x) * 4;
                data[o] = 65_535;
                data[o + 1] = 0;
                data[o + 2] = 0;
            }
        }

        let mut s = crate::initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 75, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let meta = Arc::new(shinscan_image::SourceFacts::confirmed(75.0, 8, shinscan_image::SourceColorModel::Rgb, "test"));
        let mut p = new_page_of(&mut s, NativeImage::from_rgba16_with_facts(&Image16 { width: w, height: h, data, srgb: true }, &meta), req.clone(), meta.clone(), "doc".into());
        p.region = Some(shinscan_image::Item { center: [w as f32 / 2.0, h as f32 / 2.0], size: [w as f32, h as f32], angle_deg: 0.0 });
        p.opts = Some(PageOptions {
            paper: Some((210.0, 297.0)),
            sheet_mode: shinscan_image::SheetMode::Blend,
            sheet_align: shinscan_image::SheetAlign::Center,
            ..crate::page_state::blank_options(Source::Flatbed, shinscan_image::ItemProfile::Automatic)
        });
        let id = p.id;
        s.pages.push(p);
        select_id(&mut s, id);

        // 1. Render in Blend ("The whole sheet"): 210 × 297 mm at 75 dpi = 620 × 877 px.
        render_now(&mut s, id);
        let (bw, bh) = find(&s, id).unwrap().rendered.as_ref().unwrap().size();
        assert_eq!((bw, bh), (620, 877));
        let rf_blend = find(&s, id).unwrap().render_frame.expect("blend render frame");
        let (ox, oy) = rf_blend.offset_px;
        assert!(ox > 0.0 && oy > 0.0, "centered blend must have positive sheet margins: {:?}", rf_blend);

        // Place a redaction box tightly around the red SECRET stripe in Blend coordinates (with 2 px margin).
        let r_blend = [
            (ox + 48.0) / bw as f32,
            (oy + 218.0) / bh as f32,
            (ox + 422.0) / bw as f32,
            (oy + 242.0) / bh as f32,
        ];
        {
            let cpu = s.budgets.cpu.clone();
            let p = find_mut(&mut s, id).unwrap();
            p.redactions.push(r_blend);
            remark_in(p, &cpu);
        }
        assert_eq!(count_red_pixels(&find(&s, id).unwrap().image().unwrap()), 0, "baseline Blend redaction must cover 100% of red stripe");

        // 2. Toggle to Embed ("Just the item"): redaction MUST remap cleanly and still cover 100% of red stripe!
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetMode(shinscan_image::SheetMode::Embed));
        render_now(&mut s, id);
        let p_embed = find(&s, id).unwrap();
        let (ew, eh) = p_embed.rendered.as_ref().unwrap().size();
        assert_eq!((ew, eh), (500, 700));
        assert_eq!(count_red_pixels(&p_embed.image().unwrap()), 0, "Embed redaction drifted off the SECRET stripe!");
        // Physical box width/height in pixels must stay invariant (374 × 24 px, not shrunk!).
        let r_em = p_embed.redactions[0];
        let em_w_px = (r_em[2] - r_em[0]) * ew as f32;
        let em_h_px = (r_em[3] - r_em[1]) * eh as f32;
        assert!((em_w_px - 374.0).abs() < 0.5, "redaction width drifted: {em_w_px}");
        assert!((em_h_px - 24.0).abs() < 0.5, "redaction height drifted: {em_h_px}");

        // 3. Toggle back to Blend ("The whole sheet") + change Position to TopLeft: still 0 leaked red pixels!
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetMode(shinscan_image::SheetMode::Blend));
        render_now(&mut s, id);
        assert_eq!(count_red_pixels(&find(&s, id).unwrap().image().unwrap()), 0, "Blend round-trip drifted!");

        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetAlign(shinscan_image::SheetAlign::TopLeft));
        render_now(&mut s, id);
        assert_eq!(count_red_pixels(&find(&s, id).unwrap().image().unwrap()), 0, "TopLeft align shift drifted!");

        // 4. Turn 90° clockwise and toggle Blend -> Embed -> Blend: still 0 leaked red pixels!
        turn(find_mut(&mut s, id).unwrap(), 1);
        render_now(&mut s, id);
        assert_eq!(count_red_pixels(&find(&s, id).unwrap().image().unwrap()), 0, "90° turn drifted!");
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetMode(shinscan_image::SheetMode::Embed));
        render_now(&mut s, id);
        assert_eq!(count_red_pixels(&find(&s, id).unwrap().image().unwrap()), 0, "Embed after 90° turn drifted!");

        // 5. Undo back to Blend and verify 0 leaked red pixels!
        assert!(crate::history::undo(&mut s));
        render_now(&mut s, id);
        assert_eq!(count_red_pixels(&find(&s, id).unwrap().image().unwrap()), 0, "Undo back to Blend drifted!");

        // Scenario B: Unfitted full flatbed page (620 × 877 px = A4 at 75 dpi) where Blend frames
        // the full sheet (620 × 877) while Embed trims to `item_hint` (smaller bounds with non-zero
        // origin) — the exact bug reported when toggling "The whole sheet" vs "Just the item"!
        let (fw, fh) = (620u32, 877u32);
        let mut fdata = vec![65_535u16; fw as usize * fh as usize * 4];
        // Draw page content spanning x=45..575, y=60..815 (>70% of A4 so Blend returns Placement::Framed).
        for y in 60..815usize {
            for x in [45usize, 574usize] {
                let o = (y * fw as usize + x) * 4;
                fdata[o] = 0; fdata[o + 1] = 0; fdata[o + 2] = 0;
            }
        }
        // Bright red SECRET stripe at x=80..520, y=270..295.
        for y in 270..295usize {
            for x in 80..520usize {
                let o = (y * fw as usize + x) * 4;
                fdata[o] = 65_535;
                fdata[o + 1] = 0;
                fdata[o + 2] = 0;
            }
        }
        let p2 = new_page_of(&mut s, NativeImage::from_rgba16_with_facts(&Image16 { width: fw, height: fh, data: fdata, srgb: true }, &meta), req, meta, "unfitted".into());
        let id2 = p2.id;
        s.pages.push(p2);
        select_id(&mut s, id2);
        // Start raw (`opts: None`), render, draw redaction, then set A4 + toggle Embed <-> Blend!
        render_now(&mut s, id2);
        {
            let cpu = s.budgets.cpu.clone();
            let p = find_mut(&mut s, id2).unwrap();
            p.redactions.push([78.0 / fw as f32, 268.0 / fh as f32, 522.0 / fw as f32, 297.0 / fh as f32]);
            remark_in(p, &cpu);
        }
        assert_eq!(count_red_pixels(&find(&s, id2).unwrap().image().unwrap()), 0);
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetPaper(Some((210.0, 297.0))));
        render_now(&mut s, id2);
        let p2_em = find(&s, id2).unwrap();
        let (em2_w, em2_h) = p2_em.rendered.as_ref().unwrap().size();
        assert!(em2_w < fw && em2_h < fh, "unfitted Embed must trim to detected item: ({em2_w}, {em2_h})");
        assert_eq!(count_red_pixels(&p2_em.image().unwrap()), 0, "unfitted raw->Embed redaction drifted!");
        // Exact pixel width (444 px) must be preserved when switching Embed <-> Blend!
        let r2_em = p2_em.redactions[0];
        assert!(((r2_em[2] - r2_em[0]) * em2_w as f32 - 444.0).abs() < 1.0);
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetMode(shinscan_image::SheetMode::Blend));
        render_now(&mut s, id2);
        assert_eq!(find(&s, id2).unwrap().rendered.as_ref().unwrap().size(), (620, 877));
        assert_eq!(count_red_pixels(&find(&s, id2).unwrap().image().unwrap()), 0, "unfitted Embed->Blend redaction drifted!");
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetMode(shinscan_image::SheetMode::Embed));
        render_now(&mut s, id2);
        assert_eq!(count_red_pixels(&find(&s, id2).unwrap().image().unwrap()), 0, "unfitted Blend->Embed redaction drifted!");
    }

    #[test]
    fn whole_sheet_blend_exports_full_sheet_pdf_image_without_embedded_subimage() {
        // 500 × 700 px fitted item at 75 dpi with content only in the inner ~30% (large white margins,
        // far below the old 90% silent white-margin crop threshold).
        let (w, h) = (500u32, 700u32);
        let mut data = vec![65_535u16; w as usize * h as usize * 4];
        for y in 200..480usize {
            for x in 120..380usize {
                let o = (y * w as usize + x) * 4;
                data[o] = 5_000;
                data[o + 1] = 10_000;
                data[o + 2] = 40_000;
            }
        }
        let mut s = crate::initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 75, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let meta = Arc::new(shinscan_image::SourceFacts::confirmed(75.0, 8, shinscan_image::SourceColorModel::Rgb, "test"));
        let mut p = new_page_of(&mut s, NativeImage::from_rgba16_with_facts(&Image16 { width: w, height: h, data, srgb: true }, &meta), req, meta, "doc".into());
        p.region = Some(shinscan_image::Item { center: [w as f32 / 2.0, h as f32 / 2.0], size: [w as f32, h as f32], angle_deg: 0.0 });
        p.opts = Some(PageOptions {
            paper: Some((210.0, 297.0)),
            sheet_mode: shinscan_image::SheetMode::Blend,
            sheet_align: shinscan_image::SheetAlign::Center,
            ..crate::page_state::blank_options(Source::Flatbed, shinscan_image::ItemProfile::Automatic)
        });
        let id = p.id;
        s.pages.push(p);
        select_id(&mut s, id);
        render_now(&mut s, id);

        let dir = std::env::temp_dir().join(format!("shinscan-blend-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let policy = jobs::ExportPolicy::default();
        let opts = shinscan_image::ExportOptions { format: shinscan_image::ExportFormat::Pdf, ..Default::default() };

        // Export in Blend ("The whole sheet"): image XObject MUST cover the full 620 × 877 A4 sheet at 0 0 cm!
        let blend_ep = build_export_page(&s, find(&s, id).unwrap()).unwrap();
        assert!(blend_ep.sheet.is_none());
        let blend_pdf = dir.join("whole_sheet.pdf");
        jobs::write_export_protected(&[blend_ep], &blend_pdf, opts, &[], &cancel, &policy).unwrap();
        let blend_bytes = std::fs::read(&blend_pdf).unwrap();
        let blend_str = String::from_utf8_lossy(&blend_bytes);
        assert!(blend_str.contains("/Width 620 /Height 877"), "Blend PDF must emit full-sheet 620×877 image, not cropped sub-image: {}", &blend_str[..blend_str.len().min(900)]);
        assert!(blend_str.contains("0.000 0.000 cm /Im0 Do"), "Blend PDF must draw full-sheet image at origin (0, 0)");

        // Switch to Embed ("Just the item"): image XObject MUST match exact 500 × 700 item placed inside A4 MediaBox!
        crate::page_state::edit_page(&mut s, crate::page_state::PageEdit::SetSheetMode(shinscan_image::SheetMode::Embed));
        render_now(&mut s, id);
        let embed_ep = build_export_page(&s, find(&s, id).unwrap()).unwrap();
        assert!(embed_ep.sheet.is_some());
        let embed_pdf = dir.join("just_item.pdf");
        jobs::write_export_protected(&[embed_ep], &embed_pdf, opts, &[], &cancel, &policy).unwrap();
        let embed_bytes = std::fs::read(&embed_pdf).unwrap();
        let embed_str = String::from_utf8_lossy(&embed_bytes);
        assert!(embed_str.contains("/Width 500 /Height 700"), "Embed PDF must emit exact 500×700 item image (not shrunk to inner ink)");
        assert!(!embed_str.contains("0.000 0.000 cm /Im0 Do"), "Embed PDF must offset item inside A4 sheet");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
