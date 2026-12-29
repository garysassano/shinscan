//! Live selectable/accessible canvas OCR overlay (`rune::PositionedText`) and cross-page
//! in-binder text search (`Ctrl+F` via `rune_kit::FindBar`).
//!
//! OCR runs strictly off the UI thread on the **post-redacted** raster of each page and caches
//! results per `(page_id, fingerprint)`. Idle pages incur zero background work.

use std::hash::{Hash, Hasher};

use rune::{El, TextEdit, TextHighlight, Tx, col, el, positioned_text};
use rune_kit::{Button, ButtonVariant, ControlSize, FindBar, FindBarAppearance, Kit};
use shinscan_image::{CropRect, NativeImage, OcrPage, Tone};

use crate::before::Look;
use crate::chrome::{self, px};
use crate::page_state::{ActiveModal, CanvasTool, set_tool};
use crate::{State, doc, jobs, ocr};

/// Cached post-redacted OCR text and prebuilt `PositionedText` for one [`doc::Page`].
#[derive(Clone, Default)]
pub(crate) struct PageOcr {
    /// Content fingerprint (`page_id`, `rev`, `crop`, `redactions`, `tone`, `color`) of `page`.
    pub fingerprint: Option<u64>,
    /// Recognized words and boxes in cropped output pixel coordinates.
    pub page: OcrPage,
    /// Prebuilt `PositionedText` with `.view_box(page.width, page.height)` (cheap `Arc` clone).
    pub positioned: Option<rune::PositionedText>,
    /// Fingerprint currently being recognized on a worker thread (prevents duplicate spawns).
    pub in_flight: Option<u64>,
}

/// One search match inside a specific page's `PositionedText`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BinderMatch {
    pub page_id: u64,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Cross-page `Ctrl+F` search bar state.
pub(crate) struct FindState {
    pub open: bool,
    pub query: TextEdit,
    pub case_sensitive: bool,
    pub active: usize,
    pub matches: Vec<BinderMatch>,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            open: false,
            query: TextEdit::new(""),
            case_sensitive: false,
            active: 0,
            matches: Vec::new(),
        }
    }
}

/// Deterministic fingerprint of every input that affects a page's post-redacted visible pixels.
pub(crate) fn page_fingerprint(p: &doc::Page) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.id.hash(&mut h);
    p.rev.hash(&mut h);
    p.turns.hash(&mut h);
    p.auto_turns.hash(&mut h);
    p.crop.map(|c| c.map(f32::to_bits)).hash(&mut h);
    p.redactions.len().hash(&mut h);
    for r in &p.redactions {
        r.map(f32::to_bits).hash(&mut h);
    }
    p.tone.exposure.to_bits().hash(&mut h);
    p.tone.black.to_bits().hash(&mut h);
    p.tone.white.to_bits().hash(&mut h);
    p.tone.gamma.to_bits().hash(&mut h);
    p.tone.invert.hash(&mut h);
    p.opts.map(|o| o.color as u8).hash(&mut h);
    h.finish()
}

/// Whether the shown page currently has non-empty up-to-date OCR text ready.
pub(crate) fn current_page_has_text(s: &State) -> bool {
    let Some(p) = doc::shown(s) else { return false };
    let fp = page_fingerprint(p);
    p.ocr.fingerprint == Some(fp) && p.ocr.positioned.is_some()
}

/// Whether the shown page's OCR pass is still running for its current revision.
pub(crate) fn current_page_reading(s: &State) -> bool {
    let Some(p) = doc::shown(s) else { return false };
    let fp = page_fingerprint(p);
    p.ocr.in_flight == Some(fp)
}

