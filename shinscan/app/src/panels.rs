//! The page strip (bottom or left) and the selected workspace on
//! the right.

use rune::{El, Key, KeyEvent, LiveRegion, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Callout, IconButton, Dialog, Kit, Slider, Switch, glyphs};
use shinscan_devices::Source;
use shinscan_image::Levels;
use shinscan_settings as settings;

use crate::ui::{hint, label, step_page, sz};
use crate::{PAGE_LENS, Sampler, State, current_source, doc, gpu, icons, options, tone_for};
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
            tile(k, vertical.then_some(limits), p.thumb.as_ref().map(|t| &t.1), aspect(p), s.on_preview, "Preview".into(), "Preview, not part of the document".into()).key("page-preview").on_press(|s: &mut State| doc::show_preview(s)),
        );
    }
    for (i, p) in s.pages.iter().enumerate() {
        let selected = !s.on_preview && s.sel == Some(i);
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
    let doc_page = has && !s.on_preview;
    let act = |icon: &'static rune::Icon, name: &str, keys: &str, on: bool, f: fn(&mut State)| {
        IconButton::new(icon).label(name.to_owned()).shortcut(keys.to_owned()).on_press(move |s: &mut State| { if on { f(s) } }).build(k).press_scale(0.93).disabled(!on).opacity(if on { 1.0 } else { 0.35 })
    };
    let actions = row().w_full().gap(2.0).center();
    let actions = if compact { actions.flex_wrap() } else { actions };
    let actions = actions
        .child(act(&icons::ROTATE_LEFT, "Turn left", "Ctrl+Shift+R", has, |s| doc::rotate(s, -1)))
        .child(act(&icons::ROTATE_RIGHT, "Turn right", "Ctrl+R", has, |s| doc::rotate(s, 1)))
        .child(act(if vertical { &icons::ARROW_UP } else { &icons::LEFT }, "Move earlier", if vertical { "Alt+Up" } else { "Alt+Left" },
            doc_page && s.sel.is_some_and(|i| i > 0), |s| doc::move_selected(s, -1)))
        .child(act(if vertical { &icons::ARROW_DOWN } else { &icons::RIGHT }, "Move later", if vertical { "Alt+Down" } else { "Alt+Right" },
            doc_page && s.sel.is_some_and(|i| i + 1 < s.pages.len()), |s| doc::move_selected(s, 1)))
        .child(act(&glyphs::COPY, "Duplicate page", "Ctrl+D", doc_page, doc::duplicate_selected).key("duplicate-page"))
        .child(act(&icons::TRASH, "Remove page", "Delete", has, doc::delete_selected));
    let title = row().w_full().gap(8.0).px(12.0).py(8.0).center_y()
        .child(label(k, "Pages"))
        .child(row().px(7.0).radius(9.0).fill(k.c.bg_deep)
            .child(text(s.pages.len().to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_muted)));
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
    Button::new(name.to_owned())
        .icon(&glyphs::EYEDROPPER)
        .pressed(s.sampler == Some(which))
        .help(help.to_owned())
        .on_press(move |s: &mut State| s.sampler = if s.sampler == Some(which) { None } else { Some(which) })
        .build(k)
        .grow(1.0)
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
        .on_press(|s: &mut State| {
            s.size_group = 0;
            s.size_gallery = true;
        })
        .build(k).key("all-sizes")
}

fn choose_size(s: &mut State, index: usize) {
    let panel = s.recipe_mut();
    panel.set(options::PAPER, settings::Value::Choice(index));
    s.size_gallery = false;
}

fn paper_picker(s: &State, k: &Kit) -> El {
    let cur = s.recipe().get::<usize>(options::PAPER).unwrap_or(1);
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
        s.recipe_mut().set(options::PAPER, settings::Value::Choice(choices[x]));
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
    let (w, h) = options::paper(s.recipe()).unwrap_or((210., 297.));
    s.custom_size = Some([w, h].map(|v| rune::TextEdit::new(&v.to_string())));
    s.size_gallery = true;
}

