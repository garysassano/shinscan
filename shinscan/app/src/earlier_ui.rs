//! The Open dialog: files from anywhere, and the folders of originals on the left; on the right
//! the raw scans of one, and below them the pages made from them.

use std::borrow::Cow;

use rune::{El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, Dialog, Kit, Loader, TextInput, glyphs};

use crate::chrome::{Size, Style, button, font, hline, look, px, vline};
use crate::earlier::{self, Entry, Folder};
use crate::page_state::ActiveModal;
use crate::{State, options};

/// Threshold above which an Earlier folder section switches to `El::virtual_grid`.
const VIRTUAL_GRID_THRESHOLD: usize = 24;

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    if !matches!(s.modal, ActiveModal::Earlier) {
        return;
    }
    let l = look(k);
    let w = px(900.0).min(width - 32.0);
    let h = px(620.0).min(height - 32.0);
    let nav_w = px(if w < px(720.0) { 168.0 } else { 224.0 });
    let main_w = w - nav_w - 1.0;

    let heading = text("Open").font(font(17.0, 600.0)).color(k.c.text_base).px(px(22.0)).pt(px(18.0)).pb(px(12.0)).role("heading");
    let keep = s.panel.get::<bool>(options::KEEP).unwrap_or(false);
    let files = button(k, Button::new("Choose files").icon(&glyphs::FOLDER_OPEN).shortcut("Ctrl+O")
        .help(if keep { "Images and PDFs from anywhere. A copy stays here with your edits." } else { "Images and PDFs from anywhere" })
        .on_press(|s: &mut State, tx: &mut Tx| crate::doc::open_dialog(s, tx)), Style::Bordered, Size::Normal).w_full().key("open-choose-files");
    let visible_folders = earlier::filtered_folders(s);
    let has_any = s.earlier.list.as_ref().is_some_and(|l| !l.is_empty());
    let filtering = !s.earlier.query.text.trim().is_empty();
    let mut folders = col().w_full().gap(px(2.0)).px(px(12.0)).pb(px(12.0));
    if let Some(list) = &s.earlier.list {
        for &i in &visible_folders {
            folders = folders.child(folder(k, &list[i], i, i == s.earlier.at));
        }
        if filtering && visible_folders.is_empty() {
            folders = folders.child(
                text("No matching scans")
                    .font(font(13.0, 400.0))
                    .color(k.c.text_muted)
                    .px(px(10.0))
                    .py(px(8.0)),
            );
        }
    }
    let mut nav = col().w(nav_w).h_full().min_h(0.0).fill(k.c.bg_base).child(heading)
        .child(col().w_full().px(px(12.0)).child(files))
        .child(text("Earlier scans").font(font(12.0, 600.0)).color(k.c.text_muted).px(px(22.0)).pt(px(18.0)).pb(px(6.0)).role("heading"));
    if has_any {
        let mut search = TextInput::new(&s.earlier.query)
            .label("Search earlier scans")
            .placeholder("Search scans…")
            .width(None)
            .on_edit(|s: &mut State| &mut s.earlier.query);
        if filtering {
            search = search.clear_button().on_action(|s: &mut State, _: &mut Tx| {
                s.earlier.query = rune::TextEdit::default();
                earlier::sync_filtered_selection(s);
            });
        }
        nav = nav.child(col().w_full().px(px(12.0)).pb(px(8.0)).child(search.build(k).key("earlier-search")));
    }
    nav = nav.child(col().key("earlier-folders").w_full().grow(1.0).min_h(0.0).role("tablist").label("Earlier scans").scroll(ScrollSpec::default()).child(folders));

    let shown = s.earlier.list.as_ref().and_then(|l| {
        if filtering && visible_folders.is_empty() {
            None
        } else {
            l.get(s.earlier.at)
        }
    });
    let (body, folder_path) = match (&s.earlier.list, shown) {
        (_, Some(f)) => (pages(s, k, f, main_w), f.path.clone()),
        (None, _) => (note(k, "Looking for earlier scans", "", true), options::resolved_originals_folder(&s.panel)),
        (Some(_), None) if filtering => (
            note(k, "No matching scans", "Try a different date, filename, or document type.", false),
            options::resolved_originals_folder(&s.panel),
        ),
        (Some(_), None) => (
            note(k, "No earlier scans yet", "Every scan you make and every file you open is kept here as it was, as long as \u{201c}Keep originals\u{201d} is on in Settings.", false),
            options::resolved_originals_folder(&s.panel),
        ),
    };
    let chosen = earlier::chosen(s);
    let total = shown.map_or(0, |f| f.entries.len());
    let raws = shown.map_or(0, |f| f.entries.iter().filter(|e| e.raw).count());
    let here = shown.map_or(0, |f| chosen.iter().filter(|&&i| earlier::open_page(s, &f.path, &f.entries[i]).is_some()).count());
    let go = go_label(chosen.len(), here, raws, if s.earlier.picked.is_empty() && raws > 0 { "scan" } else { shown.map_or("scan", |f| earlier::noun(chosen.iter().map(|&i| &f.entries[i]))) });
    let exists = folder_path.exists();
    let mut footer = row().w_full().h(px(64.0)).pl(px(12.0)).pr(px(20.0)).gap(px(8.0)).center_y()
        .child(button(k, Button::new("Show in folder").help("Pictures you put in the Originals folder show up here too").disabled(!exists).on_press(move |_: &mut State, tx: &mut Tx| {
            let _ = tx.reveal_path(&folder_path);
        }), Style::Quiet, Size::Normal).key("earlier-reveal"))
        .child(col().w(0.0).grow(1.0))
        .child(button(k, Button::new(if s.earlier.list.is_some() && total == 0 { "Close" } else { "Cancel" }).on_press(earlier::close), Style::Quiet, Size::Normal).key("earlier-cancel"));
    if total > 0 {
        footer = footer.child(button(k, Button::new(go).disabled(chosen.is_empty()).on_press(earlier::go), Style::Primary, Size::Normal).key("earlier-open"));
    }
    let main = col().w(0.0).grow(1.0).h_full().min_h(0.0).child(body).child(hline(k)).child(footer);
    Dialog::new("earlier-dialog", "Open")
        .open(true)
        .header(false)
        .body_padded(false)
        .body_scrollable(false)
        .width(w)
        .height(h)
        .child(row().w_full().h(h).min_h(0.0).clip_corners([15.0; 4]).fill(l.popover).child(nav).child(vline(k)).child(main))
        .on_close(earlier::close)
        .build(k, layer);
}