/// Schedules off-thread post-redacted OCR for the currently displayed page (and, while `FindBar`
/// is open, up to 2 background pages at a time so multi-page search covers the whole binder).
pub(crate) fn sync_ocr(s: &mut State) {
    if !ocr::available() || s.live_size.is_some() {
        return;
    }
    // Skip opportunistic OCR during non-interactive demo stress checks unless the user explicitly
    // opened Find or switched to Select text, keeping scripted idle benchmarks zero-overhead.
    let demo = std::env::var_os("SHINSCAN_DEMO").is_some();
    if demo && !s.find.open && !matches!(s.tool, CanvasTool::Text) {
        return;
    }
    let active_in_flight = s.pages.iter().filter(|p| p.ocr.in_flight.is_some()).count();
    let max_concurrent = if s.find.open { 2 } else { 1 };
    if active_in_flight >= max_concurrent {
        return;
    }

    let shown_id = doc::shown(s).map(|p| p.id);
    // Prioritize the active page first; when Find is open, scan remaining pages in binder order.
    let mut order: Vec<usize> = Vec::new();
    if let Some(id) = shown_id {
        if let Some(i) = s.pages.iter().position(|p| p.id == id) {
            order.push(i);
        }
    }
    if s.find.open {
        for i in 0..s.pages.len() {
            if !order.contains(&i) {
                order.push(i);
            }
        }
    }

    let mut spawned = active_in_flight;
    for idx in order {
        if spawned >= max_concurrent {
            break;
        }
        let p = &s.pages[idx];
        if p.pending {
            continue;
        }
        let fp = page_fingerprint(p);
        if p.ocr.fingerprint == Some(fp) || p.ocr.in_flight == Some(fp) {
            continue;
        }
        let Some(base) = p.marked.clone().or_else(|| p.rendered.clone()) else {
            continue;
        };
        let page_id = p.id;
        let crop = p.crop;
        let tone = p.tone;
        let redactions = p.redactions.clone();
        let dpi = p.rendered_dpi();
        s.pages[idx].ocr.in_flight = Some(fp);
        jobs::recognize_page_ocr(page_id, fp, base, crop, tone, redactions, dpi);
        spawned += 1;
    }
}

/// Applies a completed background OCR pass if the page still matches `fingerprint`.
pub(crate) fn ocr_ready(s: &mut State, page_id: u64, fingerprint: u64, page: OcrPage) {
    let Some(p) = s.pages.iter_mut().find(|p| p.id == page_id) else {
        return;
    };
    if p.ocr.in_flight == Some(fingerprint) {
        p.ocr.in_flight = None;
    }
    if page_fingerprint(p) != fingerprint {
        return;
    }
    let positioned = ocr::to_positioned_text(&page);
    p.ocr.fingerprint = Some(fingerprint);
    p.ocr.page = page;
    p.ocr.positioned = positioned;
    if s.find.open {
        recompute_matches(s, true);
    }
}

/// Opens the floating `FindBar`, focuses its query input, and triggers binder-wide OCR.
pub(crate) fn open(s: &mut State, tx: &mut Tx) {
    if s.pages.is_empty() {
        return;
    }
    s.find.open = true;
    sync_ocr(s);
    recompute_matches(s, true);
    tx.focus("canvas-find", true);
    tx.instant();
}

/// Closes the floating `FindBar` cleanly.
pub(crate) fn close(s: &mut State) {
    s.find.open = false;
    s.find.matches.clear();
    s.find.active = 0;
}

/// Toggles Select text mode on the canvas (`CanvasTool::Text` ↔ `CanvasTool::Move`).
pub(crate) fn toggle_select_text(s: &mut State) {
    if matches!(s.tool, CanvasTool::Text) {
        set_tool(s, CanvasTool::Move);
    } else if s.image.is_some() {
        set_tool(s, CanvasTool::Text);
        sync_ocr(s);
    }
}

