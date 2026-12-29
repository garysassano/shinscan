//! Unified document-level Undo / Redo stack.
//!
//! Snapshots capture only lightweight page recipes, order, selection, and metadata (zero pixel
//! buffer copies). Deleted pages remain recoverable because `State::prune_unreferenced_captures`
//! preserves every `capture_id` still referenced by the undo or redo stack.
//!
//! Continuous pointer drags (tone sliders, levels markers, tone curve points) coalesce into a
//! single undo step via [`CoalesceKey`] until the drag ends.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use shinscan_devices::ScanRequest;
use shinscan_image::{CropRect, Image16, Item, Mark, PageOptions, Placement, SourceFacts, Tone};

use crate::identify::Kind;
use crate::page_state::{CanvasTool, PageField, Selection};
use crate::{State, doc};

/// Maximum number of undo steps retained in memory.
const MAX_HISTORY: usize = 64;

/// Groups continuous edits from one interactive drag into a single undo entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoalesceKey {
    Exposure(u64),
    Black(u64),
    White(u64),
    Gamma(u64),
    Dmax(u64),
    Curve(u64, usize),
}

/// Lightweight recipe & metadata snapshot of one [`doc::Page`] (no pixel buffers).
#[derive(Clone)]
struct PageSnapshot {
    id: u64,
    capture_id: u64,
    original_size: (u32, u32),
    original_srgb: bool,
    overview: Arc<Image16>,
    source_meta: Arc<SourceFacts>,
    req: ScanRequest,
    name: String,
    region: Option<Item>,
    sides: Vec<PageSnapshot>,
    opts: Option<PageOptions>,
    kind: Kind,
    manual: BTreeSet<PageField>,
    outline_uncertain: bool,
    turns: u8,
    crop: Option<CropRect>,
    marks: Vec<Mark>,
    redactions: Vec<CropRect>,
    tone: Tone,
    tone_aside: Option<Tone>,
    crop_aside: Option<CropRect>,
    marks_aside: Vec<Mark>,
    note: String,
    auto_turns: u8,
    look_up: bool,
    placement: Option<((f32, f32), Placement)>,
    angle: Option<f32>,
    detected_rect: Option<[f32; 4]>,
    render_frame: Option<crate::jobs::RenderFrame>,
    suggested_kind: Option<Kind>,
    offer: Option<crate::multi::Offer>,
    auto_detected: bool,
    failover: String,
    original_file: Option<PathBuf>,
}

fn item_eq(a: Option<Item>, b: Option<Item>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.center == b.center && a.size == b.size && a.angle_deg == b.angle_deg,
        _ => false,
    }
}

fn req_eq(a: &ScanRequest, b: &ScanRequest) -> bool {
    a.source == b.source
        && a.resolution == b.resolution
        && a.color_mode == b.color_mode
        && a.bit_depth == b.bit_depth
        && a.area_mm == b.area_mm
}

impl PartialEq for PageSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.capture_id == other.capture_id
            && self.original_size == other.original_size
            && self.original_srgb == other.original_srgb
            && req_eq(&self.req, &other.req)
            && self.name == other.name
            && item_eq(self.region, other.region)
            && self.sides == other.sides
            && self.opts == other.opts
            && self.kind == other.kind
            && self.manual == other.manual
            && self.turns == other.turns
            && self.auto_turns == other.auto_turns
            && self.look_up == other.look_up
            && self.crop == other.crop
            && self.crop_aside == other.crop_aside
            && self.marks == other.marks
            && self.marks_aside == other.marks_aside
            && self.redactions == other.redactions
            && self.tone == other.tone
            && self.tone_aside == other.tone_aside
            && self.auto_detected == other.auto_detected
            && self.failover == other.failover
            && self.original_file == other.original_file
    }
}

