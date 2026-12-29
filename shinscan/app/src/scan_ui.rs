//! The next scan: the scanner button in the top bar with its settings, and the first-scan
//! screen the canvas shows before there is a page. Both are made of the same controls.

use rune::{El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::{Button, IconButton, IconButtonVariant, Kit, Popover, Select, TextInput, glyphs};
use shinscan_devices::Source;
use shinscan_settings as settings;

use crate::chrome::{Size, Style, button, caption, font, hline, look, px, switch_row};
use crate::page_state::OpenMenu;
use crate::ui::hint;
use crate::{Busy, LENS, State, current_source, device, icons, jobs, options, select_device, start_scan};

/// The detail choices people pick from, and what each is good for. Everything else the scanner
/// offers is under "Other resolutions". Below 300 dpi little time is saved (an HP OfficeJet 5200
/// needs 22 s at 200 and at 300 dpi, 13 s at 150), and Export can make a file smaller afterwards.
const DETAIL: [u32; 3] = [300, 600, 1200];

fn use_for(dpi: u32) -> &'static str {
    match dpi {
        300 => "Documents",
        600 => "Fine print, photos",
        1200 => "Stamps, small photos",
        1201.. => "Slides and negatives",
        // One in between: the usual ones around it say what they are for.
        _ => "",
    }
}

fn dpi_of(label: &str) -> Option<u32> {
    label.split_whitespace().next()?.parse().ok()
}

/// The rows to show out of what the scanner offers: the usual ones, or its four finest when it
/// has fewer than two of those (film). A single one left over is a row too, not a list of one.
/// They do not depend on what is chosen, so choosing never moves them. Returns choice indices.
fn detail_rows_of(names: &[String]) -> Vec<usize> {
    let usual = |i: &usize| dpi_of(&names[*i]).is_some_and(|d| DETAIL.contains(&d));
    let mut rows: Vec<usize> = (0..names.len()).filter(usual).collect();
    if rows.len() < 2 {
        rows = (names.len().saturating_sub(4)..names.len()).collect();
    }
    if names.len() == rows.len() + 1 {
        rows = (0..names.len()).collect();
    }
    rows.sort_by_key(|&i| dpi_of(&names[i]));
    rows
}

/// A choice with a name and a note on one line.
const ROW_H: f32 = 44.0;

fn finding(s: &State) -> bool {
    s.caps.is_none() && matches!(s.busy, Busy::Discovering | Busy::Opening)
}

/// The first search, or connecting to another scanner: the controls are about to appear, so
/// their outline is shown. Looking again after finding nothing keeps the screen as it is.
fn outlined(s: &State) -> bool {
    finding(s) && !s.no_scanner
}

fn find_scanners(s: &mut State) {
    if s.busy == Busy::Idle {
        s.busy = Busy::Discovering;
        s.status = "Looking for scanners…".into();
        jobs::discover();
    }
}

fn menu_open(s: &State) -> bool {
    matches!(s.menu, OpenMenu::Scan | OpenMenu::Device)
}

/// The empty canvas has the menu's source and detail too. Of the two, a list opens in the menu
/// while that is open.
fn spot(s: &State, on_canvas: bool) -> settings::Spot {
    if on_canvas { settings::Spot { key: "first.", live: !menu_open(s) } } else { settings::Spot::ONLY }
}

