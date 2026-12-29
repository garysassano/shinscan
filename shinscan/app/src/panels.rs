//! The page strip (bottom or left) and the selected workspace on
//! the right.

use crate::chrome::Dress as _;
use rune::{El, Key, KeyEvent, LiveRegion, Mods, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{
    Button, Callout, Dialog, Kit, NumberField, NumberFieldState, RangeHandle, RangeSlider, Slider,
    SortableDragPresentation, SortableItem, SortableKeyboardMode, SortableList, glyphs, watch_scroll_viewport,
};
use shinscan_devices::Source;
use shinscan_image::{SheetAlign, SheetMode, SheetOrientation, Strength, resolve_sheet_mm};
use shinscan_settings as settings;

use crate::page_state::{
    ActiveModal, CanvasTool, PageEdit, PageField, ToneEdit, edit_page, edit_tone, edit_tone_coalesced, open_modal,
    toggle_sampler,
};
use crate::chrome::{Size, Style, button, caption, digits, disclosure, font, icon_button, look, px, switch_row};
use crate::earlier::{self, Card};
use crate::ui::{hint, label, step_page, sz};
use crate::{Sampler, State, current_source, doc, gpu, icons, options};
use shinscan_gpu as gw;

// ---------------------------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------------------------

/// Sizes of the cards in the page list, in points.
#[derive(Clone, Copy)]
struct Cards {
    /// Room for a picture inside a card.
    inner: f32,
    /// The usual picture width, and the tallest picture.
    thumb: f32,
    tallest: f32,
    gap: f32,
    /// What the buttons add to the selected card.
    actions: f32,
}

impl Cards {
    /// Wide pages get more width, and long receipts less, so no page takes over the list.
    fn picture_w(self, aspect: f32) -> f32 {
        let aspect = aspect.max(0.05);
        (self.thumb * aspect.max(1.0)).min(self.inner).min(self.tallest * aspect).max(16.0)
    }
}

/// A page in the list: its picture, number and type.
fn card(
    k: &Kit,
    c: Cards,
    thumb: Option<&rune::Pixels>,
    aspect: f32,
    primary: bool,
    selected: bool,
    number: String,
    kind: &str,
    name: String,
) -> El {
    let l = look(k);
    let w = c.picture_w(aspect);
    let img = match thumb {
        Some(px) => el().pixels(px).w(w).aspect_ratio(aspect),
        None => col().w(w).aspect_ratio(aspect).fill(l.raised).center().child(text("…").font(font(13.0, 400.0)).color(k.c.text_muted)),
    };
    let mut foot = row().w_full().gap(px(6.0)).center_y()
        .child(text(number).font(digits(12.0, 600.0)).color(k.c.text_base));
    if !kind.is_empty() {
        foot = foot.child(text(kind.to_owned()).font(font(12.0, 400.0)).color(k.c.text_muted).align(rune::Align::End).truncate().w(0.0).grow(1.0));
    } else if selected && !primary {
        foot = foot.child(col().grow(1.0)).child(rune::icon(&glyphs::CHECK, px(12.0)).color(k.c.text_base).a11y_hidden());
    }
    let border_col = if primary {
        k.c.text_base
    } else if selected {
        k.c.border_focus
    } else {
        l.line
    };
    col()
        .w_full()
        .gap(px(8.0))
        .items_center()
        .px(px(10.0))
        .pt(px(10.0))
        .pb(px(8.0))
        .radius(px(10.0))
        .fill(if selected { l.raised } else { k.c.bg_base })
        .border(1.5, border_col)
        .motion(k.motion.control)
        .hover_fill(l.raised)
        .hover_border(if selected { border_col } else { l.edge_strong })
        .offset_motion(k.motion.control)
        .focusable(true)
        .child(img)
        .child(foot)
        .label(name)
        .role("button")
}

/// Width over height of a page as it will show (turned pages swap until rendered).
pub(crate) fn aspect(p: &doc::Page) -> f32 {
    // As long as an earlier look is shown, in its shape.
    if let Some((w, h)) = p.thumb.as_ref().filter(|(tone, _)| tone.is_none()).map(|(_, px)| px.size()) {
        return w as f32 / h.max(1) as f32;
    }
    match p.rendered.as_ref().map(|r| r.size()).or(p.rendered_size) {
        Some((rw, rh)) => {
            let [x0, y0, x1, y1] = p.crop.map_or([0, 0, rw, rh], |c| shinscan_image::crop_pixels(c, rw, rh));
            (x1 - x0) as f32 / (y1 - y0) as f32
        }
        None => {
            let (w, h) = p.original_size;
            if (p.turns + p.auto_turns) % 2 == 1 { h as f32 / w as f32 } else { w as f32 / h as f32 }
        }
    }
}

/// Exact estimated card height in points for virtualized `SortableList` rows.
fn card_height(c: Cards, p: &doc::Page, primary: bool) -> f32 {
    let a = aspect(p).max(0.05);
    let picture_h = c.picture_w(a) / a;
    let base = picture_h + px(18.0 + 8.0 + 18.0) + 3.0;
    if primary { base + c.actions } else { base }
}

/// Turn, duplicate, export (with OS drag-out) and remove, on the primary selected card.
fn card_actions(k: &Kit, c: Cards, in_document: bool, multi: bool) -> El {
    let n = if in_document { 4.0 } else { 2.0 };
    let w = ((c.inner - px(2.0 * (n - 1.0))) / n / px(1.0)).min(32.0);
    let act = |icon: &'static rune::Icon, name: &str, keys: &str, key: &'static str, f: fn(&mut State, &mut Tx)| {
        icon_button(k, icon, name, w, 30.0)
            .shortcut(keys.to_owned())
            .on_press(move |s: &mut State, tx: &mut Tx| f(s, tx))
            .build(k)
            .radius(px(7.0))
            .key(key)
    };
    let mut r = row().gap(px(2.0)).center().child(act(
        &icons::ROTATE_RIGHT,
        if multi { "Turn selected right" } else { "Turn right" },
        "Ctrl+R",
        "turn-page",
        |s, _| doc::rotate(s, 1),
    ));
    if in_document {
        let export_btn = icon_button(
            k,
            &icons::EXPORT,
            if multi { "Export selected (or drag out)" } else { "Export this page (or drag out)" },
            w,
            30.0,
        )
        .shortcut("Ctrl+Shift+E".to_owned())
        .on_press(|s: &mut State, tx: &mut Tx| doc::export_selected(s, tx))
        .build(k)
        .radius(px(7.0))
        .key("export-page")
        .drag_out(|s: &State| {
            let ids = doc::selected_ids(s);
            (!ids.is_empty()).then(|| doc::drag_out_item(s, Some(&ids))).flatten()
        });
        r = r
            .child(act(
                &glyphs::COPY,
                if multi { "Duplicate selected" } else { "Duplicate page" },
                "Ctrl+D",
                "duplicate-page",
                |s, _| doc::duplicate_selected(s),
            ))
            .child(export_btn);
    }
    r.child(act(
        &icons::TRASH,
        if multi { "Remove selected" } else { "Remove page" },
        "Delete",
        "remove-page",
        |s, _| doc::delete_selected(s),
    ))
}

/// Builds a single page card element for `SortableList::virtual_rows`.
fn build_page_row(s: &State, i: usize, k: &Kit, cards: Cards) -> SortableItem {
    let p = &s.pages[i];
    let id = p.id;
    let primary = s.selection == crate::page_state::Selection::Page(id);
    let selected = doc::is_selected(s, id);
    let multi = doc::selected_count(s) > 1;
    // A page without a type says nothing rather than "Unspecified".
    let kind = if p.kind == crate::identify::Kind::Raw { "" } else { p.kind.title() };
    let name = if kind.is_empty() { format!("Page {}", i + 1) } else { format!("Page {}, {kind}", i + 1) };
    let mut t = card(k, cards, p.thumb.as_ref().map(|t| &t.1), aspect(p), primary, selected, (i + 1).to_string(), kind, name.clone())
        .key(format!("page-{id}"))
        .on_press(move |s: &mut State| doc::select_id(s, id))
        .on_press_with(Mods::CMD, move |s: &mut State| doc::select_toggle(s, id))
        .on_press_with(Mods::SHIFT, move |s: &mut State| doc::select_range(s, id))
        .on_secondary_press(move |s: &mut State, at, tx: &mut Tx| crate::desktop::open_page_menu(s, id, at, tx));
    if primary {
        t = t.child(card_actions(k, cards, true, multi));
    }
    let how = match p.auto_turns.min(if p.turns == 0 { 3 } else { 0 }) {
        1 => Some("on its right side"),
        2 => Some("upside down"),
        3 => Some("on its left side"),
        _ => None,
    };
    if let Some(how) = how {
        t = t.help(format!("Turned upright by itself: it was {how}. If that is wrong, turn it with the arrow on its card."));
    }
    let el = k.focus_ring(k.apply_interaction_motion(t), 2.0, 2.0);
    SortableItem::new(id.to_string(), name, el).selected(selected)
}

pub fn pages_panel(s: &State, k: &Kit, width: f32, height: f32) -> El {
    let l = look(k);
    let pad = if width < px(150.0) { px(8.0) } else { px(12.0) };
    let inner = width - 2.0 * pad - px(20.0) - 3.0;
    // Pictures grow with the list.
    let thumb = (inner * 0.68).max(px(84.0)).min(inner);
    let cards = Cards {
        inner,
        thumb,
        // The heading, the caption and the buttons stay in view with the picture.
        tallest: (height - px(48.0 + 30.0 + 38.0 + 30.0)).clamp(px(60.0), (thumb * 1.5).max(px(150.0))),
        gap: px(10.0),
        actions: px(38.0),
    };
    let shown = earlier::cards(s);
    let selected_card = earlier::selected_card(s);
    let opening = shown.iter().any(|c| matches!(c, Card::Slot(_)));

    let mut content = col().w_full().gap(cards.gap);
    if shown.is_empty() {
        content = col().w_full().pt(px(4.0)).px(px(4.0)).child(
            text("Scanned pages and opened files show up here.").font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full(),
        );
    } else if opening {
        for (n, &at) in shown.iter().enumerate() {
            let selected = selected_card == Some(at);
            match at {
                Card::Page(i) => {
                    let p = &s.pages[i];
                    let id = p.id;
                    let kind = if p.kind == crate::identify::Kind::Raw { "" } else { p.kind.title() };
                    let name = if kind.is_empty() { format!("Page {}", n + 1) } else { format!("Page {}, {kind}", n + 1) };
                    let mut t = card(k, cards, p.thumb.as_ref().map(|t| &t.1), aspect(p), selected, selected, (n + 1).to_string(), kind, name)
                        .key(format!("page-{id}"))
                        .on_press(move |s: &mut State| doc::select_id(s, id))
                        .on_secondary_press(move |s: &mut State, at, tx: &mut Tx| crate::desktop::open_page_menu(s, id, at, tx));
                    if selected {
                        t = t.child(card_actions(k, cards, true, false));
                    }
                    content = content.child(k.focus_ring(k.apply_interaction_motion(t), 2.0, 2.0));
                }
                Card::Slot(slot) => {
                    let slot_info = earlier::slot(s, slot);
                    let kind = if slot_info.kind == crate::identify::Kind::Raw { "" } else { slot_info.kind.title() };
                    let mut t = card(k, cards, slot_info.picture.as_ref(), slot_info.aspect, selected, selected, (n + 1).to_string(), kind, format!("Page {}, opening", n + 1)).key(format!("opening-{slot}"));
                    if selected {
                        t = t.child(el().h(px(30.0)));
                    }
                    content = content.child(t);
                }
            }
        }
    } else {
        let est_h = (cards.thumb * 1.35 + px(44.0)).max(px(120.0));
        let row_kit = k.clone();
        let primary_id = match s.selection {
            crate::page_state::Selection::Page(id) => Some(id.to_string()),
            crate::page_state::Selection::None => None,
        };
        let order_ver: Vec<u64> = s.pages.iter().map(|p| p.id).collect();
        let sortable = SortableList::<State>::new("pages-sortable")
            .label("Pages")
            .gap(cards.gap)
            .scrollable(false)
            .scroll_viewport_key("pages-scroll")
            .drag_presentation(SortableDragPresentation::Lift)
            .clamp_drag_to_viewport(true)
            .keyboard_mode(SortableKeyboardMode::AltArrowsOnly)
            .state(&s.pages_sortable, |s| &mut s.pages_sortable)
            .virtual_rows(
                s.pages.len(),
                est_h,
                |s: &State, i| std::borrow::Cow::Owned(s.pages[i].id.to_string()),
                move |s: &State, i| build_page_row(s, i, &row_kit, cards),
            )
            .virtual_row_heights(move |s: &State, i| {
                s.pages.get(i).map(|p| card_height(cards, p, s.selection == crate::page_state::Selection::Page(p.id)))
            })
            .virtual_selected(|s: &State, i| s.pages.get(i).is_some_and(|p| doc::is_selected(s, p.id)))
            .virtual_rows_version(order_ver)
            .virtual_selected_row(primary_id.as_deref())
            .reveal_selected(true)
            .on_move_multi(|s: &mut State, mv| {
                doc::reorder_pages(s, &mv.item_ids, mv.to_index);
            })
            .build(k);
        content = content.child(sortable);
    }
    if let Some(crate::DuplexState::ReadyForBacks { fronts, .. }) = &s.duplex {
        let count = fronts.len();
        let prompt = if count == 1 {
            "Flip sheet to scan back".to_owned()
        } else {
            format!("Flip stack to scan backs ({count} fronts)")
        };
        let dismiss = icon_button(k, &glyphs::CLOSE, "Dismiss duplex back-side prompt", 24.0, 24.0)
            .on_press(|s: &mut State| {
                s.duplex = None;
            })
            .build(k)
            .key("duplex-dismiss");
        content = content.child(
            col().key("duplex-prompt").w_full().padding(px(10.0)).gap(px(6.0)).radius(px(10.0)).fill(l.raised)
                .child(
                    row().w_full().gap(px(4.0)).center_y()
                        .child(text(prompt).font(font(12.0, 400.0)).color(l.soft).wrap().w(0.0).grow(1.0))
                        .child(dismiss),
                )
                .child(row().child(
                    button(
                        k,
                        Button::new("Scan backs")
                            .help("Scan the back sides in reverse order and automatically interleave into 1, 2, 3, 4…")
                            .disabled(s.busy != crate::Busy::Idle)
                            .on_press(|s: &mut State| crate::start_duplex_backs(s)),
                        Style::Bordered,
                        Size::Small,
                    )
                    .key("duplex-scan-backs"),
                )),
        );
    }
    let left_out = s.skipped_blanks.len();
    if left_out > 0 {
        let what = if left_out == 1 { "1 blank page left out".to_owned() } else { format!("{left_out} blank pages left out") };
        content = content.child(
            col().w_full().padding(px(10.0)).gap(px(6.0)).radius(px(10.0)).fill(l.raised)
                .child(text(what).font(font(12.0, 400.0)).color(l.soft).wrap().w_full())
                .child(row().child(button(k, Button::new("Restore").help("Bring back the last page that was left out")
                    .on_press(|s: &mut State| { crate::restore_last_blank(s); }), Style::Bordered, Size::Small).key("restore-blank-page"))),
        );
    }
    // A slim list has room for the name and both buttons; its cards are numbered anyway.
    let slim = width < px(150.0);
    let side = if slim { 28.0 } else { 36.0 };
    let sel_count = doc::selected_count(s);
    let mut title = row().w_full().h(px(48.0)).pl(pad + px(4.0)).pr(px(6.0)).gap(px(if slim { 2.0 } else { 7.0 })).center_y()
        .child(text("Pages").font(font(14.0, 600.0)).color(k.c.text_base).truncate().shrink().role("heading"));
    if !shown.is_empty() && !slim {
        let count_text = if sel_count > 1 {
            format!("{sel_count}/{}", shown.len())
        } else {
            shown.len().to_string()
        };
        title = title.child(text(count_text).key("page-count").font(digits(13.0, 400.0)).color(k.c.text_muted));
    }
    let title = title.child(col().grow(1.0)).child(
        icon_button(k, &glyphs::PLUS, "Open", side, side)
            .shortcut("Ctrl+O")
            .help("Add earlier scans, images or PDFs as pages")
            .on_press(crate::earlier::show)
            .build(k)
            .radius(px(8.0))
            .key("pages-open"),
    );
    let scroll_el = col()
        .key("pages-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(pad)
        .pt(px(4.0))
        .pb(px(12.0))
        .scroll(ScrollSpec::default())
        .child(content);
    let scroll_el = if !opening && !shown.is_empty() {
        watch_scroll_viewport(scroll_el, "pages-sortable")
    } else {
        scroll_el
    };
    col().w(width).h_full().min_h(0.0)
        .child(title)
        .child(scroll_el)
        .key("pages-panel").fill(k.c.bg_base).role("grid").label("Pages")
        .focusable(true)
        .on_key(|s: &mut State, e: &KeyEvent, _: &mut Tx| {
            match e.key {
                Key::Delete | Key::Backspace => doc::delete_selected(s),
                Key::Command('c') => crate::desktop::copy_page(s),
                Key::Command('a') => doc::select_all(s),
                Key::Escape if doc::clear_multi_select(s) => {}
                Key::Up | Key::Left if e.mods.alt => doc::move_selected(s, -1),
                Key::Down | Key::Right if e.mods.alt => doc::move_selected(s, 1),
                Key::Up | Key::Left => step_page(s, -1),
                Key::Down | Key::Right => step_page(s, 1),
                _ => return false,
            }
            true
        })
}

// ---------------------------------------------------------------------------------------------
// Recipe panel (right): the shown page
// ---------------------------------------------------------------------------------------------

/// A labelled slider with its value shown at the right of the label (and spoken).
#[allow(clippy::too_many_arguments)]
fn slider(
    k: &Kit,
    key: &'static str,
    name: &str,
    help: &str,
    v: f32,
    range: std::ops::RangeInclusive<f32>,
    shown: String,
    set: fn(&mut State, f32, bool),
) -> El {
    let head = row()
        .w_full()
        .center_y()
        .child(text(name.to_owned()).font(k.ty.text_small).color(k.c.text_base).grow(1.0).a11y_hidden())
        .child(text(shown.clone()).font(k.ty.text_small).color(k.c.text_muted).a11y_hidden());
    let s = Slider::new(key, v)
        .range(range)
        .label(name.to_owned())
        .hide_label()
        .value_text(shown)
        .fill()
        .on_change(move |s: &mut State, v, done| set(s, v, done))
        .build(k);
    col().w_full().gap(2.0).child(head).child(s).help(help.to_owned())
}

fn sampler_button(s: &State, k: &Kit, which: Sampler, name: &str, help: &str) -> El {
    let icon = match which {
        Sampler::Black => &icons::EYEDROPPER_BLACK,
        Sampler::Grey => &icons::EYEDROPPER_GREY,
        Sampler::White => &icons::EYEDROPPER_WHITE,
        Sampler::FilmBase => &glyphs::EYEDROPPER,
    };
    let swatch = match which {
        Sampler::Black => Some(rune::color::hex("#111214").unwrap()),
        Sampler::Grey => Some(rune::color::hex("#84868e").unwrap()),
        Sampler::White => Some(rune::Color::WHITE),
        Sampler::FilmBase => None,
    };
    let border = k.c.border_strong;
    let mut b = Button::new(name.to_owned())
        .pressed(matches!(s.tool, CanvasTool::Sample(w) if w == which))
        .help(help.to_owned())
        .on_press(move |s: &mut State| toggle_sampler(s, which));
    if let Some(fill) = swatch {
        b = b.leading_with(move |c| {
            row()
                .gap(3.0)
                .center_y()
                .child(rune::icon(icon, sz(14.0)).color(c))
                .child(el().w(sz(7.0)).h(sz(7.0)).radius(2.0).fill(fill).border(1.0, border))
        });
    } else {
        b = b.icon(icon);
    }
    let on = matches!(s.tool, CanvasTool::Sample(w) if w == which);
    let el = button(k, b, Style::Bordered, Size::Normal).px(px(10.0));
    let el = if which == Sampler::FilmBase { el.w_full() } else { el.w(0.0).grow(1.0) };
    if on { el.fill(look(k).selected).border(1.0, k.c.text_base) } else { el }
}

fn page_switch(k: &Kit, field: PageField, title: &str, note: &str, checked: bool, edit: PageEdit) -> El {
    switch_row(k, title, note, checked, move |s: &mut State| {
        edit_page(s, edit);
    }).key(field.key())
}

fn group(k: &Kit, title: &str, body: El) -> El {
    col().w_full().gap(px(10.0)).child(caption(k, title)).child(body)
}

/// Index into PAPER_SIZES, independent of the order of the quick choices.
const QUICK: [usize; 3] = [1, 4, 0];
const GROUPS: &[(&str, &[usize])] = &[
    ("Paper", &[1, 4, 26, 2, 6, 5, 3, 8, 7, 9, 10, 11, 12, 13]),
    ("Photo prints", &[18, 19, 14, 15, 16, 17]),
    ("Cards", &[20, 21, 22]),
    ("Envelopes", &[23, 24, 25]),
];

fn all_sizes(k: &Kit) -> El {
    Button::new("Presets")
        .trailing_with(|c| rune::icon(&icons::RIGHT, sz(12.0)).color(c))
        .help("Browse paper, photos, cards and envelopes by size")
        .on_press(|s: &mut State| open_modal(s, ActiveModal::SizeGallery { group: 0 }))
        .dress(k, Style::Text).key("all-sizes")
}

fn sheet_for_index(index: usize) -> Option<(f32, f32)> {
    (index > 0).then(|| options::PAPER_SIZES.get(index).map(|s| (s.1, s.2))).flatten()
}

fn choose_size(s: &mut State, index: usize) {
    edit_page(s, PageEdit::SetPaper(sheet_for_index(index)));
    s.modal = ActiveModal::None;
}

fn paper_picker(s: &State, k: &Kit) -> El {
    let cur = options::paper_index(doc::shown(s).and_then(|p| p.effective_opts().paper));
    let quick = QUICK.iter().position(|&i| i == cur);
    let mut choices = QUICK;
    let mut names = QUICK.map(|i| options::PAPERS[i]);
    if quick.is_none() {
        choices[1] = cur;
        names[1] = match options::PAPERS[cur] {
            "ID or bank card" => "ID card",
            "Business card" => "Business",
            "Postcard (JP)" => "Postcard",
            "Half letter" => "½ Letter",
            name => name.strip_prefix("Photo ").or_else(|| name.strip_prefix("Envelope ")).unwrap_or(name)
                .trim_end_matches(" in").trim_end_matches(" cm"),
        };
    }
    let seg = settings::segments(k, "Output size", &names, quick.or(Some(1)), &[], move |s: &mut State, x| {
        if choices[x] != options::CUSTOM {
            edit_page(s, PageEdit::SetPaper(sheet_for_index(choices[x])));
        }
    });
    col().key("size-shortcuts").w_full().child(seg)
}

/// Both galleries keep their filters in place while one underline travels along the row.
pub(crate) fn gallery_filters(
    k: &Kit, prefix: &str, label: &str, names: &[&str], current: usize, choose: fn(&mut State, usize),
) -> El {
    let mut filters = row().w_full().px(16.0).gap(4.0).role("group").label(label)
        .grid_columns(&vec![rune::GridTrack::max_content(); names.len()])
        .child(el().key("filter-indicator").grid_cell(current).self_end().h(2.0).radius(1.0)
            .fill(k.c.text_base).lead(rune::Spring::new(0.19, 0.0), rune::Spring::new(0.24, 0.0))
            .inert().a11y_hidden());
    for (i, &name) in names.iter().enumerate() {
        let active = i == current;
        let btn = row().key(format!("{prefix}-{i}")).grid_cell(i).px(10.0).pt(6.0).pb(10.0).radius(5.0)
            .role("button").label(name).checked(active).focusable(true).hover_group_pointer()
            .on_press(move |s: &mut State| choose(s, i))
            .child(text(name).font(k.ty.ui_medium).color(if active { k.c.text_base } else { k.c.text_muted })
                .group_color(k.c.text_base).a11y_hidden());
        filters = filters.child(k.focus_ring(k.interactive(btn), 2.0, 2.0));
    }
    filters
}

/// The old cards leave immediately so rapid filter changes never stack labels.
pub(crate) fn gallery_grid(grid: El) -> El {
    grid.transition(rune::Transition::opacity().combined(rune::Transition::offset(0.0, 4.0)))
        .transition_motion(rune::Curve::tween(0.15, rune::Easing::EASE_OUT), rune::Anim::INSTANT)
}

pub(crate) fn card_feedback(k: &Kit, card: El, selected: bool) -> El {
    k.apply_interaction_motion(card.motion(k.motion.control)
        .hover_fill(if selected { k.c.layer_02 } else { k.c.surface_raised })
        .hover_border(if selected { k.c.text_base } else { k.c.border_strong })
        .press_fill(k.c.layer_03).press_border(k.c.text_base))
}

/// Relative silhouettes help distinguish A3, A4 and A5 even when their aspect ratios match.
fn format_preview(k: &Kit, index: usize, selected: bool) -> El {
    use rune::{LineCap, Path, Shape, canvas_with};
    let (name, w, h) = options::PAPER_SIZES[index];
    let tall = sz(49.0 * (h / 420.0).sqrt().clamp(0.52, 1.0));
    let wide = tall * w / h;
    let photo = name.starts_with("Photo");
    let envelope = name.starts_with("Envelope");
    let card = name.contains("card");
    let (w, h) = if envelope || card || photo { (tall, wide) } else { (wide, tall) };
    let ink = if selected { k.c.text_base } else { k.c.text_muted };
    let picture = canvas_with(move |_, _| {
        let fold = if envelope || card || photo { 0.0 } else { w * 0.26 };
        let outline = Path::new().move_to([1.0,1.0]).line_to([w-fold,1.0])
            .line_to([w,1.0+fold]).line_to([w,h]).line_to([1.0,h]).close();
        let detail = if photo {
            Path::new().move_to([w*0.12,h*0.8]).line_to([w*0.36,h*0.42]).line_to([w*0.51,h*0.65])
                .line_to([w*0.61,h*0.5]).line_to([w*0.88,h*0.8])
        } else if envelope {
            Path::new().move_to([1.0,1.0]).line_to([w*0.5,h*0.62]).line_to([w,1.0])
        } else if card {
            Path::new().move_to([1.0,h*0.32]).line_to([w,h*0.32])
        } else {
            Path::new().move_to([w-fold,1.0]).line_to([w-fold,1.0+fold]).line_to([w,1.0+fold])
        };
        Shape::new().fill_path(&outline, ink.alpha(0.05)).stroke_path(&outline, 1.4, LineCap::Round, ink)
            .stroke_path(&detail, 1.4, LineCap::Round, ink)
    });
    col().h(sz(54.0)).center().child(picture.w(w+1.0).h(h+1.0)).a11y_hidden()
}

fn size_card(k: &Kit, index: usize, selected: bool) -> El {
    let (name, w, h) = options::PAPER_SIZES[index];
    let dims = format!("{w} × {h} mm");
    let title = name.strip_prefix("Photo ").unwrap_or(name);
    let card = col().key(format!("sheet-{index}")).w(0.0).grow(1.0).h(sz(108.0))
        .gap(4.0).radius(10.0).center()
        .fill(if selected { k.c.layer_02 } else { k.c.layer_01 })
        .border(1.5, if selected { k.c.text_base } else { k.c.border_muted })
        .role("button").label(format!("{name}, {dims}{}", if selected { ", current size" } else { "" }))
        .focusable(true)
        .on_press(move |s: &mut State| choose_size(s, index))
        .child(format_preview(k, index, selected))
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).a11y_hidden())
        .child(text(dims).font(k.caption()).color(k.c.text_muted).a11y_hidden());
    k.focus_ring(card_feedback(k, card, selected), 2.0, 2.0)
}

