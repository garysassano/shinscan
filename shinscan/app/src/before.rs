//! Before, Split and After: the page as it is, the same page before cleaning, filters, marks by
//! hand and color changes, or both with a divider to drag between them. Both have the same size
//! and place, so only what was changed changes on screen. What is blacked out stays black.

use std::sync::Arc;

use shinscan_image::{NativeImage, OutputColor};

use crate::jobs::{self, BeforePart};
use crate::page_state::{CanvasTool, set_tool};
use crate::{State, doc};

/// What the canvas shows of the page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Look {
    #[default]
    After,
    /// Before on the left of the divider ([`State::divider`]), after on the right.
    Split,
    Before,
}

/// The picture of the page shown last with the switch on, kept so that switching is instant.
pub(crate) struct Before {
    page: u64,
    rev: u64,
    /// `None` while it is being made.
    image: Option<Arc<NativeImage>>,
    _lease: Option<Arc<crate::capture::ResidentImage>>,
}

/// Whether anything on the page would look different.
fn changed(p: &doc::Page) -> bool {
    let cleaned = p.opts.is_some_and(|o| o.clean || o.darken || o.stains || o.despeckle || o.color != OutputColor::Color || o.filters.any());
    cleaned || !p.marks.is_empty() || p.tone != p.plain_tone() || p.sides.iter().any(changed)
}

pub(crate) fn available(s: &State) -> bool {
    s.live_size.is_none() && !crate::multi::reviewing(s)
        && doc::shown(s).is_some_and(|p| p.rendered_size.is_some() && changed(p))
}

pub(crate) fn show(s: &mut State, look: Look) {
    if s.compare == look || (s.compare == Look::After && !available(s)) {
        return;
    }
    if look != Look::After {
        set_tool(s, CanvasTool::Move);
    }
    s.compare = look;
    doc::refresh_image(s, false);
}

/// Between before and after with one key.
pub(crate) fn flip(s: &mut State) {
    show(s, if s.compare == Look::Before { Look::After } else { Look::Before });
}

/// The divider on or off.
pub(crate) fn toggle_split(s: &mut State) {
    show(s, if s.compare == Look::Split { Look::After } else { Look::Split });
}

/// Back to the page as it is.
pub(crate) fn off(s: &mut State) {
    show(s, Look::After);
}

/// Something on the page changed, which Before alone would not show.
pub(crate) fn edited(s: &mut State) {
    if s.compare == Look::Before {
        off(s);
    }
}

/// The page before its changes, once it is made.
pub(crate) fn picture(s: &State) -> Option<&Arc<NativeImage>> {
    let p = doc::shown(s).filter(|_| s.compare != Look::After)?;
    s.before.as_ref().filter(|b| (b.page, b.rev) == (p.id, p.rev))?.image.as_ref()
}

/// The picture to show instead of the page, once it is made.
pub(crate) fn showing(s: &State) -> Option<&Arc<NativeImage>> {
    picture(s).filter(|_| s.compare == Look::Before)
}

/// Keeps the left of the divider for the canvas. While a change is being worked out the last one
/// stays, so that the page does not flash.
pub(crate) fn keep_split(s: &mut State, before: Option<Arc<NativeImage>>) {
    let size = s.image.as_ref().map(|i| i.size());
    if s.compare != Look::Split {
        s.split = None;
    } else if let Some(b) = before {
        if !s.split.as_ref().is_some_and(|(_, old)| Arc::ptr_eq(old, &b)) {
            s.split = Some((s.image_rev, b));
        }
    }
    s.split.take_if(|(_, b)| Some(b.size()) != size);
}

/// Has the shown page's picture made unless it is there or on its way.
pub(crate) fn prepare(s: &mut State) {
    let Some(p) = doc::shown(s) else { return };
    let (id, rev) = (p.id, p.rev);
    if s.before.as_ref().is_some_and(|b| (b.page, b.rev) == (id, rev)) {
        return;
    }
    let captures: Vec<u64> = p.sides.iter().map(|q| q.capture_id).chain([p.capture_id]).collect();
    s.before = None;
    let mut there = true;
    for c in captures {
        if s.captures.get(c).is_none_or(|r| r.resident.is_none()) {
            // The page is refreshed when the original has been read again.
            doc::request_reload(s, c);
            there = false;
        }
    }
    if !there {
        return;
    }
    let Some((part, sides)) = doc::shown(s).and_then(|p| parts(s, p)) else { return };
    s.before = Some(Before { page: id, rev, image: None, _lease: None });
    jobs::before(id, rev, part, sides);
}

