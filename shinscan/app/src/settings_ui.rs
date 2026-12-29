//! The Settings dialog: what applies to the whole app rather than to one page or the next scan.
//! Changes save as they are made.

use rune::{El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, Dialog, Kit, ShortcutRecorder};
use shinscan_settings as settings;

use crate::chrome::{Size, Style, button, font, hline, look, px, switch_row, vline};
use crate::keymap::CommandId;
use crate::layouts::InspectorStyle;
use crate::page_state::{ActiveModal, SettingsPage, open_modal};
use crate::ui::{TEXT_SIZES, hint};
use crate::{LENS, State, doc, icons, jobs, options};

const PAGES: [(SettingsPage, &str, &str, &str); 6] = [
    (SettingsPage::Appearance, "Appearance", "How ShinScan looks on this computer.", "settings-appearance"),
    (SettingsPage::Saving, "Saving", "Where exported files go and what they are called.", "settings-saving"),
    (SettingsPage::Originals, "Originals", "An untouched copy of every scan and every file you open.", "settings-originals"),
    (SettingsPage::NewPages, "New pages", "What a page starts with when it is scanned or opened.", "settings-new-pages"),
    (SettingsPage::Shortcuts, "Shortcuts", "Everything you can do from the keyboard.", "settings-shortcuts"),
    (SettingsPage::About, "About", "This version of ShinScan and where it comes from.", "settings-about"),
];

const TOOL_SHORTCUTS: [(&str, &str); 9] = [
    ("Previous or next page", "Page Up, Page Down"),
    ("Select multiple pages", "Ctrl+Click, Shift+Click"),
    ("Move page earlier or later", "Alt+Up, Alt+Down"),
    ("Copy the page", "Ctrl+C"),
    ("Show the page before its changes", "\\"),
    ("Move the page with a tool open", "Space"),
    ("Finish a crop", "Enter"),
    ("Erase the selected area", "Delete"),
    ("Leave a tool / smaller or larger brush", "Esc · [ and ]"),
];

pub(crate) fn open(s: &mut State) {
    open_modal(s, ActiveModal::Settings(SettingsPage::Appearance));
}

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    let ActiveModal::Settings(page) = s.modal else { return };
    let l = look(k);
    let w = px(900.0).min(width - 32.0);
    let h = px(600.0).min(height - 32.0);
    let narrow = w < px(720.0);
    let nav_w = px(if narrow { 148.0 } else { 208.0 });

    let mut nav = col().w(nav_w).h_full().px(px(12.0)).py(px(18.0)).gap(px(2.0)).fill(k.c.bg_base).role("tablist").label("Settings")
        .child(text("Settings").font(font(17.0, 600.0)).color(k.c.text_base).px(px(10.0)).pb(px(10.0)).role("heading"));
    for (which, name, _, key) in PAGES {
        let on = which == page;
        let item = row()
            .key(key)
            .w_full()
            .h(px(settings::CONTROL_H))
            .px(px(10.0))
            .center_y()
            .radius(px(8.0))
            .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
            .hover_fill(if on { l.selected } else { l.raised })
            .focusable(true)
            .role("tab")
            .checked(on)
            .label(name)
            .on_press(move |s: &mut State| s.modal = ActiveModal::Settings(which))
            .child(text(name).font(font(14.0, if on { 500.0 } else { 400.0 })).color(if on { k.c.text_base } else { l.soft }).truncate());
        nav = nav.child(k.focus_ring(k.apply_interaction_motion(item), 2.0, -2.0));
    }

    let (_, name, about, key) = PAGES.into_iter().find(|p| p.0 == page).unwrap_or(PAGES[0]);
    let mut own = Vec::new();
    let body = match page {
        SettingsPage::Appearance => appearance(s, k, narrow),
        SettingsPage::Saving => saving(s, k, narrow, &mut own),
        SettingsPage::Originals => originals(s, k, narrow, &mut own),
        SettingsPage::NewPages => new_pages(s, k),
        SettingsPage::Shortcuts => shortcuts(s, k),
        SettingsPage::About => about_page(s, k),
    };
    let head = col().w_full().px(px(28.0)).pt(px(22.0)).pb(px(14.0)).gap(px(2.0))
        .child(text(name).font(font(20.0, 600.0)).color(k.c.text_base).role("heading"))
        .child(text(about).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full());
    let footer = row().w_full().h(px(60.0)).px(px(28.0)).gap(px(12.0)).center_y()
        .child(text("Changes save as you make them").font(font(13.0, 400.0)).color(k.c.text_muted).truncate().w(0.0).grow(1.0))
        .child(button(k, Button::new("Done").on_press(|s: &mut State| s.modal = ActiveModal::None), Style::Primary, Size::Normal).key("settings-done"));
    let main = col().w(0.0).grow(1.0).h_full().min_h(0.0)
        .child(head)
        .child(col().key(format!("{key}-body")).w_full().grow(1.0).min_h(0.0).px(px(28.0)).pb(px(20.0)).scroll(ScrollSpec::default()).child(body))
        .child(hline(k))
        .child(footer);
    Dialog::new("settings", "Settings")
        .open(true)
        .header(false)
        .body_padded(false)
        .body_scrollable(false)
        .width(w)
        .height(h)
        .focus_return("settings-trigger")
        .child(row().w_full().h(h).min_h(0.0).clip_corners([15.0; 4]).fill(l.popover).child(nav).child(vline(k)).child(main))
        .on_close(|s: &mut State| s.modal = ActiveModal::None)
        .build(k, layer);
    layer.append(&mut own);
}

