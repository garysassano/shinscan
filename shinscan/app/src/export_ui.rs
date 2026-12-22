//! Compact Export dialog: format, output resolution (independent of capture DPI),
//! sample encoding compatibility matrix, and live per-page output summary.

use rune::{Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Dialog, Kit};
use shinscan_image::{ExportDpi, ExportEncoding, ExportFormat, ExportOptions, OutputColor, SourceColorModel};

use crate::page_state::ActiveModal;
use crate::{State, doc, options};

/// The colors a page is stored in, and whether a PDF holds it as JPEG.
fn stored_as(opts: ExportOptions) -> String {
    let jpeg = opts.format == ExportFormat::Pdf && opts.pdf_jpeg && opts.encoding != ExportEncoding::Bw1;
    format!("{}{}", opts.encoding.label(), if jpeg { " · JPEG" } else { "" })
}

/// Builds a concise, human-readable summary of the exact output geometry & encoding
/// for the targeted pages under `opts`.
pub(crate) fn export_summary(targets: &[&doc::Page], opts: ExportOptions) -> String {
    if targets.is_empty() {
        return "No pages selected.".into();
    }
    if targets.len() == 1 {
        let p = targets[0];
        let (sw, sh) = p.output_pixels().unwrap_or(p.original_size);
        let (sx, sy) = p.rendered_dpi();
        let blended = crate::page_state::blended_sheet_mm_for(p);
        let ((dw, dh), phys_mm, (ox, _oy)) = opts.dpi.target_geometry(sw, sh, sx, sy, blended);
        let dpi_part = if (ox - sx).abs() >= 0.5 {
            format!("{sx:.0} → {ox:.0} dpi")
        } else if p.source_meta.dpi_provenance == shinscan_image::DpiProvenance::Assumed {
            format!("{ox:.0} dpi (assumed)")
        } else {
            format!("{ox:.0} dpi")
        };
        let phys_part = if let Some(sh) = crate::page_state::pdf_sheet_for(p).filter(|_| opts.format == ExportFormat::Pdf) {
            let name = options::PAPERS[options::paper_index(Some(sh.size_mm))];
            format!("{name} sheet")
        } else if let Some(mm) = blended {
            let name = options::PAPERS[options::paper_index(Some(mm))];
            if name == "Custom" {
                format!("{:.0} × {:.0} mm", mm.0, mm.1)
            } else {
                name.to_owned()
            }
        } else {
            format!("{:.0} × {:.0} mm", phys_mm.0, phys_mm.1)
        };
        return format!(
            "{} · {dpi_part} · {dw} × {dh} px · {phys_part} · {}",
            opts.format.label(),
            stored_as(opts)
        );
    }

    let mut min_dpi = f32::MAX;
    let mut max_dpi = 0.0f32;
    let mut reduced = 0usize;
    let mut unchanged = 0usize;
    for p in targets {
        let (sw, sh) = p.output_pixels().unwrap_or(p.original_size);
        let (sx, sy) = p.rendered_dpi();
        let blended = crate::page_state::blended_sheet_mm_for(p);
        let ((dw, dh), _, (ox, _)) = opts.dpi.target_geometry(sw, sh, sx, sy, blended);
        min_dpi = min_dpi.min(ox);
        max_dpi = max_dpi.max(ox);
        if (dw, dh) != (sw, sh) {
            reduced += 1;
        } else {
            unchanged += 1;
        }
    }
    let dpi_range = if (max_dpi - min_dpi).abs() < 0.5 {
        format!("{min_dpi:.0} dpi")
    } else {
        format!("{min_dpi:.0}–{max_dpi:.0} dpi")
    };
    let change_note = if reduced > 0 && unchanged > 0 {
        format!(" ({reduced} reduced, {unchanged} unchanged)")
    } else if reduced > 0 {
        format!(" ({reduced} reduced)")
    } else {
        String::new()
    };
    format!(
        "{} · {} pages · {dpi_range}{change_note} · {}",
        opts.format.label(),
        targets.len(),
        stored_as(opts)
    )
}

