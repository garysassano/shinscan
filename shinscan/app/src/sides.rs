//! Two small pages, such as the front and back of a card, on one sheet at their real size.
//!
//! The joined page is a new picture made from the finished pages. They stay inside it with all
//! their settings, so they can be taken apart again unchanged.

use shinscan_image::{Image16, Item, PageOptions, SheetAlign, SheetMode, SheetOrientation};

use crate::identify::Kind;
use crate::{State, doc};

const A4: (f32, f32) = (210.0, 297.0);
/// Every ID and bank card.
const ID_MM: (f32, f32) = (85.6, 53.98);
/// Space between the two, less when they would not fit otherwise.
const GAP_MM: f32 = 20.0;
const LEAST_GAP_MM: f32 = 10.0;
const MARGIN_MM: f32 = 5.0;

/// A finished page's size on paper, when its picture is the item alone and not a whole sheet.
pub(crate) fn item_mm(p: &doc::Page) -> Option<(f32, f32)> {
    let whole_sheet = p.opts.is_some_and(|o| o.paper.is_some() && o.sheet_mode == SheetMode::Blend);
    if p.pending || p.film() || whole_sheet || !p.sides.is_empty() {
        return None;
    }
    let ((w, h), (dx, dy)) = (p.output_pixels()?, p.rendered_dpi());
    Some((w as f32 * 25.4 / dx, h as f32 * 25.4 / dy))
}

fn upright_sheet(p: &doc::Page) -> (f32, f32) {
    let (a, b) = p.opts.and_then(|o| o.paper).unwrap_or(A4);
    (a.min(b), a.max(b))
}

/// The gap that lets `a` stand above `b` on `sheet`.
fn gap(a: (f32, f32), b: (f32, f32), sheet: (f32, f32)) -> Option<f32> {
    let free = sheet.1 - 2.0 * MARGIN_MM - a.1 - b.1;
    (a.0.max(b.0) <= sheet.0 - 2.0 * MARGIN_MM && free >= LEAST_GAP_MM).then(|| free.min(GAP_MM))
}

/// The card a whole scan shows, still uncut: its type and size.
fn uncut(p: &doc::Page) -> Option<(Kind, (f32, f32))> {
    let kind = p.suggested_kind.filter(|k| crate::identify::two_sided(*k))?;
    if p.pending || p.kind != Kind::Raw || p.opts.is_some() || p.region.is_some() || p.crop.or(p.crop_aside).is_some() {
        return None;
    }
    let [l, t, r, b] = p.detected_rect?;
    let ((w, h), (dx, dy)) = (p.rendered_size?, p.rendered_dpi());
    let box_mm = ((r - l) * w as f32 * 25.4 / dx, (b - t) * h as f32 * 25.4 / dy);
    // The box around a tilted card is larger than the card.
    Some((kind, if kind == Kind::Id { ID_MM } else { box_mm }))
}

/// Where the card lies on a scan that is still uncut, in fractions of it.
pub(crate) fn uncut_rect(p: &doc::Page) -> Option<[f32; 4]> {
    uncut(p).and(p.detected_rect)
}

/// The pages that can share a sheet with the shown one, wherever they are in the document: the
/// same size, and both fit. A card on a whole scan counts with its own size.
pub(crate) fn partners(s: &State) -> Vec<usize> {
    let Some(i) = doc::selected_index(s) else { return Vec::new() };
    (0..s.pages.len()).filter(|&j| j != i && belong(&s.pages[i.min(j)], &s.pages[i.max(j)])).collect()
}

/// Same size, and both fit on the upper one's sheet.
fn belong(p: &doc::Page, q: &doc::Page) -> bool {
    let mm = |p| uncut(p).map(|(_, mm)| mm).or_else(|| item_mm(p));
    let (Some(m), Some(n)) = (mm(p), mm(q)) else { return false };
    // A back may be turned the other way.
    let same = (m.0.max(m.1) - n.0.max(n.1)).abs() < 5.0 && (m.0.min(m.1) - n.0.min(n.1)).abs() < 5.0;
    same && p.original_srgb == q.original_srgb && gap(m, n, upright_sheet(p)).is_some()
}

/// A scan of the other side of a page, from the button to both on one sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OtherSide {
    pub front: u64,
    /// The page the scan delivered.
    pub back: Option<u64>,
}

/// Whether the shown page can get its other side from the glass now.
pub(crate) fn can_scan(s: &State) -> bool {
    let glass = crate::current_source(s) == Some(shinscan_devices::Source::Flatbed);
    glass && s.busy == crate::Busy::Idle && doc::shown(s).is_some_and(|p| item_mm(p).is_some())
}

