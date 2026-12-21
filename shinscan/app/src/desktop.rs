//! What ShinScan asks of the desktop around it: keeping the display on while the scanner or an
//! export runs, the taskbar button, giving memory back when Windows runs low, the right-click
//! menu of a page, and copying a page to the clipboard.

use std::cell::RefCell;

use rune::{PointerPress, PopupItem, PopupMenu, Taskbar, TaskbarProgress, Tx, WindowHandle};

use crate::page_state::{CanvasTool, Selection};
use crate::{Busy, State, doc, jobs};

thread_local! {
    /// The main window, from Rune's `on_ready` (UI thread only). Headless runs have none.
    static WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

pub(crate) fn window_ready(window: &WindowHandle) {
    WINDOW.with(|w| *w.borrow_mut() = Some(window.clone()));
}

/// Moving the scan head or writing files: work that must not be cut short and that people walk
/// away from.
fn working(busy: &Busy) -> bool {
    matches!(busy, Busy::Scanning { .. } | Busy::Saving)
}

/// The bar under the taskbar button. Waiting for paper needs the person, so it shows as paused.
fn progress(busy: &Busy) -> TaskbarProgress {
    match busy {
        _ if working(busy) => TaskbarProgress::Busy,
        Busy::WaitingForPaper => TaskbarProgress::Paused,
        _ => TaskbarProgress::None,
    }
}

/// Follows `State.busy` once per poll. Windows itself skips the flash while ShinScan is in front.
pub(crate) fn sync(s: &mut State, tx: &mut Tx) {
    let now = progress(&s.busy);
    if now == s.desktop_shown {
        return;
    }
    let was_working = s.desktop_shown == TaskbarProgress::Busy;
    let is_working = now == TaskbarProgress::Busy;
    if was_working != is_working {
        tx.set_keep_awake(is_working);
    }
    WINDOW.with(|w| {
        if let Some(w) = &*w.borrow() {
            w.set_taskbar(Taskbar::new().progress(now));
            w.flash(was_working);
        }
    });
    s.desktop_shown = now;
}

/// Windows is low on memory: give back the pages that can be read again from disk, down to half
/// the budget. The page on screen and scans with no saved copy stay.
pub(crate) fn memory_warning(s: &mut State, _: &mut Tx) -> bool {
    s.evict_to_budget(s.budgets.cpu.limit_bytes() / 2);
    false
}

// ---------------------------------------------------------------------------------------------
// Copy a page
// ---------------------------------------------------------------------------------------------

/// Copies the selected page as it would export (crop, tone, cleanup and redactions included).
/// The picture is made on a worker; [`deliver_copy`] puts it on the clipboard.
pub(crate) fn copy_page(s: &mut State) {
    let Selection::Page(id) = s.selection else {
        s.status = "Select a page first to copy it.".into();
        return;
    };
    crate::page_state::set_tool(s, CanvasTool::Move);
    let Some(i) = s.pages.iter().position(|p| p.id == id) else { return };
    let page = &s.pages[i];
    let source = if page.exportable(s) { doc::build_export_page(s, page) } else { None };
    let Some(source) = source else {
        s.status = format!("Page {} is still being prepared; copy it in a moment.", i + 1);
        return;
    };
    s.copy_seq += 1;
    s.status = format!("Copying page {}…", i + 1);
    jobs::copy_page(source, i + 1, s.copy_seq);
}

/// Hands a finished copy to the clipboard, which only a UI turn can do.
pub(crate) fn deliver_copy(s: &mut State, tx: &mut Tx) {
    let Some((number, image)) = s.copy_ready.take() else { return };
    let content = rune::ClipboardContent::default().with_image(image);
    tx.copy_rich_then(content, move |s: &mut State, result, _| {
        s.status = match result {
            Ok(()) => format!("Page {number} copied. Paste it into an email or document."),
            Err(e) => format!("Couldn't copy page {number}: {e}"),
        };
    });
}

// ---------------------------------------------------------------------------------------------
// A page's right-click menu
// ---------------------------------------------------------------------------------------------

/// Every entry runs the same function as its button or shortcut (docs/CONTROLS.md).
fn page_menu(index: usize, count: usize, exportable: bool) -> PopupMenu {
    let item = |id: &str, title: &str, keys: &str| {
        let item = PopupItem::new(id, title);
        match keys.parse::<rune::Shortcut>() {
            Ok(keys) => item.key_equivalent(keys),
            Err(_) => item,
        }
    };
    PopupMenu::new()
        .item(item("copy", "Copy image", "ctrl+c").enabled(exportable))
        .item(item("export", "Export this page…", "ctrl+shift+e").enabled(exportable))
        .separator()
        .item(item("left", "Turn left", "ctrl+shift+r"))
        .item(item("right", "Turn right", "ctrl+r"))
        .separator()
        .item(item("earlier", "Move earlier", "alt+up").enabled(index > 0))
        .item(item("later", "Move later", "alt+down").enabled(index + 1 < count))
        .item(item("duplicate", "Duplicate page", "ctrl+d"))
        .separator()
        .item(item("remove", "Remove page", "delete").destructive(true))
}

/// Selects page `id`, as a click does, and opens its menu at the pointer.
pub(crate) fn open_page_menu(s: &mut State, id: u64, at: PointerPress, tx: &mut Tx) {
    let Some(index) = s.pages.iter().position(|p| p.id == id) else { return };
    doc::select_id(s, id);
    let menu = page_menu(index, s.pages.len(), s.pages[index].exportable(s));
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| {
        if let Some(action) = picked {
            run_page_action(s, id, action, tx);
        }
    });
}

/// Acts on page `id` only: the list may have changed while the menu was open.
fn run_page_action(s: &mut State, id: u64, action: &str, tx: &mut Tx) {
    if !s.pages.iter().any(|p| p.id == id) {
        return;
    }
    if s.selection != Selection::Page(id) {
        doc::select_id(s, id);
    }
    match action {
        "copy" => copy_page(s),
        "export" => doc::export_selected(s, tx),
        "left" => doc::rotate(s, -1),
        "right" => doc::rotate(s, 1),
        "earlier" => doc::move_selected(s, -1),
        "later" => doc::move_selected(s, 1),
        "duplicate" => doc::duplicate_selected(s),
        "remove" => doc::delete_selected(s),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_scanning_and_exporting_keep_the_display_on() {
        for busy in [Busy::Scanning { preview: false, fraction: None }, Busy::Scanning { preview: true, fraction: Some(0.5) }, Busy::Saving] {
            assert_eq!(progress(&busy), TaskbarProgress::Busy);
        }
        // Waiting for paper can last all day, so it must not hold the display on.
        assert_eq!(progress(&Busy::WaitingForPaper), TaskbarProgress::Paused);
        for busy in [Busy::Idle, Busy::Discovering, Busy::Opening] {
            assert_eq!(progress(&busy), TaskbarProgress::None);
        }
    }

    #[test]
    fn page_menu_has_valid_shortcuts_and_disables_what_cannot_run() {
        let menu = page_menu(0, 1, false);
        for id in ["copy", "export", "earlier", "later"] {
            assert!(!menu.find(id).unwrap().is_enabled(), "{id}");
        }
        for id in ["left", "right", "duplicate", "remove"] {
            assert!(menu.find(id).unwrap().is_enabled(), "{id}");
        }
        let menu = page_menu(1, 3, true);
        for id in ["copy", "export", "left", "right", "earlier", "later", "duplicate", "remove"] {
            let item = menu.find(id).unwrap();
            assert!(item.is_enabled() && item.key_equivalent_shortcut().is_some(), "{id}");
        }
    }
}