/// A setting's name and note, with its control beside them, or under them when it's narrow.
fn setting(k: &Kit, narrow: bool, name: &str, note: &str, control: El) -> El {
    let mut words = col().gap(px(1.0)).child(text(name.to_owned()).font(font(14.0, 500.0)).color(k.c.text_base));
    if !note.is_empty() {
        words = words.child(text(note.to_owned()).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full());
    }
    if narrow {
        col().w_full().gap(px(8.0)).child(words.w_full()).child(control.w_full())
    } else {
        row().w_full().gap(px(20.0)).center_y().child(words.w(0.0).grow(1.0)).child(col().w(px(340.0)).child(control.w_full()))
    }
}

fn block(k: &Kit, name: &str, note: &str, control: El) -> El {
    let mut c = col().w_full().gap(px(8.0)).child(text(name.to_owned()).font(font(14.0, 500.0)).color(k.c.text_base));
    if !note.is_empty() {
        c = c.child(text(note.to_owned()).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full());
    }
    c.child(control)
}

fn appearance(s: &State, k: &Kit, narrow: bool) -> El {
    use rune::ColorScheme::*;
    let theme = settings::segments(k, "Appearance", &["System", "Light", "Dark"], Some(match s.appearance {
        System => 0,
        Light => 1,
        Dark => 2,
    }), &[], |s: &mut State, i| {
        s.appearance = match i {
            1 => Light,
            2 => Dark,
            _ => System,
        };
    }).key("appearance-picker");
    let names: Vec<&str> = TEXT_SIZES.iter().map(|(n, _)| *n).collect();
    let size = TEXT_SIZES.iter().position(|(_, f)| (*f - s.text_size).abs() < 0.01);
    let size = settings::segments(k, "Text size", &names, size, &[], |s: &mut State, i| s.text_size = TEXT_SIZES[i].1).key("text-size-picker");
    let mut pictures = row().w_full().gap(px(12.0)).role("radiogroup").label("Adjustments panel").key("inspector-style-picker");
    for (style, name, note, key) in [
        (InspectorStyle::Rail, "Icon bar", "Icons along the edge", "panel-style-rail"),
        (InspectorStyle::Tabs, "Tabs", "Names along the top", "panel-style-tabs"),
        (InspectorStyle::Accordion, "List", "Everything in one list", "panel-style-list"),
    ] {
        pictures = pictures.child(panel_picture(k, style, name, note, s.inspector_style == style, narrow).key(key));
    }
    col().w_full().gap(px(22.0))
        .child(setting(k, narrow, "Theme", "", theme))
        .child(setting(k, narrow, "Text size", "On top of the size set in Windows", size))
        .child(block(k, "Adjustments panel", "The page and everything around it stay in place, whichever you choose.", pictures))
}