/// Scans the glass for the other side of the shown page.
pub(crate) fn scan_other(s: &mut State) {
    let Some(front) = doc::shown(s).filter(|_| can_scan(s)).map(|p| p.id) else { return };
    crate::start_scan(s);
    if matches!(s.busy, crate::Busy::Scanning { .. }) {
        s.other_side = Some(OtherSide { front, back: None });
    }
}

/// Joins the two sides once the new page has its type and its final picture. True when done.
pub(crate) fn settle(s: &mut State) -> bool {
    let Some(OtherSide { front, back: Some(back) }) = s.other_side else { return false };
    let at = |id: u64| s.pages.iter().position(|p| p.id == id);
    let (Some(i), Some(j)) = (at(front), at(back)) else {
        s.other_side = None;
        return true;
    };
    let (p, q) = (&s.pages[i], &s.pages[j]);
    if s.busy != crate::Busy::Idle || p.pending || q.pending || q.auto_identify || q.rendered_size.is_none() {
        return false;
    }
    s.other_side = None;
    if i == j || !belong(p, q) {
        s.status = "The two don't match in size, so they stay on their own pages.".into();
        return true;
    }
    let q = s.pages.remove(j);
    let i = if j < i { i - 1 } else { i };
    s.pages.insert(i + 1, q);
    if join(s, i) {
        doc::select(s, i);
        s.status = "Both sides are on one page now.".into();
    }
    true
}

/// The size of a finished page's picture at `dpi`.
pub(crate) fn pixels_at(p: &doc::Page, dpi: f32) -> Option<(u32, u32)> {
    let ((w, h), (dx, dy)) = (p.output_pixels()?, p.rendered_dpi());
    Some(((w as f32 * dpi / dx).round().max(1.0) as u32, (h as f32 * dpi / dy).round().max(1.0) as u32))
}

/// Where the two items lie on a joined page, in fractions of its picture, when a PDF can hold
/// them as images of their own. Otherwise nothing: a crop, marks or redactions by hand, a tone
/// that tints the white between them, and a picture merged with its sheet need one image.
pub(crate) fn parts(p: &doc::Page) -> Vec<shinscan_image::CropRect> {
    let find = || {
        let [a, b] = &p.sides[..] else { return None };
        if !can_separate(p) || crate::page_state::blended_sheet_mm_for(p).is_some() {
            return None;
        }
        // As `join` laid it, whatever the tone is now.
        let white = if a.tone.invert { 0 } else { u16::MAX };
        let speck = Image16 { width: 1, height: 1, data: vec![white, white, white, u16::MAX], srgb: p.original_srgb };
        if shinscan_image::analyze_developed_crop_8bit(&speck, [0, 0, 1, 1], &p.tone, &[], false).non_white_bounds.is_some() {
            return None;
        }
        let dpi = p.source_meta.dpi_x;
        let ((aw, ah), (bw, bh)) = (pixels_at(a, dpi)?, pixels_at(b, dpi)?);
        let quarters = (p.turns + p.auto_turns) % 4;
        let (w, h) = p.output_pixels().map(|(w, h)| if quarters % 2 == 1 { (h, w) } else { (w, h) })?;
        if w != aw.max(bw) || h <= ah + bh {
            return None;
        }
        // As `stack` lays them.
        let part = |(iw, ih): (u32, u32), top: u32| {
            let left = (w - iw) / 2;
            let (fw, fh) = (w as f32, h as f32);
            shinscan_image::turn_crop([left as f32 / fw, top as f32 / fh, (left + iw) as f32 / fw, (top + ih) as f32 / fh], quarters as i32)
        };
        Some(vec![part((aw, ah), 0), part((bw, bh), h - bh)])
    };
    find().unwrap_or_default()
}

/// The finished page with its hand crop and marks, at `dpi`.
fn picture(p: &doc::Page, dpi: f32) -> Option<Image16> {
    Some(sized(&*p.image()?, p.crop, pixels_at(p, dpi)?))
}

/// `img` cut to `crop`, at `to` pixels.
pub(crate) fn sized<'a>(img: impl Into<shinscan_image::Pixels<'a>>, crop: Option<shinscan_image::CropRect>, to: (u32, u32)) -> Image16 {
    let img = img.into();
    let (w, h) = img.size();
    let [l, t, r, b] = crop.map_or([0, 0, w, h], |c| shinscan_image::crop_pixels(c, w, h));
    let (cw, ch) = (r - l, b - t);
    let mut data = Vec::with_capacity(cw as usize * ch as usize * 4);
    let mut room = Vec::new();
    for y in t..b {
        data.extend_from_slice(img.row(y as usize, l as usize, r as usize, &mut room));
    }
    if to != (cw, ch) {
        let rgb: Vec<u16> = data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let rgb = shinscan_image::resample_rgb16(cw, ch, &rgb, to.0, to.1, shinscan_image::ResampleMethod::Lanczos3AntiRing);
        data = rgb.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], u16::MAX]).collect();
    }
    Image16 { width: to.0, height: to.1, data, srgb: img.srgb }
}