/// The scanner button: which scanner, how it will scan, and all of its settings when pressed.
pub(crate) fn scanner_button(s: &State, k: &Kit, layer: &mut Vec<El>, w: f32) -> El {
    let l = look(k);
    let open = menu_open(s);
    let (name, summary) = match (device(s), s.busy == Busy::Discovering) {
        (Some(d), _) if s.caps.is_none() && s.busy == Busy::Opening => (d.name(), "Connecting…".to_owned()),
        (Some(d), _) if s.caps.is_none() => (d.name(), "Not connected".into()),
        (Some(d), _) => (d.name(), options::summary(&s.panel).replace(" · ", ", ")),
        (None, true) => ("Finding scanners…".into(), "USB and network".into()),
        (None, false) if s.busy == Busy::Opening => ("Connecting…".into(), "USB and network".into()),
        (None, false) => ("No scanner found".into(), "Connect one, or open files".into()),
    };
    let dot = if finding(s) {
        rune_kit::Loader::new().size(px(12.0)).essential(true).build(k)
    } else {
        let on = s.caps.is_some();
        let green = rune::color::hex(if k.dark { "#34d399" } else { "#059669" }).unwrap();
        row().w(px(12.0)).center().child(rune::el().w(px(8.0)).h(px(8.0)).radius(px(4.0)).fill(if on { green } else { k.c.text_faint }))
    };
    let mut face = row().w_full().gap(px(10.0)).center_y().child(dot.a11y_hidden());
    if finding(s) {
        face = face.key("scanner-loading");
    }
    let face = face
        .child(
            col().w(0.0).grow(1.0)
                .child(text(name.clone()).font(font(13.0, 500.0).lh(px(17.0))).color(k.c.text_base).truncate())
                .child(text(summary.clone()).font(font(12.0, 400.0).lh(px(15.0))).color(k.c.text_muted).truncate()),
        )
        .child(rune::icon(&glyphs::CHEVRON_DOWN, px(14.0)).color(k.c.text_muted));
    let trigger = row()
        .w(w)
        .h(px(40.0))
        .px(px(12.0))
        .center_y()
        .radius(px(9.0))
        .fill(if open { l.raised } else { l.popover })
        .border(1.0, if open { l.edge_strong } else { l.edge })
        .hover_fill(l.raised)
        .hover_border(l.edge_strong)
        .focusable(true)
        .role("button")
        .label(format!("Scanner and scan settings: {name}, {summary}"))
        .on_press(|s: &mut State| s.menu = if menu_open(s) { OpenMenu::None } else { OpenMenu::Scan })
        .child(face);
    let trigger = k.focus_ring(k.apply_interaction_motion(trigger), 2.0, 2.0);
    // Lists opened from inside must land above the popover.
    let mut above = Vec::new();
    let body = if open { menu_body(s, k, &mut above) } else { col() };
    let mut rounder = k.clone();
    rounder.radius.md = px(14.0);
    let el = Popover::new("scan-menu")
        .placement(rune_kit::Placement::BottomStart)
        .gutter(px(6.0))
        .width(px(380.0))
        .padding(0.0)
        .label("Scan settings")
        .surface_fill(l.popover)
        .trigger(trigger)
        .open(open)
        .close_on_escape(true)
        .on_close(|s: &mut State| {
            if s.menu == OpenMenu::Scan && !s.panel.picking() {
                s.menu = OpenMenu::None;
            }
        })
        .child(body)
        .build(&rounder, layer);
    layer.append(&mut above);
    el
}

fn section(k: &Kit, name: &str, body: El) -> El {
    col().w_full().gap(px(8.0)).child(caption(k, name)).child(body)
}

fn menu_body(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut scanner_block = col().w_full().gap(px(8.0)).child(scanner_picker(s, k, layer));
    if s.manual_scanner_open {
        scanner_block = scanner_block.child(manual_scanner_panel(s, k));
    }
    let mut body = col().w_full().padding(px(18.0)).gap(px(16.0)).child(section(k, "Scanner", scanner_block));
    if s.caps.is_some() {
        body = body.child(section(k, "Source", source(s, k, layer, false))).child(section(k, "Detail", detail(s, k, layer, false)));
        if let Some(more) = more(s, k, layer) {
            body = body.child(more);
        }
    } else if outlined(s) {
        body = body.child(skeleton(k));
    } else {
        body = body.child(hint(k, "Check the cable or the network, then look for scanners again. You can still open images and PDFs."));
    }
    let footer = row().w_full().h(px(60.0)).px(px(18.0)).gap(px(8.0)).center_y()
        .child(
            button(
                k,
                Button::new("Copy diagnostics")
                    .help("Copy sanitized scanner capabilities and route report to clipboard")
                    .on_press(|s: &mut State, tx: &mut Tx| crate::copy_scanner_diagnostics(s, tx)),
                Style::Text,
                Size::Small,
            )
            .key("copy-scanner-diagnostics"),
        )
        .child(col().grow(1.0))
        .child(
            button(k, Button::new("Done").on_press(|s: &mut State| s.menu = OpenMenu::None), Style::Bordered, Size::Normal).key("scan-menu-done"),
        );
    col().w_full().min_h(0.0).shrink()
        .child(rune_kit::popover::fit_scroll(body))
        .child(hline(k))
        .child(footer)
}