/// A drawing of the panel alone in this style, large enough to read, with its real names.
fn panel_picture(k: &Kit, style: InspectorStyle, name: &'static str, note: &'static str, on: bool, narrow: bool) -> El {
    use crate::workspace as ws;
    let l = look(k);
    let word = |t: &str, size: f32, c: rune::Color| text(t.to_owned()).font(font(size, 500.0)).color(c);
    // A setting: its name as a line, and its switch.
    let line = |w: f32, on: bool| {
        let knob = el().w(px(8.0)).h(px(8.0)).radius(px(4.0)).fill(if on { k.c.bg_base } else { l.soft });
        row().w_full().center_y()
            .child(el().w(px(if narrow { w * 0.6 } else { w })).h(px(4.0)).radius(px(2.0)).fill(l.edge_strong))
            .child(col().grow(1.0))
            .child(row().w(px(20.0)).h(px(12.0)).px(px(2.0)).center_y().radius(px(6.0)).fill(if on { l.soft } else { l.edge_strong })
                .child(if on { knob.ml(px(8.0)) } else { knob }))
    };
    let section = || col().w_full().gap(px(13.0))
        .child(word("Crop", 13.0, k.c.text_base))
        .child(line(66.0, true)).child(line(48.0, true)).child(line(58.0, false));
    let picture = match style {
        InspectorStyle::Rail => {
            let mut icons = col().w(px(36.0)).h_full().padding(px(4.0)).gap(px(1.0)).items_center();
            for i in 0..ws::ALL.len() {
                let on = i == ws::CROP;
                icons = icons.child(col().w(px(28.0)).h(px(27.0)).center().radius(px(6.0)).fill(if on { l.selected } else { rune::Color::TRANSPARENT })
                    .child(rune::icon(crate::layouts::section_icon(i), px(15.0)).color(if on { k.c.text_base } else { k.c.text_muted })));
            }
            row().w_full().h_full().child(col().w(0.0).grow(1.0).padding(px(12.0)).child(section())).child(vline(k)).child(icons)
        }
        InspectorStyle::Tabs => {
            let mut tabs = row().w_full().h(px(36.0)).px(px(5.0)).center_y();
            for (i, w) in ws::ALL.iter().enumerate().take(if narrow { 3 } else { 4 }) {
                let on = i == ws::CROP;
                tabs = tabs.child(row().w(0.0).grow(1.0).h(px(26.0)).center().radius(px(6.0)).fill(if on { l.selected } else { rune::Color::TRANSPARENT })
                    .child(word(w.short, 12.0, if on { k.c.text_base } else { k.c.text_muted })));
            }
            col().w_full().h_full().child(tabs).child(hline(k)).child(col().w_full().padding(px(12.0)).child(section()))
        }
        InspectorStyle::Accordion => {
            let mut list = col().w_full().h_full().padding(px(6.0)).gap(px(4.0));
            for (i, w) in ws::ALL.iter().enumerate().take(4) {
                let open = i == ws::CROP;
                list = list.child(row().w_full().h(px(26.0)).px(px(7.0)).gap(px(6.0)).center_y().radius(px(6.0)).border(1.0, l.edge)
                    .fill(if open { l.selected } else { rune::Color::TRANSPARENT })
                    .child(crate::chrome::chevron(k, open))
                    .child(word(w.short, 12.0, if open { k.c.text_base } else { k.c.text_muted })));
                if open {
                    list = list.child(col().w_full().px(px(8.0)).py(px(4.0)).child(line(66.0, true)));
                }
            }
            list
        }
    };
    let window = col().w_full().h(px(155.0)).radius(px(7.0)).clip_corners([px(7.0); 4]).fill(k.c.bg_base).border(1.0, l.edge).child(picture);
    let card = col().w(0.0).grow(1.0).padding(px(8.0)).gap(px(8.0)).radius(px(11.0))
        .border(1.5, if on { k.c.text_base } else { l.edge })
        .fill(if on { l.selected } else { rune::Color::TRANSPARENT })
        .hover_fill(if on { l.selected } else { l.raised })
        .focusable(true)
        .role("radio")
        .checked(on)
        .label(format!("{name}. {note}"))
        .on_press(move |s: &mut State| s.inspector_style = style)
        .child(window.a11y_hidden())
        .child(col().w_full().px(px(2.0)).gap(px(1.0)).a11y_hidden()
            .child(text(name).font(font(14.0, 500.0)).color(k.c.text_base))
            .child(text(note).font(font(13.0, 400.0)).color(k.c.text_muted).wrap().w_full()));
    k.focus_ring(k.apply_interaction_motion(card), 2.0, 2.0)
}