fn open_custom(s: &mut State) {
    let (w, h) = doc::shown(s).and_then(|p| p.effective_opts().paper).unwrap_or((210., 297.));
    open_modal(s, ActiveModal::CustomSize([w, h].map(|v| NumberFieldState::new(Some(f64::from(v))))));
}

fn custom_dimensions(s: &State) -> Option<(f32, f32)> {
    let ActiveModal::CustomSize(fields) = &s.modal else { return None };
    let mm = |i: usize| {
        let raw = fields[i].text().trim();
        let n = if raw.is_empty() {
            return None;
        } else {
            raw.replace(',', ".").parse::<f32>().ok()?
        };
        (n.is_finite() && (10.0..=600.0).contains(&n)).then(|| (n * 100.).round() / 100.)
    };
    let (w, h) = (mm(0)?, mm(1)?);
    let px = |n: f32| (n * page_dpi(s) / 25.4).round();
    (px(w) * px(h) <= 100_000_000.).then_some((w.min(h), w.max(h)))
}

fn apply_custom(s: &mut State) {
    if let Some(size) = custom_dimensions(s) {
        edit_page(s, PageEdit::SetPaper(Some(size)));
        s.modal = ActiveModal::None;
    }
}

fn close_sizes(s: &mut State) {
    s.modal = ActiveModal::None;
}

