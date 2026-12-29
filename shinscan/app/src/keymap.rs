//! Declarative keyboard shortcut registry, persistence overrides, conflict detection,
//! and unified command dispatch shared by window keyboard handling, Settings → Shortcuts,
//! and the Ctrl+K Command Palette.

use std::collections::BTreeMap;

#[cfg(test)]
use rune::Keymap;
use rune::{Chord, KeyEvent, KeyPlatform, Shortcut, ShortcutError, Tx};
use rune_kit::ShortcutRecorderState;

use crate::{State, doc, start_scan};

/// Canonical customizable application commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum CommandId {
    Scan,
    Open,
    Export,
    ExportSelected,
    Print,
    PrintSelected,
    Undo,
    Redo,
    RotateRight,
    RotateLeft,
    Duplicate,
    SelectAll,
    Find,
    SelectText,
    CommandPalette,
    PopOutPreview,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomActual,
}

impl CommandId {
    pub(crate) const ALL: [CommandId; 20] = [
        Self::Scan,
        Self::Open,
        Self::Export,
        Self::ExportSelected,
        Self::Print,
        Self::PrintSelected,
        Self::Undo,
        Self::Redo,
        Self::RotateRight,
        Self::RotateLeft,
        Self::Duplicate,
        Self::SelectAll,
        Self::Find,
        Self::SelectText,
        Self::CommandPalette,
        Self::PopOutPreview,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomFit,
        Self::ZoomActual,
    ];

    /// Stable persistence key in `prefs.json` (`shortcuts` map).
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Open => "open",
            Self::Export => "export",
            Self::ExportSelected => "export_selected",
            Self::Print => "print",
            Self::PrintSelected => "print_selected",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::RotateRight => "rotate_right",
            Self::RotateLeft => "rotate_left",
            Self::Duplicate => "duplicate",
            Self::SelectAll => "select_all",
            Self::Find => "find",
            Self::SelectText => "select_text",
            Self::CommandPalette => "command_palette",
            Self::PopOutPreview => "pop_out_preview",
            Self::ZoomIn => "zoom_in",
            Self::ZoomOut => "zoom_out",
            Self::ZoomFit => "zoom_fit",
            Self::ZoomActual => "zoom_actual",
        }
    }

    pub(crate) const fn group(self) -> &'static str {
        match self {
            Self::Scan | Self::Open | Self::Export | Self::ExportSelected | Self::Print | Self::PrintSelected => {
                "Scan and files"
            }
            Self::Undo | Self::Redo | Self::RotateRight | Self::RotateLeft | Self::Duplicate | Self::SelectAll => {
                "Pages and editing"
            }
            Self::Find | Self::SelectText | Self::CommandPalette | Self::PopOutPreview | Self::ZoomIn | Self::ZoomOut | Self::ZoomFit | Self::ZoomActual => {
                "View"
            }
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Scan => "Scan a page",
            Self::Open => "Open a scan or file",
            Self::Export => "Export",
            Self::ExportSelected => "Export selected page(s)",
            Self::Print => "Print",
            Self::PrintSelected => "Print selected page(s)",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::RotateRight => "Turn right",
            Self::RotateLeft => "Turn left",
            Self::Duplicate => "Duplicate",
            Self::SelectAll => "Select all pages",
            Self::Find => "Find text in pages",
            Self::SelectText => "Select text on page",
            Self::CommandPalette => "Command palette",
            Self::PopOutPreview => "Pop out live preview",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ZoomFit => "Fit the page",
            Self::ZoomActual => "Actual pixels (100%)",
        }
    }

    /// Default platform-aware shortcut specification (`mod` = Ctrl on Windows/Linux, Cmd on macOS).
    pub(crate) const fn default_spec(self) -> &'static str {
        match self {
            Self::Scan => "mod+enter",
            Self::Open => "mod+o",
            Self::Export => "mod+e",
            Self::ExportSelected => "mod+shift+e",
            Self::Print => "mod+p",
            Self::PrintSelected => "mod+shift+p",
            Self::Undo => "mod+z",
            Self::Redo => "mod+shift+z",
            Self::RotateRight => "mod+r",
            Self::RotateLeft => "mod+shift+r",
            Self::Duplicate => "mod+d",
            Self::SelectAll => "mod+a",
            Self::Find => "mod+f",
            Self::SelectText => "mod+shift+t",
            Self::CommandPalette => "mod+k",
            Self::PopOutPreview => "mod+shift+v",
            Self::ZoomIn => "mod+equal",
            Self::ZoomOut => "mod+minus",
            Self::ZoomFit => "mod+0",
            Self::ZoomActual => "mod+1",
        }
    }

    /// Secondary built-in aliases honored when the command uses its default binding.
    pub(crate) const fn default_aliases(self) -> &'static [&'static str] {
        match self {
            Self::Export => &["mod+s"],
            Self::ExportSelected => &["mod+shift+s"],
            Self::Redo => &["mod+y"],
            _ => &[],
        }
    }

    /// Whether a focused text input should keep the chord instead of dispatching this command.
    pub(crate) const fn yield_to_text_input(self) -> bool {
        matches!(self, Self::Undo | Self::Redo | Self::SelectAll)
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }
}

