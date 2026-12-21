//! Hidden PDF data on export (DESIGN §11). Opened PDF pages come in as pictures, so an export
//! carries none of what the original held besides its look. Before exporting pages that came
//! from such a PDF, a dialog says what is left out, per file, and offers to keep the harmless
//! document info (title, author, subject, keywords) on purpose; all of it starts unticked.

use std::path::PathBuf;
use std::sync::Arc;

use rune::{Tx, col, row};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Kit};

use crate::page_state::{ActiveModal, open_modal};
use crate::pdf::{Hidden, KEEPABLE};
use crate::State;

/// The export dialog's state: each keepable field found, its value, and whether to keep it.
pub(crate) struct Check {
    pub keep: Vec<(&'static str, String, bool)>,
}

/// Opened PDFs (by the pages that came from them, in page order) that held something hidden.
fn sources(s: &State) -> Vec<(String, Arc<Hidden>)> {
    let mut out: Vec<(PathBuf, Arc<Hidden>)> = Vec::new();
    for p in crate::doc::export_targets(s).into_iter().flat_map(|p| std::iter::once(p).chain(&p.sides)) {
        let Some(path) = &p.original_file else { continue };
        if let Some(h) = s.pdf_hidden.get(path) {
            if !out.iter().any(|(q, _)| q == path) {
                out.push((path.clone(), h.clone()));
            }
        }
    }
    out.into_iter().map(|(p, h)| (p.file_name().unwrap_or_default().to_string_lossy().into_owned(), h)).collect()
}

/// Opens the dialog when the pages hold hidden data from a PDF; `false`: nothing to say.
pub(crate) fn start(s: &mut State) -> bool {
    let found = sources(s);
    if found.is_empty() {
        return false;
    }
    // Each field once, from the first file that has it.
    let mut keep: Vec<(&'static str, String, bool)> = Vec::new();
    for field in KEEPABLE {
        if let Some(v) = found.iter().find_map(|(_, h)| h.info.iter().find(|(k, _)| *k == field).map(|(_, v)| v.clone())) {
            keep.push((field, v, false));
        }
    }
    open_modal(s, ActiveModal::ExportHidden(Check { keep }));
    true
}

/// The fields ticked, for the PDF writer.
pub(crate) fn chosen(c: &Check) -> Vec<(String, String)> {
    c.keep.iter().filter(|(_, _, on)| *on).map(|(k, v, _)| (k.to_string(), v.clone())).collect()
}

fn go(s: &mut State, tx: &mut Tx) {
    if let ActiveModal::ExportHidden(c) = std::mem::take(&mut s.modal) {
        s.export_keep = chosen(&c);
        crate::doc::ask_where(s, tx);
    }
}

fn short(v: &str) -> String {
    if v.chars().count() > 48 { format!("{}…", v.chars().take(47).collect::<String>()) } else { v.to_string() }
}

fn cancel(s: &mut State) {
    s.modal = ActiveModal::None;
    s.export_page_id = None;
    s.export_keep.clear();
}

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<rune::El>) {
    let ActiveModal::ExportHidden(c) = &s.modal else { return };
    let mut body = col().w_full().gap(10.0).child(crate::ui::hint(k, "Pages from PDFs are exported as pictures of the pages. What the files held besides their look is left out:"));
    for (file, h) in sources(s) {
        let line = format!("{file}: {}.", h.found().join(", "));
        body = body.child(rune::text(line).font(k.ty.text_small).color(k.c.text_base).wrap());
    }
    if !c.keep.is_empty() {
        body = body.child(crate::ui::label(k, "Keep in the exported PDF"));
        for (i, (field, value, on)) in c.keep.iter().enumerate() {
            body = body.child(
                Checkbox::new(*on)
                    .label(format!("{field}: {}", short(value)))
                    .on_toggle(move |s: &mut State| {
                        if let ActiveModal::ExportHidden(c) = &mut s.modal {
                            c.keep[i].2 = !c.keep[i].2;
                        }
                    })
                    .build(k),
            );
        }
    }
    let footer = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(Button::new("Cancel").variant(ButtonVariant::Ghost).shortcut("Esc").on_press(|s: &mut State| cancel(s)).build(k))
        .child(Button::new("Choose where…").variant(ButtonVariant::Submit).shortcut("Enter").on_press(|s: &mut State, tx: &mut Tx| go(s, tx)).build(k));
    Dialog::new("export-hidden", "Hidden data left out")
        .open(true)
        .fit()
        .width(440.0)
        .body_padded(true)
        .child(body)
        .footer(footer)
        .on_close(|s: &mut State| cancel(s))
        .build(k, layer);
}
