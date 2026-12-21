//! Review a completed scan before creating independently editable item pages.
use crate::{State, doc};
use rune::{El, LineCap, Shape, canvas_with, el::el, text};
use rune_kit::Kit;

#[derive(Clone, Copy)]
pub(crate) struct Candidate {
    pub region: shinscan_image::Item,
    pub kind: crate::identify::Kind,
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
    let items = shinscan_image::find_items(&orig, dpi)
        .into_iter()
        .filter(|it| it.size[0] * it.size[1] < orig_size.0 as f32 * orig_size.1 as f32 * 0.9)
        .map(|region| Candidate { region, kind })
        .collect();
    s.multi_items = Some((id, items));
    doc::refresh_image(s, true);
}

pub(crate) fn split(s: &mut State) {
    if !reviewing(s) {
        return;
    }
    let Some(i) = doc::selected_index(s) else { return };
    let p = &s.pages[i];
    if !available(p) {
        return;
    }
    let Some((_, items)) = s.multi_items.take() else { return };
    if items.len() < 2 {
        return;
    }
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
    doc::select(s, i);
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