fn custom_dimensions(s: &State) -> Option<(f32, f32)> {
    let fields = s.custom_size.as_ref()?;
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
        options::set_paper(s.recipe_mut(), Some(size));
        s.custom_size = None;
        s.size_gallery = false;
    }
}

fn close_sizes(s: &mut State) {
    s.custom_size = None;
    s.size_gallery = false;
}

/// Filters stay visible when the grid scrolls. Browsing does not change the page.
pub fn size_gallery(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    if !s.size_gallery { return; }
    if let Some(fields) = &s.custom_size {
        let valid = custom_dimensions(s);
        let mut line = row().w_full().gap(12.);
        for (i, title) in ["Width (mm)", "Height (mm)"].into_iter().enumerate() {
            let field = rune_kit::TextInput::new(&fields[i]).label(title).width(None)
                .on_edit_opt(move |s: &mut State| s.custom_size.as_mut()?.get_mut(i))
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
    let panel = s.recipe();
    let cur = panel.get::<usize>(options::PAPER).unwrap_or(0);
    let dpi = page_dpi(s);
    let target = "Selected page";
    let width = (width - 48.0).min(sz(902.0));
    let cols = (((width - 44.0) / sz(146.0)).floor() as usize).clamp(1, 6);
    let filters = gallery_filters(k, "formats", "Format category", &["All", "Paper", "Photos", "Cards", "Envelopes"],
        s.size_group, |s, i| s.size_group = i);
    let mut grid = col().w_full().gap(18.0).padding(18.0);
    for (i, &(heading, indices)) in GROUPS.iter().enumerate() {
        if s.size_group != 0 && s.size_group != i + 1 { continue; }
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
    let scroll = col().key(format!("formats-grid-{}", s.size_group)).w_full()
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
        .on_close(|s: &mut State| s.size_gallery = false)
        .build(k, layer);
}

#[cfg(test)]
mod gallery_tests {
    use super::*;
    #[test]
    fn custom_sheet_is_a_draft_until_applied() {
        let mut s = crate::initial_state();
        let fields = |a, b| [a, b].map(rune::TextEdit::new);
        open_custom(&mut s);
        for n in ["NaN", "0", "2450", ""] {
            s.custom_size = Some(fields(n, "200"));
            assert!(custom_dimensions(&s).is_none());
        }
        s.custom_size = Some(fields("150,25", "201.4"));
        close_sizes(&mut s);
        assert_eq!(options::paper(s.recipe()), None);
        open_custom(&mut s);
        s.custom_size = Some(fields("150,25", "201.4"));
        apply_custom(&mut s);
        assert_eq!(options::paper(s.recipe()), Some((150.25, 201.4)));
        assert!(!s.size_gallery);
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

/// The Crop and rotate workspace's page settings: page size, turning upright, cropping,
/// centring and straightening.
fn crop_group(s: &State, k: &Kit, layer: &mut Vec<El>, dpi: f32) -> El {
    let p = s.recipe();
    let ctl = |id: &str, seg: bool, layer: &mut Vec<El>| settings::control(p, PAGE_LENS, id, seg, k, layer);
    let size = options::paper(p);
    let placement = size.and_then(|(w, h)| doc::shown(s)?.placement
        .filter(|(sheet, _)| *sheet == (w, h)).map(|(_, placement)| placement));
    let output = doc::shown(s).filter(|_| placement.is_some()).and_then(|p| p.output_pixels());
    let summary = if let Some((w, h)) = size {
        let name = options::PAPERS[options::paper_index(size)];
        use shinscan_image::Placement;
        let px = |mm: f32| (mm / 25.4 * dpi).round() as u32;
        let (pw, ph) = output.unwrap_or((px(w), px(h)));
        let (w, h) = if pw > ph && w < h && (pw, ph) == (px(h), px(w)) { (h, w) } else { (w, h) };
        let detail = match placement {
            Some(Placement::TooLarge { .. }) => "Too large to fit. Kept the scan size.".to_string(),
            Some(Placement::Empty) => "No item detected. Kept the scan size.".to_string(),
            _ if doc::shown(s).is_some_and(|p| p.crop.is_some()) => format!("Hand crop · {pw} × {ph} px"),
            _ => format!("{pw} × {ph} px at {dpi:.0} dpi"),
        };
        format!("{name}  ·  {w} × {h} mm\n{detail}")
    } else {
        "Keep the image at its own size.\nNo paper or extra margins.".into()
    };
    let mut body = col().w_full().gap(10.0).child(paper_picker(s, k)).child(hint(k, summary));
    for id in [options::UPRIGHT, options::CROP, options::STRAIGHTEN, options::CENTER] {
        if id == options::CENTER && p.get::<usize>(options::PAPER).unwrap_or(0) != 0 {
            continue; // placing on a page already centres
        }
        body = body.child(crate::ui::reveal_form(ctl(id, false, layer)));
    }
    if p.get::<bool>(options::STRAIGHTEN).unwrap_or(false) {
        let angle = doc::shown(s).filter(|page| !page.pending).and_then(|page| page.angle);
        let note = match angle {
            None => "Measuring tilt…".to_owned(),
            Some(d) if d.abs() < 0.05 => "No significant tilt detected.".to_owned(),
            Some(d) => format!("Corrected {:.1}° of tilt.", d.abs()),
        };
        body = body.child(crate::ui::reveal_form(hint(k, note).key("angle-note")
            .help("Straightening resamples the image. Turn it off to keep the captured angle.")));
    }
    let mut groups = col().w_full().gap(18.0);
    if let Some(page) = doc::shown(s) {
        let (w, h) = page.original.size();
        let mm = |px: u32| px as f32 * 25.4 / dpi.max(1.0);
        let source = if page.name.is_empty() { page.req.source.label() } else { "File" };
        let capture = format!("{source} · {:.1} × {:.1} mm\n{w} × {h} px at {dpi:.0} dpi", mm(w), mm(h));
        let mut input = col().w_full().gap(6.0).child(hint(k, capture).key("input-extent")
            .help("Dimensions of the complete input image, including any background."));
        // Keep one line mounted while the selected page is reprocessed.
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
        groups = groups.child(group(k, "Input image", input));
    }
    groups.child(col().w_full().gap(12.0)
        .child(row().w_full().center_y().gap(4.).child(label(k, "Output size")).child(col().grow(1.0))
            .child(Button::new("Custom").variant(ButtonVariant::Ghost).on_press(open_custom).build(k).key("custom-size"))
            .child(all_sizes(k)))
        .child(col().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden()).child(body))
}

/// The Clean up workspace's paper settings: whiter paper, specks and stains, and how strongly.
fn clean_group(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = s.recipe();
    let ctl = |id: &str, seg: bool, layer: &mut Vec<El>| settings::control(p, PAGE_LENS, id, seg, k, layer);
    let mut body = col().clip_y().w_full().gap(10.0).child(ctl(options::CLEAN, false, layer)).child(ctl(options::SPECKS, false, layer));
    // Keep all toggles in place as the strength control appears or disappears.
    body = body.child(ctl(options::STAINS, false, layer)).child(ctl(options::GRAY, false, layer));
    if p.get::<bool>(options::CLEAN).unwrap_or(true) || p.get::<bool>(options::SPECKS).unwrap_or(true) {
        let strength = col().key("clean-strength").gap(8.0).w_full()
            .child(ctl(options::STRENGTH, true, layer)).child(hint(
            k,
            match p.get::<usize>(options::STRENGTH).unwrap_or(1) {
                0 => "Keep pencil marks and paper texture while removing the smallest specks.",
                2 => "For faint copies and faxes. Darken text and remove larger marks.",
                _ if doc::shown(s).is_some_and(|p| p.kind.profile().receipt()) && p.get::<bool>(options::CLEAN) == Some(true) =>
                    "Deepen thermal print. Choose Gentle to keep lighter grays.",
                _ => "Whiten paper, deepen dark text and remove dust.",
            },
        ));
        body = body.child(crate::ui::reveal_form(strength));
    }
    group(k, "Paper", body)
}

fn colour_group(s: &State, k: &Kit) -> El {
    let levels = &s.tone.levels;
    let levels_note = if levels.is_identity() {
        "No samples taken. Auto, or pick paper (white) and text (black).".to_owned()
    } else {
        let f = |v: [f32; 3]| format!("{:.0} {:.0} {:.0}", v[0] * 255.0, v[1] * 255.0, v[2] * 255.0);
        format!("White {} · Black {}", f(levels.white), f(levels.black))
    };
    let picking = match s.sampler {
        Some(Sampler::White) => Some("Click paper or anything that should be white."),
        Some(Sampler::Grey) => Some("Click something that should be neutral grey."),
        Some(Sampler::Black) => Some("Click text or anything that should be black."),
        Some(Sampler::FilmBase) => Some("Click unexposed film between frames."),
        None => None,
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
                .child(Button::new("Reset").variant(ButtonVariant::Ghost).help("Forget the samples").on_press(|s: &mut State| s.tone.levels = Levels::default()).build(k)),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(sampler_button(s, k, Sampler::White, "White", "Sample white: click paper; that colour becomes pure white"))
                .child(sampler_button(s, k, Sampler::Grey, "Grey", "Sample grey: click something neutral; its tint is removed"))
                .child(sampler_button(s, k, Sampler::Black, "Black", "Sample black: click text; that colour becomes pure black")),
        )
        .child(hint(k, levels_note).live_region(LiveRegion::Polite));
    if let Some(p) = picking {
        colour = colour.child(Callout::info().title(p.to_owned()).description("Esc to stop.").build(k));
    }
    group(k, "Color", colour)
}

fn tone_group(s: &State, k: &Kit) -> El {
    let t = &s.tone;
    let ev = |v: f32| format!("{}{v:.1} EV", if v > 0.0 { "+" } else { "" });
    let tone = col()
        .w_full()
        .gap(10.0)
        .child(slider(k, "exposure", "Brightness", "Brighten or darken everything (in camera stops)", t.exposure, -2.0..=2.0, ev(t.exposure), |s, v| s.tone.exposure = v))
        .child(slider(k, "black", "Black point", "Everything this dark or darker becomes black", t.black, 0.0..=0.5, format!("{:.0}", t.black * 255.0), |s, v| s.tone.black = v))
        .child(slider(k, "white", "White point", "Everything this light or lighter becomes white", t.white, 0.5..=1.0, format!("{:.0}", t.white * 255.0), |s, v| s.tone.white = v))
        .child(slider(k, "gamma", "Midtones", "Lighten (higher) or darken (lower) the middle tones", t.gamma, 0.3..=3.0, format!("{:.2}", t.gamma), |s, v| s.tone.gamma = v))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    Button::new("Reset all")
                        .variant(ButtonVariant::Ghost)
                        .help("Undo every colour and tone adjustment on this page")
                        .on_press(|s: &mut State| s.tone = tone_for(doc::shown(s).map(|p| p.req.source)))
                        .build(k),
                )
                .child(col().grow(1.0))
                .child(
                    Button::new("Copy to all")
                        .variant(ButtonVariant::Ghost)
                        .help("Give every page this page's colour and tone (pages scanned together usually need the same)")
                        .on_press(|s: &mut State| {
                            let t = s.tone;
                            for p in &mut s.pages {
                                p.tone = t;
                            }
                            s.status = "Colour and tone copied to every page.".into();
                        })
                        .build(k)
                        .opacity(if s.pages.len() > 1 { 1.0 } else { 0.4 }),
                ),
        );
    group(k, "Tone", tone)
}

const PANEL_INSET: f32 = 20.0;

/// The right panel: the workspace chosen in the top bar. Scan holds the next scan's settings
/// (what the scanner needs to know); the other three hold what is done to pages afterwards.
pub fn recipe_panel(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, short: bool) -> El {
    use crate::workspace as ws;
    let i = ws::index(s.panel_tab);
    let w = ws::get(i);
    let (title, key) = (w.name, w.scroll);
    let body = match i {
        ws::SCAN => scan_tab(s, k, layer, short),
        ws::IDENTIFY => crate::identify::panel(s, k),
        _ if doc::shown(s).is_none() => hint(k, "Scan a page or open a file to start editing."),
        ws::CROP => crop_tab(s, k, layer),
        ws::CLEAN => clean_tab(s, k, layer),
        _ => adjust_tab(s, k, width),
    };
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
fn page_dpi(s: &State) -> f32 {
    doc::shown(s).map(|p| p.dpi()).unwrap_or_else(|| crate::chosen_dpi(s).unwrap_or(300) as f32)
}

fn is_film(s: &State) -> bool {
    doc::shown(s).map_or_else(|| current_source(s) == Some(Source::Film), |p| p.film())
}

fn scan_tab(s: &State, k: &Kit, layer: &mut Vec<El>, short: bool) -> El {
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

fn crop_tab(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    if is_film(s) {
        return hint(k, "Film frames are found, cropped and turned on their own. Crop by hand with the crop tool beside the page.");
    }
    crop_group(s, k, layer, page_dpi(s))
}

fn clean_tab(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let film = is_film(s);
    let mut c = col().w_full().gap(18.0);
    if crate::brush::available(s) {
        c = c.child(group(k, "Manual cleanup", crate::brush::controls(s, k)));
    }
    if !film {
        c = c.child(clean_group(s, k, layer));
    }
    c.child(filter_group(s, k, film))
}

/// Descreen (paper only), grain reduction and sharpening: page recipe options like the fixes.
fn filter_group(s: &State, k: &Kit, film: bool) -> El {
    let p = s.recipe();
    let mut body = col().w_full().gap(10.0);
    if !film {
        body = body.child(settings::control(p, PAGE_LENS, options::DESCREEN, false, &k, &mut Vec::new())).child(hint(k, "Reduce moiré in photos from magazines and newspapers."));
    }
    for (id, what) in [(options::GRAIN, if film { "Smooths film grain, keeping edges." } else { "Smooths noise and grain, keeping edges." }), (options::SHARPEN, "Crisper text and detail; noise is left alone.")] {
        let name = if id == options::GRAIN { "Reduce grain and noise" } else { "Sharpen" };
        let head = rune::text(name).font(k.ty.text_small).color(k.c.text_base).a11y_hidden();
        body = body.child(col().w_full().gap(4.0).child(head).child(settings::control(p, PAGE_LENS, id, true, &k, &mut Vec::new())).child(hint(k, what)));
    }
    group(k, "Filters", body)
}

fn adjust_tab(s: &State, k: &Kit, width: f32) -> El {
    let t = &s.tone;
    let page = doc::shown(s);
    let has = s.image.is_some();
    let title = match (page, s.on_preview) {
        (None, _) => "No page".to_owned(),
        (Some(_), true) => "Preview".to_owned(),
        (Some(_), false) => format!("Page {} of {}", s.sel.map_or(0, |i| i + 1), s.pages.len()),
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
            .child(Switch::new(t.invert).label("Negative (invert)").on_toggle(|s: &mut State| s.tone.invert = !s.tone.invert).build(k))
            .child(sampler_button(s, k, Sampler::FilmBase, "Pick film base", "Click unexposed film so its orange mask is removed"))
            .child(slider(k, "dmax", "Density range", "How many stops the negative spans", t.dmax, 1.0..=8.0, format!("{:.1}", t.dmax), |s, v| s.tone.dmax = v));
        c = c.child(group(k, "Film", f));
    }
    c
}
