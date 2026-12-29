//! Redaction (DESIGN §7b tool rail): drag boxes over what must not be shared (an account number,
//! a name, a signature). Each box is part of the page's recipe (`Page.redactions`, page
//! fractions) and is **burned into the pixels** of the page that shows and exports, after the
//! marks are healed: an export holds solid black there and nothing of what was under it. The
//! original scan kept on disk is not redacted; the bar says so.
//!
//! The Adjust tab lists a page's boxes (`list`): size and place in millimetres, a button to take
//! each back, and the box outlined on the page while its row is hovered.

use crate::chrome::{Dress as _, Style};
use rune::{Drag, El, Phase, col, el::el, row, text};
use rune_kit::{Button, IconButton, Kit, glyphs};

use crate::page_state::CanvasTool;
use crate::{State, doc};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Redact {
    /// The box being drawn, from the press to the pointer, in canvas points.
    drawing: Option<([f32; 2], [f32; 2])>,
}

pub fn begin(s: &mut State) {
    if doc::shown(s).is_none_or(|p| p.rendered.is_none()) {
        return;
    }
    crate::page_state::set_tool(s, CanvasTool::Redact(Redact { drawing: None }));
}

pub fn end(s: &mut State) {
    if matches!(s.tool, CanvasTool::Redact(_)) {
        crate::page_state::set_tool(s, CanvasTool::Move);
    }
}

pub fn toggle(s: &mut State) {
    if matches!(s.tool, CanvasTool::Redact(_)) { end(s) } else { begin(s) }
}

pub fn drag(s: &mut State, d: &Drag) {
    let CanvasTool::Redact(r) = &mut s.tool else { return };
    let p = [d.x, d.y];
    match d.phase {
        Phase::Down => r.drawing = Some((p, p)),
        Phase::Move => {
            if let Some((a, _)) = r.drawing {
                r.drawing = Some((a, p));
            }
        }
        _ => {
            let drawn = r.drawing.take();
            if let Some((a, b)) = drawn.filter(|_| !d.cancelled()) {
                // A click, or a box under 3 points, is not a redaction.
                if (a[0] - b[0]).abs() >= 3.0 && (a[1] - b[1]).abs() >= 3.0 {
                    add(s, a, b);
                }
            }
        }
    }
}

fn add(s: &mut State, a: [f32; 2], b: [f32; 2]) {
    let (Some(p0), Some(p1)) = (crate::brush::to_page(s, a), crate::brush::to_page(s, b)) else { return };
    let rect = [p0[0].min(p1[0]).clamp(0.0, 1.0), p0[1].min(p1[1]).clamp(0.0, 1.0), p0[0].max(p1[0]).clamp(0.0, 1.0), p0[1].max(p1[1]).clamp(0.0, 1.0)];
    if rect[2] <= rect[0] || rect[3] <= rect[1] {
        return;
    }
    crate::history::transaction(s, "redaction", |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return };
        p.redactions.push(rect);
        doc::remark_in(p, &cpu);
        let n = p.redactions.len();
        doc::refresh_image(s, false);
        s.evict_to_budget(0);
        s.status = format!("{n} area{} blacked out on this page, burned into what you export. Ctrl+Z takes the last one back.", if n == 1 { "" } else { "s" });
    });
}

/// Takes the last box back (or via the floating redaction bar). Whether there was one.
pub fn undo(s: &mut State) -> bool {
    let has = doc::shown(s).is_some_and(|p| !p.redactions.is_empty());
    if !has {
        return false;
    }
    crate::history::transaction(s, "remove redaction", |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return false };
        if p.redactions.pop().is_none() {
            return false;
        }
        doc::remark_in(p, &cpu);
        doc::refresh_image(s, false);
        true
    })
}

pub fn clear(s: &mut State) {
    crate::history::transaction(s, "clear redactions", |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return };
        p.redactions.clear();
        doc::remark_in(p, &cpu);
        doc::refresh_image(s, false);
    });
}

/// Takes box `i` back.
fn remove(s: &mut State, i: usize) {
    crate::history::transaction(s, "remove redaction", |s| {
        let cpu = s.budgets.cpu.clone();
        let Some(p) = doc::shown_mut(s) else { return };
        if i >= p.redactions.len() {
            return;
        }
        p.redactions.remove(i);
        doc::remark_in(p, &cpu);
        s.redaction_hover = None;
        doc::refresh_image(s, false);
        s.status = "Redaction taken back: what was under it shows again.".into();
    });
}

/// The box being drawn (black, as it will be), or the listed box being pointed at, in a red
/// outline.
pub fn overlay(s: &State) -> Option<El> {
    let red = rune::color::hex("#ff4050").unwrap_or(rune::Color::WHITE);
    let frame = || el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).inert().clip_x().clip_y();
    if let CanvasTool::Redact(Redact { drawing: Some((a, b)) }) = s.tool {
        let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
        let (w, h) = ((a[0] - b[0]).abs(), (a[1] - b[1]).abs());
        return Some(frame().child(el().absolute(x, y).w(w).h(h).fill(rune::Color::BLACK.alpha(0.85)).border(1.5, red)));
    }
    let i = s.redaction_hover?;
    let r = *doc::shown(s)?.redactions.get(i)?;
    let (a, b) = (crate::brush::to_screen(s, [r[0], r[1]])?, crate::brush::to_screen(s, [r[2], r[3]])?);
    Some(frame().child(el().absolute(a[0] - 3.0, a[1] - 3.0).w(b[0] - a[0] + 6.0).h(b[1] - a[1] + 6.0).radius(3.0).border(2.0, red)))
}