fn add_manual_scanner(s: &mut State) {
    let entry = s.manual_scanner_input.text.trim().trim_end_matches('/').to_owned();
    if entry.is_empty() {
        return;
    }
    if !s.manual_scanners.iter().any(|existing| existing.eq_ignore_ascii_case(&entry)) {
        s.manual_scanners.push(entry);
        jobs::set_manual_scanners(&s.manual_scanners);
    }
    s.manual_scanner_input.text.clear();
    find_scanners(s);
}

fn manual_scanner_panel(s: &State, k: &Kit) -> El {
    let l = look(k);
    let fk = settings::fields(k);
    let input = TextInput::new(&s.manual_scanner_input)
        .label("Network scanner IP address or eSCL URL")
        .placeholder("192.168.1.50 or https://…/eSCL")
        .width(None)
        .on_edit(|s: &mut State| &mut s.manual_scanner_input)
        .on_key(|s: &mut State, e: &KeyEvent, _: &mut Tx| {
            if e.key == Key::Enter {
                add_manual_scanner(s);
                true
            } else {
                false
            }
        })
        .build(&fk)
        .key("manual-scanner-input");
    let add_btn = button(
        k,
        Button::new("Add")
            .disabled(s.manual_scanner_input.text.trim().is_empty())
            .on_press(add_manual_scanner),
        Style::Bordered,
        Size::Normal,
    )
    .key("manual-scanner-add");
    let mut box_col = col()
        .key("manual-scanner-panel")
        .w_full()
        .padding(px(10.0))
        .gap(px(8.0))
        .radius(px(9.0))
        .fill(k.c.bg_base)
        .border(1.0, l.edge)
        .child(text("Add network scanner by IP or eSCL URL").font(font(12.0, 500.0)).color(k.c.text_muted))
        .child(row().w_full().gap(px(8.0)).center_y().child(col().w(0.0).grow(1.0).child(input)).child(add_btn));
    for (idx, addr) in s.manual_scanners.iter().enumerate() {
        let addr_remove = addr.clone();
        let rm = IconButton::new(&glyphs::CLOSE)
            .variant(IconButtonVariant::Ghost)
            .label(format!("Remove {addr}"))
            .size_px(px(24.0), px(24.0))
            .on_press(move |s: &mut State| {
                s.manual_scanners.retain(|e| e != &addr_remove);
                jobs::set_manual_scanners(&s.manual_scanners);
                find_scanners(s);
            })
            .build(k)
            .key(format!("manual-scanner-rm-{idx}"));
        box_col = box_col.child(
            row()
                .w_full()
                .gap(px(6.0))
                .center_y()
                .child(text(addr.clone()).font(font(12.0, 400.0)).color(k.c.text_base).truncate().w(0.0).grow(1.0))
                .child(rm),
        );
    }
    box_col
}

