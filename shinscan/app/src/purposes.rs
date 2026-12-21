//! Scan presets. The list is filtered by scanner capabilities, while saved choices
//! use stable names. Saving is a separate action below the scan settings.

use rune::{Tx, col, row};
use rune_kit::{Button, ButtonVariant, Dialog, Kit, TextInput};

use crate::page_state::{ActiveModal, OpenMenu};
use crate::{State, options, prefs};

const BUILT_IN: usize = options::PURPOSES.len();

pub(crate) fn names(s: &State) -> Vec<String> {
    options::PURPOSES.iter().map(|n| n.to_string())
        .chain(s.own_purposes.iter().map(|p| p.name.clone())).collect()
}

fn reserved(name: &str) -> bool {
    options::PURPOSES.iter().any(|p| p.eq_ignore_ascii_case(name))
}

pub(crate) fn current_name(s: &State) -> String {
    match s.purpose.checked_sub(BUILT_IN) {
        Some(j) => s.own_purposes.get(j).map_or(options::PURPOSES[0].to_string(), |p| p.name.clone()),
        None => options::PURPOSES[s.purpose].to_string(),
    }
}

/// The purpose index for a saved name (built-in or own).
pub(crate) fn index_of(s: &State, name: &str) -> Option<usize> {
    options::PURPOSES.iter().position(|p| *p == name).or_else(|| s.own_purposes.iter().position(|p| p.name == name).map(|j| BUILT_IN + j))
}

/// Sets the panel to purpose `i` (needs the scanner's capabilities).
pub(crate) fn apply(s: &mut State, i: usize) {
    if let Some(own) = i.checked_sub(BUILT_IN).and_then(|j| s.own_purposes.get(j).cloned()) {
        prefs::apply_purpose(s, &own.settings);
    }
}

/// The menu's choice.
pub(crate) fn choose(s: &mut State, picked: &str) {
    s.menu = OpenMenu::None;
    if let Some(i) = index_of(s, picked) {
        s.purpose = i;
        apply(s, i);
        crate::settle_settings(s);
    }
}

/// Saves the current settings under the dialog's name (replacing an own purpose of that name).
fn save(s: &mut State) {
    let ActiveModal::SavePreset(edit) = &s.modal else { return };
    let name = edit.text.trim().to_string();
    if name.is_empty() || reserved(&name) {
        return;
    }
    let own = prefs::OwnPurpose { name: name.clone(), settings: prefs::purpose_settings(s) };
    match s.own_purposes.iter().position(|p| p.name == name) {
        Some(j) => s.own_purposes[j] = own,
        None => s.own_purposes.push(own),
    }
    s.purpose = index_of(s, &name).unwrap_or(0);
    s.modal = ActiveModal::None;
    s.status = format!("Saved preset “{name}”.");
}

/// Writes the current settings into the chosen own purpose.
fn update(s: &mut State) {
    if let Some(j) = s.purpose.checked_sub(BUILT_IN) {
        let settings = prefs::purpose_settings(s);
        if let Some(p) = s.own_purposes.get_mut(j) {
            p.settings = settings;
            s.status = format!("Updated \u{201c}{}\u{201d} with the current settings.", p.name);
        }
    }
}

fn remove(s: &mut State) {
    if let Some(j) = s.purpose.checked_sub(BUILT_IN) {
        if j < s.own_purposes.len() {
            let gone = s.own_purposes.remove(j);
            s.purpose = 0;
            s.status = format!("Removed preset “{}”.", gone.name);
        }
    }
}

/// Update and Remove, under the menu while an own purpose is chosen.
pub(crate) fn own_actions(s: &State, k: &Kit) -> Option<rune::El> {
    s.purpose.checked_sub(BUILT_IN).filter(|&j| j < s.own_purposes.len())?;
    Some(
        row()
            .gap(4.0)
            .child(Button::new("Update").variant(ButtonVariant::Ghost).help("Update this preset with the current scan settings").on_press(|s: &mut State| update(s)).build(k))
            .child(Button::new("Remove").variant(ButtonVariant::Ghost).help("Remove this preset").on_press(|s: &mut State| remove(s)).build(k)),
    )
}

/// The name dialog, while saving.
pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<rune::El>) {
    let ActiveModal::SavePreset(edit) = &s.modal else { return };
    let name = edit.text.trim();
    let clash = reserved(name);
    let replaces = s.own_purposes.iter().any(|p| p.name == name);
    let note = if clash {
        "Choose a name different from the built-in presets."
    } else if replaces {
        "Saving will replace the preset with this name."
    } else {
        "Save the source, resolution and feeder settings for future scans."
    };
    let ok = !name.is_empty() && !clash;
    let field = TextInput::new(edit)
        .label("Name")
        .placeholder("Office feeder, High resolution…")
        .width(None)
        .invalid(clash)
        .on_edit_opt(|s: &mut State| match &mut s.modal {
            ActiveModal::SavePreset(e) => Some(e),
            _ => None,
        })
        .on_submit(|s: &mut State, _: &mut Tx| save(s))
        .build(k)
        .autofocus();
    let footer = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(Button::new("Cancel").variant(ButtonVariant::Ghost).shortcut("Esc").on_press(|s: &mut State| s.modal = ActiveModal::None).build(k))
        .child(Button::new(if replaces { "Replace" } else { "Save" }).variant(ButtonVariant::Submit).shortcut("Enter").disabled(!ok).on_press(|s: &mut State| save(s)).build(k));
    Dialog::new("save-preset", "Save scan preset")
        .open(true)
        .fit()
        .width(380.0)
        .body_padded(true)
        .child(col().w_full().gap(8.0).child(field).child(crate::ui::hint(k, note)))
        .footer(footer)
        .on_close(|s: &mut State| s.modal = ActiveModal::None)
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{Capabilities, ColorMode, Source, SourceCaps};

    #[test]
    fn saved_capture_does_not_set_page_size_or_limit_the_feeder() {
        let mut s = crate::initial_state();
        let caps = Capabilities {
            sources: [Source::Flatbed, Source::Adf, Source::AdfDuplex].map(|source| SourceCaps {
                source, resolutions: vec![150, 300, 600], color_modes: vec![ColorMode::Color, ColorMode::Gray],
                bit_depths: vec![8], max_area_mm: (216.0, 355.6), infrared: false, profiles: Vec::new(),
            }).to_vec(),
        };
        options::apply_caps(&mut s.panel, &caps);
        s.caps = Some(caps.clone());
        s.panel.set_choice_label(options::SOURCE, Source::Adf.label());
        s.modal = ActiveModal::SavePreset(rune::TextEdit::new("Feeder"));
        save(&mut s);
        assert_eq!(names(&s), ["Manual", "Feeder"]);
        s.panel.set_choice_label(options::SOURCE, Source::Flatbed.label());
        choose(&mut s, "Feeder");
        assert_eq!(crate::scan_request(&s, &caps).unwrap().area_mm, None);
        assert_eq!(crate::current_source(&s), Some(Source::Adf));
    }
}
