//! What ShinScan asks of the desktop around it: keeping the display on while the scanner or an
//! export runs, the taskbar button and Jump List, giving memory back when resting or when the
//! system runs low, the right-click menu of a page, and copying a page to the clipboard.

use std::cell::RefCell;

use rune::{Attention, JumpItem, JumpList, PointerPress, PopupItem, PopupMenu, Taskbar, TaskbarProgress, Tx, WindowHandle};

use crate::page_state::{CanvasTool, Selection};
use crate::{Busy, State, doc, jobs};

thread_local! {
    /// The main window, from Rune's `on_ready` (UI thread only). Headless runs have none.
    static WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

pub(crate) fn window_ready(window: &WindowHandle) {
    WINDOW.with(|w| *w.borrow_mut() = Some(window.clone()));
    if !crate::window_frame::headless() && std::env::var_os("SHINSCAN_DEMO").is_none() {
        install_jump_list();
        let _ = rune_notify::register(&rune_notify::Identity::new(crate::APP_ID, "ShinScan"));
    }
}

/// Posts a silent OS background notification only when the main window is hidden/minimized or
/// occluded, never during headless tests or demo runs.
pub(crate) fn notify_background(tx: &Tx, id: &str, title: &str, body: &str) {
    if tx.window_visible() || crate::window_frame::headless() || std::env::var_os("SHINSCAN_DEMO").is_some() {
        return;
    }
    let _ = rune_notify::post(
        &rune_notify::Notification::new(id, title)
            .body(body)
            .sound(false),
    );
}

/// Key of the live main window (for `Tx::focus_window`), defaulting to `"main"`.
pub(crate) fn window_key() -> String {
    WINDOW.with(|w| {
        w.borrow()
            .as_ref()
            .map_or_else(|| "main".to_owned(), |h| h.key().to_owned())
    })
}

/// Registers taskbar Jump List / Dock quick tasks off the UI thread.
fn install_jump_list() {
    let list = JumpList::new()
        .task(JumpItem::new("Scan now", "--scan").description("Start scanning from the current scanner"))
        .task(JumpItem::new("Open earlier scans", "--open-earlier").description("Browse and reopen kept scan originals"));
    rune::set_jump_list(list);
}

/// Whether a taskbar progress state represents active work (scanning or exporting).
fn is_working_progress(progress: TaskbarProgress) -> bool {
    matches!(progress, TaskbarProgress::Busy | TaskbarProgress::Value(_))
}

/// The bar under the taskbar button. Determinate when the scanner reports a fraction,
/// indeterminate while working without one, and amber when waiting for paper.
fn progress(busy: &Busy) -> TaskbarProgress {
    match busy {
        Busy::Scanning { fraction: Some(f) } if f.is_finite() => {
            // Quantize to 1% steps so progress updates don't flood taskbar COM calls.
            let step = (f.clamp(0.0, 1.0) * 100.0).round() / 100.0;
            TaskbarProgress::Value(step)
        }
        Busy::Scanning { .. } | Busy::Saving | Busy::Printing => TaskbarProgress::Busy,
        Busy::WaitingForPaper => TaskbarProgress::Paused,
        _ => TaskbarProgress::None,
    }
}

/// Follows `State.busy` once per poll. Windows skips attention while ShinScan is in front.
pub(crate) fn sync(s: &mut State, tx: &mut Tx) {
    let now = progress(&s.busy);
    if now == s.desktop_shown {
        return;
    }
    let was_working = is_working_progress(s.desktop_shown);
    let is_working = is_working_progress(now);
    if was_working != is_working {
        tx.set_keep_awake(is_working);
    }
    WINDOW.with(|w| {
        if let Some(w) = &*w.borrow() {
            w.set_taskbar(Taskbar::new().progress(now));
            if was_working && !is_working {
                w.request_attention(Some(Attention::Informational));
            } else if !was_working && is_working {
                w.request_attention(None);
            }
        }
    });
    s.desktop_shown = now;
}

/// Window has been idle, hidden, minimized, or occluded: gently trim reloadable inactive page
/// buffers if above half budget so ShinScan leaves RAM for other apps. Active page and unsaved
/// captures are never evicted.
pub(crate) fn on_rest(s: &mut State, _: &mut Tx) -> bool {
    if s.busy == Busy::Idle {
        let half = s.budgets.cpu.limit_bytes() / 2;
        if s.budgets.cpu.used_bytes() > half {
            s.evict_to_budget(half);
        }
    }
    false
}

/// The OS is low on memory: give back the pages that can be read again from disk, down to half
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
fn page_menu(index: usize, count: usize, selected_count: usize, exportable: bool) -> PopupMenu {
    let item = |id: &str, title: &str, keys: &str| {
        let item = PopupItem::new(id, title);
        match keys.parse::<rune::Shortcut>() {
            Ok(keys) => item.key_equivalent(keys),
            Err(_) => item,
        }
    };
    let multi = selected_count > 1;
    let export_lbl = if multi { format!("Export {selected_count} pages…") } else { "Export this page…".into() };
    let print_lbl = if multi { format!("Print {selected_count} pages…") } else { "Print this page…".into() };
    let left_lbl = if multi { format!("Turn {selected_count} pages left") } else { "Turn left".into() };
    let right_lbl = if multi { format!("Turn {selected_count} pages right") } else { "Turn right".into() };
    let dup_lbl = if multi { format!("Duplicate {selected_count} pages") } else { "Duplicate page".into() };
    let rm_lbl = if multi { format!("Remove {selected_count} pages") } else { "Remove page".into() };
    PopupMenu::new()
        .item(item("copy", "Copy image", "ctrl+c").enabled(exportable && !multi))
        .item(item("export", &export_lbl, "ctrl+shift+e").enabled(exportable))
        .item(item("print", &print_lbl, "ctrl+shift+p").enabled(exportable))
        .separator()
        .item(item("left", &left_lbl, "ctrl+shift+r"))
        .item(item("right", &right_lbl, "ctrl+r"))
        .separator()
        .item(item("earlier", "Move earlier", "alt+up").enabled(index > 0))
        .item(item("later", "Move later", "alt+down").enabled(index + 1 < count))
        .item(item("duplicate", &dup_lbl, "ctrl+d"))
        .separator()
        .item(item("remove", &rm_lbl, "delete").destructive(true))
}

/// Selects page `id` (preserving multi-selection if `id` is already part of one) and opens its
/// menu at the pointer.
pub(crate) fn open_page_menu(s: &mut State, id: u64, at: PointerPress, tx: &mut Tx) {
    let Some(index) = s.pages.iter().position(|p| p.id == id) else { return };
    if !(doc::selected_count(s) > 1 && doc::is_selected(s, id)) {
        doc::select_id(s, id);
    }
    let sel = doc::selected_ids(s);
    let exportable = sel
        .iter()
        .all(|&pid| doc::find(s, pid).is_some_and(|p| p.exportable(s)));
    let menu = page_menu(index, s.pages.len(), sel.len(), exportable);
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| {
        if let Some(action) = picked {
            run_page_action(s, id, action, tx);
        }
    });
}