fn folder_row(s: &State, k: &Kit, id: &'static str, title: &'static str, layer: &mut Vec<El>) -> El {
    let browse = Button::new("Browse…").on_press(move |s: &mut State, tx: &mut Tx| {
        let current = if id == options::ORIGINALS_FOLDER {
            options::resolved_originals_folder(&s.panel)
        } else {
            s.panel.get::<String>(id).map(std::path::PathBuf::from).unwrap_or_default()
        };
        let o = rune::FileDialogOptions { title: title.into(), directory: current.is_dir().then_some(current), ..Default::default() };
        tx.open_folder(o, move |s: &mut State, r, _: &mut Tx| match r {
            Ok(Some(dir)) => s.panel.set(id, settings::Value::Text(dir.display().to_string())),
            Ok(None) => {}
            Err(e) => s.status = format!("Couldn't open the folder picker: {e}"),
        });
    });
    row().w_full().gap(px(8.0)).center_y()
        .child(col().w(0.0).grow(1.0).child(settings::control(&s.panel, LENS, id, false, k, layer)))
        .child(button(k, browse, Style::Bordered, Size::Normal))
}

fn saving(s: &State, k: &Kit, narrow: bool, layer: &mut Vec<El>) -> El {
    let p = &s.panel;
    let pattern = p.get::<String>(options::NAME).unwrap_or_default();
    let fallback = jobs::preview_stem_pattern(&pattern);
    let next = s.next_stem_preview.as_deref().unwrap_or(&fallback);
    col().w_full().gap(px(22.0))
        .child(block(k, "Folder", "", folder_row(s, k, options::FOLDER, "Folder for scans", layer)))
        .child(setting(k, narrow, "File name", &format!("Next file: {next}"), settings::control(p, LENS, options::NAME, false, k, layer)))
}