/// `a` above `b`, both centered, on white (or on `paper`, the sample that shows as white).
pub(crate) fn stack(a: &Image16, b: &Image16, gap: u32, paper: u16) -> Image16 {
    let (w, h) = (a.width.max(b.width), a.height + gap + b.height);
    let mut data = vec![paper; w as usize * h as usize * 4];
    data.iter_mut().skip(3).step_by(4).for_each(|v| *v = u16::MAX);
    for (img, top) in [(a, 0), (b, a.height + gap)] {
        let left = (w - img.width) / 2;
        for y in 0..img.height {
            let to = (((top + y) * w + left) * 4) as usize;
            let from = (y * img.width * 4) as usize;
            data[to..to + img.width as usize * 4].copy_from_slice(&img.data[from..from + img.width as usize * 4]);
        }
    }
    Image16 { width: w, height: h, data, srgb: a.srgb }
}

/// Puts the shown page and page `j` on one sheet, in the place of the first of them, which goes
/// on top.
pub(crate) fn combine(s: &mut State, j: usize) {
    let Some(i) = doc::selected_index(s).filter(|_| partners(s).contains(&j)) else { return };
    let (a, b) = (i.min(j), i.max(j));
    let cut: Vec<_> = [a, b].into_iter().filter_map(|n| uncut(&s.pages[n]).map(|(kind, _)| (n, kind))).collect();
    if !cut.is_empty() {
        if s.busy != crate::Busy::Idle {
            s.status = "Wait for the scan to finish, then try again.".into();
            return;
        }
        for (n, kind) in cut {
            let id = s.pages[n].id;
            let paper = doc::binder_paper(s, id);
            let p = &mut s.pages[n];
            p.opts = kind.recipe_in(p, paper);
            (p.kind, p.auto_detected) = (kind, true);
            p.type_changed();
            doc::render(s, id);
        }
        // `settle` joins them once they are cut.
        s.other_side = Some(OtherSide { front: s.pages[a].id, back: Some(s.pages[b].id) });
        s.status = "Cutting out the card…".into();
        return;
    }
    crate::history::transaction(s, "combine sides", |s| {
        let lower = s.pages.remove(b);
        s.pages.insert(a + 1, lower);
        if join(s, a) {
            doc::select(s, a);
            s.status = format!("Pages {} and {} are on one page now.", a + 1, b + 1);
        } else {
            let lower = s.pages.remove(a + 1);
            s.pages.insert(b, lower);
        }
    });
}

/// Joins pages `i` and `i + 1`.
pub(crate) fn join(s: &mut State, i: usize) -> bool {
    let j = i + 1;
    for k in [i, j] {
        if s.pages[k].image().is_none() {
            let id = s.pages[k].id;
            doc::render_now(s, id);
        }
    }
    let (front, back) = (&s.pages[i], &s.pages[j]);
    let paper = upright_sheet(front);
    let dpi = front.rendered_dpi().0;
    let white = if front.tone.invert { 0 } else { u16::MAX };
    let joined = item_mm(front)
        .zip(item_mm(back))
        .and_then(|(m, n)| gap(m, n, paper))
        .zip(picture(front, dpi).zip(picture(back, dpi)))
        .map(|(gap, (a, b))| stack(&a, &b, (gap * dpi / 25.4).round() as u32, white));
    let Some(img) = joined else {
        s.status = "Couldn't put the pages together: their scans are unavailable.".into();
        return false;
    };
    let mut meta = (*front.source_meta).clone();
    (meta.dpi_x, meta.dpi_y) = (dpi, dpi);
    let (req, name, kind, tone) = (front.req.clone(), front.name.clone(), front.kind, (front.tone, front.tone_aside));
    let size = [img.width as f32, img.height as f32];
    let mut page = doc::new_page_with_meta(s, img, req, meta, name);
    // The whole picture is the item: nothing on it is looked for, cut or turned again.
    page.region = Some(Item { center: [size[0] / 2.0, size[1] / 2.0], size, angle_deg: 0.0 });
    page.opts = Some(PageOptions {
        paper: Some(paper),
        sheet_mode: SheetMode::Embed,
        sheet_orientation: SheetOrientation::Portrait,
        sheet_align: SheetAlign::Center,
        ..Default::default()
    });
    (page.kind, (page.tone, page.tone_aside)) = (kind, tone);
    page.sides = s.pages.drain(i..=j).collect();
    for p in &mut page.sides {
        // Made again when the pages are taken apart.
        (p.rendered, p.rendered_lease, p.marked, p.marked_lease, p.marked_key) = (None, None, None, None, None);
    }
    let id = page.id;
    s.pages.insert(i, page);
    doc::render(s, id);
    true
}