/// Filters stay visible when the grid scrolls. Browsing does not change the page.
pub fn size_gallery(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    if let ActiveModal::CustomSize(fields) = &s.modal {
        let valid = custom_dimensions(s);
        let mut line = row().w_full().gap(12.);
        for (i, title) in ["Width", "Height"].into_iter().enumerate() {
            let field = NumberField::new(&fields[i])
                .label(format!("{title} (mm)"))
                .range(10.0..=600.0)
                .step(1.0)
                .decimals(2)
                .suffix("mm")
                .alternate_decimal_separator(',')
                .scrub(true)
                .stepper(true)
                .select_all_on_focus(true)
                .allow_empty(false)
                .width(None)
                .on_edit_opt(move |s: &mut State| match &mut s.modal {
                    ActiveModal::CustomSize(f) => f.get_mut(i),
                    _ => None,
                })
                .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
                    if matches!(ev.key, Key::Enter) && !(ev.mods.ctrl || ev.mods.alt) {
                        apply_custom(s);
                        return true;
                    }
                    false
                })
                .build(&settings::fields(k))
                .key(format!("output-field-{i}"));
            line = line.child(col().w(0.).grow(1.).gap(5.).child(label(k, title)).child(field));
        }
        let info = match valid {
            Some((w,h)) => format!("{w} × {h} mm · Turns to fit the item. Keeps its actual size."),
            None => "Enter 10–600 mm per side, up to 100 megapixels at this resolution.".into(),
        };
        Dialog::new("custom-output", "Custom output size")
            .width((width - 48.).min(sz(435.))).height((height - 48.).min(sz(248.))).open(true)
            .child(col().w_full().grow(1.).min_h(0.).scroll(ScrollSpec::default())
                .child(col().w_full().padding(18.).gap(12.).child(line).child(hint(k, info))))
            .footer(row().w_full().gap(8.).justify_end()
                .child(Button::new("Cancel").on_press(close_sizes).dress(k, Style::Quiet))
                .child(Button::new("Apply").disabled(valid.is_none())
                    .on_press(apply_custom).dress(k, Style::Primary).key("output-apply")))
            .on_close(close_sizes).build(k, layer);
        return;
    }
    let ActiveModal::SizeGallery { group: size_group } = s.modal else { return };
    let cur = options::paper_index(doc::shown(s).and_then(|p| p.effective_opts().paper));
    let dpi = page_dpi(s);
    let target = "Selected page";
    let width = (width - 48.0).min(sz(902.0));
    let cols = (((width - 44.0) / sz(146.0)).floor() as usize).clamp(1, 6);
    let filters = gallery_filters(k, "formats", "Format category", &["All", "Paper", "Photos", "Cards", "Envelopes"],
        size_group, |s, i| {
            if let ActiveModal::SizeGallery { group } = &mut s.modal {
                *group = i;
            }
        });
    let mut grid = col().w_full().gap(18.0).padding(18.0);
    for (i, &(heading, indices)) in GROUPS.iter().enumerate() {
        if size_group != 0 && size_group != i + 1 { continue; }
        let mut group = col().w_full().gap(8.0).child(label(k, heading));
        for chunk in indices.chunks(cols) {
            let mut cards = row().w_full().gap(8.0);
            for &i in chunk {
                cards = cards.child(size_card(k, i, i == cur));
            }
            for _ in chunk.len()..cols {
                cards = cards.child(col().w(0.0).grow(1.0).a11y_hidden());
            }
            group = group.child(cards);
        }
        grid = grid.child(group);
    }
    let scroll = col().key(format!("formats-grid-{size_group}")).w_full()
        .grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(grid);
    let unframed = Button::new("Item size")
        .help("The page is exactly as big as what was scanned, with no paper around it")
        .on_press(|s: &mut State| choose_size(s, 0)).dress(k, Style::Bordered).key("no-frame");
    Dialog::new("size-gallery", "Output size")
        .open(true).width(width).height((height - 48.0).min(sz(710.0)))
        .description(format!("{target}  ·  {}    /    {dpi:.0} dpi", options::PAPERS[cur]))
        .footer(row().w_full().justify_end().child(unframed))
        .child(col().w_full().grow(1.0).min_h(0.0).child(filters)
            .child(col().w_full().h(1.0).fill(k.c.border_muted)).child(gallery_grid(scroll)))
        .on_close(close_sizes)
        .build(k, layer);
}

