//! Review a completed scan before creating independently editable item pages.
use crate::{State, doc};
use rune::{El, LineCap, Shape, canvas_with, el::el, text};
use rune_kit::Kit;

#[derive(Clone, Copy)]
pub(crate) struct Candidate {
    pub region: shinscan_image::Item,
    pub kind: crate::identify::Kind,
    /// Cut at its own edges.
    pub sure: bool,
}

/// Items found on a page's scan, for when it is shown.
#[derive(Clone, Default)]
pub(crate) struct Offer {
    pub items: Vec<Candidate>,
    /// Not shown yet.
    pub new: bool,
}

impl Offer {
    pub fn new(found: &[(shinscan_image::Item, crate::identify::Kind)]) -> Self {
        Self { items: found.iter().map(|&(region, kind)| Candidate { region, kind, sure: true }).collect(), new: true }
    }
}

pub(crate) fn reviewing(s: &State) -> bool {
    !doc::on_preview(s)
        && s.panel_tab == crate::workspace::IDENTIFY
        && doc::shown(s).is_some_and(|p| s.multi_items.as_ref().is_some_and(|(id, _)| *id == p.id))
}

pub(crate) fn available(p: &doc::Page) -> bool {
    p.req.source == shinscan_devices::Source::Flatbed
        && p.region.is_none()
        && p.crop.is_none()
        && p.turns == 0
        && p.marks.is_empty()
        && p.redactions.is_empty()
        && p.tone == crate::tone_for(Some(p.req.source))
}

pub(crate) fn find(s: &mut State) {
    let Some((id, cap_id, dpi, kind, orig_size)) = doc::shown(s)
        .filter(|p| !doc::on_preview(s) && available(p))
        .map(|p| (p.id, p.capture_id, p.dpi(), p.kind, p.original_size))
    else {
        return;
    };
    let Ok(res) = doc::ensure_resident_sync(s, cap_id) else {
        return;
    };
    let Ok(orig) = res.native.to_rgba16() else {
        return;
    };
    let things = shinscan_image::things(&orig, dpi, &shinscan_image::find_cards(&orig, dpi));
    let mut items: Vec<Candidate> = things
        .iter()
        .filter(|t| t.sure)
        .map(|t| Candidate { region: t.item, kind: crate::jobs::thing_kind(&orig, dpi, t).unwrap_or(kind), sure: true })
        .collect();
    // And, unless that is everything, what only stands out from the lid: none of these, nor around them.
    let all = items.len() >= 2 && items.len() == things.len();
    let within = |c: [f32; 2], it: &shinscan_image::Item| {
        let (s, k) = it.angle_deg.to_radians().sin_cos();
        let (dx, dy) = (c[0] - it.center[0], c[1] - it.center[1]);
        (dx * k + dy * s).abs() < it.size[0] / 2.0 && (dy * k - dx * s).abs() < it.size[1] / 2.0
    };
    let others: Vec<Candidate> = shinscan_image::find_items(&orig, dpi)
        .into_iter()
        .filter(|_| !all)
        .filter(|it| it.size[0] * it.size[1] < orig_size.0 as f32 * orig_size.1 as f32 * 0.9)
        .filter(|it| !items.iter().any(|t| within(it.center, &t.region) || within(t.region.center, it)))
        .map(|region| Candidate { region, kind, sure: false })
        .collect();
    items.extend(others);
    // Reading order: rows of about 4 cm, then left to right.
    let row = |c: &Candidate| ((c.region.center[1] - c.region.size[1] / 2.0) / (40.0 * dpi / 25.4)) as i32;
    items.sort_by(|a, b| row(a).cmp(&row(b)).then(a.region.center[0].total_cmp(&b.region.center[0])));
    s.multi_items = Some((id, items));
    doc::refresh_image(s, true);
}

/// Shows what the shown page's scan holds: numbered, to be checked and then split. The first time
/// it brings up its panel; later only where that is open.
pub(crate) fn offer(s: &mut State) {
    if s.live_size.is_some() || doc::on_preview(s) || reviewing(s) {
        return;
    }
    let on_panel = s.panel_tab == crate::workspace::IDENTIFY;
    let Some(p) = doc::shown_mut(s).filter(|p| available(p)) else { return };
    let id = p.id;
    let Some(o) = p.offer.as_mut().filter(|o| !o.items.is_empty() && (o.new || on_panel)) else { return };
    let (items, new) = (o.items.clone(), std::mem::take(&mut o.new));
    if new {
        s.status = format!("{} items found. Check them, then split.", items.len());
        s.panel_tab = crate::workspace::IDENTIFY;
    }
    s.multi_items = Some((id, items));
    doc::refresh_image(s, true);
}

/// Leaves the items for now, as they are; their page shows them again.
pub(crate) fn put_away(s: &mut State) {
    if let Some((id, items)) = s.multi_items.take()
        && let Some(p) = s.pages.iter_mut().find(|p| p.id == id)
    {
        p.offer = Some(Offer { items, new: false });
    }
}

