//! Detached live preview window (`rune::SharedWindowSpec<State>`):
//! lets users keep a full-screen / second-monitor live preview open while tweaking
//! crops, cleanup, or tone on the primary window. Automatically updates on every edit.

use std::hash::{Hash, Hasher};

use rune::{Cx, Drag, El, Key, KeyEvent, Phase, SharedWindowSpec, Tx, WheelEvent, WindowHandle, col, el, row, text};
use rune_kit::{Button, glyphs, root};

use crate::chrome::{Size, Style, button, font, icon_button, look, px};
use crate::ui::{BASE_TEXT_SCALE, canvas_grey, kit, step_page};
use crate::{State, doc, icons, jobs};

/// Longest side in pixels for the detached live preview surface.
const PREVIEW_MAX_PX: u32 = 2048;

#[derive(Default)]
pub(crate) struct PreviewWindow {
    pub(crate) open: bool,
    pub(crate) handle: Option<WindowHandle>,
    pub(crate) show_before: bool,
    /// `0.0` = Fit in window; positive = explicit scale factor (`1.0` = 100%).
    pub(crate) zoom: f32,
    pub(crate) pan: [f32; 2],
    drag_start: [f32; 2],
    pub(crate) seq: u64,
    pub(crate) cached_fp: Option<u64>,
    pub(crate) cached: Option<(u32, u32, rune::Pixels)>,
}

/// Opens the detached live preview window, or focuses it if already open.
pub(crate) fn open_or_focus(s: &mut State) {
    if s.preview_win.open {
        if let Some(h) = &s.preview_win.handle {
            h.open();
            h.focus();
            return;
        }
    }
    let Some(app) = jobs::handle() else {
        return;
    };
    let spec = SharedWindowSpec::new("shinscan-preview", "ShinScan — Live Preview", (920.0, 720.0), view)
        .min_size((420.0, 320.0))
        .color_scheme(s.appearance)
        .on_key(on_key)
        .on_close(on_close);
    let handle = app.open_shared_window(spec);
    s.preview_win.open = true;
    s.preview_win.handle = Some(handle);
    s.preview_win.cached_fp = None;
}

fn on_close(s: &mut State, _: &mut Tx) {
    s.preview_win.open = false;
    s.preview_win.handle = None;
    s.preview_win.cached = None;
    s.preview_win.cached_fp = None;
}

fn on_key(s: &mut State, e: &KeyEvent, tx: &mut Tx) -> bool {
    match &e.key {
        Key::Escape => {
            if s.preview_win.zoom > 0.0 {
                s.preview_win.zoom = 0.0;
                s.preview_win.pan = [0.0, 0.0];
                tx.instant();
            } else if let Some(h) = &s.preview_win.handle {
                h.close();
            }
            true
        }
        Key::PageUp | Key::Left => {
            step_page(s, -1);
            true
        }
        Key::PageDown | Key::Right => {
            step_page(s, 1);
            true
        }
        Key::Text(t) if t.as_str() == "\\" => {
            s.preview_win.show_before = !s.preview_win.show_before;
            true
        }
        Key::Command('0') => {
            s.preview_win.zoom = 0.0;
            s.preview_win.pan = [0.0, 0.0];
            tx.instant();
            true
        }
        Key::Command('1') => {
            s.preview_win.zoom = 1.0;
            s.preview_win.pan = [0.0, 0.0];
            tx.instant();
            true
        }
        _ => false,
    }
}

fn preview_fingerprint(s: &State) -> Option<u64> {
    let page = doc::shown(s)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    page.id.hash(&mut h);
    page.rev.hash(&mut h);
    s.image_rev.hash(&mut h);
    s.preview_win.show_before.hash(&mut h);
    page.crop.map(|c| c.map(f32::to_bits)).hash(&mut h);
    page.redactions.len().hash(&mut h);
    let tone = s.shown_tone();
    tone.exposure.to_bits().hash(&mut h);
    tone.black.to_bits().hash(&mut h);
    tone.white.to_bits().hash(&mut h);
    tone.gamma.to_bits().hash(&mut h);
    tone.invert.hash(&mut h);
    tone.dmax.to_bits().hash(&mut h);
    tone.levels.black.map(f32::to_bits).hash(&mut h);
    tone.levels.white.map(f32::to_bits).hash(&mut h);
    tone.levels.gamma.map(f32::to_bits).hash(&mut h);
    Some(h.finish())
}

/// Syncs the detached preview texture whenever the shown page or live tone changes.
/// Zero work runs while the preview window is closed.
pub(crate) fn sync(s: &mut State) {
    if !s.preview_win.open {
        return;
    }
    let Some(fp) = preview_fingerprint(s) else {
        s.preview_win.cached = None;
        s.preview_win.cached_fp = None;
        return;
    };
    if s.preview_win.cached_fp == Some(fp) {
        return;
    }
    let Some(page) = doc::shown(s) else { return };
    let img = if s.preview_win.show_before {
        s.split.as_ref().map(|(_, i)| i.clone()).or_else(|| page.image()).or_else(|| s.image.clone())
    } else {
        page.image().or_else(|| s.image.clone())
    };
    let Some(img) = img else { return };
    let tone = if s.preview_win.show_before { page.plain_tone() } else { s.shown_tone() };
    let crop = page.crop;
    s.preview_win.cached_fp = Some(fp);
    s.preview_win.seq = s.preview_win.seq.wrapping_add(1);
    jobs::render_detached_preview(s.preview_win.seq, img, crop, tone, PREVIEW_MAX_PX);
}

pub(crate) fn ready(s: &mut State, seq: u64, w: u32, h: u32, rgba: Vec<u8>) {
    if !s.preview_win.open || seq != s.preview_win.seq {
        return;
    }
    s.preview_win.cached = Some((w, h, rune::Pixels::from_rgba(w, h, rgba)));
}