#[cfg(test)]
mod gallery_tests {
    use super::*;
    #[test]
    fn custom_sheet_is_a_draft_until_applied() {
        let mut s = crate::initial_state();
        let req = shinscan_devices::ScanRequest {
            source: Source::Flatbed, resolution: 300, color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8, area_mm: None,
        };
        let page = doc::new_page(&mut s, shinscan_image::Image16 { width: 1, height: 1, data: vec![65535; 4], srgb: true }, req, String::new());
        s.pages.push(page);
        doc::select(&mut s, 0);
        let fields = |a, b| [a, b].map(NumberFieldState::from_text);
        open_custom(&mut s);
        for n in ["NaN", "0", "2450", ""] {
            s.modal = ActiveModal::CustomSize(fields(n, "200"));
            assert!(custom_dimensions(&s).is_none());
        }
        s.modal = ActiveModal::CustomSize(fields("150,25", "201.4"));
        close_sizes(&mut s);
        assert_eq!(doc::shown(&s).unwrap().effective_opts().paper, None);
        open_custom(&mut s);
        s.modal = ActiveModal::CustomSize(fields("150,25", "201.4"));
        apply_custom(&mut s);
        assert_eq!(doc::shown(&s).unwrap().effective_opts().paper, Some((150.25, 201.4)));
        assert!(matches!(s.modal, ActiveModal::None));
    }

    #[test]
    fn the_tilt_stays_while_another_setting_redraws_the_page() {
        let mut s = crate::initial_state();
        let req = shinscan_devices::ScanRequest {
            source: Source::Flatbed, resolution: 300, color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8, area_mm: None,
        };
        let mut page = doc::new_page(&mut s, shinscan_image::Image16 { width: 1, height: 1, data: vec![65535; 4], srgb: true }, req, String::new());
        let result = |deg| crate::jobs::PageResult {
            fit: Some(shinscan_image::PageFit { measured_deg: 0.6, angle_deg: deg, crop: [0.0, 0.0, 1.0, 1.0], edges: [false; 4] }), ..Default::default()
        };
        let mut o = page.effective_opts();
        o.straighten = true;
        page.opts = Some(o);
        page.pending = true;
        assert_eq!(tilt_note(&page), "Measuring the tilt…");
        page.update_measurements(&result(0.6));
        assert_eq!(tilt_note(&page), "Corrected 0.6° of tilt");
        o.upright = !o.upright;
        page.opts = Some(o);
        page.pending = true;
        assert_eq!(tilt_note(&page), "Corrected 0.6° of tilt");
        // Off, 0 is applied. Back on, it must not say the page was straight.
        o.straighten = false;
        page.opts = Some(o);
        page.update_measurements(&result(0.0));
        o.straighten = true;
        page.opts = Some(o);
        page.pending = true;
        assert_eq!(tilt_note(&page), "Corrected 0.6° of tilt");
    }