/// A change to the items of a joined page, which stay separate pages underneath.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change {
    /// Turns the upper (0) or lower (1) item a quarter clockwise.
    Turn(usize),
    Swap,
}

/// Whether the shown joined page can take `change` and still fit its sheet.
pub(crate) fn allows(p: &doc::Page, change: Change) -> bool {
    let [a, b] = &p.sides[..] else { return false };
    let turned = |k: usize, m: (f32, f32)| if change == Change::Turn(k) { (m.1, m.0) } else { m };
    let fits = item_mm(a).zip(item_mm(b)).and_then(|(m, n)| gap(turned(0, m), turned(1, n), upright_sheet(p)));
    can_separate(p) && !p.pending && fits.is_some()
}

/// Changes one item and lays the sheet out again, keeping the sheet's own settings.
pub(crate) fn change(s: &mut State, change: Change) {
    let Some(i) = doc::selected_index(s).filter(|&i| allows(&s.pages[i], change)) else { return };
    let label = match change {
        Change::Turn(_) => "turn side",
        Change::Swap => "swap sides",
    };
    crate::history::transaction(s, label, |s| {
        let mut old = s.pages.remove(i);
        let mut sides = std::mem::take(&mut old.sides);
        match change {
            Change::Turn(k) => doc::turn(&mut sides[k], 1),
            Change::Swap => sides.swap(0, 1),
        }
        let paper = old.opts.and_then(|o| o.paper);
        for (k, mut p) in sides.into_iter().enumerate() {
            if let Some(o) = p.opts.as_mut().filter(|_| paper.is_some()) {
                o.paper = paper;
            }
            s.pages.insert(i + k, p);
        }
        if !join(s, i) {
            doc::select(s, i);
            return;
        }
        let p = &mut s.pages[i];
        (p.id, p.opts, p.tone, p.tone_aside, p.kind, p.manual) = (old.id, old.opts, old.tone, old.tone_aside, old.kind, old.manual);
        doc::render(s, old.id);
        doc::select(s, i);
    });
    s.prune_unreferenced_captures();
}

/// Hand edits lie on the joined picture and would be lost.
pub(crate) fn can_separate(p: &doc::Page) -> bool {
    !p.hand_work()
}