/// Live shortcut bindings with persisted user overrides and Settings recorder state.
pub(crate) struct ShortcutMap {
    /// Persisted overrides (`command.id() -> ""` for unbound, or canonical `Shortcut::to_string()`).
    overrides: BTreeMap<String, String>,
    /// Recorder states used by Settings → Shortcuts.
    recorders: BTreeMap<CommandId, ShortcutRecorderState>,
}

impl Default for ShortcutMap {
    fn default() -> Self {
        Self::new()
    }
}

impl ShortcutMap {
    pub(crate) fn new() -> Self {
        let mut map = Self { overrides: BTreeMap::new(), recorders: BTreeMap::new() };
        map.rebuild_recorders();
        map
    }

    fn default_shortcut(cmd: CommandId) -> Option<Shortcut> {
        Shortcut::parse_on(cmd.default_spec(), KeyPlatform::current()).ok()
    }

    fn rebuild_recorders(&mut self) {
        self.recorders.clear();
        for cmd in CommandId::ALL {
            let sc = self.shortcut(cmd);
            self.recorders.insert(cmd, ShortcutRecorderState::new(sc));
        }
    }

    /// Replaces overrides from `prefs.json`, ignoring unknown command IDs or invalid shortcuts.
    pub(crate) fn load_overrides(&mut self, saved: &BTreeMap<String, String>) {
        self.overrides.clear();
        for (id, spec) in saved {
            let Some(cmd) = CommandId::from_id(id) else { continue };
            if spec.trim().is_empty() {
                self.overrides.insert(cmd.id().to_owned(), String::new());
                continue;
            }
            if let Ok(sc) = Shortcut::parse_on(spec, KeyPlatform::current()) {
                let default_sc = Self::default_shortcut(cmd);
                if Some(&sc) != default_sc.as_ref() {
                    self.overrides.insert(cmd.id().to_owned(), sc.to_string());
                }
            }
        }
        self.rebuild_recorders();
    }

    pub(crate) fn overrides(&self) -> &BTreeMap<String, String> {
        &self.overrides
    }

    pub(crate) fn is_customized(&self) -> bool {
        !self.overrides.is_empty()
    }

    /// Active shortcut for `cmd` (`None` if explicitly cleared by the user).
    pub(crate) fn shortcut(&self, cmd: CommandId) -> Option<Shortcut> {
        match self.overrides.get(cmd.id()) {
            Some(s) if s.is_empty() => None,
            Some(s) => Shortcut::parse_on(s, KeyPlatform::current()).ok(),
            None => Self::default_shortcut(cmd),
        }
    }

    /// Recorder state for `cmd` in Settings → Shortcuts.
    pub(crate) fn recorder(&self, cmd: CommandId) -> &ShortcutRecorderState {
        self.recorders.get(&cmd).expect("all commands have recorders")
    }

    pub(crate) fn recorder_mut(&mut self, cmd: CommandId) -> &mut ShortcutRecorderState {
        self.recorders.entry(cmd).or_insert_with(|| ShortcutRecorderState::new(Self::default_shortcut(cmd)))
    }

    /// Human-readable platform keycaps (`["Ctrl", "E"]`, `["⌘", "⇧", "E"]`).
    pub(crate) fn keycaps(&self, cmd: CommandId) -> Vec<String> {
        ShortcutRecorderState::new(self.shortcut(cmd)).keycaps()
    }