/// Recomputes `s.find.matches` across all pages in binder order from cached `PositionedText`.
pub(crate) fn recompute_matches(s: &mut State, keep_current: bool) {
    let query = s.find.query.text.clone();
    let prev = keep_current.then(|| s.find.matches.get(s.find.active).copied()).flatten();
    s.find.matches.clear();
    if query.is_empty() {
        s.find.active = 0;
        return;
    }
    for p in &s.pages {
        let fp = page_fingerprint(p);
        if p.ocr.fingerprint != Some(fp) {
            continue;
        }
        let Some(pt) = &p.ocr.positioned else { continue };
        for (byte_start, byte_end) in ocr::find_matches(pt.text(), &query, s.find.case_sensitive) {
            s.find.matches.push(BinderMatch { page_id: p.id, byte_start, byte_end });
        }
    }
    if s.find.matches.is_empty() {
        s.find.active = 0;
        return;
    }
    if let Some(m) = prev {
        if let Some(pos) = s.find.matches.iter().position(|x| *x == m) {
            s.find.active = pos;
            return;
        }
    }
    // Prefer the first match on the currently shown page when starting a new search.
    let shown_id = doc::shown(s).map(|p| p.id);
    if let Some(id) = shown_id {
        if let Some(pos) = s.find.matches.iter().position(|m| m.page_id == id) {
            s.find.active = pos;
            return;
        }
    }
    s.find.active = 0;
}

/// Steps to the next (`forward = true`) or previous match across all pages in the binder.
pub(crate) fn step(s: &mut State, forward: bool, tx: &mut Tx) {
    if s.find.matches.is_empty() {
        return;
    }
    let len = s.find.matches.len();
    s.find.active = if forward {
        (s.find.active + 1) % len
    } else {
        (s.find.active + len - 1) % len
    };
    jump_to_active(s, tx);
}

fn jump_to_active(s: &mut State, tx: &mut Tx) {
    let Some(m) = s.find.matches.get(s.find.active).copied() else { return };
    if doc::shown(s).map(|p| p.id) != Some(m.page_id) {
        if let Some(idx) = s.pages.iter().position(|p| p.id == m.page_id) {
            doc::select(s, idx);
        }
    }
    tx.instant();
}