    #[test]
    fn every_fixed_format_appears_once() {
        let mut indices: Vec<_> = GROUPS.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        indices.sort_unstable();
        assert_eq!(indices, (1..options::PAPER_SIZES.len()).collect::<Vec<_>>());
        assert_eq!(QUICK.map(|i| options::PAPERS[i]), ["A4", "A5", "Item size"]);
    }

    #[test]
    fn precision_edge_trims_and_manual_angle_support_undo_redo() {
        let mut s = crate::initial_state();
        let req = shinscan_devices::ScanRequest {
            source: Source::Flatbed,
            resolution: 300,
            color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        // 1181 × 1181 px at 300 dpi ≈ 100.0 × 100.0 mm
        let img = shinscan_image::Image16 { width: 1181, height: 1181, data: vec![65535; 1181 * 1181 * 4], srgb: true };
        let mut page = doc::new_page(&mut s, img.clone(), req, String::new());
        page.rendered = Some(crate::packed(&img));
        page.rendered_size = Some((1181, 1181));
        s.pages.push(page);
        doc::select(&mut s, 0);

        apply_trim_mm(&mut s, 0, 10.0);
        let c = doc::shown(&s).unwrap().crop.expect("left trim sets non-destructive crop");
        assert!((c[0] - 0.10).abs() < 0.005, "expected ~10% left trim, got {:?}", c);
        assert_eq!(c[1], 0.0);

        assert!(crate::history::undo(&mut s));
        assert_eq!(doc::shown(&s).unwrap().crop, None);
        assert!(crate::history::redo(&mut s));
        assert_eq!(doc::shown(&s).unwrap().crop, Some(c));

        assert!(edit_page(&mut s, PageEdit::SetManualAngle(Some(1.75))));
        assert_eq!(doc::shown(&s).unwrap().effective_opts().manual_angle_deg, Some(1.75));
        assert!(crate::history::undo(&mut s));
        assert_eq!(doc::shown(&s).unwrap().effective_opts().manual_angle_deg, None);
    }
}

/// Placement can report the bounds of content with a margin. It cannot certify
/// physical paper dimensions. A sheet-sized window has no independent estimate.
fn content_estimate(placement: Option<shinscan_image::Placement>) -> Option<String> {
    use shinscan_image::Placement;
    match placement? {
        Placement::Placed { item_mm: (w, h) } | Placement::TooLarge { item_mm: (w, h) } =>
            Some(format!("Estimated content · {w:.1} × {h:.1} mm")),
        Placement::Empty | Placement::Framed { .. } => None,
    }
}

/// What Straighten did. While the page is drawn again for any other setting the last tilt stays,
/// so the words don't change back and forth.
fn tilt_note(page: &doc::Page) -> String {
    let o = page.effective_opts();
    if let Some(deg) = o.manual_angle_deg {
        return format!("Manual tilt {}{:.2}°", if deg > 0.0 { "+" } else { "" }, deg);
    }
    match page.angle {
        _ if !o.straighten => "Levels lines of text and page edges".to_owned(),
        Some(d) if d.abs() < 0.05 => "Already straight".to_owned(),
        Some(d) => format!("Corrected {:.1}° of tilt", d.abs()),
        None if page.pending || page.rendered_size.is_none() => "Measuring the tilt…".to_owned(),
        None => "No tilt found".to_owned(),
    }
}

/// Current non-destructive manual crop trims `[left, top, right, bottom]` in millimetres,
/// alongside the rendered page's full width and height in millimetres.
fn page_trims_mm(page: &doc::Page) -> ([f64; 4], (f64, f64)) {
    let (rw, rh) = page.rendered.as_ref().map(|r| r.size()).or(page.rendered_size).unwrap_or(page.original_size);
    let (dx, dy) = page.rendered_dpi();
    let w_mm = rw as f64 * 25.4 / dx.max(1.0) as f64;
    let h_mm = rh as f64 * 25.4 / dy.max(1.0) as f64;
    let c = page.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let trims = [
        (c[0] as f64 * w_mm).max(0.0),
        (c[1] as f64 * h_mm).max(0.0),
        ((1.0 - c[2] as f64) * w_mm).max(0.0),
        ((1.0 - c[3] as f64) * h_mm).max(0.0),
    ];
    (trims, (w_mm, h_mm))
}

/// Applies an exact millimetre trim on edge `side` (`0=left, 1=top, 2=right, 3=bottom`)
/// to `Page.crop` as an undoable transaction without touching rendered pixels.
pub(crate) fn apply_trim_mm(s: &mut State, side: usize, mm: f64) {
    let Some((cur_crop, (w_mm, h_mm))) = doc::shown(s).map(|p| (p.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]), page_trims_mm(p).1)) else {
        return;
    };
    if w_mm <= 1.0 || h_mm <= 1.0 || !mm.is_finite() {
        return;
    }
    let min_frac = 0.02_f32;
    let mut next = cur_crop;
    match side {
        0 => next[0] = ((mm.max(0.0) / w_mm) as f32).clamp(0.0, (next[2] - min_frac).max(0.0)),
        1 => next[1] = ((mm.max(0.0) / h_mm) as f32).clamp(0.0, (next[3] - min_frac).max(0.0)),
        2 => next[2] = (1.0 - (mm.max(0.0) / w_mm) as f32).clamp((next[0] + min_frac).min(1.0), 1.0),
        3 => next[3] = (1.0 - (mm.max(0.0) / h_mm) as f32).clamp((next[1] + min_frac).min(1.0), 1.0),
        _ => return,
    }
    let whole = next.iter().zip([0.0_f32, 0.0, 1.0, 1.0]).all(|(a, b)| (a - b).abs() < 1e-4);
    let crop = (!whole).then_some(next);
    if doc::shown(s).is_some_and(|p| p.crop == crop) {
        return;
    }
    crate::history::transaction(s, "edge trim", |s| {
        if let Some(p) = doc::shown_mut(s) {
            p.crop_aside = None;
            p.crop = crop;
            p.stale_thumb();
        }
    });
    doc::refresh_image(s, true);
}

/// Collapsible Precision numeric controls (manual tilt angle & exact mm edge trims).
fn precision_crop_group(s: &State, k: &Kit, page: &doc::Page) -> El {
    let o = page.effective_opts();
    let (trims, (w_mm, h_mm)) = page_trims_mm(page);
    let has_manual_angle = o.manual_angle_deg.is_some();
    let has_trim = page.crop.is_some();
    let summary = match (o.manual_angle_deg, has_trim) {
        (Some(deg), true) => format!("{:+.2}° · Trimmed", deg),
        (Some(deg), false) => format!("{:+.2}°", deg),
        (None, true) => "Trimmed".into(),
        (None, false) => "Auto".into(),
    };
    let header = disclosure(k, "crop-precision-toggle", "Precision", summary, s.crop_precision, |s| {
        s.crop_precision = !s.crop_precision;
    });
    let mut section = col().w_full().gap(10.0).child(header);
    if !s.crop_precision {
        return section;
    }
    let fk = settings::fields(k);
    let shown_deg = o.manual_angle_deg.or(page.angle).unwrap_or(0.0);
    let angle_field = NumberField::new(&s.precision_angle)
        .label("Manual tilt angle in degrees")
        .controlled_value(Some(f64::from((shown_deg * 100.0).round() / 100.0)))
        .range(-15.0..=15.0)
        .step(0.05)
        .decimals(2)
        .fixed_decimals(true)
        .suffix("°")
        .alternate_decimal_separator(',')
        .scrub_whole_field(true)
        .stepper(true)
        .allow_empty(false)
        .width(None)
        .on_edit(|s: &mut State| &mut s.precision_angle)
        .on_commit(|s: &mut State, v| {
            if let Some(v) = v {
                edit_page(s, PageEdit::SetManualAngle(Some(v as f32)));
            }
        })
        .build(&fk)
        .key("crop-manual-angle");
    let mut angle_head = row()
        .w_full()
        .center_y()
        .child(caption(k, "Tilt angle").grow(1.0));
    if has_manual_angle {
        angle_head = angle_head.child(
            Button::new("Auto")
                .help("Return to automatic tilt detection")
                .on_press(|s: &mut State| {
                    edit_page(s, PageEdit::SetManualAngle(None));
                })
                .dress(k, Style::Text)
                .key("crop-angle-auto"),
        );
    }
    let angle_block = col().w_full().gap(px(6.0)).child(angle_head).child(angle_field);

    let edge_field = |side: usize, title: &'static str, max_mm: f64| {
        let f = NumberField::new(&s.precision_trims[side])
            .label(format!("{title} trim in millimetres"))
            .controlled_value(Some((trims[side] * 10.0).round() / 10.0))
            .range(0.0..=max_mm.max(1.0))
            .step(0.5)
            .decimals(1)
            .suffix("mm")
            .alternate_decimal_separator(',')
            .scrub_whole_field(true)
            .allow_empty(false)
            .width(None)
            .on_edit(move |s: &mut State| &mut s.precision_trims[side])
            .on_commit(move |s: &mut State, v| {
                if let Some(v) = v {
                    apply_trim_mm(s, side, v);
                }
            })
            .build(&fk)
            .key(format!("crop-trim-{side}"));
        col()
            .w(0.0)
            .grow(1.0)
            .gap(px(4.0))
            .child(text(title).font(k.caption()).color(k.c.text_muted))
            .child(f)
    };
    let mut trim_head = row().w_full().center_y().child(caption(k, "Edge trims").grow(1.0));
    if has_trim {
        trim_head = trim_head.child(
            Button::new("Reset")
                .help("Restore all four edges")
                .on_press(|s: &mut State| {
                    crate::history::transaction(s, "reset edge trims", |s| {
                        if let Some(p) = doc::shown_mut(s) {
                            p.crop = None;
                            p.crop_aside = None;
                            p.stale_thumb();
                        }
                    });
                    doc::refresh_image(s, true);
                })
                .dress(k, Style::Text)
                .key("crop-trims-reset"),
        );
    }
    let trim_block = col()
        .w_full()
        .gap(px(8.0))
        .child(trim_head)
        .child(row().w_full().gap(px(8.0)).child(edge_field(0, "Left", w_mm * 0.9)).child(edge_field(2, "Right", w_mm * 0.9)))
        .child(row().w_full().gap(px(8.0)).child(edge_field(1, "Top", h_mm * 0.9)).child(edge_field(3, "Bottom", h_mm * 0.9)));

    let body = col()
        .w_full()
        .gap(px(14.0))
        .child(angle_block)
        .child(trim_block)
        .child(hint(k, "Drag any field horizontally to scrub, or type an exact value."));
    section = section.child(crate::ui::reveal_form(body));
    section
}