fn originals(s: &State, k: &Kit, _narrow: bool, layer: &mut Vec<El>) -> El {
    let on = s.panel.get::<bool>(options::KEEP).unwrap_or(false);
    let keep = switch_row(k, "Keep originals", "Saved before any clean-up, with your edits kept beside them, so you can open a scan again later. They are not redacted.", on, |s: &mut State| {
        let on = s.panel.get::<bool>(options::KEEP).unwrap_or(false);
        s.panel.set(options::KEEP, settings::Value::Bool(!on));
    }).key(options::KEEP);
    let mut body = col().w_full().gap(px(22.0))
        .child(keep)
        .child(block(k, "Folder", "Leave it empty for an Originals folder beside your scans. Pictures you put there show up under Open too.", folder_row(s, k, options::ORIGINALS_FOLDER, "Originals folder", layer)));
    let folder = options::resolved_originals_folder(&s.panel);
    let sum = OriginalsSummary::of(s);
    let exists = folder.exists();
    let reveal = folder.clone();
    let mut line = row().w_full().gap(px(12.0)).padding(px(14.0)).center_y().radius(px(10.0)).border(1.0, look(k).edge)
        .child(col().w(0.0).grow(1.0).gap(px(1.0))
            .child(text(sum.headline()).font(font(14.0, 500.0)).color(if sum.failed > 0 { k.c.danger.fg } else { k.c.text_base }).wrap().w_full())
            .child(text(crate::short_path(&folder)).font(font(13.0, 400.0)).color(k.c.text_muted).truncate().w_full()));
    line = line.child(button(k, Button::new("Show in folder").disabled(!exists).on_press(move |_: &mut State, tx: &mut Tx| {
        let _ = tx.reveal_path(&reveal);
    }), Style::Bordered, Size::Normal).key("reveal-originals"));
    body = body.child(line);
    if sum.failed > 0 {
        body = body.child(row().w_full().gap(px(8.0))
            .child(button(k, Button::new(format!("Retry failed ({})", sum.failed))
                .help("Write the failed originals to this folder again")
                .on_press(|s: &mut State| { crate::retry_failed_originals(s, None); }), Style::Primary, Size::Normal).key("retry-originals"))
            .child(button(k, Button::new("Save elsewhere…")
                .help("Choose another folder for the failed originals")
                .on_press(|_s: &mut State, tx: &mut Tx| {
                    let o = rune::FileDialogOptions { title: "Save failed originals in…".into(), ..Default::default() };
                    tx.open_folder(o, |s: &mut State, r, _: &mut Tx| match r {
                        Ok(Some(dir)) => crate::retry_failed_originals(s, Some(dir)),
                        Ok(None) => {}
                        Err(e) => s.status = format!("Couldn't open the folder picker: {e}"),
                    });
                }), Style::Bordered, Size::Normal).key("save-originals-elsewhere")));
    }
    body
}

/// What became of the originals of this session's scans.
#[derive(Default)]
pub(crate) struct OriginalsSummary {
    pub verified: usize,
    pub queued: usize,
    pub failed: usize,
    bytes: u64,
}

impl OriginalsSummary {
    pub(crate) fn of(s: &State) -> Self {
        let mut o = Self::default();
        for st in s.original_saves.values() {
            match st {
                crate::OriginalSaveState::Verified(r) => {
                    o.verified += 1;
                    o.bytes += r.bytes;
                }
                crate::OriginalSaveState::Queued => o.queued += 1,
                crate::OriginalSaveState::Failed(_) => o.failed += 1,
                crate::OriginalSaveState::Disabled => {}
            }
        }
        o
    }

    fn headline(&self) -> String {
        if self.verified + self.queued + self.failed == 0 {
            return "No originals saved since ShinScan was opened".into();
        }
        let mut parts = Vec::new();
        if self.verified > 0 {
            parts.push(format!("{} saved and verified ({:.1} MB)", self.verified, self.bytes as f64 / (1024.0 * 1024.0)));
        }
        if self.queued > 0 {
            parts.push(format!("{} saving", self.queued));
        }
        if self.failed > 0 {
            parts.push(format!("{} not saved", self.failed));
        }
        parts.join(", ")
    }

    /// For the bottom bar: nothing until there is something to say.
    pub(crate) fn short(&self) -> Option<&'static str> {
        match (self.failed, self.queued, self.verified) {
            (1.., _, _) => Some("Some originals were not saved"),
            (0, 1.., _) => Some("Saving originals…"),
            (0, 0, 1..) => Some("Originals saved and verified"),
            _ => None,
        }
    }
}

