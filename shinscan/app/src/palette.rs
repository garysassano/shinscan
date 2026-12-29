//! Quick Command Palette (`Ctrl+K`): instant Unicode-folded fuzzy search across
//! commands (with live shortcut keycaps), document types, output sizes, and binder pages.

use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, row, text};
use rune_kit::{
    Dialog, Keybind, Kit, TextInput,
    search::{Fold, FoldScratch, FoldSearcher},
};

use crate::chrome::{font, hline, look, px};
use crate::identify::Kind;
use crate::keymap::{self, CommandId};
use crate::page_state::{ActiveModal, PageEdit, edit_page, open_modal};
use crate::{State, doc, options};

/// Transient UI state for the open Command Palette modal.
#[derive(Default)]
pub(crate) struct Palette {
    pub(crate) query: rune::TextEdit,
    pub(crate) selected: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Command(CommandId),
    ToggleBefore,
    ToggleSplit,
    OpenSettings,
    InterleaveDuplex,
    CopyDiagnostics,
    CheckForUpdates,
    SetKind(Kind),
    SetPaper(Option<(f32, f32)>),
    SelectPage(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct PaletteEntry {
    pub(crate) key: String,
    pub(crate) category: &'static str,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) keycaps: Vec<String>,
    pub(crate) action: Action,
}

/// Opens the Command Palette and autofocuses its search box.
pub(crate) fn open(s: &mut State, tx: &mut Tx) {
    open_modal(s, ActiveModal::Palette(Palette::default()));
    tx.focus_when_shown_in("palette-search", "input", false);
}

pub(crate) fn close(s: &mut State) {
    if matches!(s.modal, ActiveModal::Palette(_)) {
        s.modal = ActiveModal::None;
    }
}

/// Collects and fuzzy-filters every actionable item for `query`.
pub(crate) fn entries(s: &State, query: &str) -> Vec<PaletteEntry> {
    let mut all = Vec::new();

    for cmd in CommandId::ALL {
        if cmd == CommandId::CommandPalette || !keymap::is_enabled(s, cmd) {
            continue;
        }
        all.push(PaletteEntry {
            key: format!("pal-cmd-{}", cmd.id()),
            category: cmd.group(),
            title: cmd.label().to_owned(),
            subtitle: cmd.group().to_owned(),
            keycaps: s.shortcuts.keycaps(cmd),
            action: Action::Command(cmd),
        });
    }

    if s.image.is_some() && crate::before::available(s) {
        all.push(PaletteEntry {
            key: "pal-before".into(),
            category: "View",
            title: "Toggle before / after".into(),
            subtitle: "Compare cleaned page with original scan".into(),
            keycaps: vec!["\\".into()],
            action: Action::ToggleBefore,
        });
        all.push(PaletteEntry {
            key: "pal-split".into(),
            category: "View",
            title: "Toggle split comparison".into(),
            subtitle: "Drag divider between before and after".into(),
            keycaps: Vec::new(),
            action: Action::ToggleSplit,
        });
    }

    all.push(PaletteEntry {
        key: "pal-settings".into(),
        category: "Application",
        title: "Open Settings".into(),
        subtitle: "Appearance, saving, originals, shortcuts".into(),
        keycaps: Vec::new(),
        action: Action::OpenSettings,
    });

    if s.pages.len() >= 2 {
        all.push(PaletteEntry {
            key: "pal-interleave-duplex".into(),
            category: "Pages",
            title: "Interleave pages (duplex, backs reversed)".into(),
            subtitle: "Combine fronts and flipped backs from a simplex feeder (undoable)".into(),
            keycaps: Vec::new(),
            action: Action::InterleaveDuplex,
        });
    }

    all.push(PaletteEntry {
        key: "pal-copy-diagnostics".into(),
        category: "Scanner",
        title: "Copy scanner diagnostics".into(),
        subtitle: "Copy sanitized device capabilities and route info to clipboard".into(),
        keycaps: Vec::new(),
        action: Action::CopyDiagnostics,
    });

    if s.updater.can_check() {
        all.push(PaletteEntry {
            key: "pal-check-updates".into(),
            category: "Application",
            title: "Check for updates".into(),
            subtitle: "Check GitHub Releases for a newer version of ShinScan".into(),
            keycaps: Vec::new(),
            action: Action::CheckForUpdates,
        });
    }

    if let Some(page) = doc::shown(s) {
        if !page.film() {
            for &kind in Kind::ALL {
                all.push(PaletteEntry {
                    key: format!("pal-kind-{}", kind.key()),
                    category: "Document type",
                    title: format!("Set type: {}", kind.title()),
                    subtitle: kind.about().to_owned(),
                    keycaps: Vec::new(),
                    action: Action::SetKind(kind),
                });
            }
            for &(name, w, h) in options::PAPER_SIZES.iter().take(8) {
                let paper = (w > 0.0 && h > 0.0).then_some((w, h));
                let sub = match paper {
                    Some((pw, ph)) => format!("{pw:.0} × {ph:.0} mm"),
                    None => "Keep cropped item dimensions".into(),
                };
                all.push(PaletteEntry {
                    key: format!("pal-size-{}", name.to_ascii_lowercase().replace(' ', "-")),
                    category: "Output size",
                    title: format!("Output size: {name}"),
                    subtitle: sub,
                    keycaps: Vec::new(),
                    action: Action::SetPaper(paper),
                });
            }
        }
    }

    if s.pages.len() > 1 {
        for (i, p) in s.pages.iter().enumerate() {
            let kind = if p.kind == Kind::Raw { String::new() } else { format!(" · {}", p.kind.title()) };
            all.push(PaletteEntry {
                key: format!("pal-page-{}", p.id),
                category: "Pages",
                title: format!("Go to Page {}", i + 1),
                subtitle: format!("Page {} of {}{kind}", i + 1, s.pages.len()),
                keycaps: Vec::new(),
                action: Action::SelectPage(i),
            });
        }
    }

    let q = query.trim();
    if q.is_empty() {
        return all;
    }
    let searcher = FoldSearcher::new(Fold::default(), q);
    let mut scratch = FoldScratch::default();
    let mut ranked: Vec<(i32, usize, PaletteEntry)> = all
        .into_iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let title_hit = searcher.contains(&item.title, &mut scratch);
            let sub_hit = searcher.contains(&item.subtitle, &mut scratch);
            let cat_hit = searcher.contains(item.category, &mut scratch);
            if !(title_hit || sub_hit || cat_hit) {
                return None;
            }
            let score = if title_hit {
                if item.title.to_ascii_lowercase().starts_with(&q.to_ascii_lowercase()) { 300 } else { 200 }
            } else if cat_hit {
                100
            } else {
                50
            };
            Some((score, idx, item))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().map(|(_, _, item)| item).collect()
}

pub(crate) fn run_action(s: &mut State, action: Action, tx: &mut Tx) {
    close(s);
    match action {
        Action::Command(cmd) => {
            let _ = keymap::execute(s, cmd, tx);
        }
        Action::ToggleBefore => crate::before::flip(s),
        Action::ToggleSplit => crate::before::toggle_split(s),
        Action::OpenSettings => crate::settings_ui::open(s),
        Action::InterleaveDuplex => {
            doc::interleave_binder_halves(s, true);
        }
        Action::CopyDiagnostics => {
            crate::copy_scanner_diagnostics(s, tx);
        }
        Action::CheckForUpdates => {
            crate::check_for_updates(s);
        }
        Action::SetKind(kind) => {
            edit_page(s, PageEdit::ApplyKind(kind));
        }
        Action::SetPaper(paper) => {
            edit_page(s, PageEdit::SetPaper(paper));
        }
        Action::SelectPage(i) => doc::select(s, i),
    }
}

/// Handles Up/Down/Enter/Escape while the Command Palette is open.
pub(crate) fn handle_key(s: &mut State, e: &KeyEvent, tx: &mut Tx) -> bool {
    let ActiveModal::Palette(pal) = &s.modal else { return false };
    let list = entries(s, &pal.query.text);
    let len = list.len();
    match e.key {
        Key::Escape => {
            close(s);
            true
        }
        Key::Down => {
            if let ActiveModal::Palette(pal) = &mut s.modal {
                if len > 0 {
                    pal.selected = (pal.selected + 1) % len;
                }
            }
            true
        }
        Key::Up => {
            if let ActiveModal::Palette(pal) = &mut s.modal {
                if len > 0 {
                    pal.selected = if pal.selected == 0 { len - 1 } else { pal.selected - 1 };
                }
            }
            true
        }
        Key::Enter if !(e.mods.ctrl || e.mods.alt) => {
            let idx = pal.selected.min(len.saturating_sub(1));
            if let Some(entry) = list.into_iter().nth(idx) {
                run_action(s, entry.action, tx);
            } else {
                close(s);
            }
            true
        }
        _ => false,
    }
}

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    let ActiveModal::Palette(pal) = &s.modal else { return };
    let l = look(k);
    let w = px(560.0).min(width - 32.0);
    let h = px(440.0).min(height - 32.0);
    let list = entries(s, &pal.query.text);
    let active = pal.selected.min(list.len().saturating_sub(1));

    let search = TextInput::new(&pal.query)
        .label("Type a command, document type, size, or page")
        .placeholder("Type a command, document type, size, or page…")
        .width(None)
        .on_edit_opt(|s: &mut State| match &mut s.modal {
            ActiveModal::Palette(p) => {
                p.selected = 0;
                Some(&mut p.query)
            }
            _ => None,
        })
        .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| handle_key(s, ev, tx))
        .build(k)
        .key("palette-search");