fn parts(s: &State, p: &doc::Page) -> Option<(BeforePart, Option<([BeforePart; 2], u16, u32)>)> {
    let part = |p: &doc::Page, size: (u32, u32)| {
        Some(BeforePart {
            capture: s.captures.get(p.capture_id)?.resident.clone()?,
            region: p.region,
            opts: p.opts,
            turns: p.turning(),
            dpi: p.dpi(),
            axes: (p.source_meta.dpi_x, p.source_meta.dpi_y),
            fed_trim_mm: doc::fed_trim_mm_for(s, p),
            crop: p.crop,
            size,
        })
    };
    let sides = match &p.sides[..] {
        [a, b] => {
            let dpi = p.source_meta.dpi_x;
            let side = |q: &doc::Page| part(q, crate::sides::pixels_at(q, dpi)?);
            Some(([side(a)?, side(b)?], if a.tone.invert { 0 } else { u16::MAX }, p.original_size.1))
        }
        _ => None,
    };
    Some((part(p, p.original_size)?, sides))
}

/// The picture arrived.
pub(crate) fn made(s: &mut State, id: u64, rev: u64, image: Option<Arc<NativeImage>>) {
    let Some(b) = s.before.as_mut().filter(|b| (b.page, b.rev) == (id, rev)) else { return };
    match image {
        Some(image) => {
            let bytes = image.capacity_bytes() as u64;
            let lease = s.budgets.cpu.account_existing(crate::memory::MemoryOwner::Render, bytes);
            b._lease = Some(crate::capture::ResidentImage::new(image.clone(), lease));
            b.image = Some(image);
            if s.compare != Look::After {
                doc::refresh_image(s, false);
            }
        }
        None => {
            s.before = None;
            off(s);
            s.status = "Couldn't show this page before its changes.".into();
        }
    }
}