fn new_pages(s: &State, k: &Kit) -> El {
    let current = doc::shown(s).map(|p| crate::prefs::DefaultRecipe::from_page(&p.effective_opts(), &p.tone));
    let saved = s.default_recipe.as_ref();
    let same = current.is_some() && current.as_ref() == saved;
    let what = match saved {
        Some(d) => d.summary(),
        None => "The defaults of the document type ShinScan recognizes".into(),
    };
    let from = doc::selected_index(s).map_or("Use settings from this page".to_owned(), |i| format!("Use settings from page {}", i + 1));
    let mut actions = row().w_full().gap(px(8.0)).child(
        button(k, Button::new(if same { "These are in use".to_owned() } else { from })
            .disabled(current.is_none() || same)
            .help("New pages then start with this page's crop, clean-up, light and color, and layout")
            .on_press(|s: &mut State| {
                if let Some(p) = doc::shown(s) {
                    s.default_recipe = Some(crate::prefs::DefaultRecipe::from_page(&p.effective_opts(), &p.tone));
                }
            }), Style::Bordered, Size::Normal).key("save-default-recipe"),
    );
    if saved.is_some() {
        actions = actions.child(button(k, Button::new("Restore defaults").on_press(|s: &mut State| s.default_recipe = None), Style::Quiet, Size::Normal).key("clear-default-recipe"));
    }
    let mut body = col().w_full().gap(px(16.0))
        .child(row().w_full().gap(px(12.0)).padding(px(14.0)).center_y().radius(px(10.0)).border(1.0, look(k).edge)
            .child(rune::icon(&icons::SLIDERS, px(18.0)).color(k.c.text_muted))
            .child(col().w(0.0).grow(1.0).gap(px(1.0))
                .child(text("New pages start with").font(font(13.0, 400.0)).color(k.c.text_muted))
                .child(text(what).font(font(14.0, 500.0)).color(k.c.text_base).wrap().w_full())))
        .child(actions);
    if current.is_none() {
        body = body.child(hint(k, "Set up a page the way you like, then come back here to make it the starting point."));
    }
    body
}

fn shortcuts(s: &State, k: &Kit) -> El {
    let l = look(k);
    let mut body = col().w_full().gap(px(20.0));
    let mut header_row = row()
        .w_full()
        .center_y()
        .gap(px(12.0))
        .child(
            text("Click any shortcut to record a new key combination. Press Backspace to clear, or Esc to cancel.")
                .font(font(13.0, 400.0))
                .color(k.c.text_muted)
                .wrap()
                .w(0.0)
                .grow(1.0),
        );
    if s.shortcuts.is_customized() {
        header_row = header_row.child(
            button(
                k,
                Button::new("Reset to defaults").on_press(|s: &mut State| s.shortcuts.reset_all()),
                Style::Bordered,
                Size::Small,
            )
            .key("shortcuts-reset"),
        );
    }
    body = body.child(header_row);

    for group_name in ["Scan and files", "Pages and editing", "View"] {
        let mut c = col()
            .w_full()
            .child(text(group_name).font(font(13.0, 600.0)).color(k.c.text_base).pb(px(4.0)).role("heading"));
        for cmd in CommandId::ALL.into_iter().filter(|cmd| cmd.group() == group_name) {
            let recorder = ShortcutRecorder::new(
                format!("shortcut-{}", cmd.id()),
                s.shortcuts.recorder(cmd),
                move |s: &mut State| s.shortcuts.recorder_mut(cmd),
            )
            .label(cmd.label())
            .width(px(188.0))
            .on_change(move |s: &mut State, next, _: &mut Tx| s.shortcuts.set_binding(cmd, next))
            .error_message(|err, proposed| match (err, proposed) {
                (rune::ShortcutError::Conflict, Some(sc)) => format!("{} is already used by another command.", sc),
                _ => rune_kit::shortcut_error_message(err, proposed),
            })
            .build(k);
            c = c.child(
                row()
                    .w_full()
                    .min_h(px(42.0))
                    .py(px(4.0))
                    .gap(px(12.0))
                    .center_y()
                    .border_sides([0.0, 0.0, 1.0, 0.0], l.line)
                    .child(text(cmd.label()).font(font(14.0, 400.0)).color(l.soft).truncate().w(0.0).grow(1.0))
                    .child(recorder),
            );
        }
        body = body.child(c);
    }

    let mut tools = col()
        .w_full()
        .child(text("Tools and navigation").font(font(13.0, 600.0)).color(k.c.text_base).pb(px(4.0)).role("heading"));
    for (what, keys) in TOOL_SHORTCUTS {
        tools = tools.child(
            row()
                .w_full()
                .h(px(36.0))
                .gap(px(12.0))
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], l.line)
                .child(text(what).font(font(14.0, 400.0)).color(l.soft).truncate().w(0.0).grow(1.0))
                .child(text(keys).font(font(13.0, 400.0)).color(k.c.text_muted)),
        );
    }
    body.child(tools)
}

