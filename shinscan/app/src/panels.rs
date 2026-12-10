//! The side panels (DESIGN §7b): the document's pages on the left, the shown page's recipe on
//! the right.

use rune::{El, Key, KeyEvent, LiveRegion, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Callout, IconButton, Kit, SegmentedControl, Select, Slider, Switch, glyphs};
use shinscan_devices::Source;
use shinscan_image::Levels;
use shinscan_settings as settings;

use crate::ui::{hint, label, step_page, sz};
use crate::{LENS, Sampler, State, current_source, doc, gpu, icons, options, tone_for};
use shinscan_gpu as gw;

// ---------------------------------------------------------------------------------------------
// Pages (left)
// ---------------------------------------------------------------------------------------------

fn tile(k: &Kit, w: f32, thumb: Option<&rune::Pixels>, aspect: f32, selected: bool, caption: String, name: String) -> El {
    // A tall page never grows taller than the pane is wide plus half.
    let w = w.min(w * 1.5 * aspect.max(0.1)).max(40.0);
    let img = match thumb {
        Some(px) => el().pixels(px).w(w).aspect_ratio(aspect),
        None => col().w(w).aspect_ratio(aspect).fill(k.c.bg_deep).center().child(text("…").font(k.ty.text_small).color(k.c.text_muted)),
    };
    let border = if selected { k.c.border_focus } else { k.c.border_muted };
    col()
        .gap(4.0)
        .items_center()
        .padding(6.0)
        .radius(6.0)
        .fill(if selected { k.c.surface_raised } else { k.c.bg_base })
        .child(img.border(if selected { 2.0 } else { 1.0 }, border))
        .child(text(caption).font(k.ty.text_small).color(if selected { k.c.text_base } else { k.c.text_muted }))
        .label(name)
        .role("button")
}

/// Width over height of a page as it will show (turned pages swap until rendered).
fn aspect(p: &doc::Page) -> f32 {
    match &p.rendered {
        Some(r) => r.width as f32 / r.height as f32,
        None => {
            let (w, h) = p.original.size();
            if p.turns % 2 == 1 { h as f32 / w as f32 } else { w as f32 / h as f32 }
        }
    }
}

pub fn pages_panel(s: &State, k: &Kit) -> El {
    // Thumbnails fill the pane, less the list's and the tile's padding.
    let tw = s.pages_w - 40.0;
    let mut list = col().w_full().gap(6.0).items_center();
    if let Some(p) = &s.preview {
        list = list.child(
            tile(k, tw, p.thumb.as_ref().map(|t| &t.1), aspect(p), s.on_preview, "Preview".into(), "Preview, not part of the document".into()).on_press(|s: &mut State| doc::show_preview(s)),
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
            Some(_) => format!("{} · turned", i + 1),
            None => format!("{}", i + 1),
        };
        let mut t = tile(k, tw, p.thumb.as_ref().map(|t| &t.1), aspect(p), selected, caption, format!("Page {}", i + 1)).on_press(move |s: &mut State| doc::select(s, i));
        if let Some(how) = turned {
            t = t.help(format!("Turned upright automatically (it was {how}). The turn buttons below turn it further; Turn pages upright in the page settings switches this off."));
        }
        list = list.child(t);
    }
    if s.pages.is_empty() {
        list = list.child(col().w_full().padding(8.0).child(hint(k, "Scanned pages collect here. Export saves them together, as one PDF.")));
    }
    let has = doc::shown(s).is_some();
    let doc_page = has && !s.on_preview;
    let act = |icon: &'static rune::Icon, name: &str, keys: &str, on: bool, f: fn(&mut State)| {
        IconButton::new(icon).label(name.to_owned()).shortcut(keys.to_owned()).on_press(move |s: &mut State| f(s)).build(k).opacity(if on { 1.0 } else { 0.4 })
    };
    let actions = row()
        .w_full()
        .gap(2.0)
        .center()
        .child(act(&icons::ROTATE_LEFT, "Turn left", "Ctrl+Shift+R", has, |s| doc::rotate(s, -1)))
        .child(act(&icons::ROTATE_RIGHT, "Turn right", "Ctrl+R", has, |s| doc::rotate(s, 1)))
        .child(act(&icons::ARROW_UP, "Move up", "Alt+Up", doc_page, |s| doc::move_selected(s, -1)))
        .child(act(&icons::ARROW_DOWN, "Move down", "Alt+Down", doc_page, |s| doc::move_selected(s, 1)))
        .child(act(&icons::TRASH, "Remove page", "Delete", has, doc::delete_selected));
    let n = s.pages.len();
    col()
        .key("pages-panel")
        .w(s.pages_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .role("region")
        .label("Pages")
        .focusable(true)
        .on_key(|s: &mut State, e: &KeyEvent, _: &mut Tx| {
            match e.key {
                Key::Delete | Key::Backspace => doc::delete_selected(s),
                Key::Up if e.mods.alt => doc::move_selected(s, -1),
                Key::Down if e.mods.alt => doc::move_selected(s, 1),
                Key::Up => step_page(s, -1),
                Key::Down => step_page(s, 1),
                _ => return false,
            }
            true
        })
        .child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .child(label(k, "Pages"))
                .child(col().grow(1.0))
                .child(text(if n == 0 { String::new() } else { n.to_string() }).font(k.ty.text_small).color(k.c.text_muted)),
        )
        .child(col().key("pages-scroll").w_full().grow(1.0).min_h(0.0).px(8.0).scroll(ScrollSpec::default()).child(list))
        .child(col().w_full().py(6.0).child(actions))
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
    col().w_full().gap(8.0).child(label(k, title)).child(body)
}