/// The Crop and straighten workspace's page settings. Output sheet size & placement live in Page layout.
fn crop_group(s: &State, k: &Kit, dpi: f32) -> El {
    let Some(page) = doc::shown(s) else { return col() };
    let o = page.effective_opts();
    let size = o.paper;
    let placement = size.and_then(|(w, h)| page.placement
        .filter(|(sheet, _)| *sheet == (w, h)).map(|(_, placement)| placement));
    let tilt = tilt_note(page);
    let mut body = col().w_full()
        .child(page_switch(k, PageField::Straighten, "Straighten", &tilt, o.straighten, PageEdit::ToggleStraighten))
        .child(page_switch(k, PageField::Crop, "Crop to page edges", "Cuts away the scanner background", o.crop, PageEdit::ToggleCrop));
    body = body.children(hand_crop(s, k));
    if page.req.source == Source::Flatbed && page.region.is_none() && o.crop && page.detected_rect.is_some() && page.crop.is_none() {
        body = body.child(row().w_full().pt(px(12.0)).child(button(k, Button::new("Adjust edges on the full glass").icon(&icons::CROP)
            .help("Shows the whole scan with handles on the edges that were found")
            .on_press(crate::crop::adjust_on_full_glass), Style::Bordered, Size::Normal).w_full().key("adjust-full-glass")));
    }
    let (w, h) = page.original_size;
    let (in_w_mm, in_h_mm) = page.source_meta.extent_mm(w, h);
    let mm = |px: u32| px as f32 * 25.4 / dpi.max(1.0);
    let source = if page.name.is_empty() { page.req.source.label() } else { "File" };
    let mut capture = format!(
        "{source} · {in_w_mm:.1} × {in_h_mm:.1} mm\n{w} × {h} px · {}",
        page.source_meta.detail_label()
    );
    if let Some((pw, ph)) = page.source_meta.pdf_page_mm {
        capture.push_str(&format!("\nPDF page box · {pw:.1} × {ph:.1} mm"));
    }
    let mut input = col().w_full().gap(6.0).child(hint(k, capture).key("input-extent")
        .help("Dimensions and source metadata of the complete input image, including any background."));
    let estimate = if size.is_none() {
        match page.output_pixels().filter(|_| page.placement.is_none()) {
            Some((w, h)) => format!("Page size · {:.1} × {:.1} mm", mm(w), mm(h)),
            None => "Measuring content…".into(),
        }
    } else {
        content_estimate(placement).unwrap_or_else(|| match placement {
            None => "Measuring content…".into(),
            Some(shinscan_image::Placement::Empty) => "No separate item detected".into(),
            _ => "Full page".into(),
        })
    };
    input = input.child(text(estimate).key("content-extent").font(k.caption()).color(k.c.text_muted)
            .w_full().truncate().instant_changes()
            .help("Approximate bounds used for placement. Paper edges and blank margins may differ."));
    col().w_full().gap(px(20.0)).child(body).child(precision_crop_group(s, k, page)).child(group(k, "This scan", input))
}

/// The Page layout workspace: output sheet size, Embed vs Blend mode, orientation, alignment,
/// and the canvas PDF-image-bounds overlay toggle.
pub(crate) fn layout_tab(s: &State, k: &Kit) -> El {
    let Some(page) = doc::shown(s) else { return col() };
    let dpi = page_dpi(s);
    let o = page.effective_opts();
    let size = o.paper;
    let placement = size.and_then(|(w, h)| page.placement
        .filter(|(sheet, _)| *sheet == (w, h)).map(|(_, placement)| placement));
    let output = page.output_pixels();
    let mm = |px: u32| px as f32 * 25.4 / dpi.max(1.0);
    let too_large = matches!(placement, Some(shinscan_image::Placement::TooLarge { .. }));
    // Measured on the page, whatever sheet it was last on.
    let needs = page.placement.and_then(|(_, placed)| placed.needs_mm());
    let summary = if let Some((w, h)) = size {
        let name = options::PAPERS[options::paper_index(size)];
        use shinscan_image::Placement;
        let item_mm = needs.or(output.map(|(pw, ph)| (mm(pw), mm(ph)))).unwrap_or((w, h));
        let (sw, sh) = crate::page_state::blended_sheet_mm_for(page).filter(|_| placement.is_some()).unwrap_or_else(|| resolve_sheet_mm((w, h), o.sheet_orientation, item_mm));
        let px = |m: f32| (m / 25.4 * dpi).round() as u32;
        let detail = match placement {
            Some(Placement::Empty) => "No separate item detected. Kept the scan size.".to_string(),
            _ if o.sheet_mode == SheetMode::Embed => match output {
                Some((pw, ph)) => format!("Image on the sheet · {:.1} × {:.1} mm ({pw} × {ph} px)", mm(pw), mm(ph)),
                None => format!("Sheet · {} × {} px at {dpi:.0} dpi", px(sw), px(sh)),
            },
            _ => match output {
                Some((pw, ph)) if page.crop.is_some() => format!("Hand crop · {pw} × {ph} px"),
                Some((pw, ph)) => format!("Whole sheet · {pw} × {ph} px at {dpi:.0} dpi"),
                None => format!("{} × {} px at {dpi:.0} dpi", px(sw), px(sh)),
            },
        };
        match output.filter(|_| too_large) {
            Some((pw, ph)) => format!("Larger than {name}, so the page keeps its own size: {:.0} × {:.0} mm.", mm(pw), mm(ph)),
            None => format!("{name}  ·  {sw} × {sh} mm\n{detail}"),
        }
    } else {
        match output {
            Some((pw, ph)) => format!("The page is as big as the item: {:.1} × {:.1} mm · {pw} × {ph} px.", mm(pw), mm(ph)),
            None => "The page is as big as the item.".into(),
        }
    };
    let mut sheet_body = col().w_full().gap(12.0)
        .child(paper_picker(s, k))
        .child(hint(k, summary).key("layout-summary"));
    if size.is_some() {
        let mode_idx = match o.sheet_mode {
            SheetMode::Embed => 0,
            SheetMode::Blend => 1,
        };
        let mode_ctl = settings::segments(
            k,
            "The image covers",
            &["Just the item", "The whole sheet"],
            Some(mode_idx),
            &[
                Some("The item stays its own image, placed on the sheet"),
                Some("Item and white sheet become one image"),
            ],
            |s: &mut State, x| {
                edit_page(s, PageEdit::SetSheetMode(if x == 1 { SheetMode::Blend } else { SheetMode::Embed }));
            },
        ).key("sheet-mode");
        let mode_hint = match o.sheet_mode {
            SheetMode::Embed => "A PDF shows the full sheet with the item on it. PNG, TIFF and JPEG hold only the item.",
            SheetMode::Blend => "The white sheet is part of the image, so PNG, TIFF and JPEG are full pages too.",
        };
        let orient_idx = match o.sheet_orientation {
            SheetOrientation::Auto => 0,
            SheetOrientation::Portrait => 1,
            SheetOrientation::Landscape => 2,
        };
        let orient_ctl = settings::segments(
            k,
            "Sheet orientation",
            &["Auto", "Portrait", "Landscape"],
            Some(orient_idx),
            &[],
            |s: &mut State, x| {
                let orient = match x {
                    1 => SheetOrientation::Portrait,
                    2 => SheetOrientation::Landscape,
                    _ => SheetOrientation::Auto,
                };
                edit_page(s, PageEdit::SetSheetOrientation(orient));
            },
        ).key("sheet-orientation");
        let align_idx = match o.sheet_align {
            SheetAlign::Center => 0,
            SheetAlign::TopCenter => 1,
            SheetAlign::TopLeft => 2,
        };
        let align_ctl = settings::segments(
            k,
            "Item position",
            &["Center", "Top", "Top-left"],
            Some(align_idx),
            &[],
            |s: &mut State, x| {
                let align = match x {
                    1 => SheetAlign::TopCenter,
                    2 => SheetAlign::TopLeft,
                    _ => SheetAlign::Center,
                };
                edit_page(s, PageEdit::SetSheetAlign(align));
            },
        ).key("sheet-align");
        sheet_body = sheet_body
            .child(crate::ui::reveal_form(col().w_full().gap(6.0)
                .child(caption(k, "The image covers"))
                .child(mode_ctl)
                .child(hint(k, mode_hint))));
        // Only what can change something: a full page neither turns its sheet nor moves on it.
        let [turns, moves] = crate::page_state::sheet_choices(page);
        if turns {
            sheet_body = sheet_body.child(crate::ui::reveal_form(col().w_full().gap(6.0)
                .child(caption(k, "Orientation"))
                .child(orient_ctl)));
        }
        if moves {
            sheet_body = sheet_body.child(crate::ui::reveal_form(col().w_full().gap(6.0)
                .child(caption(k, "Position"))
                .child(align_ctl)));
        }
    }
    let sheet_section = col().w_full().gap(12.0)
        .child(row().w_full().center_y().gap(px(20.0))
            .child(caption(k, "Output size"))
            .child(col().grow(1.0))
            .child(Button::new("Custom").on_press(|s: &mut State, tx: &mut Tx| {
                open_custom(s);
                tx.focus_when_shown_in("output-field-0", "input", false);
            }).dress(k, Style::Text).key("custom-size"))
            .child(all_sizes(k)))
        .child(sheet_body);
    col().w_full().gap(18.0)
        .child(sheet_section)
}