impl PageSnapshot {
    fn from_page(p: &doc::Page) -> Self {
        Self {
            id: p.id,
            capture_id: p.capture_id,
            original_size: p.original_size,
            original_srgb: p.original_srgb,
            overview: p.overview.clone(),
            source_meta: p.source_meta.clone(),
            req: p.req.clone(),
            name: p.name.clone(),
            region: p.region,
            sides: p.sides.iter().map(Self::from_page).collect(),
            opts: p.opts,
            kind: p.kind,
            manual: p.manual.clone(),
            outline_uncertain: p.outline_uncertain,
            turns: p.turns,
            crop: p.crop,
            marks: p.marks.clone(),
            redactions: p.redactions.clone(),
            tone: p.tone,
            tone_aside: p.tone_aside,
            crop_aside: p.crop_aside,
            marks_aside: p.marks_aside.clone(),
            note: p.note.clone(),
            auto_turns: p.auto_turns,
            look_up: p.look_up,
            placement: p.placement,
            angle: p.angle,
            detected_rect: p.detected_rect,
            render_frame: p.render_frame,
            suggested_kind: p.suggested_kind,
            offer: p.offer.clone(),
            auto_detected: p.auto_detected,
            failover: p.failover.clone(),
            original_file: p.original_file.clone(),
        }
    }

    fn collect_captures(&self, out: &mut HashSet<u64>) {
        out.insert(self.capture_id);
        for side in &self.sides {
            side.collect_captures(out);
        }
    }

    /// Whether `existing` already holds a valid rendered buffer for this snapshot's render inputs.
    fn matches_render_inputs(&self, existing: &doc::Page) -> bool {
        self.capture_id == existing.capture_id
            && item_eq(self.region, existing.region)
            && self.opts == existing.opts
            && self.turns == existing.turns
            && self.auto_turns == existing.auto_turns
            && self.look_up == existing.look_up
            && self.sides.len() == existing.sides.len()
            && self.sides.iter().zip(&existing.sides).all(|(a, b)| a.matches_render_inputs(b))
    }

    fn into_fresh_page(self, tick: u64) -> doc::Page {
        doc::Page {
            id: self.id,
            capture_id: self.capture_id,
            original_size: self.original_size,
            original_srgb: self.original_srgb,
            overview: self.overview,
            source_meta: self.source_meta,
            req: self.req,
            name: self.name,
            region: self.region,
            sides: self.sides.into_iter().map(|s| s.into_fresh_page(tick)).collect(),
            opts: self.opts,
            kind: self.kind,
            manual: self.manual,
            pending: false,
            outline_uncertain: self.outline_uncertain,
            turns: self.turns,
            crop: self.crop,
            marks: self.marks,
            marked: None,
            marked_lease: None,
            marked_key: None,
            redactions: self.redactions,
            tone: self.tone,
            tone_aside: self.tone_aside,
            crop_aside: self.crop_aside,
            marks_aside: self.marks_aside,
            rendered: None,
            rendered_size: None,
            rendered_lease: None,
            small: None,
            thumb: None,
            note: self.note,
            auto_turns: self.auto_turns,
            look_up: self.look_up,
            placement: self.placement,
            angle: self.angle,
            detected_rect: self.detected_rect,
            render_frame: self.render_frame,
            suggested_kind: self.suggested_kind,
            auto_identify: false,
            known_kind: None,
            offer: self.offer,
            auto_detected: self.auto_detected,
            failover: self.failover,
            original_file: self.original_file,
            rev: 0,
            last_used_tick: tick,
            ocr: Default::default(),
        }
    }
}

/// Complete recipe/order/selection snapshot of the binder.
#[derive(Clone, PartialEq)]
struct DocSnapshot {
    pages: Vec<PageSnapshot>,
    selection: Selection,
    selected_extra: BTreeSet<u64>,
    skipped_blanks: Vec<PageSnapshot>,
}

impl DocSnapshot {
    fn capture(s: &State) -> Self {
        Self {
            pages: s.pages.iter().map(PageSnapshot::from_page).collect(),
            selection: s.selection,
            selected_extra: s.selected_extra.clone(),
            skipped_blanks: s.skipped_blanks.iter().map(PageSnapshot::from_page).collect(),
        }
    }

