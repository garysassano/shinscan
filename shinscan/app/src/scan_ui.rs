//! The next scan: the scanner button in the top bar with its settings, and the first-scan
//! screen the canvas shows before there is a page. Both are made of the same controls.

use rune::{El, Tx, col, row, text};
use rune_kit::{Button, IconButton, IconButtonVariant, Kit, Popover, Select, glyphs};
use shinscan_devices::{Device, Source};
use shinscan_settings as settings;

use crate::chrome::{Style, button, caption, font, hline, look, px, switch_row};
use crate::page_state::{ActiveModal, OpenMenu, open_modal};
use crate::ui::hint;
use crate::{Busy, LENS, State, current_source, device, doc, icons, jobs, options, select_device, start_scan};

/// The detail choices people pick from, and what each is good for. Everything else the scanner
/// offers is in "All resolutions".
const DETAIL: [u32; 4] = [150, 300, 600, 1200];

fn use_for(dpi: u32) -> &'static str {
    match dpi {
        0..=150 => "Quick copy",
        151..=300 => "Documents",
        301..=600 => "Fine print, photos",
        601..=1200 => "Stamps, small photos",
        _ => "Slides and negatives",
    }
}

fn dpi_of(label: &str) -> Option<u32> {
    label.split_whitespace().next()?.parse().ok()
}

/// The rows to show out of what the scanner offers: the usual ones, or its four finest when it
/// has fewer than two of those (film), and always the chosen one. Returns choice indices.
fn detail_rows_of(names: &[String], chosen: usize) -> Vec<usize> {
    let usual = |i: &usize| dpi_of(&names[*i]).is_some_and(|d| DETAIL.contains(&d));
    let mut rows: Vec<usize> = (0..names.len()).filter(usual).collect();
    if rows.len() < 2 {
        rows = (names.len().saturating_sub(4)..names.len()).collect();
    }
    if chosen < names.len() && !rows.contains(&chosen) {
        rows.push(chosen);
    }
    rows.sort_by_key(|&i| dpi_of(&names[i]));
    rows
}

fn finding(s: &State) -> bool {
    s.caps.is_none() && matches!(s.busy, Busy::Discovering | Busy::Opening)
}

fn find_scanners(s: &mut State) {
    if s.busy == Busy::Idle {
        s.busy = Busy::Discovering;
        s.status = "Looking for scanners…".into();
        jobs::discover();
    }
}

fn menu_open(s: &State) -> bool {
    matches!(s.menu, OpenMenu::Scan | OpenMenu::Device | OpenMenu::Purpose)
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
    let mut body = col().w_full().padding(px(18.0)).gap(px(16.0)).child(section(k, "Scanner", scanner_picker(s, k, layer)));
    if s.caps.is_some() {
        body = body.child(section(k, "Source", source(s, k, layer))).child(section(k, "Detail", detail(s, k, layer, false)));
        if let Some(more) = more(s, k, layer) {
            body = body.child(more);
        }
    } else if finding(s) {
        body = body.child(skeleton(k));
    } else {
        body = body.child(hint(k, "Check the cable or the network, then look for scanners again. You can still open images and PDFs."));
    }
    // The quiet button's own padding brings its words in line with the rows above.
    let mut footer = row().w_full().h(px(60.0)).pl(px(8.0)).pr(px(18.0)).gap(px(8.0)).center_y();
    if s.caps.is_some() {
        footer = footer.child(
            button(k, Button::new("Save as preset…").help("Keep this source and detail under a name")
                .on_press(|s: &mut State| open_modal(s, ActiveModal::SavePreset(rune::TextEdit::new("")))), Style::Quiet, 34.0, 10.0)
                .key("save-scan-preset"),
        );
    }
    let footer = footer.child(col().grow(1.0)).child(
        button(k, Button::new("Done").on_press(|s: &mut State| s.menu = OpenMenu::None), Style::Bordered, 36.0, 16.0).key("scan-menu-done"),
    );
    col().w_full().min_h(0.0).shrink()
        .child(rune_kit::popover::fit_scroll(body))
        .child(hline(k))
        .child(footer)
}