/// The Clean up workspace's primary settings: paper, and dust.
/// Specialist switches (stains, descreen, grain, sharpen) live in the collapsible Advanced group.
fn clean_group(s: &State, k: &Kit) -> El {
    let Some(page) = doc::shown(s) else { return col() };
    let o = page.effective_opts();
    // How hard it works comes with the page's type; how light or dark is up to Light and color.
    let clean = match o.strength {
        Strength::Gentle if o.clean => "Gently, so light gray stays",
        Strength::Strong if o.clean => "Strongly, for gray copies",
        _ => "Removes gray, shadows and yellowing",
    };
    let body = col().w_full()
        .child(page_switch(k, PageField::Clean, "Whiten paper", clean, o.clean, PageEdit::ToggleClean))
        .child(page_switch(k, PageField::Despeckle, "Remove dust and hairs", "Leaves marks that could be content", o.despeckle, PageEdit::ToggleDespeckle));
    body
}

/// Whether the page is saved in color or grayscale.
fn color_mode(k: &Kit, page: &doc::Page) -> El {
    let o = page.effective_opts();
    let color_idx = match o.color {
        shinscan_image::OutputColor::Color => 0,
        shinscan_image::OutputColor::Gray | shinscan_image::OutputColor::BlackAndWhite => 1,
    };
    let color_ctl = settings::segments(
        k,
        "Color mode",
        &["Color", "Grayscale"],
        Some(color_idx),
        &[
            Some("Full color output (preserves logos, stamps, signatures and photos)"),
            Some("Neutral grayscale output (smooth anti-aliased text and shading)"),
        ],
        |s: &mut State, x| {
            let c = if x == 1 {
                shinscan_image::OutputColor::Gray
            } else {
                shinscan_image::OutputColor::Color
            };
            edit_page(s, PageEdit::SetColor(c));
        },
    )
    .key(PageField::ColorMode.key());
    let mut block = col().w_full().gap(px(8.0)).child(caption(k, "Color mode")).child(color_ctl);
    if page.req.color_mode != shinscan_devices::ColorMode::Color {
        block = block.child(hint(k, "This page was captured in monochrome."));
    }
    block
}

/// What most pages need.
fn light_group(s: &State, k: &Kit) -> El {
    let t = doc::shown(s).and_then(|p| p.tone_aside).unwrap_or_else(|| s.shown_tone());
    let ev = |v: f32| format!("{}{v:.1} EV", if v > 0.0 { "+" } else { "" });
    slider(k, "exposure", "Brightness", "Brighten or darken everything (in camera stops)", t.exposure, -2.0..=2.0, ev(t.exposure), |s, v, done| {
        edit_tone_coalesced(s, ToneEdit::Exposure(v), done);
    })
}

fn colour_group(s: &State, k: &Kit) -> El {
    let tone = s.shown_tone();
    let levels = &tone.levels;
    let levels_note = if levels.is_identity() {
        "Click one, then the spot on the page that should be that color, or let ShinScan pick.".to_owned()
    } else {
        let f = |v: [f32; 3]| format!("{:.0} {:.0} {:.0}", v[0] * 255.0, v[1] * 255.0, v[2] * 255.0);
        format!("White {} · Black {}", f(levels.white), f(levels.black))
    };
    let picking = match s.tool {
        CanvasTool::Sample(Sampler::White) => Some("Click paper or anything that should be white."),
        CanvasTool::Sample(Sampler::Grey) => Some("Click something that should be neutral gray."),
        CanvasTool::Sample(Sampler::Black) => Some("Click text or anything that should be black."),
        CanvasTool::Sample(Sampler::FilmBase) => Some("Click unexposed film between frames."),
        _ => None,
    };
    let mut colour = col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(sampler_button(s, k, Sampler::Black, "Black", "Set black point: click text or shadows (click multiple times to refine; Esc to stop)"))
                .child(sampler_button(s, k, Sampler::Grey, "Gray", "Set neutral gray: click mid-gray to remove tint (click multiple times to refine; Esc to stop)"))
                .child(sampler_button(s, k, Sampler::White, "White", "Set white point: click paper (click multiple times to refine; Esc to stop)")),
        )
        .child(hint(k, levels_note).live_region(LiveRegion::Polite))
        .child(row().w_full().gap(8.0).center_y()
            .child(button(k, Button::new("Pick automatically")
                .help("Takes black from the darkest text and white from the paper")
                .on_press(|s: &mut State| crate::auto_levels(s)), Style::Bordered, Size::Normal).key("light-auto").grow(1.0))
            .child(button(k, Button::new("Clear").disabled(levels.is_identity()).help("Takes the picked colors back")
                .on_press(|s: &mut State| { edit_tone(s, ToneEdit::ResetLevels); }), Style::Text, Size::Normal).ml(px(8.0))));
    if let Some(p) = picking {
        colour = colour.child(
            Callout::info()
                .title(p.to_owned())
                .description("Click multiple spots to refine. Press Esc or click Done when finished.")
                .action(
                    Button::new("Done")
                        .on_press(|s: &mut State| crate::page_state::set_tool(s, CanvasTool::Move))
                        .build(k),
                )
                .build(k),
        );
    }
    group(k, "Pick from the page", colour)
}

fn tone_group(s: &State, k: &Kit) -> El {
    let t = s.shown_tone();
    let bw_readout = format!("{:.0} – {:.0}", t.black * 255.0, t.white * 255.0);
    let bw_head = row()
        .w_full()
        .center_y()
        .child(text("Black & white point").font(k.ty.text_small).color(k.c.text_base).grow(1.0).a11y_hidden())
        .child(text(bw_readout).font(k.ty.text_small).color(k.c.text_muted).a11y_hidden());
    let bw_range = RangeSlider::new("levels-range", t.black, t.white)
        .range(0.0..=1.0)
        .min_gap(crate::page_state::LEVELS_GAP)
        .fill()
        .low_label("Black point")
        .high_label("White point")
        .low_value_text(format!("{:.0}", t.black * 255.0))
        .high_value_text(format!("{:.0}", t.white * 255.0))
        .on_change(|s: &mut State, handle, v, done| {
            let _ = match handle {
                RangeHandle::Low => edit_tone_coalesced(s, ToneEdit::Black(v), done),
                RangeHandle::High => edit_tone_coalesced(s, ToneEdit::White(v), done),
            };
        })
        .build(k);
    let bw = col()
        .w_full()
        .gap(2.0)
        .child(bw_head)
        .child(bw_range)
        .help("Drag the left handle to set black point and the right handle to set white point");
    let tone = col()
        .w_full()
        .gap(10.0)
        .child(bw)
        .child(slider(k, "gamma", "Midtones", "Lighten (higher) or darken (lower) the middle tones", t.gamma, 0.3..=3.0, format!("{:.2}", t.gamma), |s, v, done| {
            edit_tone_coalesced(s, ToneEdit::Gamma(v), done);
        }));
    group(k, "Black, white and midtones", tone)
}

/// A section's controls. `width` is the room for them.
pub(crate) fn panel_body(s: &State, k: &Kit, layer: &mut Vec<El>, i: usize, width: f32) -> El {
    use crate::workspace as ws;
    let _ = layer;
    match i {
        ws::IDENTIFY => crate::identify::panel(s, k),
        ws::CROP => crop_tab(s, k),
        ws::CLEAN => clean_tab(s, k),
        ws::LIGHT => adjust_tab(s, k, width),
        _ => layout_tab(s, k),
    }
}

/// Editing follows the selected page, even after the next scan source changes.
pub(crate) fn page_dpi(s: &State) -> f32 {
    doc::shown(s).map(|p| p.dpi()).unwrap_or_else(|| crate::chosen_dpi(s).unwrap_or(300) as f32)
}