/// Opens the tool, with the page's boxes under it. The controls live in Clean up.
pub fn controls(s: &State, k: &Kit) -> El {
    let open = matches!(s.tool, CanvasTool::Redact(_));
    let start = Button::new("Black out an area").icon(&crate::icons::REDACT).pressed(open)
        .help("Drag over what others should not read").on_press(toggle)
        .dress(k, Style::Quiet).key("tool-redact").w_full().h(crate::chrome::px(36.0))
        .radius(crate::chrome::px(8.0)).border(1.0, crate::chrome::look(k).edge);
    let below = list(s, k).unwrap_or_else(|| crate::ui::hint(k, "Hides private text in every export of this page."));
    col().w_full().gap(8.0).child(start).child(below)
}

/// The page's boxes; `None` when it has none.
fn list(s: &State, k: &Kit) -> Option<El> {
    let p = doc::shown(s)?;
    if p.redactions.is_empty() {
        return None;
    }
    let (w, h) = p.rendered.as_ref().map(|r| (r.width, r.height)).or(p.rendered_size).unwrap_or((0, 0));
    let (dx, dy) = p.rendered_dpi();
    let mm_x = |f: f32| f * w as f32 / dx.max(1.0) * 25.4;
    let mm_y = |f: f32| f * h as f32 / dy.max(1.0) * 25.4;
    let mut c = col().w_full().gap(2.0).role("list").label("Redactions");
    for (i, r) in p.redactions.iter().enumerate() {
        let (bw, bh, x, y) = (mm_x(r[2] - r[0]).round(), mm_y(r[3] - r[1]).round(), mm_x(r[0]).round(), mm_y(r[1]).round());
        let words = format!("{bw} × {bh} mm · at {x}, {y} mm");
        let spoken = format!("Redaction {}: {bw} by {bh} millimetres, {x} from the left, {y} down", i + 1);
        let hot = s.redaction_hover == Some(i);
        c = c.child(
            row()
                .key(format!("redaction-{i}"))
                .w_full()
                .gap(8.0)
                .px(6.0)
                .py(2.0)
                .center_y()
                .radius(6.0)
                .fill(if hot { k.c.bg_deep } else { rune::Color::TRANSPARENT })
                .role("listitem")
                .label(spoken)
                .on_hover_change(move |s: &mut State, inside: bool, _: &mut rune::Tx| {
                    if inside {
                        s.redaction_hover = Some(i);
                    } else if s.redaction_hover == Some(i) {
                        s.redaction_hover = None;
                    }
                })
                .child(el().w(10.0).h(10.0).radius(2.0).fill(rune::Color::BLACK).border(1.0, if hot { rune::color::hex("#ff4050").unwrap_or(k.c.text_muted) } else { k.c.text_muted }))
                .child(text(words).a11y_hidden().font(k.ty.text_small).color(k.c.text_base).truncate().grow(1.0).min_w(0.0))
                .child(IconButton::new(&glyphs::CLOSE).label("Take this redaction back").on_press(move |s: &mut State| remove(s, i)).build(k)),
        );
    }
    Some(
        col()
            .w_full()
            .gap(6.0)
            .child(c)
            .child(crate::ui::hint(k, "Black in every export of this page; the kept original is not redacted. Point at one to see it on the page.")),
    )
}

/// Undo, Clear all and Done, with what redaction does and doesn't cover.
pub fn bar(s: &State, k: &Kit, available: f32) -> Option<El> {
    let narrow = available < crate::ui::sz(215.0);
    if !matches!(s.tool, CanvasTool::Redact(_)) { return None; }
    let n = doc::shown(s).map_or(0, |p| p.redactions.len());
    Some(
        row().pin(None, Some(12.0), None, None).w_full().justify_center().child(
            row()
                .gap(6.0)
                .padding(6.0)
                .center_y()
                .radius(crate::chrome::px(11.0))
                .fill(k.c.bg_base)
                .border(1.0, crate::chrome::look(k).edge_strong)
                .role("toolbar")
                .label("Redact")
                .help("Drag to black out an area. Exports are redacted. The saved original is unchanged.")
                .children((available >= crate::ui::sz(525.0)).then(|| text("Redacts exports only. The original stays intact.")
                    .font(k.ty.text_small).color(k.c.text_muted).px(6.0)))
                .child(Button::new("Undo").shortcut("Ctrl+Z").disabled(n == 0).help("Take the last box back").on_press(|s: &mut State| {
                    undo(s);
                }).dress_small(k, Style::Quiet))
                .child(if narrow {
                    IconButton::new(&crate::icons::TRASH).label("Clear all").disabled(n == 0)
                        .help("Take back every box on this page").on_press(clear).build(k)
                } else { Button::new("Clear all").disabled(n == 0).help("Take back every box on this page").on_press(clear).dress(k, Style::Quiet) })
                .child(Button::new("Done").shortcut("Esc").on_press(end).dress(k, Style::Primary)),
        ),
    )
}