/// Acts on the targeted page (or preserved multi-selection containing `id`).
fn run_page_action(s: &mut State, id: u64, action: &str, tx: &mut Tx) {
    if !s.pages.iter().any(|p| p.id == id) {
        return;
    }
    if !doc::is_selected(s, id) {
        doc::select_id(s, id);
    }
    match action {
        "copy" => copy_page(s),
        "export" => doc::export_selected(s, tx),
        "print" => doc::print_selected(s),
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
        assert_eq!(progress(&Busy::Scanning { fraction: None }), TaskbarProgress::Busy);
        assert_eq!(progress(&Busy::Scanning { fraction: Some(0.5) }), TaskbarProgress::Value(0.5));
        assert_eq!(progress(&Busy::Scanning { fraction: Some(0.456) }), TaskbarProgress::Value(0.46));
        assert_eq!(progress(&Busy::Scanning { fraction: Some(f32::NAN) }), TaskbarProgress::Busy);
        assert_eq!(progress(&Busy::Saving), TaskbarProgress::Busy);
        for busy in [Busy::Scanning { fraction: None }, Busy::Scanning { fraction: Some(0.5) }, Busy::Saving] {
            assert!(is_working_progress(progress(&busy)), "{busy:?} should keep the display awake");
        }
        // Waiting for paper can last all day, so it must not hold the display on.
        assert_eq!(progress(&Busy::WaitingForPaper), TaskbarProgress::Paused);
        assert!(!is_working_progress(progress(&Busy::WaitingForPaper)));
        for busy in [Busy::Idle, Busy::Discovering, Busy::Opening] {
            assert_eq!(progress(&busy), TaskbarProgress::None);
            assert!(!is_working_progress(progress(&busy)));
        }
    }

    #[test]
    fn page_menu_has_valid_shortcuts_and_disables_what_cannot_run() {
        let menu = page_menu(0, 1, 1, false);
        for id in ["copy", "export", "print", "earlier", "later"] {
            assert!(!menu.find(id).unwrap().is_enabled(), "{id}");
        }
        for id in ["left", "right", "duplicate", "remove"] {
            assert!(menu.find(id).unwrap().is_enabled(), "{id}");
        }
        let menu = page_menu(1, 3, 1, true);
        for id in ["copy", "export", "print", "left", "right", "earlier", "later", "duplicate", "remove"] {
            let item = menu.find(id).unwrap();
            assert!(item.is_enabled() && item.key_equivalent_shortcut().is_some(), "{id}");
        }
        let multi = page_menu(1, 3, 2, true);
        assert!(!multi.find("copy").unwrap().is_enabled(), "multi-select copy stays disabled");
        assert!(multi.find("export").unwrap().is_enabled());
        assert!(multi.find("print").unwrap().is_enabled());
    }
}