fn is_film(s: &State) -> bool {
    doc::shown(s).map_or_else(|| current_source(s) == Some(Source::Film), |p| p.film())
}

/// Opens the crop tool.
fn hand_crop(s: &State, k: &Kit) -> Option<El> {
    let open = matches!(s.tool, crate::page_state::CanvasTool::Crop(_));
    if !open && doc::shown(s).is_none_or(|p| p.rendered.is_none()) {
        return None;
    }
    let (on, off) = doc::shown(s).map_or((false, false), |p| (p.crop.is_some(), p.crop_aside.is_some()));
    let drawn = !open && (on || off);
    let b = Button::new(if drawn { "Change the box" } else { "Crop by hand" }).icon(&icons::CROP).help("Drag the edges on the page, or draw a new box").pressed(open).on_press(crate::crop::toggle);
    let switch = drawn.then(|| switch_row(k, "Crop by hand", "Only what is inside the box you drew", on, crate::crop::switch).key("crop-switch"));
    Some(col().w_full().children(switch).child(row().w_full().pt(px(12.0)).child(button(k, b, Style::Bordered, Size::Normal).w_full().key("tool-crop"))))
}

pub(crate) fn crop_tab(s: &State, k: &Kit) -> El {
    if is_film(s) {
        return col().w_full().child(hint(k, "Film frames are found, cropped and turned on their own.")).children(hand_crop(s, k));
    }
    crop_group(s, k, page_dpi(s))
}

pub(crate) fn clean_tab(s: &State, k: &Kit) -> El {
    let film = is_film(s);
    let mut c = col().w_full().gap(18.0);
    if !film {
        c = c.child(clean_group(s, k));
    }
    if crate::brush::available(s) {
        c = c.child(group(k, "Manual cleanup", crate::brush::controls(s, k)));
        c = c.child(group(k, "Redact", crate::redact::controls(s, k)));
    }
    c.child(advanced_clean_group(s, k, film))
}

/// Collapsible Advanced section holding niche/pro switches (stains, descreen,
/// grain reduction, sharpen) so everyday document cleanup stays calm and uncluttered.
fn advanced_clean_group(s: &State, k: &Kit, film: bool) -> El {
    let Some(page) = doc::shown(s) else { return col() };
    let o = page.effective_opts();
    let filters = o.filters;
    let mut active_tags = Vec::new();
    if !film && o.stains { active_tags.push("Stains"); }
    if !film && filters.descreen { active_tags.push("Descreen"); }
    if filters.grain > 0 { active_tags.push("Grain"); }
    if filters.sharpen > 0 { active_tags.push("Sharpen"); }
    let summary = if active_tags.is_empty() { "Default".to_owned() } else { active_tags.join(" · ") };
    let header = disclosure(k, "clean-advanced-toggle", "Advanced", summary, s.clean_advanced, |s| s.clean_advanced = !s.clean_advanced);
    let mut section = col().w_full().gap(10.0).child(header);
    if !s.clean_advanced {
        return section;
    }
    let mut body = col().w_full().gap(px(16.0));
    if !film {
        body = body.child(col().w_full()
            .child(page_switch(k, PageField::Stains, "Remove rust and stains", "Lightens colored spots on the paper", o.stains, PageEdit::ToggleStains))
            .child(page_switch(k, PageField::Descreen, "Remove printing dots", "For magazines and newspapers. Text stays crisp.", filters.descreen, PageEdit::ToggleDescreen)));
    }
    let grain_head = caption(k, "Reduce grain and noise");
    let grain_ctl = settings::segments(k, "Reduce grain and noise", &options::LEVELS4, Some(filters.grain as usize), &[], |s: &mut State, x| {
        edit_page(s, PageEdit::SetGrain(x as u8));
    }).key(PageField::Grain.key());
    body = body.child(col().w_full().gap(px(8.0)).child(grain_head).child(grain_ctl)
        .child(hint(k, if film { "Smooths film grain, keeping edges." } else { "Smooths noise and grain, keeping edges." })));

    let sharp_head = caption(k, "Sharpen");
    let sharp_ctl = settings::segments(k, "Sharpen", &options::LEVELS4, Some(filters.sharpen as usize), &[], |s: &mut State, x| {
        edit_page(s, PageEdit::SetSharpen(x as u8));
    }).key(PageField::Sharpen.key());
    body = body.child(col().w_full().gap(px(8.0)).child(sharp_head).child(sharp_ctl)
        .child(hint(k, "Crisper text and detail; noise is left alone.")));
    section = section.child(crate::ui::reveal_form(body));
    section
}

pub(crate) fn adjust_tab(s: &State, k: &Kit, width: f32) -> El {
    let t = s.shown_tone();
    let page = doc::shown(s);
    let has = s.image.is_some();
    let hist = if has { gw::slot(s.gpu_ready, gpu::HIST_SLOT, "hist", col).w_full().h(sz(90.0)) } else { col().w_full().h(sz(90.0)).fill(k.c.bg_deep) }
        .role("img")
        .label(if has { "Histogram before black point, white point and midtones" } else { "Histogram (no page yet)" });
    let hist = if has { col().w_full().gap(2.0).child(hist).child(crate::levels::strip(s, k, sz(12.0))) } else { hist };
    let off = page.is_some_and(|p| p.tone_aside.is_some());
    let changed = off || page.is_some_and(|p| p.tone != p.plain_tone());
    // Off, the settings stay readable where they are.
    let light = light_group(s, k);
    let mut c = col().w_full().gap(px(18.0));
    if let Some(p) = page.filter(|p| !p.film()) {
        let on = p.effective_opts().darken;
        c = c.child(color_mode(k, p))
            .child(page_switch(k, PageField::Darken, "Darken text", "Makes ink black and colors stronger", on, PageEdit::ToggleDarken));
    }
    c = c.child(if off { light.opacity(0.45).inert() } else { light });
    if changed {
        let note = if off { "Off. What you set is kept" } else { "Off shows the scan's own light" };
        c = c.child(switch_row(k, "Brightness and tint", note, !off, |s: &mut State| {
            crate::page_state::set_tool(s, CanvasTool::Move);
            edit_tone(s, ToneEdit::Toggle);
        }).key("tone-switch"));
    }
    if off {
        return c;
    }
    let film = page.map_or(current_source(s) == Some(Source::Film), |p| p.film());
    if film || t.invert {
        let profiles = shinscan_image::FilmProfile::ALL;
        let active_prof = shinscan_image::FilmProfile::match_tone(&t).and_then(|p| profiles.iter().position(|&q| q == p));
        let prof_ids = [
            "film-profile-c41".to_owned(),
            "film-profile-e6".to_owned(),
            "film-profile-bw".to_owned(),
        ];
        let prof_names = ["C-41", "E-6 Slide", "B&W Neg"];
        let prof_tips = [
            Some("Color negative film (removes orange base mask)"),
            Some("Positive color slide / transparency film"),
            Some("Silver-halide black-and-white negative film"),
        ];
        let prof_ctl = settings::segments_proportional_with_ids(
            k,
            "Film profile",
            &prof_ids,
            &prof_names,
            active_prof,
            &prof_tips,
            move |s: &mut State, i| {
                edit_tone(s, ToneEdit::FilmProfile(profiles[i]));
            },
        )
        .key("film-profile");
        let f = col()
            .w_full()
            .gap(8.0)
            .child(prof_ctl)
            .child(switch_row(k, "Negative", "Turns film negatives into positives", t.invert, |s: &mut State| { edit_tone(s, ToneEdit::ToggleInvert); }))
            .child(sampler_button(s, k, Sampler::FilmBase, "Pick film base", "Click unexposed film so its orange mask is removed"))
            .child(slider(k, "dmax", "Density range", "How many stops the negative spans", t.dmax, 1.0..=8.0, format!("{:.1}", t.dmax), |s, v, done| {
                edit_tone_coalesced(s, ToneEdit::Dmax(v), done);
            }));
        c = c.child(group(k, "Film", f));
    }
    // By hand: everything the two above do, point by point.
    let plain = page.map_or_else(|| crate::tone_for(current_source(s)), |p| p.plain_tone());
    let by_hand = t.levels != plain.levels || (t.black, t.white, t.gamma) != (plain.black, plain.white, plain.gamma)
        || t.curve != plain.curve || t.channel_curves != plain.channel_curves;
    let mut more = col().w_full().gap(px(10.0)).child(disclosure(k, "light-advanced-toggle", "Advanced", if by_hand { "Changed" } else { "Default" }.to_owned(), s.light_advanced, |s| {
        s.light_advanced = !s.light_advanced;
        // Its pickers go out of sight.
        if matches!(s.tool, CanvasTool::Sample(Sampler::White | Sampler::Grey | Sampler::Black)) {
            crate::page_state::set_tool(s, CanvasTool::Move);
        }
    }));
    if s.light_advanced {
        let mut body = col().w_full().gap(px(18.0)).child(hist).child(tone_group(s, k)).child(colour_group(s, k));
        if has {
            // Square, filling the panel's width inside its padding.
            body = body.child(group(k, "Curve", crate::curves::group(s, k, width)));
        }
        more = more.child(crate::ui::reveal_form(body));
    }
    c.child(more)
}