/// Which scanner, and the search for scanners.
fn scanner_picker(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let picker = if s.devices.is_empty() {
        row().w_full().h(px(settings::CONTROL_H)).px(px(settings::FIELD_PAD)).center_y()
            .radius(px(settings::CONTROL_RADIUS)).fill(k.c.bg_base).border(1.0, look(k).edge)
            .child(text(if finding(s) { "Finding scanners…" } else { "No scanner found" }).font(font(14.0, 400.0)).color(k.c.text_muted).truncate())
    } else {
        // By number: two scanners can have the same name.
        let options = s.devices.iter().enumerate().map(|(i, d)| rune_kit::SelectOption::new(i.to_string(), d.name()));
        let select = Select::options("device", options)
            .label("Scanner")
            .current(s.device.map(|i| i.to_string()).as_deref())
            .open(s.menu == OpenMenu::Device)
            .on_toggle(|s: &mut State| s.menu = if s.menu == OpenMenu::Device { OpenMenu::Scan } else { OpenMenu::Device })
            .on_close(|s: &mut State| if s.menu == OpenMenu::Device { s.menu = OpenMenu::Scan })
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                s.menu = OpenMenu::Scan;
                if let Some(i) = picked.parse().ok().filter(|&i| i < s.devices.len() && s.device != Some(i) && s.busy == Busy::Idle) {
                    select_device(s, i);
                }
            });
        settings::dropdown(select, &settings::fields(k), layer)
    };
    let add_manual = IconButton::new(&glyphs::PLUS)
        .variant(IconButtonVariant::Ghost)
        .label("Add network scanner by IP or URL")
        .help("Add a network scanner by IP address or eSCL URL")
        .size_px(px(settings::CONTROL_H), px(settings::CONTROL_H))
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.manual_scanner_open = !s.manual_scanner_open;
            if s.manual_scanner_open {
                tx.focus_when_shown_in("manual-scanner-input", "input", false);
            }
        })
        .build(k)
        .radius(px(settings::CONTROL_RADIUS))
        .key("toggle-manual-scanner");
    let refresh = IconButton::new(&icons::REFRESH)
        .variant(IconButtonVariant::Ghost)
        .label("Refresh scanners")
        .help("Look for USB and network scanners again")
        .size_px(px(settings::CONTROL_H), px(settings::CONTROL_H))
        .disabled(s.busy != Busy::Idle)
        .on_press(find_scanners)
        .build(k).radius(px(settings::CONTROL_RADIUS)).key("refresh-scanners");
    row().w_full().gap(px(6.0)).center_y().child(col().w(0.0).grow(1.0).child(picker)).child(add_manual).child(refresh)
}

/// One of several rows to choose from. On the grey canvas it brings its own background.
fn choice_row(k: &Kit, key: String, on: bool, on_canvas: bool, label: String, choose: impl Fn(&mut State) + 'static) -> El {
    let l = look(k);
    let (fill, edge) = if on_canvas { (l.popover, l.edge_strong) } else { (rune::Color::TRANSPARENT, l.edge) };
    row()
        .key(key)
        .w_full()
        .h(px(ROW_H))
        .px(px(settings::FIELD_PAD))
        .gap(px(10.0))
        .center_y()
        .radius(px(settings::CONTROL_RADIUS))
        .border(1.0, if on { k.c.text_muted } else { edge })
        .fill(if on { l.selected } else { fill })
        .hover_fill(if on { l.selected } else { l.raised })
        .focusable(true)
        .role("radio")
        .checked(on)
        .label(label)
        .on_press(choose)
}

/// Glass, feeder or film, with what the scanner will read and what its feeder sees.
fn source(s: &State, k: &Kit, layer: &mut Vec<El>, on_canvas: bool) -> El {
    col().w_full().gap(px(8.0)).child(short_switch(s, k, options::SOURCE, "Source", layer, on_canvas)).child(area_readout(s, k))
}

/// Capture extent comes from the scanner, never from a detected page edge.
pub(crate) fn scan_area(s: &State) -> Option<String> {
    let caps = s.caps.as_ref()?;
    let source = options::current_source(&s.panel, caps)?;
    if matches!(source.source, Source::Adf | Source::AdfDuplex) {
        return Some("Full sheet".into());
    }
    let label = if source.source == Source::Film { "Film holder" } else { "Full flatbed" };
    let (w, h) = source.max_area_mm;
    let mm = |v: f32| (v * 10.0).round() / 10.0;
    Some(format!("{label} · {} × {} mm", mm(w), mm(h)))
}

fn area_readout(s: &State, k: &Kit) -> El {
    let area = text(scan_area(s).unwrap_or_default()).key("scan-area")
        .font(font(12.0, 400.0)).color(k.c.text_muted)
        .help("Area read by the scanner. Set the output paper size in Page layout.");
    // Only the right edge changes when the sensor responds. The area label
    // keeps the line at its final height even before the first reading.
    let mut line = row().w_full().center_y().child(area).child(col().grow(1.0));
    if let Some(message) = s.feeder.label().filter(|_| crate::feeder_chosen(s)) {
        line = line.child(text(message).key("feeder-status").font(font(12.0, 400.0)).color(k.c.text_base)
            .live_region(rune::LiveRegion::Polite));
    }
    // The old ADF status must disappear on the same frame as the source changes.
    line.instant_changes()
}