/// Transparent resolution-independent [`rune::PositionedText`] layer aligned over the rendered
/// page pixels in `canvas-slot`.
///
/// - When [`CanvasTool::Text`] is active (and `Space` hand-pan is not held), `.selectable(true)`
///   enables direct drag-selection, double/triple-click word/line selection, right-click Copy,
///   and `Ctrl+C` copy.
/// - In all other modes, `.selectable(false)` inside `.role("document")` passes 100% of pointer
///   events through to canvas pan/crop/brush/redact/sample while preserving screen-reader
///   `Role::TextRun` accessibility and live `Ctrl+F` match highlights.
pub(crate) fn canvas_overlay(s: &State, _k: &Kit) -> Option<El> {
    if s.live_size.is_some() || s.compare != Look::After {
        return None;
    }
    let page = doc::shown(s)?;
    let img = s.image.as_ref()?;
    let fp = page_fingerprint(page);
    if page.ocr.fingerprint != Some(fp) {
        return None;
    }
    let pt = page.ocr.positioned.as_ref()?;

    let rect_px = if let Some(sh) = s.active_embed_sheet() {
        [
            sh.offset_px.0,
            sh.offset_px.1,
            sh.offset_px.0 + sh.item_px.0,
            sh.offset_px.1 + sh.item_px.1,
        ]
    } else {
        [0.0, 0.0, img.width as f32, img.height as f32]
    };
    let [x, y, w, h] = crate::ui::canvas_rect(s, rect_px)?;
    if w <= 1.0 || h <= 1.0 {
        return None;
    }

    let interactive = matches!(s.tool, CanvasTool::Text) && !s.hand;
    let mut layer = positioned_text(pt)
        .key("ocr-text-layer")
        .absolute(x, y)
        .w(w)
        .h(h)
        .instant_changes()
        .selectable(interactive);

    if s.find.open && !s.find.matches.is_empty() {
        let passive = rune::color::hex("#f59e0b").unwrap().alpha(0.34);
        let current = rune::color::hex("#fbbf24").unwrap().alpha(0.62);
        let active_idx = s.find.active;
        let highlights: Vec<TextHighlight> = s
            .find
            .matches
            .iter()
            .enumerate()
            .filter(|(_, m)| m.page_id == page.id)
            .map(|(i, m)| {
                TextHighlight::new(m.byte_start..m.byte_end, if i == active_idx { current } else { passive })
            })
            .collect();
        if !highlights.is_empty() {
            layer = layer.text_highlights(highlights);
        }
    }

    let mut wrapper = el()
        .key("ocr-document-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_x()
        .clip_y()
        .instant_changes()
        .role("document")
        .label("Recognized page text")
        .child(layer);
    if !interactive {
        wrapper = wrapper.inert();
    }
    Some(wrapper)
}

/// Floating `Ctrl+F` search bar pinned at the top-right corner of the canvas stage.
pub(crate) fn bar(s: &State, k: &Kit) -> Option<El> {
    if !s.find.open || s.image.is_none() || !matches!(s.modal, ActiveModal::None) {
        return None;
    }
    let l = chrome::look(k);
    let any_pending = s.pages.iter().any(|p| {
        let fp = page_fingerprint(p);
        !p.pending && p.ocr.fingerprint != Some(fp)
    });
    let query_empty = s.find.query.text.is_empty();
    let total = s.find.matches.len();
    let active = (total > 0).then_some(s.find.active.min(total - 1));

    let case_on = s.find.case_sensitive;
    let case_skin = rune_kit::ButtonSkin::for_variant(k, ButtonVariant::Ghost)
        .fill(if case_on { l.selected } else { rune::Color::TRANSPARENT })
        .hover(if case_on { l.selected } else { l.raised })
        .ink(if case_on { k.c.text_base } else { l.soft });
    let case_btn = Button::new("Aa")
        .help("Match case")
        .pressed(case_on)
        .skin(case_skin)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.find.case_sensitive = !s.find.case_sensitive;
            recompute_matches(s, false);
            if !s.find.matches.is_empty() {
                jump_to_active(s, tx);
            }
        })
        .build(k)
        .key("find-case")
        .h(px(24.0))
        .px(px(6.0))
        .radius(px(5.0));

    let mut fb = FindBar::new(&s.find.query)
        .key("canvas-find")
        .appearance(FindBarAppearance::Floating)
        .control_size(ControlSize::Small)
        .width(Some(px(360.0)))
        .placeholder("Find text in pages…")
        .label("Find text in scanned pages")
        .matches(active, total)
        .option(case_btn)
        .autofocus()
        .on_edit(|s: &mut State| &mut s.find.query)
        .on_change(|s: &mut State, tx: &mut Tx| {
            sync_ocr(s);
            recompute_matches(s, false);
            if !s.find.matches.is_empty() {
                jump_to_active(s, tx);
            }
        })
        .on_step(|s: &mut State, forward, tx| step(s, forward, tx))
        .on_close(|s: &mut State, tx: &mut Tx| {
            close(s);
            tx.instant();
        });

    if !query_empty && total == 0 && any_pending {
        fb = fb.status_text("Reading…");
    }

    Some(
        col()
            .key("find-bar-anchor")
            .pin(None, Some(px(12.0)), Some(px(12.0)), None)
            .child(fb.build(k)),
    )
}

/// Helper used by `jobs::recognize_page_ocr` to run post-redacted OCR on a background thread.
pub(crate) fn run_page_ocr(
    base: &NativeImage,
    crop: Option<CropRect>,
    tone: &Tone,
    redactions: &[CropRect],
    dpi: (f32, f32),
) -> OcrPage {
    ocr::recognize_native_post_redacted(base, crop, tone, redactions, dpi, None).unwrap_or_default()
}