/// The scan is one item. A new one gets the type it looks like, which waited for this.
pub(crate) fn keep_whole(s: &mut State) {
    s.multi_items = None;
    if let Some(id) = doc::shown(s).map(|p| p.id) {
        let paper = doc::binder_paper(s, id);
        let Some(p) = doc::shown_mut(s) else { return };
        p.offer = None;
        if std::mem::take(&mut p.auto_identify)
            && let Some(kind) = p.suggested_kind.filter(|_| p.opts.is_none())
        {
            p.kind = kind;
            p.auto_detected = true;
            p.opts = kind.recipe_in(p, paper);
            doc::render(s, id);
        }
    }
    doc::refresh_image(s, true);
}

/// Adds what lies in a box drawn on the scan (fractions).
pub(crate) fn add(s: &mut State, [l, t, r, b]: shinscan_image::CropRect) {
    let Some((cap_id, dpi, kind)) = doc::shown(s).filter(|_| reviewing(s)).map(|p| (p.capture_id, p.dpi(), p.kind)) else { return };
    let Ok(res) = doc::ensure_resident_sync(s, cap_id) else { return };
    let Ok(orig) = res.native.to_rgba16() else { return };
    let (w, h) = (orig.width as f32, orig.height as f32);
    let thing = shinscan_image::thing_in(&orig, dpi, [l * w, t * h, r * w, b * h]);
    let kind = crate::jobs::thing_kind(&orig, dpi, &thing).unwrap_or(kind);
    if let Some((_, items)) = &mut s.multi_items {
        items.push(Candidate { region: thing.item, kind, sure: thing.sure });
        s.status = if thing.sure { "Added, cut at its own edges." } else { "Added as you drew it. Its edges can't be told from the lid." }.into();
    }
}

/// Item `n` is a `kind`. Its size, when it has one, tells its edges better than before.
pub(crate) fn set_kind(s: &mut State, n: usize, kind: crate::identify::Kind) {
    let Some((cap_id, dpi)) = doc::shown(s).map(|p| (p.capture_id, p.dpi())) else { return };
    let Some(c) = s.multi_items.as_mut().and_then(|(_, items)| items.get_mut(n)) else { return };
    c.kind = kind;
    let (at, sure) = (c.region, c.sure);
    if sure && !sized(kind.profile()) {
        return;
    }
    let Ok(res) = doc::ensure_resident_sync(s, cap_id) else { return };
    let Ok(orig) = res.native.to_rgba16() else { return };
    let Some(region) = shinscan_image::thing_like(&orig, dpi, &at, kind.profile()) else { return };
    if let Some(c) = s.multi_items.as_mut().and_then(|(_, items)| items.get_mut(n)) {
        (c.region, c.sure) = (region, true);
        s.status = format!("Item {} now follows the edges of its type.", n + 1);
    }
}

/// A page split from its scan got another type: as in the list before the split, its size can
/// tell its edges better. Hand edits lie on the old outline and keep it.
pub(crate) fn refit(s: &mut State) {
    let Some(p) = doc::shown(s).filter(|p| p.sides.is_empty() && p.crop.is_none() && p.marks.is_empty() && p.redactions.is_empty()) else { return };
    let (id, cap_id, dpi, kind) = (p.id, p.capture_id, p.dpi(), p.kind.profile());
    let Some(at) = p.region.filter(|_| sized(kind)) else { return };
    let Ok(res) = doc::ensure_resident_sync(s, cap_id) else { return };
    let Ok(orig) = res.native.to_rgba16() else { return };
    if let Some(region) = shinscan_image::thing_like(&orig, dpi, &at, kind) {
        if let Some(p) = doc::shown_mut(s) {
            p.region = Some(region);
        }
        doc::render(s, id);
    }
}

fn sized(kind: shinscan_image::ItemProfile) -> bool {
    use shinscan_image::ItemProfile::{Automatic, Photo, Receipt};
    !matches!(kind, Automatic | Receipt | Photo)
}

pub(crate) fn remove(s: &mut State, n: usize) {
    if let Some((_, items)) = s.multi_items.as_mut().filter(|(_, items)| n < items.len()) {
        items.remove(n);
    }
}

pub(crate) fn split(s: &mut State) {
    if !reviewing(s) {
        return;
    }
    let Some(i) = doc::selected_index(s) else { return };
    if !available(&s.pages[i]) {
        return;
    }
    let Some((_, items)) = s.multi_items.take() else { return };
    if items.len() >= 2 {
        let n = items.len();
        split_page(s, i, items);
        doc::select(s, i);
        s.status = format!("Split into {n} pages. Undo split brings the scan back.");
    }
}

/// The pages one scan was split into, when they can go back together without losing hand edits.
fn parts(s: &State) -> Option<Vec<usize>> {
    let p = doc::shown(s).filter(|p| p.region.is_some() && !doc::on_preview(s))?;
    let of: Vec<usize> = (0..s.pages.len()).filter(|&i| s.pages[i].capture_id == p.capture_id).collect();
    let clean = |p: &doc::Page| p.region.is_some() && p.sides.is_empty() && p.crop.is_none() && p.marks.is_empty() && p.redactions.is_empty();
    (of.len() >= 2 && of.iter().all(|&i| clean(&s.pages[i]))).then_some(of)
}