/// The version, updates, the author and the project page.
fn about_page(s: &State, k: &Kit) -> El {
    let l = look(k);
    let line = |name: &'static str, value: El| {
        row().w_full().min_h(px(52.0)).gap(px(12.0)).center_y().border_sides([0.0, 0.0, 1.0, 0.0], l.line)
            .child(text(name).font(font(14.0, 500.0)).color(k.c.text_base).w(0.0).grow(1.0))
            .child(value)
    };
    let value = |t: &'static str| text(t).font(font(14.0, 400.0)).color(k.c.text_muted);
    let project = Button::new("Open on GitHub")
        .help(env!("CARGO_PKG_REPOSITORY"))
        .on_press(|s: &mut State, tx: &mut Tx| {
            if let Err(e) = tx.open_url(env!("CARGO_PKG_REPOSITORY")) {
                s.status = format!("Couldn't open the project page: {e}");
            }
        });
    let mut update_ctl = row().gap(px(10.0)).center_y()
        .child(text(s.updater.status_label()).font(font(13.0, 400.0)).color(k.c.text_muted).key("about-update-status"));
    if s.updater.can_install() {
        update_ctl = update_ctl.child(
            button(
                k,
                Button::new("Restart to update")
                    .on_press(|s: &mut State| crate::install_update(s)),
                Style::Primary,
                Size::Small,
            )
            .key("about-update-install"),
        );
    } else if s.updater.can_check() {
        update_ctl = update_ctl.child(
            button(
                k,
                Button::new("Check for updates")
                    .on_press(|s: &mut State| crate::check_for_updates(s)),
                Style::Bordered,
                Size::Small,
            )
            .key("about-update-check"),
        );
    }
    col().w_full().gap(px(18.0))
        .child(row().w_full().gap(px(16.0)).center_y()
            .child(crate::ui::logo(px(72.0)).a11y_hidden())
            .child(col().w(0.0).grow(1.0).gap(px(2.0))
                .child(text("ShinScan").font(font(20.0, 600.0)).color(k.c.text_base))
                .child(text("Scan, clean up and export paper, cards and photos.").font(font(14.0, 400.0)).color(k.c.text_muted).wrap().w_full())))
        .child(col().w_full()
            .child(line("Version", value(env!("CARGO_PKG_VERSION")).key("about-version")))
            .child(line("Updates", update_ctl))
            .child(line("Author", value(env!("CARGO_PKG_AUTHORS"))))
            .child(line("Project", button(k, project, Style::Bordered, Size::Normal).key("about-project"))))
}

/// The Settings button in the bottom bar.
pub(crate) fn trigger(k: &Kit) -> El {
    button(k, Button::new("Settings").leading_with(|c| rune::icon(&icons::SLIDERS, px(15.0)).color(c)).help("Appearance, saving, originals, shortcuts and version").on_press(open), Style::Quiet, Size::Small)
        .key("settings-trigger")
}