/// How big a scan at `dpi` is, in megapixels.
fn megapixels(s: &State, dpi: u32) -> Option<f32> {
    let caps = s.caps.as_ref()?;
    let sc = options::current_source(&s.panel, caps)?;
    let extent = crate::scan_request(s, caps).and_then(|r| r.area_mm).map_or(sc.max_area_mm, |a| (a[2], a[3]));
    let (w, h) = shinscan_devices::pixels(extent, dpi);
    Some(w as f32 * h as f32 / 1e6)
}

/// How fine to scan, by what it is good for, with the time it takes once that is known.
/// On the grey canvas the rows bring their own background.
fn detail(s: &State, k: &Kit, layer: &mut Vec<El>, on_canvas: bool) -> El {
    let l = look(k);
    let names = s.panel.choices(options::RES);
    let chosen = s.panel.get::<usize>(options::RES).unwrap_or(usize::MAX);
    let rows = detail_rows_of(names);
    let time_at = |dpi| megapixels(s, dpi).and_then(|mp| crate::scan_time(s, mp)).unwrap_or_default();
    let note = |time: String| text(time).font(font(12.0, 400.0)).color(k.c.text_muted).a11y_hidden();
    let mut list = col().w_full().gap(px(6.0)).role("radiogroup").label("Detail");
    for &i in &rows {
        let Some(dpi) = dpi_of(&names[i]) else { continue };
        let on = i == chosen;
        let time = time_at(dpi);
        let label = [&format!("{dpi} dpi"), use_for(dpi), &time].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ");
        let line = choice_row(k, format!("detail-{dpi}"), on, on_canvas, label, move |s: &mut State| {
            if s.panel.get::<usize>(options::RES) != Some(i) {
                s.panel.set(options::RES, settings::Value::Choice(i));
            }
        })
            .child(text(format!("{dpi} dpi")).font(font(14.0, 600.0)).color(k.c.text_base).w(px(68.0)).a11y_hidden())
            .child(text(use_for(dpi)).font(font(13.0, 400.0)).color(if on { k.c.text_base } else { l.soft }).truncate().w(0.0).grow(1.0).a11y_hidden())
            .child(note(time));
        list = list.child(k.focus_ring(k.apply_interaction_motion(line), 2.0, 2.0));
    }
    if names.len() > rows.len() {
        let mut f = settings::fields(k);
        let mut rest = settings::Rest { name: "Other resolutions", shown: &rows, note: None };
        if let Some(dpi) = names.get(chosen).filter(|_| !rows.contains(&chosen)).and_then(|n| dpi_of(n)) {
            // It holds the choice: it looks like the chosen row.
            f.c.bg_base = l.selected;
            f.elevation = f.elevation.with_input(vec![rune::Shadow { spread: 1.0, inset: true, color: k.c.text_muted, ..Default::default() }]);
            rest.note = Some(note(time_at(dpi)));
        }
        list = list.child(settings::rest_dropdown(&s.panel, LENS, options::RES, rest, spot(s, on_canvas), &f, layer).h(px(ROW_H)));
    }
    let mp = chosen_mp(s);
    if mp > 60.0 {
        // Measured on whole color pages: the window itself, and 18 bytes a pixel at the busiest moment.
        list = list.child(hint(k, format!("A very large scan: cleaning it can take {:.1} GB of memory.", 0.2 + mp * 18.0 / 1000.0)));
    }
    list
}

fn chosen_mp(s: &State) -> f32 {
    crate::chosen_dpi(s).and_then(|d| megapixels(s, d)).unwrap_or(0.0)
}