/// The main button: what is open already is shown, not opened again.
pub(crate) fn go_label(chosen: usize, here: usize, raws: usize, noun: &str) -> String {
    match chosen - here {
        0 if here == 1 => format!("Show {noun}"),
        0 if here > 1 => format!("Show {noun}s"),
        0 | 1 => format!("Open {noun}"),
        n if n == raws && noun == "scan" => format!("Open all {n} scans"),
        n => format!("Open {n} {noun}s"),
    }
}

fn count(f: &Folder) -> String {
    let raws = f.entries.iter().filter(|e| e.raw).count();
    let (n, noun) = if raws > 0 { (raws, "scan") } else { (f.entries.len(), "page") };
    if n == 1 { format!("1 {noun}") } else { format!("{n} {noun}s") }
}

fn folder(k: &Kit, f: &Folder, i: usize, on: bool) -> El {
    let l = look(k);
    let about = match &f.day {
        Some(day) => format!("{day} · {}", count(f)),
        None => count(f),
    };
    let item = col()
        .key(format!("earlier-folder-{i}"))
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .gap(px(1.0))
        .radius(px(8.0))
        .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
        .hover_fill(if on { l.selected } else { l.raised })
        .focusable(true)
        .role("tab")
        .checked(on)
        .label(format!("{}, {about}", f.title))
        .on_press(move |s: &mut State| earlier::show_folder(s, i))
        .child(text(f.title.clone()).font(font(14.0, 500.0)).color(if on { k.c.text_base } else { l.soft }).truncate().w_full().a11y_hidden())
        .child(text(about).font(font(12.0, 400.0)).color(k.c.text_muted).truncate().w_full().a11y_hidden());
    k.focus_ring(k.apply_interaction_motion(item), 2.0, -2.0)
}

fn note(k: &Kit, title: &str, about: &str, busy: bool) -> El {
    let mut c = col().w(px(320.0)).gap(px(8.0)).center();
    if busy {
        c = c.child(Loader::new().size(px(20.0)).essential(true).build(k));
    }
    c = c.child(text(title.to_owned()).font(font(15.0, 500.0)).color(k.c.text_base).align(rune::Align::Center));
    if !about.is_empty() {
        c = c.child(text(about.to_owned()).font(font(13.0, 400.0)).color(k.c.text_muted).align(rune::Align::Center).wrap().w_full());
    }
    col().w_full().grow(1.0).min_h(0.0).center().child(c)
}