/// Without a window's event loop: makes the picture on this thread.
#[cfg(test)]
pub(crate) fn make_now(s: &mut State) -> Arc<NativeImage> {
    let p = doc::shown(s).unwrap();
    let (part, sides) = parts(s, p).unwrap();
    jobs::before_picture(&part, sides.as_ref()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wide;
    use shinscan_image::{Image16, ItemProfile, PageOptions, SheetMode};

    /// A gray, slightly turned page with square marks on a larger glass, and its page id.
    fn page(opts: PageOptions) -> State {
        let (w, h, dpi) = (850u32, 1170u32, 100u32);
        let mut data = vec![63_000u16; (w * h * 4) as usize];
        let (s, c) = 1.2f32.to_radians().sin_cos();
        for (i, p) in data.chunks_exact_mut(4).enumerate() {
            let (dx, dy) = ((i as u32 % w) as f32 - 330.0, (i as u32 / w) as f32 - 420.0);
            let (x, y) = (dx * c + dy * s, -dx * s + dy * c);
            if x.abs() < 280.0 && y.abs() < 380.0 {
                let mark = x.abs() < 240.0 && y.abs() < 340.0 && (x + 240.0) % 60.0 < 22.0 && (y + 340.0) % 80.0 < 18.0;
                p[..3].fill(if mark { 14_000 } else { 55_000 });
            } else if x.abs() < 282.0 && y.abs() < 382.0 {
                p[..3].fill(38_000);
            }
        }
        let img = Image16 { width: w, height: h, data, srgb: true };
        let mut st = crate::initial_state();
        let req = shinscan_devices::ScanRequest {
            source: shinscan_devices::Source::Flatbed,
            resolution: dpi,
            color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let p = doc::new_page(&mut st, img, req, String::new());
        let id = p.id;
        st.pages.push(p);
        st.pages[0].opts = Some(opts);
        doc::render_now(&mut st, id);
        doc::select(&mut st, 0);
        st
    }

    /// How far `b` would have to be moved so that its print lies on that of `a`.
    fn offset(a: &Image16, b: &Image16) -> (i32, i32) {
        let (w, h) = (a.width as i32, a.height as i32);
        let dark = |i: &Image16, x: i32, y: i32| i.data[((y * w + x) * 4) as usize] < 30_000;
        let misses = |dx: i32, dy: i32| {
            (4..h - 4).flat_map(|y| (4..w - 4).map(move |x| (x, y))).filter(|&(x, y)| dark(a, x + dx, y + dy) != dark(b, x, y)).count()
        };
        (-2..=2).flat_map(|dy| (-2..=2).map(move |dx| (dx, dy))).min_by_key(|&(dx, dy)| misses(dx, dy)).unwrap()
    }

    #[test]
    fn the_page_before_its_changes_lies_exactly_on_the_page_after() {
        let base = PageOptions { clean: true, crop: true, straighten: true, profile: ItemProfile::Automatic, ..Default::default() };
        let a4 = Some((210.0, 297.0));
        for (name, opts, turns) in [
            ("cut and straightened", base, 0),
            ("turned", base, 1),
            ("on a sheet", PageOptions { paper: a4, sheet_mode: SheetMode::Embed, ..base }, 0),
            ("merged with a sheet", PageOptions { paper: a4, sheet_mode: SheetMode::Blend, ..base }, 0),
            ("whole glass framed", PageOptions { paper: a4, sheet_mode: SheetMode::Blend, crop: false, ..base }, 0),
            ("centered", PageOptions { center: true, crop: false, ..base }, 0),
        ] {
            let mut s = page(opts);
            s.pages[0].turns = turns;
            let id = s.pages[0].id;
            doc::render_now(&mut s, id);
            let (after, before) = (wide(&s.pages[0].image().unwrap()), wide(&make_now(&mut s)));
            assert_eq!(after.size(), before.size(), "{name}");
            assert_eq!(offset(&after, &before), (0, 0), "{name}");
            // Only one of them is cleaned.
            let paper = |i: &Image16| i.data.chunks_exact(4).filter(|p| (50_000..60_000).contains(&p[0])).count();
            assert!(paper(&before) > 100_000 && paper(&after) < 20_000, "{name}: {} {}", paper(&before), paper(&after));
        }
    }

    #[test]
    fn the_switch_shows_the_page_unchanged_but_keeps_black_boxes_and_the_view() {
        let mut s = page(PageOptions { clean: true, ..Default::default() });
        assert!(available(&s));
        s.pages[0].redactions = vec![[0.2, 0.2, 0.5, 0.5]];
        doc::remark(&mut s.pages[0]);
        s.pages[0].tone.exposure = 1.0;
        doc::refresh_image(&mut s, false);
        s.view = shinscan_image::View { center: [300.0, 200.0], zoom: 3.0 };
        let after = wide(s.image.as_ref().unwrap());
        s.compare = Look::Before;
        let (p, picture) = ((s.pages[0].id, s.pages[0].rev), make_now(&mut s));
        s.before = Some(Before { page: p.0, rev: p.1, image: None, _lease: None });
        // Until it is made the page stays as it is, with its own light and color.
        assert_eq!(s.shown_tone().exposure, 1.0);
        made(&mut s, p.0, p.1, Some(picture));
        assert_eq!(s.shown_tone().exposure, 0.0);
        assert_eq!((s.view.center, s.view.zoom), ([300.0, 200.0], 3.0));
        let shown = wide(s.image.as_ref().unwrap());
        assert_eq!(shown.size(), after.size());
        assert_ne!(shown.data, after.data);
        let (w, h) = (shown.width as usize, shown.height as usize);
        for (x, y) in [(w / 4, h / 4), (w * 2 / 5, h * 2 / 5), (w * 49 / 100, h * 49 / 100)] {
            assert_eq!(shown.data[(y * w + x) * 4..][..3], [0, 0, 0], "{x},{y}");
        }
        // Split keeps the page and its color, with the same picture on the left of the divider.
        show(&mut s, Look::Split);
        assert_eq!((wide(s.image.as_ref().unwrap()).data == after.data, s.shown_tone().exposure), (true, 1.0));
        assert_eq!(wide(&s.split.as_ref().unwrap().1).data, shown.data);
        crate::page_state::edit_tone(&mut s, crate::page_state::ToneEdit::Exposure(0.5));
        assert!(s.compare == Look::Split && s.split.is_some(), "a change is watched against the original");
        flip(&mut s);
        assert!(s.compare == Look::Before && s.split.is_none());
        crate::page_state::edit_tone(&mut s, crate::page_state::ToneEdit::Exposure(1.0));
        assert_eq!(s.compare, Look::After, "Before alone would hide the change");
        assert_eq!(wide(s.image.as_ref().unwrap()).data, after.data);
        assert_eq!(s.view.zoom, 3.0);
    }

    #[test]
    fn nothing_to_compare_on_an_untouched_page() {
        let mut s = page(PageOptions { crop: true, straighten: true, ..Default::default() });
        assert!(!available(&s), "cutting and straightening are not switched");
        flip(&mut s);
        show(&mut s, Look::Split);
        assert_eq!(s.compare, Look::After);
        s.pages[0].tone.gamma = 1.4;
        assert!(available(&s));
        crate::page_state::edit_tone(&mut s, crate::page_state::ToneEdit::Toggle);
        assert!(!available(&s));
        crate::page_state::edit_tone(&mut s, crate::page_state::ToneEdit::Toggle);
        assert_eq!(s.pages[0].tone.gamma, 1.4, "switched back on as it was");
    }

    #[test]
    fn hand_edits_and_the_hand_crop_switch_off_and_on_without_losing_them() {
        let mut s = page(PageOptions::default());
        let plain = wide(&s.pages[0].image().unwrap());
        s.pages[0].crop = Some([0.1, 0.1, 0.6, 0.6]);
        s.pages[0].marks = vec![shinscan_image::Mark::WhiteArea([[0.2, 0.2], [0.5, 0.2], [0.5, 0.5], [0.2, 0.5]])];
        doc::remark(&mut s.pages[0]);
        doc::refresh_image(&mut s, false);
        let edited = wide(s.image.as_ref().unwrap());
        crate::brush::switch(&mut s);
        crate::crop::switch(&mut s);
        assert_eq!(wide(s.image.as_ref().unwrap()).data, plain.data, "off, the page is as it was");
        assert!(s.pages[0].hand_work(), "but nothing may treat it as untouched");
        // Turned while they are off, they still lie on the same spots.
        for quarters in [1, -1] {
            doc::turn(&mut s.pages[0], quarters);
        }
        crate::crop::switch(&mut s);
        crate::brush::switch(&mut s);
        assert_eq!(wide(s.image.as_ref().unwrap()).data, edited.data);
    }
}
