//! A suggested scan area after a glass preview (DESIGN §3 preview and crop): what lies on the
//! glass, found by `shinscan_image::suggest_area` (the photos or cards, or a sheet by its edge
//! shadows, with a 3 mm margin), outlined on the preview with a chip: "Scan just this" sets it
//! as the scan area (as drawing it with the Scan area tool would), × puts the suggestion away for
//! this preview. Nothing is suggested when an area is already set, when several items are
//! split into pages anyway, or when what's there fills nearly the whole glass. While a
//! suggestion is up the preview shows the glass as scanned (its coordinates), as with items.

use crate::chrome::{Dress as _, Style};
use rune::{El, LineCap, Shape, canvas_with, el::el, row, text};
use rune_kit::{Button, IconButton, Kit, glyphs};
use shinscan_devices::Source;

use crate::crop::{ScanArea, area_for, to_screen};
use crate::{State, doc};

/// The preview it was worked out for, and the suggestion (`None`: nothing, or put away).
pub(crate) type Hint = (u64, Option<[f32; 4]>);

fn wanted(s: &State) -> Option<&doc::Page> {
    let p = s.preview.as_ref().filter(|p| doc::on_preview(s) && p.req.source == Source::Flatbed)?;
    area_for(s, p.req.source).is_none().then_some(p)
}

/// Works the suggestion out once per preview (called when the image refreshes).
pub(crate) fn prepare(s: &mut State) {
    let Some(p) = wanted(s) else { return };
    let (id, cap_id, dpi, overview) = (p.id, p.capture_id, p.dpi(), p.overview.clone());
    if s.area_hint.is_some_and(|(hid, _)| hid == id) {
        return;
    }
    let expanded = s.captures.get(cap_id).and_then(|r| r.expand_rgba16().ok().flatten());
    let img = expanded.unwrap_or(overview);
    let hint = shinscan_image::suggest_area(&img, dpi);
    s.area_hint = Some((id, hint));
}

/// The glass size in mm of the preview, and the suggestion.
fn current(s: &State) -> Option<(&doc::Page, [f32; 4])> {
    let p = wanted(s).filter(|_| !matches!(s.tool, crate::page_state::CanvasTool::Crop(_)))?;
    let r = s.area_hint.filter(|(id, _)| *id == p.id)?.1?;
    Some((p, r))
}

fn mm(p: &doc::Page, r: [f32; 4]) -> [f32; 4] {
    let (gw, gh) = (p.original_size.0 as f32 / p.dpi() * 25.4, p.original_size.1 as f32 / p.dpi() * 25.4);
    [r[0] * gw, r[1] * gh, (r[2] - r[0]) * gw, (r[3] - r[1]) * gh]
}

fn accept(s: &mut State) {
    let Some((p, r)) = current(s) else { return };
    let area = ScanArea { frac: r, mm: mm(p, r), source: p.req.source };
    s.scan_area = Some(area);
    s.status = format!("Scan area {:.0} × {:.0} mm: the next scan takes only that part of the glass.", area.mm[2], area.mm[3]);
    doc::refresh_image(s, true);
}

fn dismiss(s: &mut State) {
    if let Some((_, hint)) = &mut s.area_hint {
        *hint = None;
    }
    // Back to the preview with its page fixes (the glass showed for the suggestion).
    doc::refresh_image(s, true);
}

/// The outline and its chip, over the preview.
pub(crate) fn overlay(s: &State, k: &Kit) -> Option<El> {
    let (p, r) = current(s)?;
    let (a, b) = (to_screen(s, [r[0], r[1]])?, to_screen(s, [r[2], r[3]])?);
    let line = rune::Color::WHITE;
    let paint = canvas_with(move |_, _| {
        // Dashes along each side, so it reads as a suggestion, not a set area.
        let mut sh = Shape::new();
        let side = |sh: Shape, p: [f32; 2], q: [f32; 2]| {
            let len = (q[0] - p[0]).hypot(q[1] - p[1]);
            let n = (len / 10.0).floor().max(1.0) as usize;
            let mut sh = sh;
            for i in (0..n).step_by(2) {
                let (t0, t1) = (i as f32 / n as f32, ((i + 1) as f32 / n as f32).min(1.0));
                let at = |t: f32| [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t];
                sh = sh.line(at(t0), at(t1), 2.0, LineCap::Butt, line);
            }
            sh
        };
        sh = side(sh, a, [b[0], a[1]]);
        sh = side(sh, [b[0], a[1]], b);
        sh = side(sh, b, [a[0], b[1]]);
        sh = side(sh, [a[0], b[1]], a);
        sh
    })
    .absolute(0.0, 0.0)
    .w_full()
    .h_full()
    .inert()
    .a11y_hidden();
    let m = mm(p, r);
    let chip = row()
        .gap(4.0)
        .padding(4.0)
        .center_y()
        .radius(8.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_base)
        .role("group")
        .label("Suggested scan area")
        .child(text(format!("{:.0} × {:.0} mm", m[2], m[3])).font(k.ty.text_small).color(k.c.text_muted).px(6.0))
        .child(Button::new("Scan just this").help("Make this the scan area: smaller files and faster scans").on_press(accept).dress(k, Style::Primary))
        .child(IconButton::new(&glyphs::CLOSE).label("No suggestion").help("Put the suggestion away").on_press(dismiss).build(k));
    // Above the box when there's room, else inside its top edge.
    let top = if a[1] > 48.0 { a[1] - 44.0 } else { a[1] + 6.0 };
    Some(el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).clip_x().clip_y().child(paint).child(chip.absolute(a[0].max(6.0), top)))
}