    fn collect_captures(&self, out: &mut HashSet<u64>) {
        for p in self.pages.iter().chain(&self.skipped_blanks) {
            p.collect_captures(out);
        }
    }
}

struct HistoryEntry {
    label: String,
    coalesce: Option<CoalesceKey>,
    before: DocSnapshot,
    after: DocSnapshot,
}

/// Document-level Undo / Redo stacks.
#[derive(Default)]
pub(crate) struct History {
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    active_coalesce: Option<CoalesceKey>,
    suppress: bool,
    last_menu_state: Option<rune::StandardUndoState>,
}

impl History {
    pub(crate) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub(crate) fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|e| e.label.as_str())
    }

    pub(crate) fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|e| e.label.as_str())
    }

    pub(crate) fn collect_captures(&self, out: &mut HashSet<u64>) {
        for entry in self.undo.iter().chain(&self.redo) {
            entry.before.collect_captures(out);
            entry.after.collect_captures(out);
        }
    }

    /// Builds the OS menu bar `StandardUndoState` reflecting current undo/redo availability.
    pub(crate) fn menu_state(&self) -> rune::StandardUndoState {
        let undo = match self.undo_label() {
            Some(label) => rune::StandardUndoItem::enabled_with_title(format!("Undo {label}")),
            None => rune::StandardUndoItem::disabled(),
        };
        let redo = match self.redo_label() {
            Some(label) => rune::StandardUndoItem::enabled_with_title(format!("Redo {label}")),
            None => rune::StandardUndoItem::disabled(),
        };
        rune::StandardUndoState::new(undo, redo)
    }

    /// Syncs `Tx::set_standard_undo_state` only when undo/redo availability or labels change.
    pub(crate) fn sync_menu(&mut self, tx: &mut rune::Tx) {
        let next = self.menu_state();
        if self.last_menu_state.as_ref() != Some(&next) {
            tx.set_standard_undo_state(Some(next.clone()));
            self.last_menu_state = Some(next);
        }
    }
}

/// Breaks any active slider/curve coalescing window so the next edit creates a fresh step.
pub(crate) fn end_coalesce(s: &mut State) {
    s.history.active_coalesce = None;
}

/// Runs `f` as one atomic undoable transaction labeled `label`. Nested calls while already
/// inside a transaction run directly without pushing duplicate entries.
pub(crate) fn transaction<R>(s: &mut State, label: impl Into<String>, f: impl FnOnce(&mut State) -> R) -> R {
    if s.history.suppress {
        return f(s);
    }
    s.history.active_coalesce = None;
    let before = DocSnapshot::capture(s);
    s.history.suppress = true;
    let result = f(s);
    s.history.suppress = false;
    let after = DocSnapshot::capture(s);
    if before != after {
        push_entry(s, HistoryEntry { label: label.into(), coalesce: None, before, after });
    }
    result
}

/// Runs a continuous edit (slider drag, levels drag, curve drag) that coalesces consecutive
/// updates with the same `key` into one undo entry until `done` is `true`.
pub(crate) fn coalesced<R>(
    s: &mut State,
    label: impl Into<String>,
    key: CoalesceKey,
    done: bool,
    f: impl FnOnce(&mut State) -> R,
) -> R {
    if s.history.suppress {
        return f(s);
    }
    let continuing = s.history.active_coalesce == Some(key)
        && s.history.undo.last().is_some_and(|e| e.coalesce == Some(key));
    let before = (!continuing).then(|| DocSnapshot::capture(s));
    s.history.suppress = true;
    let result = f(s);
    s.history.suppress = false;
    let after = DocSnapshot::capture(s);
    if continuing {
        if let Some(top) = s.history.undo.last_mut() {
            top.after = after;
            if done {
                s.history.active_coalesce = None;
                if top.before == top.after {
                    s.history.undo.pop();
                    s.prune_unreferenced_captures();
                }
            }
        }
    } else if let Some(before) = before {
        if before != after {
            push_entry(
                s,
                HistoryEntry {
                    label: label.into(),
                    coalesce: Some(key),
                    before,
                    after,
                },
            );
            s.history.active_coalesce = (!done).then_some(key);
        } else if done {
            s.history.active_coalesce = None;
        }
    }
    result
}