/// Brings back the two pages as they were.
pub(crate) fn separate(s: &mut State) {
    let Some(i) = doc::selected_index(s).filter(|&i| !s.pages[i].sides.is_empty() && can_separate(&s.pages[i])) else {
        return;
    };
    crate::history::transaction(s, "separate sides", |s| {
        let sides = std::mem::take(&mut s.pages[i].sides);
        let ids: Vec<u64> = sides.iter().map(|p| p.id).collect();
        s.pages.splice(i..=i, sides);
        for id in ids {
            doc::render(s, id);
        }
        doc::select(s, i);
        s.status = "The two pages are separate again.".into();
    });
    s.prune_unreferenced_captures();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identify::Kind;

    /// A page of `mm` in one color with a dark mark in its top left corner.
    fn page(s: &mut State, mm: (f32, f32), dpi: u32, shade: u16) -> u64 {
        let px = |v: f32| (v / 25.4 * dpi as f32).round() as u32;
        let (w, h) = (px(mm.0), px(mm.1));
        let mut img = Image16 { width: w, height: h, data: vec![shade; (w * h * 4) as usize], srgb: true };
        for y in 0..h / 8 {
            img.data[(y * w * 4) as usize..][..(w / 8 * 4) as usize].fill(4000);
        }
        img.data.iter_mut().skip(3).step_by(4).for_each(|v| *v = u16::MAX);
        let req = shinscan_devices::ScanRequest {
            source: shinscan_devices::Source::Flatbed,
            resolution: dpi,
            color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let mut p = doc::new_page(s, img, req, String::new());
        p.region = Some(Item { center: [w as f32 / 2.0, h as f32 / 2.0], size: [w as f32, h as f32], angle_deg: 0.0 });
        p.opts = Some(PageOptions { paper: Some(A4), sheet_mode: SheetMode::Embed, ..Default::default() });
        p.kind = Kind::Id;
        let id = p.id;
        s.pages.push(p);
        doc::render_now(s, id);
        id
    }

    const CARD: (f32, f32) = (85.6, 53.98);

    #[test]
    fn front_and_back_stand_centered_at_real_size_and_come_apart_unchanged() {
        let mut s = crate::initial_state();
        // The back was scanned finer: both must still have their real size.
        let ids = [page(&mut s, CARD, 200, 50_000), page(&mut s, CARD, 300, 30_000)];
        s.pages[1].kind = Kind::Business;
        let before = s.pages[0].image().unwrap();
        doc::select(&mut s, 1);
        assert_eq!(partners(&s), [0]);
        combine(&mut s, 0);
        assert_eq!((s.pages.len(), doc::selected_index(&s)), (1, Some(0)));
        let id = s.pages[0].id;
        doc::render_now(&mut s, id);
        let p = &s.pages[0];
        let img = crate::wide(&p.image().unwrap());
        let (cw, ch, gap) = (674, 425, 157);
        assert_eq!(img.size(), (cw, ch * 2 + gap));
        let at = |x: u32, y: u32| img.data[((y * cw + x) * 4) as usize];
        assert_eq!([at(400, 200), at(400, ch + gap / 2), at(400, ch + gap + 200)], [50_000, u16::MAX, 30_000]);
        assert_eq!([at(3, 3), at(3, ch + gap + 3)], [4000, 4000], "both keep their direction");
        // In the middle of an upright A4 page.
        let sheet = crate::page_state::pdf_sheet_for(p).unwrap();
        assert_eq!(sheet.size_mm, A4);
        assert!((sheet.offset_mm.0 - (210.0 - 85.6) / 2.0).abs() < 0.1 && (sheet.offset_mm.1 - (297.0 - 127.96) / 2.0).abs() < 0.2);
        assert!(p.exportable(&s) && partners(&s).is_empty());
        let path = std::env::temp_dir().join(format!("shinscan-sides-{}.pdf", std::process::id()));
        crate::jobs::write_export(&[doc::build_export_page(&s, p).unwrap()], &path, 0, &[]).unwrap();
        let pdf = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let count = |what: &str| pdf.windows(what.len()).filter(|w| *w == what.as_bytes()).count();
        assert_eq!((count("/MediaBox [0 0 595.276 841.890]"), count("/Width 674 /Height 425"), count("/Subtype /Image")), (1, 2, 2));

        // The scans stay while they are needed, and hand edits hold the page together.
        s.prune_unreferenced_captures();
        assert!(s.pages[0].sides.iter().all(|q| s.captures.get(q.capture_id).is_some()));
        s.pages[0].redactions.push(Default::default());
        separate(&mut s);
        assert_eq!(s.pages.len(), 1);
        s.pages[0].redactions.clear();
        separate(&mut s);
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), ids);
        doc::render_now(&mut s, ids[0]);
        assert_eq!(crate::wide(&s.pages[0].image().unwrap()).data, crate::wide(&before).data);
        assert_eq!((s.pages[0].kind, s.pages[1].kind), (Kind::Id, Kind::Business));
    }

    #[test]
    fn items_on_one_sheet_stay_separate_and_can_be_turned_and_swapped() {
        let mut s = crate::initial_state();
        let ids = [page(&mut s, CARD, 100, 50_000), page(&mut s, CARD, 100, 30_000)];
        doc::select(&mut s, 0);
        combine(&mut s, 1);
        let id = s.pages[0].id;
        doc::render_now(&mut s, id);
        s.pages[0].pending = false;
        // A choice made for the sheet outlives changes to its items.
        s.pages[0].opts.as_mut().unwrap().sheet_align = SheetAlign::TopCenter;

        change(&mut s, Change::Swap);
        doc::render_now(&mut s, id);
        s.pages[0].pending = false;
        let shade = |s: &State, y: u32| {
            let img = crate::wide(&s.pages[0].image().unwrap());
            img.data[((y * img.width + img.width / 2) * 4) as usize]
        };
        assert_eq!((shade(&s, 100), shade(&s, 213 + 79 + 100)), (30_000, 50_000));

        assert!(allows(&s.pages[0], Change::Turn(1)));
        change(&mut s, Change::Turn(1));
        doc::render_now(&mut s, id);
        s.pages[0].pending = false;
        let img = crate::wide(&s.pages[0].image().unwrap());
        assert_eq!(img.size(), (337, 213 + 79 + 337));
        // The mark went from the top left to the top right corner of the lower item only.
        let at = |x: u32, y: u32| img.data[((y * img.width + x) * 4) as usize];
        let left = (337 - 213) / 2;
        assert_eq!([at(3, 3), at(left + 210, 213 + 79 + 3), at(left + 3, 213 + 79 + 3)], [4000, 4000, 50_000]);
        assert_eq!((s.pages.len(), s.pages[0].id), (1, id));
        assert_eq!(s.pages[0].opts.unwrap().sheet_align, SheetAlign::TopCenter);

        // Hand edits lie on the sheet as it is, so it can't change under them.
        s.pages[0].redactions.push(Default::default());
        assert!(!allows(&s.pages[0], Change::Swap));
        s.pages[0].redactions.clear();
        separate(&mut s);
        assert_eq!(s.pages.iter().map(|p| (p.id, p.turns)).collect::<Vec<_>>(), [(ids[1], 0), (ids[0], 1)]);

        // Too tall when turned: two of these fit lying down, not with one standing.
        let mut s = crate::initial_state();
        page(&mut s, (190.0, 120.0), 50, 50_000);
        page(&mut s, (190.0, 120.0), 50, 30_000);
        doc::select(&mut s, 0);
        combine(&mut s, 1);
        s.pages[0].pending = false;
        assert!(allows(&s.pages[0], Change::Swap) && !allows(&s.pages[0], Change::Turn(0)));
    }

    #[test]
    fn a_scanned_other_side_joins_its_front_only_when_it_is_ready_and_fits() {
        let waiting = |back: (f32, f32)| {
            let mut s = crate::initial_state();
            s.busy = crate::Busy::Idle;
            // Another page lies between the front and the new scan.
            let front = page(&mut s, CARD, 100, 50_000);
            let other = page(&mut s, CARD, 100, 40_000);
            let back = page(&mut s, back, 100, 30_000);
            s.other_side = Some(OtherSide { front, back: Some(back) });
            (s, [front, other, back])
        };
        let (mut s, ids) = waiting(CARD);
        s.pages[2].auto_identify = true;
        assert!(!settle(&mut s) && s.pages.len() == 3, "it has no type yet");
        s.pages[2].auto_identify = false;
        assert!(settle(&mut s) && s.other_side.is_none());
        assert_eq!(s.pages[0].sides.iter().map(|p| p.id).collect::<Vec<_>>(), [ids[0], ids[2]]);
        assert_eq!((s.pages.len(), s.pages[1].id, doc::selected_index(&s)), (2, ids[1], Some(0)));

        // Something else was scanned: every page stays as it is.
        let (mut s, ids) = waiting((150.0, 200.0));
        assert!(settle(&mut s) && s.other_side.is_none());
        assert_eq!(s.pages.iter().map(|p| p.id).collect::<Vec<_>>(), ids);

        // The front was removed meanwhile.
        let (mut s, _) = waiting(CARD);
        s.pages.remove(0);
        assert!(settle(&mut s) && s.other_side.is_none() && s.pages.len() == 2);

        // Nothing is waiting: neighbours of one size are never joined by themselves.
        let (mut s, _) = waiting(CARD);
        s.other_side = None;
        assert!(!settle(&mut s) && s.pages.len() == 3);
    }

    #[test]
    fn a_card_on_a_whole_scan_is_cut_out_and_joins() {
        let mut s = crate::initial_state();
        s.busy = crate::Busy::Idle;
        let ids = [page(&mut s, (216.0, 297.0), 100, 60_000), page(&mut s, (125.0, 176.0), 100, 50_000), page(&mut s, CARD, 100, 30_000)];
        let p = &mut s.pages[0];
        (p.kind, p.opts, p.region) = (Kind::Raw, None, None);
        doc::select(&mut s, 2);
        assert!(partners(&s).is_empty(), "a page with nothing found on it");
        // A tilted card, so its box is larger than the card.
        (s.pages[0].suggested_kind, s.pages[0].detected_rect) = (Some(Kind::Id), Some([0.2, 0.2, 0.62, 0.41]));
        assert_eq!(partners(&s), [0]);
        combine(&mut s, 0);
        assert_eq!((s.pages.len(), s.pages[0].kind), (3, Kind::Id), "it waits for the cut");
        assert!(s.pages[0].opts.is_some_and(|o| o.crop && o.straighten) && s.pages[0].pending && !settle(&mut s));
        // The cut arrives.
        let cut = page(&mut s, CARD, 100, 60_000);
        let cut = s.pages.iter().position(|p| p.id == cut).map(|n| s.pages.remove(n)).unwrap();
        let p = &mut s.pages[0];
        (p.rendered, p.rendered_size, p.pending) = (cut.rendered, cut.rendered_size, false);
        assert!(settle(&mut s));
        assert_eq!(s.pages[0].sides.iter().map(|p| p.id).collect::<Vec<_>>(), [ids[0], ids[2]]);
        assert_eq!((s.pages.len(), s.pages[1].id), (2, ids[1]));
    }

    #[test]
    fn pages_far_apart_share_a_sheet_and_the_others_keep_their_order() {
        for (shown, other) in [(1, 3), (3, 1)] {
            let mut s = crate::initial_state();
            let ids: Vec<u64> = [(125.0, 176.0), CARD, CARD, CARD, (105.0, 148.0)].into_iter().map(|mm| page(&mut s, mm, 100, 50_000)).collect();
            doc::select(&mut s, shown);
            assert_eq!(partners(&s), [1, 2, 3].into_iter().filter(|&n| n != shown).collect::<Vec<_>>());
            combine(&mut s, other);
            assert_eq!(s.pages[1].sides.iter().map(|p| p.id).collect::<Vec<_>>(), [ids[1], ids[3]], "the first one on top");
            assert_eq!([s.pages[0].id, s.pages[2].id, s.pages[3].id], [ids[0], ids[2], ids[4]]);
            assert_eq!(doc::selected_index(&s), Some(1));
            // A page of another size is refused.
            doc::select(&mut s, 2);
            combine(&mut s, 0);
            assert_eq!(s.pages.len(), 4);
        }
    }

    #[test]
    fn any_page_of_one_size_that_fits_is_offered() {
        let offered = |a, b| {
            let mut s = crate::initial_state();
            page(&mut s, a, 100, 50_000);
            page(&mut s, b, 100, 50_000);
            doc::select(&mut s, 0);
            partners(&s)
        };
        assert_eq!(offered(CARD, CARD), [1]);
        assert_eq!(offered(CARD, (53.98, 85.6)), [1], "a back printed the other way");
        assert_eq!(offered((125.0, 88.0), (125.0, 88.0)), [1]);
        assert!(offered(CARD, (105.0, 148.0)).is_empty());
        assert!(offered((210.0, 297.0), (210.0, 297.0)).is_empty());

        // Wherever they are; a page on its own, or one still rendering, offers nothing.
        let mut s = crate::initial_state();
        for _ in 0..3 {
            page(&mut s, CARD, 100, 50_000);
        }
        doc::select(&mut s, 1);
        assert_eq!(partners(&s), [0, 2]);
        s.pages[2].pending = true;
        assert_eq!(partners(&s), [0]);
        s.pages.truncate(1);
        doc::select(&mut s, 0);
        assert!(partners(&s).is_empty());
        combine(&mut s, 1);
        assert_eq!(s.pages.len(), 1);
    }

    /// Two cards joined on A4 at 100 dpi, ready for export.
    fn joined(a: (f32, f32), b: (f32, f32), shades: [u16; 2]) -> State {
        let mut s = crate::initial_state();
        page(&mut s, a, 100, shades[0]);
        page(&mut s, b, 100, shades[1]);
        doc::select(&mut s, 0);
        combine(&mut s, 1);
        done(&mut s);
        s
    }

    fn done(s: &mut State) {
        let id = s.pages[0].id;
        doc::render_now(s, id);
        s.pages[0].pending = false;
    }

    /// The PDF of the first page, with its items apart or as one picture: how many images it
    /// holds, and how it looks.
    fn exported(s: &State, apart: bool, opts: shinscan_image::ExportOptions) -> (usize, Image16) {
        static NUMBER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("shinscan-parts-{}-{n}.pdf", std::process::id()));
        let mut p = doc::build_export_page(s, &s.pages[0]).unwrap();
        if !apart {
            p.parts.clear();
        }
        crate::jobs::write_export_with_options(&[p], &path, opts, &[], &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let images = bytes.windows(15).filter(|w| w == b"/Subtype /Image").count();
        let mut look = None;
        crate::pdf::render_pages(bytes, |_| {}, |_, _, r| look = Some(r.unwrap().0)).unwrap();
        (images, crate::wide(&look.unwrap()))
    }

    /// Pixels of 8-bit levels that differ by more than rounding.
    fn differing(a: &Image16, b: &Image16) -> usize {
        assert_eq!(a.size(), b.size());
        a.data.chunks_exact(4).zip(b.data.chunks_exact(4)).filter(|(p, q)| p.iter().zip(*q).any(|(&x, &y)| x.abs_diff(y) > 3 * 257)).count()
    }

    #[test]
    fn a_pdf_holds_the_two_items_as_images_of_their_own_and_looks_the_same() {
        use shinscan_image::{ExportDpi, ExportEncoding, ExportOptions};
        for (back, turns) in [(CARD, 0), (CARD, 1), (CARD, 2), ((53.98, 85.6), 0), ((53.98, 85.6), 3)] {
            let mut s = joined(CARD, back, [50_000, 30_000]);
            for _ in 0..turns {
                doc::turn(&mut s.pages[0], 1);
            }
            done(&mut s);
            for encoding in [ExportEncoding::MatchPage, ExportEncoding::Gray8, ExportEncoding::Bw1] {
                let opts = ExportOptions { encoding, ..Default::default() };
                let ((two, apart), (one, whole)) = (exported(&s, true, opts), exported(&s, false, opts));
                assert_eq!((two, one), (2, 1), "{back:?} turned {turns}, {encoding:?}");
                // The edges of the pictures may round to the next pixel of the 300 dpi view.
                let (off, all) = (differing(&apart, &whole), apart.data.len() / 4);
                assert!(off * 1000 < all, "{back:?} turned {turns}, {encoding:?}: {off} of {all}");
            }
            // Reduced: the items stay in place and keep their size.
            let opts = ExportOptions { dpi: ExportDpi::Max(72), ..Default::default() };
            let ((two, apart), (_, whole)) = (exported(&s, true, opts), exported(&s, false, opts));
            let (off, all) = (differing(&apart, &whole), apart.data.len() / 4);
            assert!(two == 2 && off * 100 < all, "{back:?} turned {turns}, reduced: {off} of {all}");
        }
        // A blank back needs no image.
        let s = joined(CARD, CARD, [50_000, u16::MAX]);
        let mut s = s;
        let mut img = crate::wide(&s.pages[0].image().unwrap());
        let half = img.data.len() / 2;
        img.data[half..].fill(u16::MAX);
        s.pages[0].rendered = Some(crate::packed(&img));
        assert_eq!(exported(&s, true, Default::default()).0, 1);
    }

    /// "Before" is put together from the two scans again; with nothing changed on them that must
    /// give the very same picture, also with an item turned and the page turned as a whole.
    #[test]
    fn a_joined_page_before_its_changes_has_both_items_in_their_places() {
        let mut s = joined((85.6, 54.0), (80.0, 50.0), [50_000, 40_000]);
        change(&mut s, Change::Turn(1));
        s.pages[0].turns = 1;
        done(&mut s);
        let before = crate::before::make_now(&mut s);
        let (before, after) = (crate::wide(&before), crate::wide(&s.pages[0].image().unwrap()));
        assert_eq!((before.size(), differing(&before, &after)), (after.size(), 0));
    }

    #[test]
    fn a_joined_page_changed_as_a_whole_stays_one_image() {
        let same = |s: &State, what: &str| {
            assert!(parts(&s.pages[0]).is_empty(), "{what}");
            let ((one, a), (_, b)) = (exported(s, true, Default::default()), exported(s, false, Default::default()));
            assert!(one == 1 && a.data == b.data, "{what}");
        };
        let fresh = || joined(CARD, CARD, [50_000, 30_000]);
        assert_eq!(parts(&fresh().pages[0]).len(), 2);

        let mut s = fresh();
        s.pages[0].crop = Some([0.1, 0.1, 0.9, 0.9]);
        same(&s, "cropped");
        let mut s = fresh();
        s.pages[0].redactions.push([0.2, 0.3, 0.6, 0.6]);
        same(&s, "a box across the gap");
        let mut s = fresh();
        s.pages[0].marks.push(shinscan_image::Mark::Stroke { points: vec![[0.5, 0.1], [0.5, 0.9]], radius: 0.02, erase: false });
        same(&s, "a stroke across the gap");
        let mut s = fresh();
        s.pages[0].opts.as_mut().unwrap().sheet_mode = SheetMode::Blend;
        done(&mut s);
        same(&s, "merged with the sheet");
        let mut s = fresh();
        s.pages[0].tone.invert = !s.pages[0].tone.invert;
        same(&s, "the white between them turned black");

        // Nothing between the items is ever lost, whatever put it there.
        let mut s = fresh();
        let mut img = crate::wide(&s.pages[0].image().unwrap());
        let at = (img.height / 2 * img.width + img.width / 2) as usize * 4;
        img.data[at..at + 3].fill(0);
        s.pages[0].rendered = Some(crate::packed(&img));
        let ((one, a), (_, b)) = (exported(&s, true, Default::default()), exported(&s, false, Default::default()));
        assert!(one == 1 && a.data == b.data, "a dot between the items");

        // A page of its own is one picture as before.
        let mut s = crate::initial_state();
        page(&mut s, CARD, 100, 50_000);
        s.pages[0].pending = false;
        assert!(parts(&s.pages[0]).is_empty() && exported(&s, true, Default::default()).0 == 1);
    }
}
