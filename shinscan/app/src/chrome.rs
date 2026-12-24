//! The window's shared look: design sizes, the few greys the kit has no name for, and the
//! buttons, rows and switches built from them. Sizes are the design's own points at normal text
//! size, so a number here is the number in the design.

use rune::{Color, El, Icon, TextStyle, col, el, row, text};
use rune_kit::{Button, ButtonSkin, ButtonVariant, IconButton, IconButtonVariant, Kit};

use shinscan_settings as settings;

use crate::State;
use crate::ui::{BASE_TEXT_SCALE, sz};

thread_local! {
    /// The system asks for increased contrast this frame.
    static CONTRAST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn set_contrast(on: bool) {
    CONTRAST.with(|c| c.set(on));
}

/// A design size in points, grown with the text scale.
pub(crate) fn px(v: f32) -> f32 {
    sz(v / BASE_TEXT_SCALE)
}

/// A design text style on its own line height (size 13 on 18, 14 on 20, 17 on 24).
pub(crate) fn font(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(px(size), weight).lh(px((size * 1.42).round()))
}

/// Text that changes in place (zoom, counts) keeps its width.
pub(crate) fn digits(size: f32, weight: f32) -> TextStyle {
    font(size, weight).features("'tnum' 1")
}

pub(crate) struct Look {
    /// Hairlines between areas.
    pub line: Color,
    /// The edge of a control, and of one that stands out or floats.
    pub edge: Color,
    pub edge_strong: Color,
    /// Under the pointer, and chosen.
    pub raised: Color,
    pub selected: Color,
    /// Popovers and dialogs.
    pub popover: Color,
    /// Between the text color and the muted one.
    pub soft: Color,
}

pub(crate) fn look(k: &Kit) -> Look {
    let hex = |c: &str| rune::color::hex(c).unwrap();
    let mut l = if k.dark {
        Look {
            line: hex("#232327"),
            edge: hex("#2e2e33"),
            edge_strong: hex("#3a3a40"),
            raised: hex("#1f1f23"),
            selected: hex("#232327"),
            popover: hex("#131316"),
            soft: hex("#d4d4d8"),
        }
    } else {
        Look {
            line: hex("#e4e4e7"),
            edge: hex("#d9d9de"),
            edge_strong: hex("#c3c3ca"),
            raised: hex("#f4f4f5"),
            selected: hex("#ebebee"),
            popover: hex("#ffffff"),
            soft: hex("#3f3f46"),
        }
    };
    if CONTRAST.with(|c| c.get()) {
        l.line = k.c.border_strong;
        l.edge = k.c.text_muted;
        l.edge_strong = k.c.text_base;
        l.soft = k.c.text_base;
    }
    l
}

/// Lifts a bar off the canvas it floats over.
pub(crate) fn floating(bar: El) -> El {
    bar.shadow(px(8.0), px(28.0), Color::BLACK.alpha(0.38))
}

pub(crate) fn hline(k: &Kit) -> El {
    col().w_full().h(1.0).fill(look(k).line).a11y_hidden()
}

pub(crate) fn vline(k: &Kit) -> El {
    col().w(1.0).h_full().fill(look(k).line).a11y_hidden()
}

/// A small heading over a group of controls.
pub(crate) fn caption(k: &Kit, t: &str) -> El {
    text(t.to_owned()).font(font(13.0, 600.0)).color(k.c.text_base).role("heading")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Style {
    /// The one action the screen is for.
    Primary,
    Bordered,
    /// Beside a button that stands out, or in a bar.
    Quiet,
    /// Words alone, for an action among text: they line up with it and light up under the pointer.
    Text,
    Danger,
}

/// Every control in the window has one of these sizes. [`Size::Normal`] is also the size of
/// dropdowns, text fields, switches of choices and icon buttons beside them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Size {
    /// Inside another control or a bar 40 points high.
    Small,
    Normal,
    /// The top bar.
    Bar,
    /// The two ways to start on the empty canvas.
    Big,
}

impl Size {
    /// Height, side padding and corners, in design points.
    pub(crate) fn metrics(self) -> (f32, f32, f32) {
        match self {
            Size::Small => (28.0, 10.0, 8.0),
            Size::Normal => (settings::CONTROL_H, 14.0, settings::CONTROL_RADIUS),
            Size::Bar => (40.0, 16.0, settings::CONTROL_RADIUS),
            Size::Big => (48.0, 18.0, settings::CONTROL_RADIUS),
        }
    }
}

/// A text button in the design's look.
pub(crate) fn button(k: &Kit, b: Button, style: Style, size: Size) -> El {
    let (h, pad, radius) = size.metrics();
    let l = look(k);
    let skin = match style {
        Style::Primary => ButtonSkin::for_variant(k, ButtonVariant::Contrast).sheen(None).shadows(Vec::new()),
        Style::Bordered => ButtonSkin::for_variant(k, ButtonVariant::Ghost)
            .fill(if k.dark { k.c.layer_01 } else { k.c.bg_base })
            .ring(Some((1.0, if h >= 40.0 { l.edge_strong } else { l.edge }))),
        Style::Quiet => ButtonSkin::for_variant(k, ButtonVariant::Ghost).ink(l.soft).icon(l.soft),
        Style::Text => ButtonSkin::for_variant(k, ButtonVariant::Ghost).ink(l.soft).icon(l.soft).hover(Color::TRANSPARENT).pressed(Color::TRANSPARENT),
        Style::Danger => ButtonSkin::for_variant(k, ButtonVariant::Danger).fill(k.c.danger.bg).ring(Some((1.0, k.c.danger.border))).sheen(None).shadows(Vec::new()),
    };
    let b = b.skin(skin).build(k).h(px(h)).gap(px(8.0)).radius(px(radius));
    if style == Style::Text { b.px(0.0).hover_brightness(if k.dark { 1.2 } else { 0.2 }) } else { b.px(px(pad)) }
}

/// [`button`] at the two sizes panels and dialogs use.
pub(crate) trait Dress {
    fn dress(self, k: &Kit, style: Style) -> El;
    fn dress_small(self, k: &Kit, style: Style) -> El;
}

impl Dress for Button {
    fn dress(self, k: &Kit, style: Style) -> El {
        button(k, self, style, Size::Normal)
    }

    fn dress_small(self, k: &Kit, style: Style) -> El {
        button(k, self, style, Size::Small)
    }
}

/// An icon-only button without a surface until it is pointed at. `name` is what it does.
pub(crate) fn icon_button(k: &Kit, icon: &'static Icon, name: &str, w: f32, h: f32) -> IconButton {
    let _ = k;
    IconButton::new(icon).variant(IconButtonVariant::Ghost).label(name.to_owned()).size_px(px(w), px(h))
}

/// The dot beside a section with settings changed by hand.
pub(crate) fn changed_dot(k: &Kit, on: bool) -> El {
    el().w(px(6.0)).h(px(6.0)).radius(px(3.0)).fill(k.c.text_base).opacity(if on { 1.0 } else { 0.0 }).a11y_hidden()
}

/// The switch drawing, without behavior.
pub(crate) fn switch(k: &Kit, on: bool) -> El {
    let (w, h, inset) = (px(38.0), px(22.0), px(3.0));
    let d = h - 2.0 * inset;
    let l = look(k);
    let fill = if on { k.c.text_base } else { l.edge_strong };
    row()
        .key("control")
        .w(w)
        .h(h)
        .radius(h / 2.0)
        .fill(fill)
        .group_fill(fill.mix(if on { k.c.bg_base } else { k.c.text_base }, 0.12))
        .motion(k.motion.control)
        .child(
            el().key("thumb").w(d).h(d).absolute(if on { w - inset - d } else { inset }, inset).radius(d / 2.0)
                .fill(if on { k.c.bg_base } else if k.dark { k.c.text_muted } else { Color::WHITE })
                .lead(rune::Spring::new(0.15, 0.0), rune::Spring::new(0.20, 0.0)),
        )
        .a11y_hidden()
}

/// A full-width switch row: name, an optional note under it, and the switch. The whole row is
/// the target.
pub(crate) fn switch_row(k: &Kit, name: &str, note: &str, on: bool, toggle: impl Fn(&mut State) + 'static) -> El {
    let mut words = col().w(0.0).grow(1.0).gap(px(1.0))
        .child(text(name.to_owned()).font(font(14.0, 400.0)).color(k.c.text_base).wrap().w_full().a11y_hidden());
    if !note.is_empty() {
        words = words.child(text(note.to_owned()).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full().a11y_hidden());
    }
    let content = row()
        .w_full()
        .min_h(px(48.0))
        .py(px(7.0))
        .gap(px(12.0))
        .center_y()
        .hover_group_pointer()
        .border_sides([0.0, 0.0, 1.0, 0.0], look(k).line)
        .child(words)
        .child(switch(k, on));
    let mut sw = rune_kit::headless::Switch::new(on, content).label(name.to_owned()).on_toggle(toggle).build();
    if !note.is_empty() {
        sw = sw.description(note.to_owned());
    }
    k.focus_ring(sw, 2.0, 2.0)
}

/// A line that opens and closes what is under it.
pub(crate) fn disclosure(k: &Kit, key: &'static str, name: &str, summary: String, open: bool, toggle: impl Fn(&mut State) + 'static) -> El {
    let l = look(k);
    let head = row()
        .key(key)
        .w_full()
        .h(px(40.0))
        .px(px(6.0))
        .gap(px(8.0))
        .center_y()
        .radius(px(settings::CONTROL_RADIUS))
        .focusable(true)
        .role("button")
        .label(name.to_owned())
        .expanded(open)
        .on_press(move |s: &mut State| toggle(s))
        .child(chevron(k, open))
        .child(text(name.to_owned()).font(font(14.0, 500.0)).color(k.c.text_base).truncate().min_w(0.0))
        .child(col().grow(1.0))
        .child(text(summary).font(font(13.0, 400.0)).color(k.c.text_muted).truncate().min_w(0.0))
        .hover_fill(l.raised);
    k.focus_ring(head, 2.0, -2.0)
}

pub(crate) fn chevron(k: &Kit, open: bool) -> El {
    let icon = if open { &rune_kit::glyphs::CHEVRON_DOWN } else { &rune_kit::glyphs::CHEVRON_RIGHT };
    rune::icon(icon, px(14.0)).color(k.c.text_muted).a11y_hidden()
}