    /// Readable shortcut string (`"Ctrl+E"`) for tooltips and accessibility hints.
    pub(crate) fn display_label(&self, cmd: CommandId) -> String {
        let caps = self.keycaps(cmd);
        if caps.is_empty() {
            String::new()
        } else if KeyPlatform::current() == KeyPlatform::Mac {
            caps.concat()
        } else {
            caps.join("+")
        }
    }

    /// Returns the conflicting command if `proposed` is already bound to another command.
    pub(crate) fn conflict_for(&self, cmd: CommandId, proposed: &Shortcut) -> Option<CommandId> {
        CommandId::ALL
            .into_iter()
            .find(|&other| other != cmd && self.shortcut(other).as_ref() == Some(proposed))
    }

    /// Updates `cmd`'s binding, rejecting duplicates across other commands.
    pub(crate) fn set_binding(&mut self, cmd: CommandId, next: Option<&Shortcut>) -> Result<(), ShortcutError> {
        if let Some(sc) = next {
            if self.conflict_for(cmd, sc).is_some() {
                return Err(ShortcutError::Conflict);
            }
        }
        let default_sc = Self::default_shortcut(cmd);
        match next {
            Some(sc) if default_sc.as_ref() == Some(sc) => {
                self.overrides.remove(cmd.id());
            }
            Some(sc) => {
                self.overrides.insert(cmd.id().to_owned(), sc.to_string());
            }
            None => {
                self.overrides.insert(cmd.id().to_owned(), String::new());
            }
        }
        self.recorders.insert(cmd, ShortcutRecorderState::new(next.cloned()));
        Ok(())
    }

    /// Restores every command to its built-in default binding.
    pub(crate) fn reset_all(&mut self) {
        self.overrides.clear();
        self.rebuild_recorders();
    }

    /// Builds a declarative [`rune::Keymap`] representing every active binding.
    #[cfg(test)]
    pub(crate) fn to_rune_keymap(&self) -> Keymap {
        let mut km = Keymap::new();
        for cmd in CommandId::ALL {
            if let Some(sc) = self.shortcut(cmd) {
                km = km.bind(&sc.to_string(), cmd.id());
            }
            if !self.overrides.contains_key(cmd.id()) {
                for alias in cmd.default_aliases() {
                    km = km.bind(alias, cmd.id());
                }
            }
        }
        km
    }

    /// Matches a window `KeyEvent` against active command bindings, honoring international keyboard layouts via `Tx`.
    pub(crate) fn match_key(&self, ev: &KeyEvent, tx: &Tx) -> Option<CommandId> {
        let text_focused = tx.text_focused();
        for cmd in CommandId::ALL {
            if text_focused && cmd.yield_to_text_input() {
                continue;
            }
            if let Some(sc) = self.shortcut(cmd) {
                if chord_matches(&sc.to_string(), ev, tx) {
                    return Some(cmd);
                }
            }
            if !self.overrides.contains_key(cmd.id()) {
                for alias in cmd.default_aliases() {
                    if chord_matches(alias, ev, tx) {
                        return Some(cmd);
                    }
                }
            }
        }
        None
    }
}

fn chord_matches(spec: &str, ev: &KeyEvent, tx: &Tx) -> bool {
    let Ok(chord) = Chord::parse(spec) else {
        return false;
    };
    if chord.matches_tx(ev, tx) {
        return true;
    }
    // Also match `+` when bound to `equal` (e.g. numpad `+` or shifted `+` for ZoomIn).
    if let Some(prefix) = spec.strip_suffix("equal") {
        if let Ok(plus_chord) = Chord::parse(&format!("{prefix}+")) {
            if plus_chord.matches_tx(ev, tx) {
                return true;
            }
        }
    }
    false
}