fn push_entry(s: &mut State, entry: HistoryEntry) {
    let had_redo = !s.history.redo.is_empty();
    s.history.redo.clear();
    s.history.undo.push(entry);
    let trimmed = s.history.undo.len() > MAX_HISTORY;
    if trimmed {
        let drop_n = s.history.undo.len() - MAX_HISTORY;
        s.history.undo.drain(0..drop_n);
    }
    if had_redo || trimmed {
        s.prune_unreferenced_captures();
    }
}

/// Undoes the most recent document edit. Returns `true` if an entry was undone.
pub(crate) fn undo(s: &mut State) -> bool {
    s.history.active_coalesce = None;
    let Some(entry) = s.history.undo.pop() else {
        return false;
    };
    let label = entry.label.clone();
    let target = entry.before.clone();
    s.history.redo.push(entry);
    apply_snapshot(s, target);
    s.status = format!("Undid {label}.");
    true
}

/// Redoes the most recently undone document edit. Returns `true` if an entry was redone.
pub(crate) fn redo(s: &mut State) -> bool {
    s.history.active_coalesce = None;
    let Some(entry) = s.history.redo.pop() else {
        return false;
    };
    let label = entry.label.clone();
    let target = entry.after.clone();
    s.history.undo.push(entry);
    apply_snapshot(s, target);
    s.status = format!("Redid {label}.");
    true
}