    let mut rows = col().w_full().gap(px(2.0)).padding(px(8.0));
    if list.is_empty() {
        rows = rows.child(
            col()
                .w_full()
                .py(px(28.0))
                .center()
                .child(text("No matching commands").font(font(14.0, 400.0)).color(k.c.text_muted)),
        );
    } else {
        for (i, item) in list.into_iter().take(48).enumerate() {
            let is_sel = i == active;
            let action = item.action.clone();
            let mut r = row()
                .key(item.key)
                .w_full()
                .min_h(px(40.0))
                .px(px(12.0))
                .py(px(6.0))
                .gap(px(12.0))
                .center_y()
                .radius(px(8.0))
                .fill(if is_sel { l.selected } else { rune::Color::TRANSPARENT })
                .hover_fill(if is_sel { l.selected } else { l.raised })
                .focusable(true)
                .role("option")
                .checked(is_sel)
                .label(format!("{}. {}", item.title, item.subtitle))
                .on_press(move |s: &mut State, tx: &mut Tx| run_action(s, action.clone(), tx))
                .child(
                    col()
                        .w(0.0)
                        .grow(1.0)
                        .gap(px(1.0))
                        .a11y_hidden()
                        .child(text(item.title).font(font(14.0, 500.0)).color(k.c.text_base).truncate())
                        .child(text(item.subtitle).font(font(12.0, 400.0)).color(k.c.text_muted).truncate()),
                );
            if !item.keycaps.is_empty() {
                r = r.child(Keybind::new(&item.keycaps).build(k).a11y_hidden());
            }
            rows = rows.child(k.focus_ring(k.apply_interaction_motion(r), 2.0, -2.0));
        }
    }

