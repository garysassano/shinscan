//! The page strip (bottom or left) and the selected workspace on
//! the right.

use rune::{El, Key, KeyEvent, LiveRegion, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Callout, Dialog, IconButton, Kit, Slider, Switch, glyphs};
use shinscan_devices::Source;
use shinscan_image::{SheetAlign, SheetMode, SheetOrientation, Strength, resolve_sheet_mm};
use shinscan_settings as settings;

use crate::page_state::{ActiveModal, CanvasTool, PageEdit, PageField, ToneEdit, edit_page, edit_tone, open_modal, toggle_sampler};
use crate::ui::{hint, label, step_page, sz};
use crate::{Sampler, State, current_source, doc, gpu, icons, options};
use shinscan_gpu as gw;

// ---------------------------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------------------------

/// Use the same fitted dimensions for the tile and the drag-to-reorder thresholds.
fn thumb_w((w, h): (f32, f32), aspect: f32) -> f32 {
    w.min(w * 1.5 * aspect.max(0.1)).max(40.0).min(h * aspect)
}

/// Gap between thumbnails in the list.
const LIST_GAP: f32 = 6.0;

fn tile(k: &Kit, side_limits: Option<(f32, f32)>, thumb: Option<&rune::Pixels>, aspect: f32, selected: bool, caption: String, name: String) -> El {
    let w = match side_limits {
        Some(limits) => thumb_w(limits, aspect),
        None => (66.0 * aspect).min(88.0),
    };
    let img = match thumb {
        Some(px) => el().pixels(px).w(w).aspect_ratio(aspect),
        None => col().w(w).aspect_ratio(aspect).fill(k.c.bg_deep).center().child(text("…").font(k.ty.text_small).color(k.c.text_muted)),
    };
    let border = if selected { rune::color::hex("#438fff").unwrap() } else { k.c.border_muted };
    let img = if side_limits.is_none() { col().w(88.0).h(66.0).center().child(img) } else { img };
    col()
        .gap(4.0)
        .items_center()
        .padding(6.0)
        .radius(6.0)
        .fill(if selected { k.c.surface_raised } else { k.c.bg_base })
        .border(1.5, border)
        .motion(k.motion.control)
        .hover_fill(k.c.surface_raised)
        .hover_border(if selected { border } else { k.c.border_strong })
        .press_fill(k.c.layer_01)
        .offset_motion(k.motion.control)
        .focusable(true)
        .child(img)
        .child(text(caption).font(k.ty.text_xsmall_medium).color(if selected { k.c.text_base } else { k.c.text_muted }))
        .label(name)
        .role("button")
}

/// Width over height of a page as it will show (turned pages swap until rendered).
fn aspect(p: &doc::Page) -> f32 {
    match &p.rendered {
        Some(r) => {
            let [x0, y0, x1, y1] = p.crop.map_or([0, 0, r.width, r.height], |c| shinscan_image::crop_pixels(c, r.width, r.height));
            (x1 - x0) as f32 / (y1 - y0) as f32
        }
        None => {
            let (w, h) = p.original.size();
            if p.turns % 2 == 1 { h as f32 / w as f32 } else { w as f32 / h as f32 }
        }
    }
}

/// Drag to reorder: Down notes the tile's size; Move works out where it would land (it passes a
/// page once past that page's middle); Up drops it there. A cancelled drag (Esc) changes nothing.
fn drag_page(s: &mut State, i: usize, limits: (f32, f32), vertical: bool, d: &mut rune::Drag) {
    use rune::Phase;
    let travel = if vertical { d.dy } else { d.dx };
    let pic_h = |s: &State, j: usize| s.pages.get(j).map_or(0.0, |p| { let a = aspect(p); thumb_w(limits, a) / a });
    match d.phase {
        Phase::Down => {
            s.page_drag = None;
            d.data = if vertical { d.h } else { d.w };
        }
        Phase::Move => {
            if s.page_drag.is_none() && travel.abs() < 6.0 {
                return; // a click, not a drag yet
            }
            let extra = (d.data - pic_h(s, i)).max(0.0);
            let extent = |s: &State, j: usize| if vertical { pic_h(s, j) + extra + LIST_GAP } else { d.data + LIST_GAP };
            let mut to = i;
            let mut acc = 0.0;
            if travel > 0.0 {
                for j in i + 1..s.pages.len() {
                    if travel > acc + extent(s, j) / 2.0 {
                        to = j;
                        acc += extent(s, j);
                    } else {
                        break;
                    }
                }
            } else {
                for j in (0..i).rev() {
                    if -travel > acc + extent(s, j) / 2.0 {
                        to = j;
                        acc += extent(s, j);
                    } else {
                        break;
                    }
                }
            }
            s.page_drag = Some(crate::PageDrag { from: i, to, travel, step: d.data + LIST_GAP });
        }
        _ => {
            let drop = s.page_drag.take();
            if let Some(g) = drop.filter(|_| !d.cancelled()) {
                doc::move_page(s, g.from, g.to);
            }
        }
    }
}