/// The scanner choice and the search for scanners.
fn scanner_picker(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let names: Vec<String> = s.devices.iter().map(Device::name).collect();
    let picker = if names.is_empty() {
        let l = look(k);
        row().w_full().h(px(36.0)).px(px(10.0)).center_y().radius(px(8.0)).border(1.0, l.edge)
            .child(text(if finding(s) { "Finding scanners…" } else { "No scanner found" }).font(font(13.0, 400.0)).color(k.c.text_muted).truncate())
    } else {
        Select::new("device", &names)
            .label("Scanner").appearance(rune_kit::SelectAppearance::Field)
            .current(device(s).map(|d| d.name()).as_deref())
            .fill()
            .open(s.menu == OpenMenu::Device)
            .on_toggle(|s: &mut State| s.menu = if s.menu == OpenMenu::Device { OpenMenu::Scan } else { OpenMenu::Device })
            .on_close(|s: &mut State| if s.menu == OpenMenu::Device { s.menu = OpenMenu::Scan })
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| {
                s.menu = OpenMenu::Scan;
                if let Some(i) = s.devices.iter().position(|d| d.name() == picked) {
                    if s.device != Some(i) && s.busy == Busy::Idle {
                        select_device(s, i);
                    }
                }
            })
            .build(k, layer)
    };
    row().w_full().gap(px(8.0)).center_y()
        .child(col().grow(1.0).min_w(0.0).child(picker))
        .child(
            IconButton::new(&icons::REFRESH)
                .variant(IconButtonVariant::Ghost)
                .label("Refresh scanners")
                .help("Look for USB and network scanners again")
                .size_px(px(36.0), px(36.0))
                .disabled(s.busy != Busy::Idle)
                .on_press(find_scanners)
                .build(k).key("refresh-scanners"),
        )
}

/// Glass, feeder or film, with what the scanner will read and what its feeder sees.
fn source(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    col().w_full().gap(px(8.0)).child(short_switch(s, k, options::SOURCE, "Source", layer)).child(area_readout(s, k))
}

/// Capture extent comes from the scanner or preview, never from a detected page edge.
pub(crate) fn scan_area(s: &State) -> Option<String> {
    let caps = s.caps.as_ref()?;
    let source = options::current_source(&s.panel, caps)?;
    if matches!(source.source, Source::Adf | Source::AdfDuplex) {
        return Some("Full sheet".into());
    }
    let (label, w, h) = match crate::crop::area_for(s, source.source) {
        Some(a) => ("Selected area", a.mm[2], a.mm[3]),
        None => (if source.source == Source::Film { "Film holder" } else { "Full flatbed" },
                 source.max_area_mm.0, source.max_area_mm.1),
    };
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
    let (fill, edge) = if on_canvas { (l.popover, l.edge_strong) } else { (rune::Color::TRANSPARENT, l.edge) };
    let names = s.panel.choices(options::RES);
    let chosen = s.panel.get::<usize>(options::RES).unwrap_or(usize::MAX);
    let rows = detail_rows_of(names, chosen);
    let mut list = col().w_full().gap(px(6.0)).role("radiogroup").label("Detail");
    for &i in &rows {
        let Some(dpi) = dpi_of(&names[i]) else { continue };
        let on = i == chosen;
        let time = megapixels(s, dpi).and_then(|mp| crate::scan_estimate(s, mp)).map(|secs| {
            if secs < 90.0 { format!("{:.0} s", secs.max(1.0)) } else { format!("{:.0} min", secs / 60.0) }
        }).unwrap_or_default();
        let line = row()
            .key(format!("detail-{dpi}"))
            .w_full()
            .h(px(44.0))
            .px(px(12.0))
            .gap(px(10.0))
            .center_y()
            .radius(px(9.0))
            .border(1.0, if on { k.c.text_muted } else { edge })
            .fill(if on { l.selected } else { fill })
            .hover_fill(if on { l.selected } else { l.raised })
            .focusable(true)
            .role("radio")
            .checked(on)
            .label(format!("{dpi} dpi, {}{}{time}", use_for(dpi), if time.is_empty() { "" } else { ", " }))
            .on_press(move |s: &mut State| {
                if s.panel.get::<usize>(options::RES) != Some(i) {
                    s.panel.set(options::RES, settings::Value::Choice(i));
                }
            })
            .child(text(format!("{dpi} dpi")).font(font(13.0, 600.0)).color(k.c.text_base).w(px(64.0)).a11y_hidden())
            .child(text(use_for(dpi)).font(font(13.0, 400.0)).color(if on { k.c.text_base } else { l.soft }).truncate().w(0.0).grow(1.0).a11y_hidden())
            .child(text(time).font(font(12.0, 400.0)).color(k.c.text_muted).a11y_hidden());
        list = list.child(k.focus_ring(k.apply_interaction_motion(line), 2.0, 2.0));
    }
    if names.len() > rows.len() {
        list = list.child(
            row().w_full().gap(px(10.0)).center_y()
                .child(text("All resolutions").font(font(13.0, 400.0)).color(if on_canvas { l.soft } else { k.c.text_muted }).w(0.0).grow(1.0))
                .child(col().w(px(150.0)).child(settings::control(&s.panel, LENS, options::RES, false, k, layer))),
        );
    }
    let mp = chosen_mp(s);
    if mp > 60.0 {
        list = list.child(hint(k, format!("A very large scan: about {:.1} GB of memory while editing.", mp * 8.0 * 2.0 / 1000.0)));
    }
    list
}