/// What only some scanners or scans need: bit depth, the feeder's switches.
fn more(s: &State, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let mut any = false;
    let mut body = col().w_full().gap(px(14.0));
    if s.panel.choices(options::BITS).len() > 1 {
        any = true;
        body = body.child(section(k, "Bit depth", short_switch(s, k, options::BITS, "Bit depth", layer, false)));
    }
    if crate::feeder_chosen(s) {
        any = true;
        let flip = |id: &'static str| move |s: &mut State| {
            let on = s.panel.get::<bool>(id).unwrap_or(false);
            s.panel.set(id, settings::Value::Bool(!on));
        };
        let on = |id: &str| s.panel.get::<bool>(id).unwrap_or(false);
        body = body.child(
            col().w_full()
                .child(switch_row(k, "Start when paper is loaded", "Scans as soon as pages are in the feeder", on(options::AUTO_FEED), flip(options::AUTO_FEED)).key(options::AUTO_FEED))
                .child(switch_row(k, "Leave out blank pages", "Their originals are still kept", on(options::SKIP_BLANK), flip(options::SKIP_BLANK)).key(options::SKIP_BLANK)),
        );
    }
    any.then_some(body)
}

/// The controls' outline while the scanner is being found, at the height they will have.
fn skeleton(k: &Kit) -> El {
    let bar = |h: f32| rune_kit::Skeleton::new().height(px(h)).radius(px(9.0)).build(k);
    let word = |w: f32, h: f32| col().h(px(h)).justify_center().child(rune_kit::Skeleton::new().width(px(w)).height(px(11.0)).radius(px(4.0)).build(k));
    let mut rows = col().w_full().gap(px(6.0));
    // The usual ones and "Other resolutions".
    for _ in 0..DETAIL.len() + 1 {
        rows = rows.child(bar(ROW_H));
    }
    col().key("capture-skeleton").w_full().gap(px(16.0))
        .child(col().w_full().gap(px(8.0)).child(word(52.0, 18.0)).child(bar(settings::CONTROL_H)).child(word(170.0, 17.0)))
        .child(col().w_full().gap(px(8.0)).child(word(44.0, 18.0)).child(rows))
}

/// A scanner choice as a switch with short names ("Flatbed", "Feeder", "Film"), the full name
/// in each one's hover text. More choices than fit side by side: a list.
fn short_switch(s: &State, k: &Kit, id: &'static str, title: &str, layer: &mut Vec<El>, on_canvas: bool) -> El {
    let p = &s.panel;
    let names = p.choices(id);
    let short = |n: &str| -> String {
        match n {
            "Film / transparency" => "Film".into(),
            "Black & white" => "B&W".into(),
            "ADF" => "Feeder".into(),
            "ADF (2-sided)" => "Feeder, 2-sided".into(),
            n if id == options::BITS => format!("{n}-bit"),
            n => n.into(),
        }
    };
    if names.len() > 3 {
        return settings::choice_at(p, LENS, id, spot(s, on_canvas), k, layer);
    }
    let shown: Vec<String> = names.iter().map(|n| short(n)).collect();
    let tips: Vec<_> = names.iter().zip(&shown).map(|(name, label)| match name.as_str() {
        "ADF" => Some("Automatic document feeder"),
        "ADF (2-sided)" => Some("Automatic document feeder, both sides"),
        "Flatbed" => Some("Place the original on the scanner glass"),
        _ if label != name => Some(name.as_str()),
        _ => None,
    }).collect();
    settings::segments(k, title, &shown, p.get::<usize>(id), &tips, move |s: &mut State, x| {
        // Re-clicking the current source must not reset dpi or restart its sensor.
        if s.panel.get::<usize>(id) != Some(x) {
            s.panel.set(id, settings::Value::Choice(x));
        }
    }).key(id)
}