fn pages(s: &State, k: &Kit, f: &Folder, width: f32) -> El {
    let (pad, gap) = (px(24.0), px(12.0));
    let raws = f.entries.iter().filter(|e| e.raw).count();
    let one = raws == 1;
    let left = (0..raws).any(|i| earlier::left_as(f, i).is_some());
    let about = if f.unreadable {
        "The edits of these scans can't be read. They will open as they were scanned."
    } else if raws == 0 {
        "Made from scans in another folder. They open as you left them."
    } else if f.entries[..raws].iter().all(|e| earlier::open_page(s, &f.path, e).is_some()) {
        if one { "This scan is already open." } else { "These scans are already open." }
    } else if one {
        if left { "Opens as you left it. Pick the raw scan to start over." } else { "Opens like a new scan." }
    } else if left {
        "Scans you edited open as you left them. Pick a raw one to start over."
    } else {
        "They open like new scans. Pick some to open only those."
    };
    let head = col().w_full().px(pad).pt(px(20.0)).pb(px(14.0)).gap(px(2.0))
        .child(text(f.title.clone()).font(font(20.0, 600.0)).color(k.c.text_base).truncate().w_full().role("heading"))
        .child(text(about).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full());

    let inner = width - pad * 2.0;
    let folder_at = s.earlier.at;
    let grid = |entries: std::ops::Range<usize>, least: f32, tall: f32| {
        let cols = (((inner + gap) / px(least)).floor() as usize).clamp(2, 8);
        let cell = (inner - gap * (cols - 1) as f32) / cols as f32;
        let from = entries.start;
        let count = entries.len();
        if count > VIRTUAL_GRID_THRESHOLD {
            let cell_h = px(tall) + px(6.0 + 18.0);
            let kit = k.clone();
            return col()
                .w_full()
                .gap(gap)
                .virtual_grid(
                    count,
                    (cell, cell_h),
                    move |_: &State, idx| Cow::Owned(format!("earlier-cell-{}", from + idx)),
                    move |s: &State, idx| {
                        let i = from + idx;
                        let Some(folder) = s.earlier.list.as_ref().and_then(|l| l.get(folder_at)) else {
                            return el().w(cell).h(cell_h);
                        };
                        let Some(entry) = folder.entries.get(i) else {
                            return el().w(cell).h(cell_h);
                        };
                        let name = if i >= raws {
                            format!("Page {}", i - from + 1)
                        } else if one {
                            "Raw scan".into()
                        } else {
                            format!("Scan {}", i + 1)
                        };
                        page(s, &kit, folder, entry, i, name, (cell, px(tall)))
                    },
                )
                .virtual_grid_cols(cols);
        }
        let mut grid = col().w_full().gap(gap);
        for line in entries.collect::<Vec<_>>().chunks(cols) {
            grid = grid.child(row().w_full().gap(gap).children(line.iter().map(|&i| {
                let name = if i >= raws { format!("Page {}", i - from + 1) } else if one { "Raw scan".into() } else { format!("Scan {}", i + 1) };
                page(s, k, f, &f.entries[i], i, name, (cell, px(tall)))
            })));
        }
        grid
    };
    let mut body = col().w_full().px(pad).pt(px(4.0)).pb(px(20.0)).child(grid(0..raws, 150.0, 158.0));
    if raws < f.entries.len() {
        let words = if one { "Pages made from it" } else { "Pages made from them" };
        body = body
            .child(text(words).font(font(14.0, 600.0)).color(k.c.text_base).pt(px(if raws > 0 { 24.0 } else { 0.0 })).role("heading"))
            .child(text(if left { "Pick one to open only that." } else { "Pick one to open it with your edits instead." }).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full().pt(px(2.0)).pb(px(10.0)))
            .child(grid(raws..f.entries.len(), 118.0, 112.0));
    }
    col().w_full().grow(1.0).min_h(0.0).child(head)
        .child(col().key(format!("earlier-pages-{}", s.earlier.at)).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn page(s: &State, k: &Kit, f: &Folder, e: &Entry, i: usize, name: String, (w, h): (f32, f32)) -> El {
    let l = look(k);
    let on = s.earlier.picked.contains(&i);
    let state = if e.removed {
        Some("Removed")
    } else if earlier::open_page(s, &f.path, e).is_some() {
        Some("Already open")
    } else {
        None
    };
    let picture = match s.earlier.pictures.get(&i) {
        Some(Some(p)) => {
            let (pw, ph) = p.size();
            let f = ((w - px(20.0)) / pw as f32).min((h - px(20.0)) / ph as f32);
            el().pixels(p).w(pw as f32 * f).h(ph as f32 * f)
        }
        Some(None) => text("No picture").font(font(12.0, 400.0)).color(k.c.text_muted),
        None => Loader::new().size(px(16.0)).build(k),
    };
    let mut sheet = el().w(w).h(h).radius(px(10.0)).fill(crate::ui::canvas_grey(k.dark))
        .border(if on { 2.0 } else { 1.0 }, if on { k.c.border_focus } else { l.edge })
        .child(col().w(w).h(h).center().child(picture.opacity(if e.removed { 0.5 } else { 1.0 })).absolute(0.0, 0.0));
    if on {
        sheet = sheet.child(
            col().w(px(22.0)).h(px(22.0)).center().radius(px(11.0)).fill(k.c.border_focus)
                .child(rune::icon(&glyphs::CHECK, px(14.0)).color(rune::Color::WHITE))
                .absolute(w - px(29.0), px(7.0)),
        );
    }
    let mut words = row().w_full().gap(px(6.0)).center_y().child(text(name.clone()).font(font(13.0, 500.0)).color(k.c.text_base));
    if let Some(state) = state {
        words = words.child(text(state).font(font(12.0, 400.0)).color(k.c.text_muted).truncate());
    }
    let item = col().key(format!("earlier-page-{i}")).w(w).gap(px(6.0)).radius(px(10.0))
        .focusable(true)
        .role("checkbox")
        .checked(on)
        .label(state.map_or(name.clone(), |s| format!("{name}, {s}")))
        .on_press(move |s: &mut State| {
            if !s.earlier.picked.remove(&i) {
                s.earlier.picked.insert(i);
            }
        })
        .child(sheet)
        .child(words.a11y_hidden());
    k.focus_ring(k.apply_interaction_motion(item), 2.0, 2.0)
}