fn chosen_mp(s: &State) -> f32 {
    crate::chosen_dpi(s).and_then(|d| megapixels(s, d)).unwrap_or(0.0)
}

/// What only some scanners or scans need: bit depth, the feeder's switches, a preview, presets.
fn more(s: &State, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let mut any = false;
    let mut body = col().w_full().gap(px(14.0));
    if s.panel.choices(options::BITS).len() > 1 {
        any = true;
        body = body.child(section(k, "Bit depth", short_switch(s, k, options::BITS, "Bit depth", layer)));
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
    if !s.own_purposes.is_empty() {
        any = true;
        let names = crate::purposes::names(s);
        let current = crate::purposes::current_name(s);
        let mut presets = col().w_full().gap(px(6.0)).child(Select::new("purpose", &names)
            .label("Saved presets").appearance(rune_kit::SelectAppearance::Field)
            .current(Some(&current)).fill().open(s.menu == OpenMenu::Purpose)
            .on_toggle(|s: &mut State| s.menu = if s.menu == OpenMenu::Purpose { OpenMenu::Scan } else { OpenMenu::Purpose })
            .on_close(|s: &mut State| if s.menu == OpenMenu::Purpose { s.menu = OpenMenu::Scan })
            .on_choose(|s: &mut State, picked: &str, _: &mut Tx| crate::purposes::choose(s, picked))
            .build(k, layer));
        if let Some(a) = crate::purposes::own_actions(s, k) {
            presets = presets.child(a);
        }
        body = body.child(section(k, "Preset", presets));
    }
    if crate::preview_pays(s) {
        any = true;
        body = body.child(preview_button(s, k).w_full());
    }
    any.then_some(body)
}

fn preview_button(s: &State, k: &Kit) -> El {
    let ready = s.caps.is_some() && s.busy == Busy::Idle;
    button(k, Button::new("Preview first").shortcut("Ctrl+P")
        .help("A quick low-resolution scan, to choose the part to scan before a long one")
        .disabled(!ready)
        .on_press(|s: &mut State| { s.menu = OpenMenu::None; start_scan(s, true); }), Style::Bordered, 36.0, 14.0)
}

/// The controls' outline while the scanner is being found, at the height they will have.
fn skeleton(k: &Kit) -> El {
    let bar = |h: f32| rune_kit::Skeleton::new().height(px(h)).radius(px(9.0)).build(k);
    let word = |w: f32, h: f32| col().h(px(h)).justify_center().child(rune_kit::Skeleton::new().width(px(w)).height(px(11.0)).radius(px(4.0)).build(k));
    let mut rows = col().w_full().gap(px(6.0));
    for _ in 0..DETAIL.len() {
        rows = rows.child(bar(44.0));
    }
    col().key("capture-skeleton").w_full().gap(px(16.0))
        .child(col().w_full().gap(px(8.0)).child(word(52.0, 18.0)).child(bar(38.0)).child(word(170.0, 17.0)))
        .child(col().w_full().gap(px(8.0)).child(word(44.0, 18.0)).child(rows.child(row().w_full().h(px(31.0)).center_y()
            .child(word(96.0, 18.0)).child(col().grow(1.0)).child(col().w(px(150.0)).child(bar(31.0))))))
}

/// A scanner choice as a switch with short names ("Flatbed", "Feeder", "Film"), the full name
/// in each one's hover text. More choices than fit side by side: a list.
fn short_switch(s: &State, k: &Kit, id: &'static str, title: &str, layer: &mut Vec<El>) -> El {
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
        return settings::control(p, LENS, id, false, k, layer);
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
/// when it answers.
pub(crate) fn first_scan(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    // While the popover is open its lists are the ones on screen.
    let mut unseen = Vec::new();
    let layer = if menu_open(s) { &mut unseen } else { layer };
    let source = current_source(s);
    let (title, note) = if finding(s) {
        ("Looking for scanners…", "You can open images and PDFs in the meantime.")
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
    if finding(s) {
        head = head.key("loading-silhouette").child(rune_kit::Loader::new().size(px(20.0)).essential(true).build(k));
    }
    let head = head.child(text(title).font(font(26.0, 600.0).lh(px(34.0))).color(k.c.text_base).role("heading").wrap().shrink());
    let mut body = col().key("first-scan").w_full().gap(px(18.0)).px(px(4.0))
        .child(col().w_full().gap(px(6.0)).child(head)
            .child(text(note).font(font(14.0, 400.0)).color(look(k).soft).wrap().w_full()));
    if s.caps.is_some() {
        body = body
            .child(section(k, "Source", self::source(s, k, layer)))
            .child(section(k, "Detail", detail(s, k, layer, true)));
    } else if finding(s) {
        body = body.child(skeleton(k));
    }
    let feeder = matches!(source, Some(Source::Adf | Source::AdfDuplex));
    let first = if s.caps.is_none() && !finding(s) {
        button(k, Button::new("Look again").icon(&icons::REFRESH).on_press(find_scanners).disabled(s.busy != Busy::Idle), Style::Primary, 48.0, 18.0)
    } else {
        button(k, Button::new(if feeder { "Scan pages" } else { "Scan page" }).icon(&icons::SCAN).shortcut("Ctrl+Enter")
            .disabled(s.caps.is_none() || s.busy != Busy::Idle)
            .on_press(|s: &mut State| start_scan(s, false)), Style::Primary, 48.0, 18.0).key("first-scan-start")
    };
    let open = button(k, Button::new("Open files").icon(&glyphs::FOLDER_OPEN).shortcut("Ctrl+O")
        .on_press(|s: &mut State, tx: &mut Tx| doc::open_dialog(s, tx)), Style::Bordered, 48.0, 18.0).key("first-scan-open");
    let mut actions = row().w_full().gap(px(10.0)).child(first.w(0.0).grow(1.0)).child(open.w(0.0).grow(1.0));
    if s.caps.is_some() && crate::preview_pays(s) {
        actions = actions.child(preview_button(s, k).h(px(48.0)));
    }
    let earlier = button(k, Button::new("Open an earlier scan").icon(&glyphs::CLOCK).shortcut("Ctrl+Shift+O")
        .on_press(crate::earlier::show), Style::Quiet, 36.0, 10.0).key("first-scan-earlier");
    let body = body.child(col().w_full().gap(px(12.0)).child(actions)
        .child(text("You can also drag images and PDFs anywhere on this window.").font(font(13.0, 400.0)).color(look(k).soft).wrap().w_full())
        .child(row().child(earlier).offset(-px(10.0), 0.0)));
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
    fn detail_shows_the_usual_choices_and_the_chosen_one() {
        let n = names(&[75, 100, 150, 200, 300, 600, 1200]);
        assert_eq!(detail_rows_of(&n, 4), [2, 4, 5, 6]);
        // An unusual choice (from a preset or "All resolutions") still shows, in order.
        assert_eq!(detail_rows_of(&n, 3), [2, 3, 4, 5, 6]);
    }

    #[test]
    fn detail_never_comes_up_empty() {
        assert_eq!(detail_rows_of(&names(&[1200, 2400, 3200, 4800, 6400]), 0), [0, 1, 2, 3, 4]);
        assert_eq!(detail_rows_of(&names(&[300]), 0), [0]);
        assert!(detail_rows_of(&[], usize::MAX).is_empty());
    }
}