/// Restores `target` onto `s`, reusing valid cached renders/marks wherever render inputs match
/// and queuing re-renders only for resurrected pages or pages whose render inputs changed.
fn apply_snapshot(s: &mut State, target: DocSnapshot) {
    // Drop transient canvas tools without re-committing a half-drawn crop.
    if let CanvasTool::Brush(b) = &s.tool {
        s.brush_size = b.size;
    }
    s.tool = CanvasTool::Move;
    s.multi_items = None;
    s.redaction_hover = None;
    s.curve_edit = Default::default();
    crate::page_state::close_page_overlays(s);
    crate::before::off(s);

    let tick = s.captures.next_tick();
    let cpu = s.budgets.cpu.clone();
    let mut existing: HashMap<u64, doc::Page> = std::mem::take(&mut s.pages)
        .into_iter()
        .map(|p| (p.id, p))
        .collect();
    let mut existing_blanks: HashMap<u64, doc::Page> = std::mem::take(&mut s.skipped_blanks)
        .into_iter()
        .map(|p| (p.id, p))
        .collect();

    let mut need_render = Vec::new();
    let mut restored_pages = Vec::with_capacity(target.pages.len());

    for snap in target.pages {
        if let Some(mut page) = existing.remove(&snap.id) {
            let same_render = snap.matches_render_inputs(&page) && page.rendered.is_some() && !page.pending;
            let marks_changed = page.marks != snap.marks
                || page.marks_aside != snap.marks_aside
                || page.redactions != snap.redactions
                || page.tone.invert != snap.tone.invert;
            let visual_changed = marks_changed
                || page.crop != snap.crop
                || page.crop_aside != snap.crop_aside
                || page.tone != snap.tone
                || page.tone_aside != snap.tone_aside;

            page.capture_id = snap.capture_id;
            page.original_size = snap.original_size;
            page.original_srgb = snap.original_srgb;
            page.overview = snap.overview;
            page.source_meta = snap.source_meta;
            page.req = snap.req;
            page.name = snap.name;
            page.region = snap.region;
            page.sides = snap.sides.into_iter().map(|s| s.into_fresh_page(tick)).collect();
            page.opts = snap.opts;
            page.kind = snap.kind;
            page.manual = snap.manual;
            page.turns = snap.turns;
            page.auto_turns = snap.auto_turns;
            page.look_up = snap.look_up;
            page.crop = snap.crop;
            page.crop_aside = snap.crop_aside;
            page.marks = snap.marks;
            page.marks_aside = snap.marks_aside;
            page.redactions = snap.redactions;
            page.tone = snap.tone;
            page.tone_aside = snap.tone_aside;
            page.auto_detected = snap.auto_detected;
            page.offer = snap.offer;
            page.failover = snap.failover;
            page.original_file = snap.original_file;
            page.last_used_tick = tick;

            if same_render {
                let remapped = snap
                    .render_frame
                    .zip(page.render_frame)
                    .is_some_and(|(old, cur)| page.remap_annotations(old, cur));
                if marks_changed || remapped {
                    doc::remark_in(&mut page, &cpu);
                }
                if visual_changed || remapped {
                    page.stale_thumb();
                }
            } else {
                page.outline_uncertain = snap.outline_uncertain;
                page.note = snap.note;
                page.placement = snap.placement;
                page.angle = snap.angle;
                page.detected_rect = snap.detected_rect;
                page.render_frame = snap.render_frame;
                page.suggested_kind = snap.suggested_kind;
                page.marked = None;
                page.marked_lease = None;
                page.marked_key = None;
                page.stale_thumb();
                need_render.push(page.id);
            }
            restored_pages.push(page);
        } else {
            let id = snap.id;
            let page = snap.into_fresh_page(tick);
            restored_pages.push(page);
            need_render.push(id);
        }
    }

    let restored_blanks: Vec<doc::Page> = target
        .skipped_blanks
        .into_iter()
        .map(|snap| existing_blanks.remove(&snap.id).unwrap_or_else(|| snap.into_fresh_page(tick)))
        .collect();

    s.pages = restored_pages;
    s.skipped_blanks = restored_blanks;
    s.blanks_left_out = s.skipped_blanks.len();

    // Restore selection safely (never dangling).
    let has = |id: u64| s.pages.iter().any(|p| p.id == id);
    s.selection = match target.selection {
        Selection::Page(id) if has(id) => Selection::Page(id),
        _ => s.pages.first().map_or(Selection::None, |p| Selection::Page(p.id)),
    };
    let primary = match s.selection {
        Selection::Page(id) => Some(id),
        Selection::None => None,
    };
    s.selected_extra = target.selected_extra;
    doc::sanitize_selection(s);
    s.selection_anchor = primary;
    s.reveal_page = true;

    for id in need_render {
        doc::render(s, id);
    }
    doc::refresh_image(s, false);
    s.evict_to_budget(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identify::Kind;
    use crate::page_state::{PageEdit, ToneEdit, edit_page, edit_tone, edit_tone_coalesced, reset_section, use_on_all_pages};
    use shinscan_devices::{ColorMode, Source};

    fn make_page(s: &mut State, shade: u16) -> u64 {
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 150,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let img = Image16 { width: 16, height: 16, data: vec![shade; 16 * 16 * 4], srgb: true };
        let p = doc::new_page(s, img, req, format!("p{shade}.png"));
        let id = p.id;
        s.pages.push(p);
        doc::render_now(s, id);
        id
    }

    #[test]
    fn undo_and_redo_preserve_deleted_page_capture_and_restore_order() {
        let mut s = crate::initial_state();
        let id1 = make_page(&mut s, 10_000);
        let id2 = make_page(&mut s, 40_000);
        let cap2 = s.pages[1].capture_id;
        doc::select_id(&mut s, id2);

        doc::delete_selected(&mut s);
        assert_eq!(s.pages.len(), 1);
        assert_eq!(s.pages[0].id, id1);
        // Capture for deleted page MUST remain alive while undo can restore it.
        assert!(s.captures.get(cap2).is_some(), "capture must stay alive for undo");

        assert!(undo(&mut s));
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), vec![id1, id2]);
        assert_eq!(s.selection, Selection::Page(id2));
        assert!(s.captures.get(cap2).is_some());

        assert!(redo(&mut s));
        assert_eq!(s.pages.len(), 1);
        assert_eq!(s.pages[0].id, id1);
    }

    #[test]
    fn slider_drag_coalesces_into_single_undo_step_and_new_edit_clears_redo() {
        let mut s = crate::initial_state();
        let id = make_page(&mut s, 30_000);
        doc::select_id(&mut s, id);
        let orig_exp = s.pages[0].tone.exposure;

        for step in 1..=10 {
            let v = step as f32 * 0.1;
            edit_tone_coalesced(&mut s, ToneEdit::Exposure(v), step == 10);
        }
        assert!((s.pages[0].tone.exposure - 1.0).abs() < 1e-5);
        assert_eq!(s.history.undo.len(), 1, "entire slider drag must coalesce to 1 step");

        // Undoing once returns directly to the original value without re-rendering.
        let rendered_before = s.pages[0].rendered.clone().unwrap();
        assert!(undo(&mut s));
        assert!((s.pages[0].tone.exposure - orig_exp).abs() < 1e-5);
        assert!(
            Arc::ptr_eq(s.pages[0].rendered.as_ref().unwrap(), &rendered_before),
            "tone undo must reuse rendered buffer without re-render"
        );
        assert!(s.history.can_redo());

        // New edit clears redo stack.
        edit_page(&mut s, PageEdit::ApplyKind(Kind::Document));
        assert!(!s.history.can_redo());
        assert_eq!(s.pages[0].kind, Kind::Document);

        assert!(undo(&mut s));
        assert_eq!(s.pages[0].kind, Kind::Raw);
    }

    #[test]
    fn copy_section_and_reset_section_each_undo_in_one_step() {
        let mut s = crate::initial_state();
        let id1 = make_page(&mut s, 20_000);
        let id2 = make_page(&mut s, 50_000);
        doc::select_id(&mut s, id1);
        edit_page(&mut s, PageEdit::ApplyKind(Kind::Document));
        doc::select_id(&mut s, id2);
        edit_page(&mut s, PageEdit::ApplyKind(Kind::Document));
        doc::select_id(&mut s, id1);

        edit_tone(&mut s, ToneEdit::Exposure(0.8));
        edit_page(&mut s, PageEdit::ToggleDarken);
        let history_before = s.history.undo.len();

        use_on_all_pages(&mut s, crate::workspace::LIGHT);
        assert_eq!(s.history.undo.len(), history_before + 1, "use_on_all_pages must be one transaction");
        assert!((s.pages[1].tone.exposure - 0.8).abs() < 1e-5);

        assert!(undo(&mut s));
        assert!((s.pages[1].tone.exposure - 0.0).abs() < 1e-5);

        let before_reset = s.history.undo.len();
        reset_section(&mut s, crate::workspace::LIGHT);
        assert_eq!(s.history.undo.len(), before_reset + 1, "reset_section must be one transaction");
        assert!((s.pages[0].tone.exposure - 0.0).abs() < 1e-5);
        assert!(undo(&mut s));
        assert!((s.pages[0].tone.exposure - 0.8).abs() < 1e-5);
    }

    #[test]
    fn rotate_duplicate_reorder_and_redaction_all_undo_and_redo_cleanly() {
        let mut s = crate::initial_state();
        let id1 = make_page(&mut s, 12_000);
        doc::select_id(&mut s, id1);

        doc::rotate(&mut s, 1);
        assert_eq!(s.pages[0].turns, 1);
        assert!(undo(&mut s));
        assert_eq!(s.pages[0].turns, 0);
        assert!(redo(&mut s));
        assert_eq!(s.pages[0].turns, 1);

        doc::duplicate_selected(&mut s);
        assert_eq!(s.pages.len(), 2);
        let id2 = s.pages[1].id;
        doc::move_page(&mut s, 1, 0);
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), vec![id2, id1]);
        assert!(undo(&mut s));
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), vec![id1, id2]);
        assert!(undo(&mut s));
        assert_eq!(s.pages.len(), 1);
    }
}