pub fn pages_panel(s: &State, k: &Kit, left: Option<f32>, stage: f32, height: f32) -> El {
    let vertical = left.is_some();
    let compact = !vertical && stage < sz(150.0) + 185.0;
    let actions_width = if compact { sz(76.0) + 10.0 } else { sz(150.0) + 22.0 };
    let width = left.unwrap_or(actions_width);
    // Reserve room for the Pages heading, actions, tile caption and padding.
    let limits = (width - 40.0, (height - sz(20.0 + 23.0 + 18.0) - 48.0).max(66.0));
    let mut list = if vertical { col().w_full().items_center() } else { row().center_y() }.gap(LIST_GAP);
    if let Some(p) = &s.preview {
        list = list.child(
            tile(k, vertical.then_some(limits), p.thumb.as_ref().map(|t| &t.1), aspect(p), doc::on_preview(s), "Preview".into(), "Preview, not part of the document".into()).key("page-preview").on_press(|s: &mut State| doc::show_preview(s)),
        );
    }
    let sel_index = doc::selected_index(s);
    for (i, p) in s.pages.iter().enumerate() {
        let selected = sel_index == Some(i);
        let turned = match p.auto_turns {
            1 => Some("90° right"),
            2 => Some("upside down"),
            3 => Some("90° left"),
            _ => None,
        };
        let caption = match turned {
            Some(_) if !vertical => format!("{} ↻", i + 1),
            Some(_) => format!("{} · turned", i + 1),
            None => format!("{}", i + 1),
        };
        let mut t = tile(k, vertical.then_some(limits), p.thumb.as_ref().map(|t| &t.1), aspect(p), selected, caption, format!("Page {}", i + 1))
            .key(format!("page-{}", p.id))
            .on_press(move |s: &mut State| doc::select(s, i))
            .on_drag(move |s: &mut State, d: &mut rune::Drag, _: &mut Tx| drag_page(s, i, limits, vertical, d));
        // While a page is dragged: it follows the pointer, raised; the pages it passes slide
        // aside to show where it will land.
        if let Some(g) = s.page_drag {
            let shift = if i == g.from {
                g.travel
            } else if g.from < i && i <= g.to {
                -g.step
            } else if g.to <= i && i < g.from {
                g.step
            } else {
                0.0
            };
            t = if vertical { t.offset(0.0, shift) } else { t.offset(shift, 0.0) };
            if i == g.from {
                t = t.offset_motion(rune::Anim::INSTANT).raise().fill(k.c.surface_raised).border(1.5, k.c.border_focus).opacity(0.92);
            }
        }
        if let Some(how) = turned {
            t = t.help(format!("Turned upright automatically (it was {how}). Use the turn buttons to rotate it again. Turn off automatic rotation in Crop and rotate."));
        }
        list = list.child(k.apply_interaction_motion(t));
    }
    if s.pages.is_empty() && s.preview.is_none() {
        list = col().w_full().padding(8.0).center().child(hint(k, "Scan or open files to add pages."));
    }
    let has = doc::shown(s).is_some();
    let doc_page = has && !doc::on_preview(s);
    let act = |icon: &'static rune::Icon, name: &str, keys: &str, on: bool, f: fn(&mut State)| {
        IconButton::new(icon).label(name.to_owned()).shortcut(keys.to_owned()).on_press(move |s: &mut State| { if on { f(s) } }).build(k).press_scale(0.93).disabled(!on).opacity(if on { 1.0 } else { 0.35 })
    };
    let actions = row().w_full().gap(2.0).center();
    let actions = if compact { actions.flex_wrap() } else { actions };
    let actions = actions
        .child(act(&icons::ROTATE_LEFT, "Turn left", "Ctrl+Shift+R", has, |s| doc::rotate(s, -1)))
        .child(act(&icons::ROTATE_RIGHT, "Turn right", "Ctrl+R", has, |s| doc::rotate(s, 1)))
        .child(act(if vertical { &icons::ARROW_UP } else { &icons::LEFT }, "Move earlier", if vertical { "Alt+Up" } else { "Alt+Left" },
            doc_page && sel_index.is_some_and(|i| i > 0), |s| doc::move_selected(s, -1)))
        .child(act(if vertical { &icons::ARROW_DOWN } else { &icons::RIGHT }, "Move later", if vertical { "Alt+Down" } else { "Alt+Right" },
            doc_page && sel_index.is_some_and(|i| i + 1 < s.pages.len()), |s| doc::move_selected(s, 1)))
        .child(act(&glyphs::COPY, "Duplicate page", "Ctrl+D", doc_page, doc::duplicate_selected).key("duplicate-page"))
        .child(act(&icons::TRASH, "Remove page", "Delete", has, doc::delete_selected));
    let mut title = row().w_full().gap(8.0).px(12.0).py(8.0).center_y()
        .child(label(k, "Pages"))
        .child(row().px(7.0).radius(9.0).fill(k.c.bg_deep)
            .child(text(s.pages.len().to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_muted)));
    if vertical {
        title = title
            .child(col().grow(1.0))
            .child(
                IconButton::new(&glyphs::FOLDER_OPEN)
                    .label("Open files")
                    .shortcut("Ctrl+O")
                    .help("Import images or PDFs as pages")
                    .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx))
                    .build(k)
                    .key("pages-open-files"),
            )
            .child(
                IconButton::new(&icons::EXPORT)
                    .label("Export selected page")
                    .shortcut("Ctrl+Shift+E")
                    .help("Export only the selected page")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if doc_page {
                            doc::export_selected(s, tx);
                        }
                    })
                    .build(k)
                    .key("export-page")
                    .disabled(!doc_page)
                    .opacity(if doc_page { 1.0 } else { 0.35 }),
            );
    }
    let title = if compact {
        text(format!("Pages · {}", s.pages.len())).font(k.ty.text_xsmall_medium).color(k.c.text_muted)
    } else { title };
    let panel = if vertical {
        col().w(width).h_full().min_h(0.0)
            .child(title)
            .child(col().key("pages-scroll").w_full().grow(1.0).min_h(0.0).px(8.0).scroll(ScrollSpec::default()).child(list))
            .child(col().w_full().py(6.0).child(actions))
    } else {
        row().w_full().h(96.0 + sz(20.0)).gap(12.0).px(10.0).center_y()
            .child(col().w(actions_width).gap(4.0).items_center().child(title).child(actions))
            .child(col().w(1.0).h(76.0).fill(k.c.border_muted))
            .child(row().key("pages-strip").grow(1.0).min_w(0.0).h_full().center_y().scroll_x().child(list))
    };
    panel.key("pages-panel").fill(k.c.bg_base).role("region").label("Pages")
        .focusable(true)
        .on_key(|s: &mut State, e: &KeyEvent, _: &mut Tx| {
            match e.key {
                Key::Delete | Key::Backspace => doc::delete_selected(s),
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
fn slider(k: &Kit, key: &'static str, name: &str, help: &str, v: f32, range: std::ops::RangeInclusive<f32>, shown: String, set: fn(&mut State, f32)) -> El {
    let head = row()
        .w_full()
        .center_y()
        .child(text(name.to_owned()).font(k.ty.text_small).color(k.c.text_base).grow(1.0).a11y_hidden())
        .child(text(shown.clone()).font(k.ty.text_small).color(k.c.text_muted).a11y_hidden());
    let s = Slider::new(key, v).range(range).label(name.to_owned()).hide_label().value_text(shown).fill().on_change(move |s: &mut State, v, _| set(s, v)).build(k);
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
    b.build(k).grow(1.0)
}

/// Full-width native Rune switch row: clicking anywhere on the row toggles the switch.
fn row_switch(k: &Kit, key: &'static str, title: &str, checked: bool, on_toggle: impl Fn(&mut State) + 'static) -> El {
    let visual = Switch::new(checked).hide_label().build(k).inert().a11y_hidden();
    let content = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(text(title).font(k.ty.text_small).color(k.c.text_base).w(0.0).grow(1.0).wrap().a11y_hidden())
        .child(visual);
    let sw = rune_kit::headless::Switch::new(checked, content)
        .label(title)
        .on_toggle(on_toggle)
        .build();
    k.focus_ring(sw, 2.0, 2.0).key(key)
}

fn page_switch(k: &Kit, field: PageField, title: &str, checked: bool, edit: PageEdit) -> El {
    row_switch(k, field.key(), title, checked, move |s: &mut State| {
        edit_page(s, edit);
    })
}

fn group(k: &Kit, title: &str, body: El) -> El {
    col().w_full().gap(12.0).child(label(k, title))
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden()).child(body)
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
        .variant(ButtonVariant::Neutral)
        .trailing_with(|c| rune::icon(&icons::RIGHT, sz(12.0)).color(c))
        .help("Browse paper, photos, cards and envelopes by size")
        .on_press(|s: &mut State| open_modal(s, ActiveModal::SizeGallery { group: 0 }))
        .build(k).key("all-sizes")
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
    let blue = rune::color::hex("#438fff").unwrap();
    k.apply_interaction_motion(card.motion(k.motion.control)
        .hover_fill(if selected { blue.alpha(0.20) } else { k.c.surface_raised })
        .hover_border(if selected { blue } else { blue.alpha(0.5) })
        .press_fill(blue.alpha(0.24)).press_border(blue))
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
    let blue = rune::color::hex("#438fff").unwrap();
    let card = col().key(format!("sheet-{index}")).w(0.0).grow(1.0).h(sz(108.0))
        .gap(4.0).radius(10.0).center()
        .fill(if selected { blue.alpha(0.14) } else { k.c.bg_deep })
        .border(2.0, if selected { blue } else { blue.alpha(0.0) })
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
    open_modal(s, ActiveModal::CustomSize([w, h].map(|v| rune::TextEdit::new(&v.to_string()))));
}

fn custom_dimensions(s: &State) -> Option<(f32, f32)> {
    let ActiveModal::CustomSize(fields) = &s.modal else { return None };
    let mm = |i: usize| {
        let n = fields[i].text.trim().replace(',', ".").parse::<f32>().ok()?;
        (10.0..=600.0).contains(&n).then(|| (n * 100.).round() / 100.)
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
        for (i, title) in ["Width (mm)", "Height (mm)"].into_iter().enumerate() {
            let field = rune_kit::TextInput::new(&fields[i]).label(title).width(None)
                .on_edit_opt(move |s: &mut State| match &mut s.modal {
                    ActiveModal::CustomSize(f) => f.get_mut(i),
                    _ => None,
                })
                .on_submit(|s: &mut State, _: &mut Tx| apply_custom(s))
                .build(k).key(format!("output-field-{i}"));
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
                .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(close_sizes).build(k))
                .child(Button::new("Apply").variant(ButtonVariant::Submit).disabled(valid.is_none())
                    .on_press(apply_custom).build(k).key("output-apply")))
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
    let unframed = Button::new("No frame").variant(if cur == 0 { ButtonVariant::Submit } else { ButtonVariant::Neutral })
        .help("Use the cropped image dimensions without adding a paper frame")
        .on_press(|s: &mut State| choose_size(s, 0)).build(k).key("no-frame");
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
        let fields = |a, b| [a, b].map(rune::TextEdit::new);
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
    fn only_measured_content_has_an_estimate() {
        use shinscan_image::Placement;
        assert_eq!(content_estimate(None), None);
        assert_eq!(content_estimate(Some(Placement::Empty)), None);
        assert_eq!(content_estimate(Some(Placement::Framed { offset_mm: (1.0, 0.0) })), None);
        let item_mm = (140.0, 210.0);
        for p in [Placement::Placed { item_mm }, Placement::TooLarge { item_mm }] {
            assert_eq!(content_estimate(Some(p)).unwrap(), "Estimated content · 140.0 × 210.0 mm");
        }
    }

    #[test]
    fn every_fixed_format_appears_once() {
        let mut indices: Vec<_> = GROUPS.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        indices.sort_unstable();
        assert_eq!(indices, (1..options::PAPER_SIZES.len()).collect::<Vec<_>>());
        assert_eq!(QUICK.map(|i| options::PAPERS[i]), ["A4", "A5", "No frame"]);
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

/// The Crop and rotate workspace's page settings: turning upright, cropping,
/// straightening, and unframed centring. Output sheet size & placement live in Page layout.
fn crop_group(s: &State, k: &Kit, dpi: f32) -> El {
    let Some(page) = doc::shown(s) else { return col() };
    let o = page.effective_opts();
    let size = o.paper;
    let placement = size.and_then(|(w, h)| page.placement
        .filter(|(sheet, _)| *sheet == (w, h)).map(|(_, placement)| placement));
    let mut body = col().w_full().gap(10.0)
        .child(crate::ui::reveal_form(page_switch(k, PageField::Upright, "Turn pages upright", o.upright, PageEdit::ToggleUpright)))
        .child(crate::ui::reveal_form(page_switch(k, PageField::Crop, "Crop to page edges", o.crop, PageEdit::ToggleCrop)));
    if page.req.source == Source::Flatbed && page.region.is_none() {
        if o.crop && page.detected_rect.is_some() && page.crop.is_none() {
            body = body.child(crate::ui::reveal_form(
                row().w_full().child(
                    Button::new("Adjust boundary on full glass")
                        .variant(ButtonVariant::Ghost)
                        .help("Show the full flatbed scan with crop handles on the detected edges so you can widen or fine-tune any side")
                        .on_press(crate::crop::adjust_on_full_glass)
                        .build(k)
                        .key("adjust-full-glass"),
                ),
            ));
        } else if !o.crop {
            body = body
                .child(crate::ui::reveal_form(row_switch(k, "show-detected", "Show detected boundary", s.show_detected, |s: &mut State| {
                    s.show_detected = !s.show_detected;
                })))
                .child(crate::ui::reveal_form(hint(k, "Outlines the detected document on the full flatbed glass.")));
        }
    }
    body = body.child(crate::ui::reveal_form(page_switch(k, PageField::Straighten, "Straighten pages", o.straighten, PageEdit::ToggleStraighten)));
    if size.is_none() {
        // Placing on a sheet controls alignment in Page layout.
        body = body.child(crate::ui::reveal_form(page_switch(k, PageField::Center, "Center content", o.center, PageEdit::ToggleCenter)));
    }
    if o.straighten {
        let angle = (!page.pending).then_some(page.angle).flatten();
        let note = match angle {
            None => "Measuring tilt…".to_owned(),
            Some(d) if d.abs() < 0.05 => "No significant tilt detected.".to_owned(),
            Some(d) => format!("Corrected {:.1}° of tilt.", d.abs()),
        };
        body = body.child(crate::ui::reveal_form(hint(k, note).key("angle-note")
            .help("Straightening resamples the image. Turn it off to keep the captured angle.")));
    }
    let (w, h) = page.original.size();
    let mm = |px: u32| px as f32 * 25.4 / dpi.max(1.0);
    let source = if page.name.is_empty() { page.req.source.label() } else { "File" };
    let capture = format!("{source} · {:.1} × {:.1} mm\n{w} × {h} px at {dpi:.0} dpi", mm(w), mm(h));
    let mut input = col().w_full().gap(6.0).child(hint(k, capture).key("input-extent")
        .help("Dimensions of the complete input image, including any background."));
    let estimate = if size.is_none() {
        match page.output_pixels().filter(|_| page.placement.is_none()) {
            Some((w, h)) => format!("Unframed · {:.1} × {:.1} mm", mm(w), mm(h)),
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
    col().w_full().gap(18.0)
        .child(group(k, "Input image", input))
        .child(group(k, "Item geometry", body))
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
    let summary = if let Some((w, h)) = size {
        let name = options::PAPERS[options::paper_index(size)];
        use shinscan_image::Placement;
        let item_mm = output.map(|(pw, ph)| (mm(pw), mm(ph))).unwrap_or((w, h));
        let (sw, sh) = resolve_sheet_mm((w, h), o.sheet_orientation, item_mm);
        let px = |m: f32| (m / 25.4 * dpi).round() as u32;
        let detail = match placement {
            Some(Placement::TooLarge { .. }) => "Too large to fit on sheet. Kept the image size.".to_string(),
            Some(Placement::Empty) => "No separate item detected. Kept the scan size.".to_string(),
            _ if o.sheet_mode == SheetMode::Embed => match output {
                Some((pw, ph)) => format!("Embedded image · {:.1} × {:.1} mm ({pw} × {ph} px)", mm(pw), mm(ph)),
                None => format!("Sheet · {} × {} px at {dpi:.0} dpi", px(sw), px(sh)),
            },
            _ => match output {
                Some((pw, ph)) if page.crop.is_some() => format!("Hand crop · {pw} × {ph} px"),
                Some((pw, ph)) => format!("Merged sheet · {pw} × {ph} px at {dpi:.0} dpi"),
                None => format!("{} × {} px at {dpi:.0} dpi", px(sw), px(sh)),
            },
        };
        format!("{name}  ·  {sw} × {sh} mm\n{detail}")
    } else {
        match output {
            Some((pw, ph)) => format!("Keep the image at its own size ({:.1} × {:.1} mm · {pw} × {ph} px).\nNo sheet or extra margins.", mm(pw), mm(ph)),
            None => "Keep the image at its own size.\nNo paper or extra margins.".into(),
        }
    };
    let mut sheet_body = col().w_full().gap(12.0)
        .child(paper_picker(s, k))
        .child(hint(k, summary).key("layout-summary"));
    if s.pages.len() > 1 {
        let cur_name = options::PAPERS[options::paper_index(size)];
        sheet_body = sheet_body.child(
            row().w_full().child(
                Button::new(format!("Apply {cur_name} to all pages"))
                    .control_size(rune_kit::ControlSize::Small)
                    .variant(ButtonVariant::Ghost)
                    .help("Use this output sheet size on every page (keeps each page's Embed or Blend mode)")
                    .on_press(|s: &mut State| {
                        edit_page(s, PageEdit::ApplyPaperToAll);
                    })
                    .build(k)
                    .key("apply-paper-all"),
            ),
        );
    }
    if size.is_some() {
        let mode_idx = match o.sheet_mode {
            SheetMode::Embed => 0,
            SheetMode::Blend => 1,
        };
        let mode_ctl = settings::segments(
            k,
            "Sheet mode",
            &["Embed on sheet", "Blend onto white"],
            Some(mode_idx),
            &[
                Some("Keep the cropped item at its original pixel bounds inside the PDF sheet (editable in Photoshop/Illustrator)"),
                Some("Merge the image into a white sheet raster so every format fills the full page"),
            ],
            |s: &mut State, x| {
                edit_page(s, PageEdit::SetSheetMode(if x == 1 { SheetMode::Blend } else { SheetMode::Embed }));
            },
        ).key("sheet-mode");
        let mode_hint = match o.sheet_mode {
            SheetMode::Embed => "PDF shows the full sheet while storing only the cropped image at its exact size. PNG, TIFF and JPEG keep the image size.",
            SheetMode::Blend => "Merges the image seamlessly onto a white sheet canvas so PDF, PNG, TIFF and JPEG all fill the full page.",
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
                .child(label(k, "PDF & canvas mode"))
                .child(mode_ctl)
                .child(hint(k, mode_hint))))
            .child(crate::ui::reveal_form(col().w_full().gap(6.0)
                .child(label(k, "Orientation"))
                .child(orient_ctl)))
            .child(crate::ui::reveal_form(col().w_full().gap(6.0)
                .child(label(k, "Position"))
                .child(align_ctl)));
    }
    let sheet_section = col().w_full().gap(12.0)
        .child(row().w_full().center_y().gap(4.)
            .child(label(k, "Output size"))
            .child(col().grow(1.0))
            .child(Button::new("Custom").variant(ButtonVariant::Ghost).on_press(open_custom).build(k).key("custom-size"))
            .child(all_sizes(k)))
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden())
        .child(sheet_body);
    col().w_full().gap(18.0)
        .child(sheet_section)
}

/// The Clean up workspace's primary settings: per-page output Color / Gray / B&W mode,
/// paper/ink clean-up, strength, and dust/specks.
/// Specialist switches (stains, descreen, grain, sharpen) live in the collapsible Advanced group.
fn clean_group(s: &State, k: &Kit) -> El {
    let Some(page) = doc::shown(s) else { return col() };
    let o = page.effective_opts();
    let color_idx = match o.color {
        shinscan_image::OutputColor::Color => 0,
        shinscan_image::OutputColor::Gray => 1,
        shinscan_image::OutputColor::BlackAndWhite => 2,
    };
    let color_ctl = settings::segments(
        k,
        "Color mode",
        &["Color", "Gray", "B&W"],
        Some(color_idx),
        &[
            Some("Full color output (preserves logos, stamps, signatures and photos)"),
            Some("Neutral grayscale output (smooth anti-aliased text and shading)"),
            Some("Crisp high-contrast black & white document output"),
        ],
        |s: &mut State, x| {
            let c = match x {
                1 => shinscan_image::OutputColor::Gray,
                2 => shinscan_image::OutputColor::BlackAndWhite,
                _ => shinscan_image::OutputColor::Color,
            };
            edit_page(s, PageEdit::SetColor(c));
        },
    )
    .key(PageField::ColorMode.key());
    let mut color_block = col().w_full().gap(6.0).child(label(k, "Color mode")).child(color_ctl);
    if page.req.color_mode != shinscan_devices::ColorMode::Color {
        color_block = color_block.child(hint(k, "This page was captured in monochrome. Scan in Color to keep full color."));
    }
    let mut body = col().clip_y().w_full().gap(10.0)
        .child(color_block)
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden())
        .child(page_switch(k, PageField::Clean, "Clean up paper and ink", o.clean, PageEdit::ToggleClean))
        .child(page_switch(k, PageField::Despeckle, "Remove dust and specks", o.despeckle, PageEdit::ToggleDespeckle));
    if o.clean || o.despeckle {
        let strength_idx = match o.strength {
            Strength::Gentle => 0,
            Strength::Normal => 1,
            Strength::Strong => 2,
        };
        let strength_ctl = settings::segments(k, "Clean-up strength", &options::STRENGTHS, Some(strength_idx), &[], |s: &mut State, x| {
            let st = match x {
                0 => Strength::Gentle,
                2 => Strength::Strong,
                _ => Strength::Normal,
            };
            edit_page(s, PageEdit::SetStrength(st));
        }).key(PageField::Strength.key());
        let strength = col().key("clean-strength").gap(8.0).w_full()
            .child(strength_ctl)
            .child(hint(
                k,
                match o.strength {
                    Strength::Gentle => "Keep pencil marks and paper texture while removing the smallest specks.",
                    Strength::Strong => "For faint copies and faxes. Darken text and remove larger marks.",
                    Strength::Normal if page.kind.profile().receipt() && o.clean =>
                        "Deepen thermal print. Choose Gentle to keep lighter grays.",
                    Strength::Normal => "Whiten paper, deepen dark text and remove dust & staple marks.",
                },
            ));
        body = body.child(crate::ui::reveal_form(strength));
    }
    group(k, "Paper", body)
}

fn colour_group(s: &State, k: &Kit) -> El {
    let tone = s.shown_tone();
    let levels = &tone.levels;
    let levels_note = if levels.is_identity() {
        "No samples taken. Auto, or pick paper (white) and text (black).".to_owned()
    } else {
        let f = |v: [f32; 3]| format!("{:.0} {:.0} {:.0}", v[0] * 255.0, v[1] * 255.0, v[2] * 255.0);
        format!("White {} · Black {}", f(levels.white), f(levels.black))
    };
    let picking = match s.tool {
        CanvasTool::Sample(Sampler::White) => Some("Click paper or anything that should be white."),
        CanvasTool::Sample(Sampler::Grey) => Some("Click something that should be neutral grey."),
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
                .gap(8.0)
                .center_y()
                .child(
                    Button::new("Auto")
                        .variant(ButtonVariant::Submit)
                        .help("Paper becomes white and the darkest text black, removing any tint (like the white and black samplers)")
                        .on_press(|s: &mut State| crate::auto_levels(s))
                        .build(k)
                        .grow(1.0),
                )
                .child(Button::new("Reset").variant(ButtonVariant::Ghost).help("Forget the samples").on_press(|s: &mut State| { edit_tone(s, ToneEdit::ResetLevels); }).build(k)),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(sampler_button(s, k, Sampler::Black, "Black", "Set black point: click text or shadows (click multiple times to refine; Esc to stop)"))
                .child(sampler_button(s, k, Sampler::Grey, "Grey", "Set neutral grey: click mid-grey to remove tint (click multiple times to refine; Esc to stop)"))
                .child(sampler_button(s, k, Sampler::White, "White", "Set white point: click paper (click multiple times to refine; Esc to stop)")),
        )
        .child(hint(k, levels_note).live_region(LiveRegion::Polite));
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
    group(k, "Color", colour)
}

fn tone_group(s: &State, k: &Kit) -> El {
    let t = s.shown_tone();
    let ev = |v: f32| format!("{}{v:.1} EV", if v > 0.0 { "+" } else { "" });
    let tone = col()
        .w_full()
        .gap(10.0)
        .child(slider(k, "exposure", "Brightness", "Brighten or darken everything (in camera stops)", t.exposure, -2.0..=2.0, ev(t.exposure), |s, v| { edit_tone(s, ToneEdit::Exposure(v)); }))
        .child(slider(k, "black", "Black point", "Everything this dark or darker becomes black", t.black, 0.0..=0.5, format!("{:.0}", t.black * 255.0), |s, v| { edit_tone(s, ToneEdit::Black(v)); }))
        .child(slider(k, "white", "White point", "Everything this light or lighter becomes white", t.white, 0.5..=1.0, format!("{:.0}", t.white * 255.0), |s, v| { edit_tone(s, ToneEdit::White(v)); }))
        .child(slider(k, "gamma", "Midtones", "Lighten (higher) or darken (lower) the middle tones", t.gamma, 0.3..=3.0, format!("{:.2}", t.gamma), |s, v| { edit_tone(s, ToneEdit::Gamma(v)); }))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    Button::new("Reset all")
                        .variant(ButtonVariant::Ghost)
                        .help("Undo every color and tone adjustment on this page")
                        .on_press(|s: &mut State| { edit_tone(s, ToneEdit::ResetAll); })
                        .build(k),
                )
                .child(col().grow(1.0))
                .child(
                    Button::new("Copy to all")
                        .variant(ButtonVariant::Ghost)
                        .help("Give every page this page's color and tone (pages scanned together usually need the same)")
                        .on_press(|s: &mut State| { edit_tone(s, ToneEdit::CopyToAll); })
                        .build(k)
                        .opacity(if s.pages.len() > 1 { 1.0 } else { 0.4 }),
                ),
        );
    group(k, "Tone", tone)
}

const PANEL_INSET: f32 = 20.0;

pub(crate) fn panel_body(s: &State, k: &Kit, layer: &mut Vec<El>, i: usize, width: f32, short: bool) -> El {
    use crate::workspace as ws;
    match i {
        ws::SCAN => scan_tab(s, k, layer, short),
        ws::IDENTIFY => crate::identify::panel(s, k),
        _ if doc::shown(s).is_none() => hint(k, "Scan a page or open a file to start editing."),
        ws::CROP => crop_tab(s, k),
        ws::CLEAN => clean_tab(s, k),
        ws::LIGHT => adjust_tab(s, k, width),
        _ => layout_tab(s, k),
    }
}

/// The right panel: the workspace chosen in the top bar. Scan holds the next scan's settings
/// (what the scanner needs to know); the other workspaces hold what is done to pages afterwards.
pub fn recipe_panel(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, short: bool) -> El {
    use crate::workspace as ws;
    let i = ws::index(s.panel_tab);
    let w = ws::get(i);
    let (title, key) = (w.name, w.scroll);
    let body = panel_body(s, k, layer, i, width, short);
    let inset = PANEL_INSET;
    let spacing = if short { 10.0 } else { inset };
    let mut heading = col().w_full().px(inset).pt(if short { 10.0 } else { 18.0 }).gap(4.0)
        .child(text(title).font(rune::TextStyle::new(sz(17.0), 620.0)).color(k.c.text_base).role("heading"));
    if !w.subtitle.is_empty() {
        let note = if doc::shown(s).is_some() { w.subtitle } else { "No page selected" };
        heading = heading.child(hint(k, note));
    }
    let mut c = col()
        .key("recipe-panel")
        .w(width)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .role("region")
        .label(title)
        .child(heading.instant_changes())
        .child(crate::ui::reveal_form(col().key(key).w_full().grow(1.0).min_h(0.0)
            .px(inset).py(spacing).scroll(ScrollSpec::default()).child(body)));
    if i == ws::SCAN {
        c = c.child(crate::ui::reveal_form(col().w_full().px(inset).py(spacing).child(crate::ui::scan_actions(s, k))));
    }
    c
}

/// Editing follows the selected page, even after the next scan source changes.
pub(crate) fn page_dpi(s: &State) -> f32 {
    doc::shown(s).map(|p| p.dpi()).unwrap_or_else(|| crate::chosen_dpi(s).unwrap_or(300) as f32)
}

fn is_film(s: &State) -> bool {
    doc::shown(s).map_or_else(|| current_source(s) == Some(Source::Film), |p| p.film())
}

pub(crate) fn scan_tab(s: &State, k: &Kit, layer: &mut Vec<El>, short: bool) -> El {
    // At minimum height, keep the device and source in view.
    if short {
        return col().w_full().gap(14.0)
            .child(crate::ui::scanner_picker(s, k, layer))
            .child(crate::ui::scan_body(s, k, layer));
    }
    col().w_full().gap(18.0)
        .child(col().w_full().gap(6.0).child(label(k, "Scanner")).child(crate::ui::scanner_picker(s, k, layer)))
        .child(group(k, "Capture settings", crate::ui::scan_body(s, k, layer)))
}

pub(crate) fn crop_tab(s: &State, k: &Kit) -> El {
    if is_film(s) {
        return hint(k, "Film frames are found, cropped and turned on their own. Crop by hand with the crop tool beside the page.");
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
    let chev = if s.clean_advanced { "▾" } else { "▸" };
    let header = row()
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(k.c.bg_deep)
        .border(1.0, k.c.border_muted)
        .hover_border(k.c.border_strong)
        .focusable(true)
        .role("button")
        .label("Advanced cleanup")
        .on_press(|s: &mut State| s.clean_advanced = !s.clean_advanced)
        .key("clean-advanced-toggle")
        .child(text(chev).font(k.ty.ui_medium).color(k.c.text_muted))
        .child(text("Advanced").font(k.ty.text_small_medium).color(k.c.text_base))
        .child(col().grow(1.0))
        .child(text(summary).font(k.caption()).color(k.c.text_muted).truncate());

    let mut section = col().w_full().gap(10.0).child(header);
    if !s.clean_advanced {
        return section;
    }
    let mut body = col().w_full().gap(10.0).px(4.0);
    if !film {
        body = body
            .child(page_switch(k, PageField::Stains, "Remove rust and stains", o.stains, PageEdit::ToggleStains))
            .child(page_switch(k, PageField::Descreen, "Remove printing dots", filters.descreen, PageEdit::ToggleDescreen))
            .child(hint(k, "Smooths halftone dots in magazines and newspapers while keeping sharp text crisp."));
    }
    let grain_head = rune::text("Reduce grain and noise").font(k.ty.text_small).color(k.c.text_base).a11y_hidden();
    let grain_ctl = settings::segments(k, "Reduce grain and noise", &options::LEVELS4, Some(filters.grain as usize), &[], |s: &mut State, x| {
        edit_page(s, PageEdit::SetGrain(x as u8));
    }).key(PageField::Grain.key());
    body = body.child(col().w_full().gap(4.0).child(grain_head).child(grain_ctl)
        .child(hint(k, if film { "Smooths film grain, keeping edges." } else { "Smooths noise and grain, keeping edges." })));

    let sharp_head = rune::text("Sharpen").font(k.ty.text_small).color(k.c.text_base).a11y_hidden();
    let sharp_ctl = settings::segments(k, "Sharpen", &options::LEVELS4, Some(filters.sharpen as usize), &[], |s: &mut State, x| {
        edit_page(s, PageEdit::SetSharpen(x as u8));
    }).key(PageField::Sharpen.key());
    body = body.child(col().w_full().gap(4.0).child(sharp_head).child(sharp_ctl)
        .child(hint(k, "Crisper text and detail; noise is left alone.")));
    section = section.child(crate::ui::reveal_form(body));
    section
}

pub(crate) fn adjust_tab(s: &State, k: &Kit, width: f32) -> El {
    let t = s.shown_tone();
    let page = doc::shown(s);
    let has = s.image.is_some();
    let title = match (page, doc::on_preview(s)) {
        (None, _) => "No page".to_owned(),
        (Some(_), true) => "Preview".to_owned(),
        (Some(_), false) => format!("Page {} of {}", doc::selected_index(s).map_or(0, |i| i + 1), s.pages.len()),
    };
    let hist = if has { gw::slot(s.gpu_ready, gpu::HIST_SLOT, "hist", col).w_full().h(sz(90.0)) } else { col().w_full().h(sz(90.0)).fill(k.c.bg_deep) }
        .role("img")
        .label(if has { "Histogram before black point, white point and midtones" } else { "Histogram (no page yet)" });
    let hist = if has { col().w_full().gap(2.0).child(hist).child(crate::levels::strip(s, k, sz(12.0))) } else { hist };
    let mut c = col().w_full().gap(18.0).child(text(title).font(k.ty.body_medium).color(k.c.text_base).role("heading")).child(hist);
    let film = page.map_or(current_source(s) == Some(Source::Film), |p| p.film());
    if let Some(l) = crate::redact::list(s, k) {
        c = c.child(group(k, "Redactions", l));
    }
    c = c.child(colour_group(s, k)).child(tone_group(s, k));
    if has {
        // Square, filling the panel's width inside its padding.
        c = c.child(group(k, "Curve", crate::curves::group(s, k, width - 2.0 * PANEL_INSET)));
    }
    if film || t.invert {
        let f = col()
            .w_full()
            .gap(8.0)
            .child(Switch::new(t.invert).label("Negative (invert)").on_toggle(|s: &mut State| { edit_tone(s, ToneEdit::ToggleInvert); }).build(k))
            .child(sampler_button(s, k, Sampler::FilmBase, "Pick film base", "Click unexposed film so its orange mask is removed"))
            .child(slider(k, "dmax", "Density range", "How many stops the negative spans", t.dmax, 1.0..=8.0, format!("{:.1}", t.dmax), |s, v| { edit_tone(s, ToneEdit::Dmax(v)); }));
        c = c.child(group(k, "Film", f));
    }
    c
}