/// Whether `cmd` is currently actionable in `s`.
pub(crate) fn is_enabled(s: &State, cmd: CommandId) -> bool {
    let idle = s.busy == crate::Busy::Idle;
    let has_pages = !s.pages.is_empty();
    let has_image = s.image.is_some();
    match cmd {
        CommandId::Scan => s.caps.is_some() && idle,
        CommandId::Open => idle,
        CommandId::Export | CommandId::ExportSelected | CommandId::Print | CommandId::PrintSelected => {
            has_pages && idle
        }
        CommandId::Undo => s.history.can_undo() && idle,
        CommandId::Redo => s.history.can_redo() && idle,
        CommandId::RotateRight | CommandId::RotateLeft | CommandId::Duplicate => has_pages && idle,
        CommandId::SelectAll => has_pages,
        CommandId::Find => has_pages && crate::ocr::available(),
        CommandId::SelectText => has_image && crate::ocr::available(),
        CommandId::CommandPalette => true,
        CommandId::PopOutPreview => has_image,
        CommandId::ZoomIn | CommandId::ZoomOut | CommandId::ZoomFit | CommandId::ZoomActual => has_image,
    }
}

/// Executes a canonical command from either a keyboard shortcut or the Command Palette.
pub(crate) fn execute(s: &mut State, cmd: CommandId, tx: &mut Tx) -> bool {
    match cmd {
        CommandId::Scan => start_scan(s),
        CommandId::Open => crate::earlier::show(s),
        CommandId::Export => doc::export(s, tx),
        CommandId::ExportSelected => doc::export_selected(s, tx),
        CommandId::Print => doc::print_all(s),
        CommandId::PrintSelected => doc::print_selected(s),
        CommandId::Undo => {
            if crate::brush::unselect(s) {
                return true;
            }
            if crate::history::undo(s) {
                return true;
            }
            return if matches!(s.tool, crate::page_state::CanvasTool::Redact(_)) {
                crate::redact::undo(s)
            } else {
                crate::brush::undo(s)
            };
        }
        CommandId::Redo => return crate::history::redo(s),
        CommandId::RotateRight => doc::rotate(s, 1),
        CommandId::RotateLeft => doc::rotate(s, -1),
        CommandId::Duplicate => doc::duplicate_selected(s),
        CommandId::SelectAll => doc::select_all(s),
        CommandId::Find => crate::find::open(s, tx),
        CommandId::SelectText => crate::find::toggle_select_text(s),
        CommandId::CommandPalette => crate::palette::open(s, tx),
        CommandId::PopOutPreview => crate::preview_win::open_or_focus(s),
        CommandId::ZoomIn => {
            crate::ui::zoom_by(s, 1.25);
            tx.instant();
        }
        CommandId::ZoomOut => {
            crate::ui::zoom_by(s, 0.8);
            tx.instant();
        }
        CommandId::ZoomFit => {
            s.view.zoom = 0.0;
            tx.instant();
        }
        CommandId::ZoomActual => {
            crate::ui::zoom_to(s, 1.0);
            tx.instant();
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keymap_has_no_conflicts_and_formats_labels() {
        let map = ShortcutMap::new();
        let km = map.to_rune_keymap();
        assert!(!km.is_empty());
        for (i, a) in CommandId::ALL.iter().enumerate() {
            let sa = map.shortcut(*a).expect("every default command has a binding");
            for b in &CommandId::ALL[i + 1..] {
                assert_ne!(
                    Some(&sa),
                    map.shortcut(*b).as_ref(),
                    "duplicate default shortcut between {:?} and {:?}",
                    a,
                    b
                );
            }
        }
        assert!(!map.display_label(CommandId::CommandPalette).is_empty());
    }

    #[test]
    fn rebinding_rejects_conflicts_and_persists_overrides() {
        let mut map = ShortcutMap::new();
        let print_sc = map.shortcut(CommandId::Print).unwrap();
        assert_eq!(map.set_binding(CommandId::Export, Some(&print_sc)), Err(ShortcutError::Conflict));
        assert!(!map.is_customized());

        let custom: Shortcut = "ctrl+alt+e".parse().unwrap();
        assert_eq!(map.set_binding(CommandId::Export, Some(&custom)), Ok(()));
        assert!(map.is_customized());
        assert_eq!(map.shortcut(CommandId::Export), Some(custom.clone()));

        let saved = map.overrides().clone();
        let mut restored = ShortcutMap::new();
        restored.load_overrides(&saved);
        assert_eq!(restored.shortcut(CommandId::Export), Some(custom));

        restored.reset_all();
        assert!(!restored.is_customized());
        assert_eq!(restored.shortcut(CommandId::Export), ShortcutMap::new().shortcut(CommandId::Export));
    }
}
