//! The Earlier scans dialog: the folders of originals on the left, the pages of one on the right.

use rune::{El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, Dialog, Kit, Loader, glyphs};

use crate::chrome::{Style, button, font, hline, look, px, vline};
use crate::earlier::{self, Entry, Folder};
use crate::page_state::ActiveModal;
use crate::{State, options};

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    if !matches!(s.modal, ActiveModal::Earlier) {
        return;
    }
    let l = look(k);
    let w = px(900.0).min(width - 32.0);
    let h = px(620.0).min(height - 32.0);
    let nav_w = px(if w < px(720.0) { 168.0 } else { 224.0 });
    let main_w = w - nav_w - 1.0;

    let heading = text("Earlier scans").font(font(17.0, 600.0)).color(k.c.text_base).px(px(22.0)).pt(px(18.0)).pb(px(10.0)).role("heading");
    let mut folders = col().w_full().gap(px(2.0)).px(px(12.0)).pb(px(12.0));
    for (i, f) in s.earlier.list.iter().flatten().enumerate() {
        folders = folders.child(folder(k, f, i, i == s.earlier.at));
    }
    let nav = col().w(nav_w).h_full().min_h(0.0).fill(k.c.bg_base).child(heading)
        .child(col().key("earlier-folders").w_full().grow(1.0).min_h(0.0).role("tablist").label("Earlier scans").scroll(ScrollSpec::default()).child(folders));

    let shown = s.earlier.list.as_ref().and_then(|l| l.get(s.earlier.at));
    let (body, folder_path) = match (&s.earlier.list, shown) {
        (_, Some(f)) => (pages(s, k, f, main_w), f.path.clone()),
        (None, _) => (note(k, "Looking for earlier scans", "", true), options::resolved_originals_folder(&s.panel)),
        (Some(_), None) => (
            note(k, "No earlier scans yet", "Every scan you make is kept and shows up here with your edits, as long as \u{201c}Keep originals\u{201d} is on in Settings.", false),
            options::resolved_originals_folder(&s.panel),
        ),
    };
    let chosen = earlier::chosen(s);
    let total = shown.map_or(0, |f| f.entries.len());
    let here = shown.map_or(0, |f| chosen.iter().filter(|&&i| earlier::open_page(s, &f.path, &f.entries[i]).is_some()).count());
    let go = go_label(chosen.len(), here, total);
    let exists = folder_path.exists();
    let mut footer = row().w_full().h(px(64.0)).pl(px(12.0)).pr(px(20.0)).gap(px(8.0)).center_y()
        .child(button(k, Button::new("Show in folder").help("Pictures you put in the Originals folder show up here too").disabled(!exists).on_press(move |_: &mut State, tx: &mut Tx| {
            let _ = tx.reveal_path(&folder_path);
        }), Style::Quiet, 40.0, 12.0).key("earlier-reveal"))
        .child(col().w(0.0).grow(1.0))
        .child(button(k, Button::new(if s.earlier.list.is_some() && total == 0 { "Close" } else { "Cancel" }).on_press(earlier::close), Style::Quiet, 40.0, 16.0).key("earlier-cancel"));
    if total > 0 {
        footer = footer.child(button(k, Button::new(go).disabled(chosen.is_empty()).on_press(earlier::go), Style::Primary, 40.0, 20.0).key("earlier-open"));
    }
    let main = col().w(0.0).grow(1.0).h_full().min_h(0.0).child(body).child(hline(k)).child(footer);
    Dialog::new("earlier-dialog", "Earlier scans")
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

/// The main button: pages that are open already are shown, not opened again.
pub(crate) fn go_label(chosen: usize, here: usize, total: usize) -> String {
    match chosen - here {
        0 if here == 1 => "Show page".into(),
        0 if here > 1 => "Show pages".into(),
        0 | 1 => "Open page".into(),
        n if n == total => format!("Open all {n} pages"),
        n => format!("Open {n} pages"),
    }
}

fn count(n: usize) -> String {
    if n == 1 { "1 page".into() } else { format!("{n} pages") }
}

fn folder(k: &Kit, f: &Folder, i: usize, on: bool) -> El {
    let l = look(k);
    let about = match &f.day {
        Some(day) => format!("{day} · {}", count(f.entries.len())),
        None => count(f.entries.len()),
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
    let about = if f.unreadable {
        "The edits of these scans can't be read. They will open as they were scanned."
    } else if f.entries.iter().all(|e| earlier::open_page(s, &f.path, e).is_some()) {
        if f.entries.len() == 1 { "This page is already open." } else { "These pages are already open." }
    } else if f.entries.len() == 1 {
        "It opens as you left it."
    } else {
        "They open as you left them. Pick pages to open only those."
    };
    let head = col().w_full().px(pad).pt(px(20.0)).pb(px(14.0)).gap(px(2.0))
        .child(text(f.title.clone()).font(font(20.0, 600.0)).color(k.c.text_base).truncate().w_full().role("heading"))
        .child(text(about).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full());

    let inner = width - pad * 2.0;
    let cols = (((inner + gap) / px(150.0)).floor() as usize).clamp(2, 6);
    let cell = (inner - gap * (cols - 1) as f32) / cols as f32;
    let mut grid = col().w_full().gap(gap).px(pad).pt(px(4.0)).pb(px(20.0));
    for (r, entries) in f.entries.chunks(cols).enumerate() {
        let mut line = row().w_full().gap(gap);
        for (c, e) in entries.iter().enumerate() {
            line = line.child(page(s, k, f, e, r * cols + c, cell));
        }
        grid = grid.child(line);
    }
    col().w_full().grow(1.0).min_h(0.0).child(head)
        .child(col().key(format!("earlier-pages-{}", s.earlier.at)).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(grid))
}

fn page(s: &State, k: &Kit, f: &Folder, e: &Entry, i: usize, w: f32) -> El {
    let l = look(k);
    let on = s.earlier.picked.contains(&i);
    let state = if e.removed() {
        Some("Removed")
    } else if earlier::open_page(s, &f.path, e).is_some() {
        Some("Already open")
    } else {
        None
    };
    let h = px(158.0);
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
        .child(col().w(w).h(h).center().child(picture.opacity(if e.removed() { 0.5 } else { 1.0 })).absolute(0.0, 0.0));
    if on {
        sheet = sheet.child(
            col().w(px(22.0)).h(px(22.0)).center().radius(px(11.0)).fill(k.c.border_focus)
                .child(rune::icon(&glyphs::CHECK, px(14.0)).color(rune::Color::WHITE))
                .absolute(w - px(29.0), px(7.0)),
        );
    }
    let name = format!("Page {}", i + 1);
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