    let list_scroll = col()
        .key("palette-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(rows);

    let content = col()
        .w_full()
        .h(h)
        .min_h(0.0)
        .clip_corners([15.0; 4])
        .fill(l.popover)
        .child(col().w_full().padding(px(12.0)).child(search))
        .child(hline(k))
        .child(list_scroll);

    Dialog::new("command-palette", "Command palette")
        .open(true)
        .header(false)
        .body_padded(false)
        .body_scrollable(false)
        .width(w)
        .height(h)
        .child(content)
        .on_close(close)
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_filters_commands_and_types_with_folding() {
        let mut s = crate::initial_state();
        let req = shinscan_devices::ScanRequest {
            source: shinscan_devices::Source::Flatbed,
            resolution: 300,
            color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let page = doc::new_page(
            &mut s,
            shinscan_image::Image16 { width: 16, height: 16, data: vec![65535; 16 * 16 * 4], srgb: true },
            req,
            String::new(),
        );
        s.pages.push(page);
        s.busy = crate::Busy::Idle;
        doc::select(&mut s, 0);

        let all = entries(&s, "");
        assert!(all.iter().any(|e| matches!(e.action, Action::Command(CommandId::Export))));
        assert!(all.iter().any(|e| matches!(e.action, Action::SetKind(Kind::Receipt))));
        assert!(all.iter().any(|e| matches!(e.action, Action::SetPaper(Some(_)))));

        let receipt = entries(&s, "receipt");
        assert!(!receipt.is_empty());
        assert!(receipt.iter().any(|e| matches!(e.action, Action::SetKind(Kind::Receipt))));

        let print = entries(&s, "PRİNT");
        assert!(print.iter().any(|e| matches!(e.action, Action::Command(CommandId::Print))));
    }
}