/// The common sizes one click away (as scanned, A4, Letter), the rest under "Other": its list
/// opens below, and the size picked there becomes the fourth button.
fn paper_picker(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    const COMMON: usize = 3;
    let cur = s.panel.get::<usize>(options::PAPER).unwrap_or(0);
    let other = if cur >= COMMON { Some(cur) } else { s.paper_other };
    let fourth = other.map_or("Other", |i| options::PAPERS[i]);
    // "As scanned" as an icon (its name is the hover text), so the sizes keep their room.
    let seg = SegmentedControl::new(&["As scanned: no page size", "A4", "Letter", fourth], Some(cur.min(COMMON)))
        .icons(&[Some(&icons::SCAN), None, None, None])
        .icon_only(true)
        .label("Page size")
        .on_pick(move |s: &mut State, x: usize, _: &mut Tx| {
            if x < COMMON {
                s.panel.set(options::PAPER, settings::Value::Choice(x));
                s.paper_menu_open = false;
            } else if let Some(i) = s.paper_other.filter(|_| s.panel.get::<usize>(options::PAPER).unwrap_or(0) < COMMON) {
                s.panel.set(options::PAPER, settings::Value::Choice(i));
            } else {
                s.paper_menu_open = true;
            }
        })
        .build(k);
    let mut c = col().w_full().gap(6.0).child(seg);
    if cur >= COMMON || s.paper_menu_open {
        let group = |i: usize| match options::PAPERS[i] {
            n if n.starts_with("Photo") => "Photos",
            n if n.contains("card") || n.contains("Envelope") || n.contains("Postcard") => "Cards and envelopes",
            _ => "Paper",
        };
        let items: Vec<(&str, &str)> = (COMMON..options::PAPERS.len()).map(|i| (group(i), options::PAPERS[i])).collect();
        let pick = Select::grouped("paper-other", &items)
            .current((cur >= COMMON).then(|| options::PAPERS[cur]))
            .current_label((cur < COMMON).then_some("Choose a size…"))
            .open(s.paper_menu_open)
            .on_toggle(|s: &mut State| s.paper_menu_open = !s.paper_menu_open)
            .on_close(|s: &mut State| s.paper_menu_open = false)
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                s.paper_menu_open = false;
                if let Some(i) = options::PAPERS.iter().position(|n| *n == picked) {
                    s.paper_other = Some(i);
                    s.panel.set(options::PAPER, settings::Value::Choice(i));
                }
            })
            .build(k, layer);
        c = c.child(pick);
    }
    c
}

fn page_group(s: &State, k: &Kit, layer: &mut Vec<El>, dpi: f32) -> El {
    let p = &s.panel;
    let ctl = |id: &str, seg: bool, layer: &mut Vec<El>| settings::control(p, LENS, id, seg, k, layer);
    let sheet = |name: &str, mm: (f32, f32)| {
        let px = |v: f32| (v / 25.4 * dpi).round() as u32;
        format!("{name}: {} × {} mm = {} × {} px at {dpi:.0} dpi. Small items keep their real size, centred; full pages are framed, never scaled.", mm.0, mm.1, px(mm.0), px(mm.1))
    };
    let size = options::PAPER_SIZES.get(p.get::<usize>(options::PAPER).unwrap_or(0)).filter(|s| s.1 > 0.0);
    let mut body = col().w_full().gap(10.0).child(paper_picker(s, k, layer)).child(hint(
        k,
        match size {
            Some(&(name, w, h)) => sheet(name, (w, h)),
            None => "The scan as it came (cropped to the item when Crop is on). A page size makes a standard page: receipts and small items are placed at their real size in the middle; a feeder scans only that length.".into(),
        },
    ));
    for id in [options::UPRIGHT, options::CROP, options::CLEAN, options::SPECKS, options::STAINS, options::CENTER, options::STRAIGHTEN] {
        if id == options::CENTER && p.get::<usize>(options::PAPER).unwrap_or(0) != 0 {
            continue; // placing on a page already centres
        }
        body = body.child(ctl(id, false, layer));
    }
    if p.get::<bool>(options::STRAIGHTEN).unwrap_or(false) {
        body = body.child(hint(k, "Straightening resamples the page and softens text slightly; leave it off when the page lies square."));
    }
    group(k, "Page", body)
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
    group(k, "Colour", colour)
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

pub fn recipe_panel(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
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
        .label(if has { "Histogram of the adjusted page" } else { "Histogram (no page yet)" });
    let mut c = col().w_full().gap(18.0).child(text(title).font(k.ty.body_medium).color(k.c.text_base).role("heading")).child(hist);
    let film = page.map_or(current_source(s) == Some(Source::Film), |p| p.film());
    if !film {
        c = c.child(page_group(s, k, layer, page.map_or(300.0, |p| p.dpi())));
    }
    c = c.child(colour_group(s, k)).child(tone_group(s, k));
    if film || t.invert {
        let f = col()
            .w_full()
            .gap(8.0)
            .child(Switch::new(t.invert).label("Negative (invert)").on_toggle(|s: &mut State| s.tone.invert = !s.tone.invert).build(k))
            .child(sampler_button(s, k, Sampler::FilmBase, "Pick film base", "Click unexposed film so its orange mask is removed"))
            .child(slider(k, "dmax", "Density range", "How many stops the negative spans", t.dmax, 1.0..=8.0, format!("{:.1}", t.dmax), |s, v| s.tone.dmax = v));
        c = c.child(group(k, "Film", f));
    }
    col()
        .key("recipe-panel")
        .w(s.recipe_w)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .role("region")
        .label("This page")
        .child(col().key("recipe-scroll").w_full().grow(1.0).min_h(0.0).padding(12.0).scroll(ScrollSpec::default()).child(c))
}