/// The canvas before there is a page: what to do, how to scan it, and the two ways to start.
/// Finding a scanner shows the same block with the controls still to come, so nothing moves
/// when it answers. Looking again after finding none changes the button only.
pub(crate) fn first_scan(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let source = current_source(s);
    let (title, note) = if outlined(s) {
        ("Looking for scanners…", "You can open images and PDFs in the meantime.")
    } else if s.caps.is_none() && s.busy == Busy::Opening {
        ("Scanner found", "Connecting to it. You can open images and PDFs in the meantime.")
    } else if s.caps.is_none() && device(s).is_some() {
        ("Scanner not connected", "Check that it is on and connected, or open images and PDFs.")
    } else if s.caps.is_none() {
        ("No scanner found", "Check the cable or the network, or open images and PDFs.")
    } else {
        match source {
            Some(Source::Adf | Source::AdfDuplex) => ("Load pages in the feeder", "Printed side up, first page on top, then scan."),
            Some(Source::Film) => ("Place film in the holder", "Then scan. Frames are found and cropped for you."),
            _ => ("Place a page on the glass", "Lay it face down in the marked corner, then scan."),
        }
    };
    let mut head = row().w_full().gap(px(12.0)).center_y();
    if outlined(s) {
        head = head.key("loading-silhouette").child(rune_kit::Loader::new().size(px(20.0)).essential(true).build(k));
    }
    let head = head.child(text(title).font(font(26.0, 600.0).lh(px(34.0))).color(k.c.text_base).role("heading").wrap().shrink());
    let mut body = col().key("first-scan").w_full().gap(px(18.0)).px(px(4.0))
        .child(col().w_full().gap(px(6.0)).child(head)
            .child(text(note).font(font(14.0, 400.0)).color(look(k).soft).wrap().w_full()));
    if s.caps.is_some() {
        body = body
            .child(section(k, "Source", self::source(s, k, layer, true)))
            .child(section(k, "Detail", detail(s, k, layer, true)));
    } else if outlined(s) {
        body = body.child(skeleton(k));
    }
    let feeder = matches!(source, Some(Source::Adf | Source::AdfDuplex));
    let first = if s.caps.is_none() && !outlined(s) {
        let again = Button::new(match s.busy {
            Busy::Discovering => "Looking…",
            Busy::Opening => "Connecting…",
            _ => "Look again",
        });
        // Not faded and still focused while it works; `find_scanners` ignores further presses.
        let again = if finding(s) {
            let kit = k.clone();
            again.leading_with(move |ink| rune_kit::Loader::new().size(px(16.0)).color(ink).essential(true).build(&kit))
        } else {
            again.icon(&icons::REFRESH)
        };
        button(k, again.on_press(find_scanners), Style::Primary, Size::Big).key("look-again")
    } else {
        button(k, Button::new(if feeder { "Scan pages" } else { "Scan page" }).icon(&icons::SCAN).shortcut("Ctrl+Enter")
            .disabled(s.caps.is_none() || s.busy != Busy::Idle)
            .on_press(|s: &mut State| start_scan(s)), Style::Primary, Size::Big).key("first-scan-start")
    };
    let open = button(k, Button::new("Open scan or file").icon(&glyphs::FOLDER_OPEN).shortcut("Ctrl+O")
        .on_press(crate::earlier::show), Style::Bordered, Size::Big).key("first-scan-open");
    let actions = row().w_full().gap(px(10.0)).child(first.w(0.0).grow(1.0)).child(open.w(0.0).grow(1.0));
    let body = body.child(col().w_full().gap(px(12.0)).child(actions)
        .child(text("You can also drag images and PDFs anywhere on this window.").font(font(13.0, 400.0)).color(look(k).soft).wrap().w_full()));
    col().w_full().grow(1.0).min_h(0.0).center().py(px(12.0))
        .child(col().w_full().max_w(px(448.0)).min_h(0.0).shrink().child(rune_kit::popover::fit_scroll(body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(d: &[u32]) -> Vec<String> {
        d.iter().map(|d| format!("{d} dpi")).collect()
    }

    #[test]
    fn detail_shows_the_usual_choices() {
        let n = names(&[75, 100, 150, 200, 300, 600, 1200]);
        assert_eq!(detail_rows_of(&n), [4, 5, 6]);
        // One left over needs no list.
        assert_eq!(detail_rows_of(&names(&[200, 300, 600, 1200])), [0, 1, 2, 3]);
    }

    #[test]
    fn detail_never_comes_up_empty() {
        assert_eq!(detail_rows_of(&names(&[1200, 2400, 3200, 4800, 6400])), [0, 1, 2, 3, 4]);
        assert_eq!(detail_rows_of(&names(&[300])), [0]);
        assert!(detail_rows_of(&[]).is_empty());
    }
}