pub(crate) fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = match s.appearance {
        rune::ColorScheme::Dark => true,
        rune::ColorScheme::Light => false,
        rune::ColorScheme::System => cx.system_dark(),
    };
    let (width, height) = cx.window_size();
    let scale = (BASE_TEXT_SCALE * cx.system_text_scale() * s.text_size).clamp(0.75, 2.0);
    let k = kit(dark, cx.system_increased_contrast(), scale);
    let l = look(&k);
    let grey = canvas_grey(dark);

    let stage_w = (width - 32.0).max(120.0);
    let stage_h = (height - 96.0).max(120.0);
    let canvas_el = match &s.preview_win.cached {
        Some((iw, ih, pixels)) if *iw > 0 && *ih > 0 => {
            let fit = (stage_w / *iw as f32).min(stage_h / *ih as f32).min(1.0);
            let z = if s.preview_win.zoom > 0.0 { s.preview_win.zoom } else { fit };
            let dw = (*iw as f32 * z).max(1.0);
            let dh = (*ih as f32 * z).max(1.0);
            let left = (stage_w - dw) * 0.5 + s.preview_win.pan[0];
            let top = (stage_h - dh) * 0.5 + s.preview_win.pan[1];
            el()
                .key("detached-preview-stage")
                .w(stage_w)
                .h(stage_h)
                .clip_x()
                .clip_y()
                .cursor(rune::Cursor::Grab)
                .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down if d.clicks == 2 => {
                        s.preview_win.zoom = 0.0;
                        s.preview_win.pan = [0.0, 0.0];
                        tx.instant();
                    }
                    Phase::Down => s.preview_win.drag_start = s.preview_win.pan,
                    Phase::Move => {
                        s.preview_win.pan = [s.preview_win.drag_start[0] + d.dx, s.preview_win.drag_start[1] + d.dy];
                        tx.instant();
                    }
                    _ => {}
                })
                .on_wheel(|s: &mut State, e: WheelEvent, tx: &mut Tx| {
                    let base = if s.preview_win.zoom > 0.0 { s.preview_win.zoom } else { 0.5 };
                    s.preview_win.zoom = (base * (e.dy * 0.004).exp()).clamp(0.05, 8.0);
                    tx.instant();
                    true
                })
                .on_magnify(|s: &mut State, ev: rune::MagnifyEvent, tx: &mut Tx| {
                    let base = if s.preview_win.zoom > 0.0 { s.preview_win.zoom } else { 0.5 };
                    let factor = (1.0 + ev.delta).clamp(0.25, 4.0);
                    s.preview_win.zoom = (base * factor).clamp(0.05, 8.0);
                    tx.instant();
                    true
                })
                .child(el().pixels(pixels).absolute(left, top).w(dw).h(dh))
        }
        _ => col()
            .w_full()
            .grow(1.0)
            .center()
            .child(text("No page selected").font(font(15.0, 500.0)).color(k.c.text_muted)),
    };

    let page_label = match (doc::selected_index(s), s.pages.len()) {
        (Some(i), n) if n > 0 => format!("Page {} of {n}", i + 1),
        _ => "Preview".into(),
    };
    let bar = row()
        .key("detached-preview-bar")
        .h(px(44.0))
        .px(px(10.0))
        .gap(px(6.0))
        .center_y()
        .radius(px(12.0))
        .fill(k.c.bg_base)
        .border(1.0, l.edge_strong)
        .child(
            icon_button(&k, &glyphs::CHEVRON_LEFT, "Previous page", 30.0, 30.0)
                .disabled(s.pages.len() < 2)
                .on_press(|s: &mut State| step_page(s, -1))
                .build(&k)
                .radius(px(7.0)),
        )
        .child(text(page_label).font(font(13.0, 500.0)).color(k.c.text_base).px(px(4.0)))
        .child(
            icon_button(&k, &glyphs::CHEVRON_RIGHT, "Next page", 30.0, 30.0)
                .disabled(s.pages.len() < 2)
                .on_press(|s: &mut State| step_page(s, 1))
                .build(&k)
                .radius(px(7.0)),
        )
        .child(col().w(1.0).h(px(18.0)).mx(px(4.0)).fill(l.edge).a11y_hidden())
        .child(
            button(
                &k,
                Button::new(if s.preview_win.show_before { "Before" } else { "After" })
                    .icon(if s.preview_win.show_before { &icons::BEFORE } else { &icons::AFTER })
                    .pressed(s.preview_win.show_before)
                    .on_press(|s: &mut State| s.preview_win.show_before = !s.preview_win.show_before),
                Style::Quiet,
                Size::Small,
            )
            .radius(px(7.0)),
        )
        .child(
            button(
                &k,
                Button::new("Fit").on_press(|s: &mut State, tx: &mut Tx| {
                    s.preview_win.zoom = 0.0;
                    s.preview_win.pan = [0.0, 0.0];
                    tx.instant();
                }),
                Style::Quiet,
                Size::Small,
            )
            .radius(px(7.0)),
        )
        .child(
            button(
                &k,
                Button::new("100%").on_press(|s: &mut State, tx: &mut Tx| {
                    s.preview_win.zoom = 1.0;
                    s.preview_win.pan = [0.0, 0.0];
                    tx.instant();
                }),
                Style::Quiet,
                Size::Small,
            )
            .radius(px(7.0)),
        );

    let body = col()
        .w_full()
        .h_full()
        .fill(grey)
        .padding(16.0)
        .gap(12.0)
        .items_center()
        .child(col().w_full().grow(1.0).min_h(0.0).center().child(canvas_el))
        .child(crate::chrome::floating(bar));
    root(body, Vec::new())
}