pub(crate) fn can_join(s: &State) -> bool {
    parts(s).is_some()
}

/// Undoes a split: the scan is one page again and shows its items, to be split another way.
pub(crate) fn join(s: &mut State) {
    let Some(of) = parts(s) else { return };
    let i = of[0];
    let p = &s.pages[i];
    let (id, capture_id, req, name, path) = (p.id, p.capture_id, p.req.clone(), p.name.clone(), p.original_file.clone());
    let mut whole = doc::new_page_for_capture(s, capture_id, req, name, Some(id));
    whole.original_file = path;
    let items: Vec<_> = of.iter().filter_map(|&i| Some((s.pages[i].region?, s.pages[i].kind))).collect();
    whole.offer = Some(Offer { new: true, ..Offer::new(&items) });
    s.pages.retain(|p| p.capture_id != capture_id);
    s.pages.insert(i, whole);
    s.multi_items = None;
    doc::render(s, id);
    doc::select(s, i);
    s.status = "The scan is one page again. Its items can be changed and split once more.".into();
}

fn split_page(s: &mut State, i: usize, items: Vec<Candidate>) {
    let p = &s.pages[i];
    let paper = p.opts.and_then(|o| o.paper).or_else(|| doc::binder_paper(s, p.id));
    let capture_id = p.capture_id;
    let first_id = p.id;
    let (req, path, name) = (p.req.clone(), p.original_file.clone(), p.name.clone());
    let mut pages = Vec::new();
    for (idx, it) in items.into_iter().enumerate() {
        // Keep the first ID for an original file save still in flight.
        let mut item = doc::new_page_for_capture(s, capture_id, req.clone(), name.clone(), (idx == 0).then_some(first_id));
        item.region = Some(it.region);
        item.kind = it.kind;
        item.opts = paper.map(|_| shinscan_image::PageOptions { paper, ..Default::default() });
        item.opts = it.kind.recipe(&item);
        item.original_file = path.clone();
        pages.push(item);
    }
    let ids: Vec<_> = pages.iter().map(|p| p.id).collect();
    s.pages.splice(i..=i, pages);
    for id in ids {
        doc::render(s, id);
    }
}

pub(crate) fn overlay(s: &State, k: &Kit) -> Option<El> {
    if !reviewing(s) || matches!(s.tool, crate::page_state::CanvasTool::Crop(_)) {
        return None;
    }
    let p = doc::shown(s)?;
    let (w, h) = (p.original_size.0 as f32, p.original_size.1 as f32);
    let items = s.multi_items.as_ref().filter(|(id, _)| *id == p.id).map(|(_, v)| v.clone())?;
    let corners: Vec<[[f32; 2]; 4]> = items
        .iter()
        .filter_map(|candidate| {
            let it = candidate.region;
            let a = it.angle_deg.to_radians();
            let (c, sn) = (a.cos(), a.sin());
            let at = |u: f32, v: f32| crate::crop::to_screen(s, [(it.center[0] + u * c - v * sn) / w, (it.center[1] + u * sn + v * c) / h]);
            let (hw, hh) = (it.size[0] / 2.0, it.size[1] / 2.0);
            Some([at(-hw, -hh)?, at(hw, -hh)?, at(hw, hh)?, at(-hw, hh)?])
        })
        .collect();
    let line = rune::Color::WHITE;
    let quads = corners.clone();
    let paint = canvas_with(move |_, _| {
        let mut sh = Shape::new();
        for q in &quads {
            let path = rune::Path::new().move_to(q[0]).line_to(q[1]).line_to(q[2]).line_to(q[3]).close();
            sh = sh.fill_path(&path, line.alpha(0.12)).stroke_path(&path, 2.0, LineCap::Round, line);
        }
        sh
    });
    let mut o = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_x()
        .clip_y()
        .child(paint.inert().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)));
    for (n, q) in corners.iter().enumerate() {
        let c = [(q[0][0] + q[2][0]) / 2.0, (q[0][1] + q[2][1]) / 2.0];
        o = o.child(
            rune::row()
                .absolute(c[0] - 14.0, c[1] - 14.0)
                .w(28.0)
                .h(28.0)
                .radius(14.0)
                .fill(rune::color::hex("#18181b").unwrap())
                .border(1.5, rune::Color::WHITE)
                .key(format!("item-marker-{n}"))
                .role("button")
                .focusable(true)
                .label(format!("Choose type for item {}", n + 1))
                .on_press(move |s: &mut State| crate::identify::open_item(s, n))
                .justify_center()
                .center_y()
                .child(text(format!("{}", n + 1)).font(k.ty.body_medium).color(rune::Color::WHITE)),
        );
    }
    Some(o)
}