fn color_discard_warning(targets: &[&doc::Page], opts: ExportOptions) -> Option<&'static str> {
    if !opts.encoding.is_monochrome() {
        return None;
    }
    let has_color = targets.iter().any(|p| {
        p.effective_opts().color == OutputColor::Color
            && p.source_meta.color_model == SourceColorModel::Rgb
    });
    has_color.then_some("This encoding converts color content to monochrome in the exported copy; your originals remain untouched.")
}

fn cancel(s: &mut State) {
    s.modal = ActiveModal::None;
    s.export_page_id = None;
    s.export_keep.clear();
}

fn proceed(s: &mut State, tx: &mut Tx) {
    if let Err(err) = s.export_opts.validate() {
        s.status = err;
        return;
    }
    s.modal = ActiveModal::None;
    // Hidden PDF metadata check only applies when exporting to PDF.
    if s.export_opts.format == ExportFormat::Pdf && crate::hidden::start(s) {
        return;
    }
    doc::ask_where(s, tx);
}

pub(crate) fn dialog(s: &State, k: &Kit, layer: &mut Vec<rune::El>) {
    if !matches!(s.modal, ActiveModal::ExportDialog) {
        return;
    }
    let targets = doc::export_targets(s);
    let opts = s.export_opts;
    let mut body = col().w_full().gap(12.0);

    // Scope selector when binder has multiple pages.
    if s.pages.len() > 1 {
        let selected_id = match s.selection {
            crate::page_state::Selection::Page(id) => Some(id),
            _ => s.export_page_id,
        };
        let page_num = selected_id.and_then(|id| s.pages.iter().position(|p| p.id == id).map(|i| i + 1));
        let single_active = s.export_page_id.is_some();
        let scope_row = row()
            .w_full()
            .gap(6.0)
            .child(
                Button::new(format!("All {} pages", s.pages.len()))
                    .control_size(rune_kit::ControlSize::Small)
                    .variant(if !single_active { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                    .on_press(|s: &mut State| s.export_page_id = None)
                    .build(k)
                    .key("export-scope-all"),
            )
            .child(
                Button::new(match page_num {
                    Some(n) => format!("Page {n} only"),
                    None => "Current page".into(),
                })
                .control_size(rune_kit::ControlSize::Small)
                .variant(if single_active { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                .disabled(selected_id.is_none())
                .on_press(move |s: &mut State| {
                    if let Some(id) = selected_id {
                        s.export_page_id = Some(id);
                    }
                })
                .build(k)
                .key("export-scope-page"),
            );
        body = body.child(col().w_full().gap(6.0).child(crate::ui::label(k, "Scope")).child(scope_row));
    }

    // Format row.
    let mut fmt_row = row().gap(6.0);
    for fmt in ExportFormat::ALL {
        let active = opts.format == fmt;
        fmt_row = fmt_row.child(
            Button::new(fmt.label())
                .control_size(rune_kit::ControlSize::Small)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                .on_press(move |s: &mut State| {
                    s.export_opts.format = fmt;
                    if fmt.check_encoding(s.export_opts.encoding).is_err() {
                        s.export_opts.encoding = ExportEncoding::MatchPage;
                    }
                })
                .build(k)
                .key(format!("export-fmt-{}", fmt.key())),
        );
    }
    let mut formats = row().w_full().gap(24.0).wrap().child(col().key("export-format").gap(6.0).child(crate::ui::label(k, "Format")).child(fmt_row));

    // Beside the formats, so the dialog is no taller and still fits the smallest window.
    if opts.format == ExportFormat::Pdf {
        // Black and white pages have a lossless form of their own that is smaller still.
        let bw = opts.encoding == ExportEncoding::Bw1;
        let mut size_row = row().gap(6.0);
        for (jpeg, name, key, tip) in [
            (false, "Lossless", "lossless", "Every pixel exactly as you see it"),
            (true, "Smaller file", "jpeg", "Stores images as high-quality JPEG, often about a quarter of the size"),
        ] {
            size_row = size_row.child(
                Button::new(name)
                    .control_size(rune_kit::ControlSize::Small)
                    .variant(if (opts.pdf_jpeg && !bw) == jpeg { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                    .disabled(bw && jpeg)
                    .help(if bw && jpeg { "B&W 1 is already small without loss" } else { tip })
                    .on_press(move |s: &mut State| s.export_opts.pdf_jpeg = jpeg)
                    .build(k)
                    .key(format!("export-pdf-{key}")),
            );
        }
        formats = formats.child(col().key("export-pdf-images").gap(6.0).child(crate::ui::label(k, "PDF images")).child(size_row));
    }
    body = body.child(formats);

    // Output resolution row (independent of capture resolution; never upscales).
    let mut dpi_row = row().w_full().gap(6.0).wrap();
    for preset in ExportDpi::PRESETS {
        let active = opts.dpi == preset;
        let tip = match preset {
            ExportDpi::Original => "Keep each page's exact scan resolution (no resampling)",
            ExportDpi::Max(_) => "Downsample higher-DPI pages to this cap without upscaling lower-DPI pages",
        };
        dpi_row = dpi_row.child(
            Button::new(preset.short_label())
                .control_size(rune_kit::ControlSize::Small)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                .help(tip)
                .on_press(move |s: &mut State| s.export_opts.dpi = preset)
                .build(k)
                .key(format!("export-dpi-{}", preset.key())),
        );
    }
    body = body.child(
        col()
            .w_full()
            .gap(6.0)
            .child(crate::ui::label(k, "Output resolution"))
            .child(dpi_row)
            .child(crate::ui::hint(k, "Caps pages independently without upscaling; your originals are never changed.")),
    );

    // Sample encoding row with compatibility matrix enforcement.
    let mut enc_row = row().w_full().gap(6.0).wrap();
    let mut disabled_notes: Vec<&'static str> = Vec::new();
    for enc in ExportEncoding::ALL {
        let active = opts.encoding == enc;
        let check = opts.format.check_encoding(enc);
        let disabled = check.is_err();
        let help = match check {
            Ok(()) => match enc {
                ExportEncoding::MatchPage => "Preserve each page's edited color or grayscale automatically",
                ExportEncoding::Gray8 => "Single-channel 8-bit grayscale (256 levels)",
                ExportEncoding::Gray16 => "Single-channel 16-bit grayscale (65,536 levels)",
                ExportEncoding::Bw1 => "1-bit black & white thresholded at output DPI (smallest text files)",
                ExportEncoding::Rgb8 => "8-bit RGB color",
                ExportEncoding::Rgb16 => "16-bit lossless RGB color",
            },
            Err(reason) => {
                if !disabled_notes.contains(&reason) {
                    disabled_notes.push(reason);
                }
                reason
            }
        };
        enc_row = enc_row.child(
            Button::new(enc.label())
                .control_size(rune_kit::ControlSize::Small)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                .disabled(disabled)
                .help(help)
                .on_press(move |s: &mut State| {
                    if s.export_opts.format.check_encoding(enc).is_ok() {
                        s.export_opts.encoding = enc;
                    }
                })
                .build(k)
                .key(format!("export-enc-{}", enc.key())),
        );
    }
    let mut enc_block = col().w_full().gap(6.0).child(crate::ui::label(k, "Color & depth")).child(enc_row);
    if let Some(first_reason) = disabled_notes.first() {
        enc_block = enc_block.child(crate::ui::hint(k, format!("Unavailable options for {}: {first_reason}.", opts.format.label())));
    }
    if let Some(warn) = color_discard_warning(&targets, opts) {
        enc_block = enc_block.child(text(warn.to_owned()).font(k.caption()).color(k.c.text_base).wrap().w_full());
    }
    body = body.child(enc_block);

    // Live output summary strip.
    let summary = export_summary(&targets, opts);
    let summary_box = col()
        .key("export-summary")
        .w_full()
        .padding(10.0)
        .radius(8.0)
        .fill(k.c.bg_deep)
        .border(1.0, k.c.border_muted)
        .child(text(summary).font(k.ty.text_small_medium).color(k.c.text_base).wrap().w_full());
    body = body.child(summary_box);

    let footer = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .shortcut("Esc")
                .on_press(|s: &mut State| cancel(s))
                .build(k)
                .key("export-cancel"),
        )
        .child(
            Button::new("Choose where…")
                .variant(ButtonVariant::Submit)
                .shortcut("Enter")
                .disabled(targets.is_empty() || opts.validate().is_err())
                .on_press(|s: &mut State, tx: &mut Tx| proceed(s, tx))
                .build(k)
                .key("export-continue"),
        );

    Dialog::new("export-dialog", "Export")
        .open(true)
        .fit()
        .width(crate::ui::sz(480.0))
        .body_padded(true)
        .child(body)
        .footer(footer)
        .on_close(|s: &mut State| cancel(s))
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{ColorMode, ScanRequest, Source};
    use shinscan_image::{Image16, PageOptions, SheetMode, SourceFacts};

    #[test]
    fn live_summary_reflects_600_to_300_a4_and_mixed_dpi_binder() {
        let mut s = crate::initial_state();
        let req600 = ScanRequest { source: Source::Flatbed, resolution: 600, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let req150 = ScanRequest { source: Source::Flatbed, resolution: 150, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let p1_orig = std::sync::Arc::new(Image16 { width: 4961, height: 7016, data: vec![65535; 4], srgb: true });
        let mut p1 = doc::new_page_with_meta(
            &mut s,
            Image16 { width: 4961, height: 7016, data: vec![65535; 4], srgb: true },
            req600,
            SourceFacts::confirmed(600.0, 8, SourceColorModel::Rgb, "eSCL"),
            "p1".into(),
        );
        p1.rendered = Some(p1_orig);
        p1.rendered_size = Some((4961, 7016));
        p1.opts = Some(PageOptions { paper: Some((210.0, 297.0)), sheet_mode: SheetMode::Blend, ..Default::default() });
        p1.placement = Some(((210.0, 297.0), shinscan_image::Placement::Placed { item_mm: (210.0, 297.0) }));

        let p2_orig = std::sync::Arc::new(Image16 { width: 1240, height: 1754, data: vec![65535; 4], srgb: true });
        let mut p2 = doc::new_page_with_meta(
            &mut s,
            Image16 { width: 1240, height: 1754, data: vec![65535; 4], srgb: true },
            req150,
            SourceFacts::confirmed(150.0, 8, SourceColorModel::Rgb, "eSCL"),
            "p2".into(),
        );
        p2.rendered = Some(p2_orig);
        p2.rendered_size = Some((1240, 1754));

        let opts = ExportOptions { format: ExportFormat::Pdf, dpi: ExportDpi::Max(300), encoding: ExportEncoding::MatchPage, ..Default::default() };
        let one = export_summary(&[&p1], opts);
        assert!(one.contains("600 → 300 dpi"), "got: {one}");
        assert!(one.contains("2480 × 3508 px"), "got: {one}");
        assert!(one.contains("A4"), "got: {one}");

        assert!(!one.contains("JPEG"), "got: {one}");
        let jpeg = ExportOptions { pdf_jpeg: true, ..opts };
        assert!(export_summary(&[&p1], jpeg).ends_with("· JPEG") && export_summary(&[&p1, &p2], jpeg).ends_with("· JPEG"));
        for other in [ExportOptions { encoding: ExportEncoding::Bw1, ..jpeg }, ExportOptions { format: ExportFormat::Png, ..jpeg }] {
            assert!(!export_summary(&[&p1], other).contains("JPEG"));
        }

        let mixed = export_summary(&[&p1, &p2], opts);
        assert!(mixed.contains("2 pages"), "got: {mixed}");
        assert!(mixed.contains("150–300 dpi"), "got: {mixed}");
        assert!(mixed.contains("1 reduced, 1 unchanged"), "got: {mixed}");
    }
}
