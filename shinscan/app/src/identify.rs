//! Recipes belong to completed pages. Nothing here changes a device request.
use crate::chrome::Dress as _;
use shinscan_settings as settings;

use crate::chrome::{Size, Style, button, font, look, px};
use crate::page_state::{ActiveModal, PageEdit, edit_page, open_modal};
use crate::{
    State, doc, multi, sides, panels,
    ui::{hint, label, sz},
};
use rune::{El, ScrollSpec, TextEdit, col, el, row, text};
use rune_kit::{Button, Dialog, Kit, TextInput};
use shinscan_image::{ItemProfile, PageOptions, Strength};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) enum Kind {
    Raw,
    Document,
    Invoice(u16, u16),
    Text,
    Faded,
    Notes,
    // Earlier versions had a type of its own for each roll width.
    #[serde(alias = "Terminal", alias = "Store")]
    Receipt,
    Id,
    Business,
    Passport,
    // Postcard was a type of its own that took one size only.
    #[serde(alias = "Postcard")]
    Photo,
    Magazine,
}

use Kind::*;

const TYPES: &[Kind] = &[
    Raw,
    Document,
    Invoice(1400, 2100),
    Receipt,
    Id,
    Business,
    Passport,
    Photo,
    Magazine,
    Text,
    Faded,
    Notes,
];
const GROUPS: &[&str] = &["All", "Paper", "IDs and cards", "Photos"];
/// Sizes invoice and receipt books are sold in, in mm. Any other can be typed in.
const INVOICES: [(&str, f32, f32); 8] = [
    ("10 × 17 cm", 100., 170.),
    ("14 × 21 cm", 140., 210.),
    ("A5", 148., 210.),
    ("14.8 × 21.5 cm", 148., 215.),
    ("Half letter", 139.7, 215.9),
    ("15 × 23 cm", 150., 230.),
    ("A4", 210., 297.),
    ("Letter", 215.9, 279.4),
];

impl Kind {
    pub(crate) const ALL: &'static [Kind] = TYPES;

    // Stable key, gallery heading, example and processing summary.
    fn info(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Raw => ("raw", "Unspecified", "Choose settings manually", "No type defaults"),
            Document => ("document", "Document", "Letters, forms and reports", "White paper · color"),
            Invoice(..) => ("invoice", "Invoice", "Choose or enter a size", "Custom dimensions"),
            Text => ("text", "Text page", "Books and contracts", "Grayscale · sharpen"),
            Faded => ("faded", "Faded copy", "Light ink and old faxes", "Strong cleanup"),
            Notes => ("notes", "Handwriting", "Pencil and colored notes", "Gentle cleanup"),
            Receipt => ("receipt", "Receipt", "Cash register, card terminal", "57–58 or 80 mm roll"),
            Id => ("id", "ID or bank card", "Licenses and credit cards", "85.6 × 53.98 mm"),
            Business => ("business", "Business card", "Printed contact cards", "85 × 55 or 89 × 51 mm"),
            Passport => ("passport", "Passport", "Photo page or open booklet", "Color · 125 × 88 mm"),
            Photo => ("photo", "Photo print", "Any size, also postcards", "Color · reduce grain"),
            Magazine => ("magazine", "Magazine", "Halftone prints and ads", "Remove printing dots"),
        }
    }
    pub(crate) fn key(self) -> &'static str {
        self.info().0
    }
    pub(crate) fn about(self) -> &'static str {
        self.info().2
    }
    fn group(self) -> usize {
        match self {
            Id | Business | Passport => 2,
            Photo | Magazine => 3,
            _ => 1,
        }
    }
    pub(crate) fn title(self) -> &'static str {
        self.info().1
    }
    pub(crate) fn profile(self) -> ItemProfile {
        match self {
            Receipt => ItemProfile::Receipt,
            Id => ItemProfile::Card,
            Business => ItemProfile::BusinessCard,
            Passport => ItemProfile::Passport,
            Invoice(x, y) => ItemProfile::Fixed(x, y),
            Photo => ItemProfile::Photo,
            _ => ItemProfile::Automatic,
        }
    }
    fn detail(self) -> String {
        // The card describes the input. Preset effects in the gallery may have
        // been overridden in a different workspace.
        match self {
            Invoice(w, h) => format!("{} × {} mm", w as f32 / 10., h as f32 / 10.),
            Receipt | Id | Business => self.info().3.into(),
            _ => self.info().2.into(),
        }
    }

    /// Default PDF/canvas sheet mode for this document type:
    /// full-page documents blend seamlessly onto white; smaller items (receipts, cards, photos)
    /// embed at their exact cropped pixel bounds inside the PDF sheet.
    pub(crate) fn default_sheet_mode(self) -> shinscan_image::SheetMode {
        match self {
            Document | Invoice(..) | Text | Faded | Notes | Magazine => shinscan_image::SheetMode::Blend,
            Raw | Receipt | Id | Business | Passport | Photo => shinscan_image::SheetMode::Embed,
        }
    }

    pub(crate) fn recipe(self, p: &doc::Page) -> Option<PageOptions> {
        self.recipe_in(p, None)
    }

    pub(crate) fn recipe_in(self, p: &doc::Page, binder_paper: Option<(f32, f32)>) -> Option<PageOptions> {
        let prev = p.effective_opts();
        let fed = matches!(p.req.source, shinscan_devices::Source::Adf | shinscan_devices::Source::AdfDuplex);
        let sheet_mode = if self == Raw { prev.sheet_mode } else { self.default_sheet_mode() };
        let paper = if prev.paper.is_some() || self == Raw {
            prev.paper
        } else if binder_paper.is_some() {
            binder_paper
        } else if matches!(self, Document | Invoice(..) | Text | Faded | Notes | Magazine) {
            Some(infer_standard_paper(p).unwrap_or((210.0, 297.0)))
        } else if matches!(self, Receipt | Id | Business | Passport) {
            Some((210.0, 297.0))
        } else {
            None
        };
        let mut o = PageOptions {
            paper,
            sheet_mode,
            sheet_orientation: prev.sheet_orientation,
            sheet_align: prev.sheet_align,
            fed,
            ..Default::default()
        };
        o.profile = self.profile();
        o.straighten = self != Raw && p.region.is_none();
        o.crop = self != Raw && p.region.is_none();
        o.clean = matches!(self, Document | Invoice(..) | Notes | Text | Faded | Receipt);
        o.darken = o.clean;
        o.despeckle = o.clean && self != Notes;
        let prefers_gray = matches!(self, Text | Faded | Receipt);
        let region_rect = p.region.as_ref().map(|it| {
            let (w, h) = (p.original_size.0.max(1) as f32, p.original_size.1.max(1) as f32);
            [
                ((it.center[0] - it.size[0] * 0.5) / w).clamp(0.0, 1.0),
                ((it.center[1] - it.size[1] * 0.5) / h).clamp(0.0, 1.0),
                ((it.center[0] + it.size[0] * 0.5) / w).clamp(0.0, 1.0),
                ((it.center[1] + it.size[1] * 0.5) / h).clamp(0.0, 1.0),
            ]
        });
        let has_color = has_meaningful_color(&p.overview, region_rect.or(p.detected_rect));
        o.color = if prefers_gray && !has_color {
            shinscan_image::OutputColor::Gray
        } else {
            shinscan_image::OutputColor::Color
        };
        o.upright = (o.clean && self != Notes) || matches!(self, Id | Business | Passport);
        o.strength = match self {
            Faded => Strength::Strong,
            Notes => Strength::Gentle,
            _ => Strength::Normal,
        };
        o.filters.descreen = self == Magazine;
        o.filters.grain = u8::from(self == Photo);
        o.filters.sharpen = u8::from(self == Text);
        // Type defaults apply only to controls that the user hasn't edited.
        crate::page_state::preserve_manual(p, &mut o);
        (self != Raw || o.fixes() || o.filters.any() || !p.manual.is_empty()).then_some(o)
    }
}

/// Infers A4 or US Letter for a full-page flatbed/feeder document scan whose physical size
/// matches a standard sheet (e.g. HP OfficeJet 215.9 × 296.9 mm → A4 210 × 297 mm).
fn infer_standard_paper(p: &doc::Page) -> Option<(f32, f32)> {
    if p.region.is_some() || p.original_size.0 < 64 || p.original_size.1 < 64 {
        return None;
    }
    let dpi = p.dpi();
    if !(50.0..=4800.0).contains(&dpi) {
        return None;
    }
    let ppmm = dpi / 25.4;
    let w_mm = p.original_size.0 as f32 / ppmm;
    let h_mm = p.original_size.1 as f32 / ppmm;
    let (short_mm, long_mm) = (w_mm.min(h_mm), w_mm.max(h_mm));
    if (195.0..=222.0).contains(&short_mm) && (285.0..=315.0).contains(&long_mm) {
        Some((210.0, 297.0)) // A4
    } else if (205.0..=225.0).contains(&short_mm) && (268.0..=285.0).contains(&long_mm) {
        Some((215.9, 279.4)) // Letter
    } else {
        None
    }
}

/// Estimates whether a scanned image (or its detected item region) contains meaningful
/// color (logos, colored headings, stamps, signatures, charts, photos) rather than pure
/// monochrome ink on neutral or slightly tinted paper.
///
/// White-balances pixels against the sampled paper color first so warm-cream or cool-blue
/// thermal paper never produces false color, then checks color pixels relative to ink area
/// so even a small colored logo/signature on a mostly white A4 page preserves Color mode.
pub(crate) fn has_meaningful_color<'a>(img: impl Into<shinscan_image::Pixels<'a>>, detected_rect: Option<[f32; 4]>) -> bool {
    let img = img.into();
    if img.width < 16 || img.height < 16 {
        return false;
    }
    let [x0, y0, x1, y1] = match detected_rect {
        Some([l, t, r, b]) => [
            (l * img.width as f32).round().clamp(0.0, img.width as f32) as usize,
            (t * img.height as f32).round().clamp(0.0, img.height as f32) as usize,
            (r * img.width as f32).round().clamp(0.0, img.width as f32) as usize,
            (b * img.height as f32).round().clamp(0.0, img.height as f32) as usize,
        ],
        None => [0, 0, img.width as usize, img.height as usize],
    };
    let (rw, rh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if rw < 8 || rh < 8 {
        return false;
    }
    let step = ((rw * rh) / 10_000).isqrt().max(1);
    let (mut pr, mut pg, mut pb, mut pcnt) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let p = img.at(x, y);
            let (r, g, b) = (p[0] as f32 / 65535.0, p[1] as f32 / 65535.0, p[2] as f32 / 65535.0);
            let maxc = r.max(g).max(b);
            let minc = r.min(g).min(b);
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            if lum >= 0.72 && (maxc - minc) < 0.16 {
                pr += r as f64;
                pg += g as f64;
                pb += b as f64;
                pcnt += 1;
            }
            x += step;
        }
        y += step;
    }
    let (pr, pg, pb) = if pcnt >= 16 {
        ((pr / pcnt as f64) as f32, (pg / pcnt as f64) as f32, (pb / pcnt as f64) as f32)
    } else {
        (1.0, 1.0, 1.0)
    };
    let (pr, pg, pb) = (pr.max(0.5), pg.max(0.5), pb.max(0.5));

    let (mut total, mut color_px, mut ink_px) = (0usize, 0usize, 0usize);
    y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let p = img.at(x, y);
            let nr = (p[0] as f32 / 65535.0 / pr).min(1.15);
            let ng = (p[1] as f32 / 65535.0 / pg).min(1.15);
            let nb = (p[2] as f32 / 65535.0 / pb).min(1.15);
            let maxc = nr.max(ng).max(nb);
            let minc = nr.min(ng).min(nb);
            let sat = maxc - minc;
            let lum = 0.2126 * nr + 0.7152 * ng + 0.0722 * nb;
            total += 1;
            if sat >= 0.14 && maxc >= 0.15 {
                color_px += 1;
                ink_px += 1;
            } else if lum < 0.78 {
                ink_px += 1;
            }
            x += step;
        }
        y += step;
    }
    if total == 0 {
        return false;
    }
    let color_frac = color_px as f32 / total as f32;
    let color_of_ink = color_px as f32 / ink_px.max(1) as f32;
    (color_px >= 12 && color_of_ink >= 0.03) || color_frac >= 0.0025
}

/// Fast physical-size + color/ink classifier run on the worker thread right after capture.
/// Returns a high-confidence `Kind` suggestion (or `None` when ambiguous), always editable by the user.
pub(crate) fn classify<'a>(
    img: impl Into<shinscan_image::Pixels<'a>>,
    dpi: f32,
    detected_rect: Option<[f32; 4]>,
    ink: shinscan_image::Ink,
) -> Option<Kind> {
    let img = img.into();
    if !(50.0..=4800.0).contains(&dpi) || img.width < 32 || img.height < 32 {
        return None;
    }
    let ppmm = dpi / 25.4;
    let [x0, y0, x1, y1] = match detected_rect {
        Some([l, t, r, b]) => [
            (l * img.width as f32).round().clamp(0.0, img.width as f32) as usize,
            (t * img.height as f32).round().clamp(0.0, img.height as f32) as usize,
            (r * img.width as f32).round().clamp(0.0, img.width as f32) as usize,
            (b * img.height as f32).round().clamp(0.0, img.height as f32) as usize,
        ],
        None => [0, 0, img.width as usize, img.height as usize],
    };
    let (rw, rh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if rw < 16 || rh < 16 {
        return None;
    }
    let w_mm = rw as f32 / ppmm;
    let h_mm = rh as f32 / ppmm;
    let (short_mm, long_mm) = (w_mm.min(h_mm), w_mm.max(h_mm));
    let step = ((rw * rh) / 8000).isqrt().max(1);
    let (mut total, mut paper, mut color, mut dark_ink) = (0usize, 0usize, 0usize, 0usize);
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let p = img.at(x, y);
            let (r, g, b) = (p[0] as f32 / 65535.0, p[1] as f32 / 65535.0, p[2] as f32 / 65535.0);
            let maxc = r.max(g).max(b);
            let minc = r.min(g).min(b);
            let sat = maxc - minc;
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            total += 1;
            if lum >= 0.78 && sat < 0.14 {
                paper += 1;
            }
            if sat >= 0.18 && maxc >= 0.12 {
                color += 1;
            }
            if lum < 0.45 && sat < 0.18 {
                dark_ink += 1;
            }
            x += step;
        }
        y += step;
    }
    if total == 0 {
        return None;
    }
    let paper_frac = paper as f32 / total as f32;
    let color_frac = color as f32 / total as f32;
    let ink_frac = dark_ink as f32 / total as f32;
    let has_color = has_meaningful_color(img, detected_rect);

    // A roll is 57–58 mm wide at least, so a white card of either size is not a short receipt.
    let business = (54.0..=56.0).contains(&short_mm) && (83.5..=87.0).contains(&long_mm)
        || (49.8..=52.0).contains(&short_mm) && (87.4..=90.4).contains(&long_mm);
    if business && paper_frac >= 0.40 && color_frac < 0.25 {
        return Some(Business);
    }
    let roll = (51.0..=63.0).contains(&short_mm) && long_mm >= 65.0 || (74.0..=86.0).contains(&short_mm) && long_mm >= 85.0;
    if roll && paper_frac >= 0.40 && color_frac < 0.25 {
        return Some(Receipt);
    }
    if (50.0..=58.0).contains(&short_mm) && (80.0..=91.0).contains(&long_mm) {
        return Some(Id);
    }
    if (94.0..=108.0).contains(&short_mm) && (142.0..=158.0).contains(&long_mm) && color_frac >= 0.18 {
        return Some(Photo);
    }
    if detected_rect.is_some() && paper_frac < 0.30 && color_frac >= 0.25 {
        return Some(Photo);
    }
    if ink == shinscan_image::Ink::FaintOnly && paper_frac >= 0.50 && !has_color {
        return Some(Faded);
    }
    if short_mm >= 120.0 && paper_frac >= 0.62 && !has_color && ink_frac >= 0.005 {
        return Some(Text);
    }
    if short_mm >= 120.0 && paper_frac >= 0.55 && (ink_frac >= 0.005 || has_color) {
        return Some(Document);
    }
    None
}

pub(crate) struct Picker {
    group: usize,
    item: Option<usize>,
    // Edit a draft so Escape and Back do not touch the active page.
    invoice: Option<[TextEdit; 2]>,
}

fn picker_ref(s: &State) -> Option<&Picker> {
    match &s.modal {
        ActiveModal::TypePicker(p) => Some(p),
        _ => None,
    }
}

fn picker_mut(s: &mut State) -> Option<&mut Picker> {
    match &mut s.modal {
        ActiveModal::TypePicker(p) => Some(p),
        _ => None,
    }
}

fn open(s: &mut State) {
    open_modal(
        s,
        ActiveModal::TypePicker(Picker {
            group: 0,
            invoice: None,
            item: None,
        }),
    );
}

pub(crate) fn open_item(s: &mut State, n: usize) {
    if multi::reviewing(s) {
        open_modal(
            s,
            ActiveModal::TypePicker(Picker {
                group: 0,
                invoice: None,
                item: Some(n),
            }),
        );
    }
}

fn current(s: &State) -> Option<Kind> {
    if let Some(i) = picker_ref(s).and_then(|p| p.item) {
        return s.multi_items.as_ref()?.1.get(i).map(|c| c.kind);
    }
    doc::shown(s).map(|p| p.kind)
}

fn apply(s: &mut State, kind: Kind) {
    if let Some(i) = picker_ref(s).and_then(|p| p.item) {
        multi::set_kind(s, i, kind);
        s.modal = ActiveModal::None;
        return;
    }
    s.modal = ActiveModal::None;
    edit_page(s, PageEdit::ApplyKind(kind));
    multi::refit(s);
}

fn pick(s: &mut State, kind: Kind) {
    if matches!(kind, Invoice(..)) {
        let (w, h) = match current(s) {
            Some(Invoice(w, h)) => (w as f32 / 10., h as f32 / 10.),
            _ => (140., 210.),
        };
        set_dims(s, w, h);
    } else {
        apply(s, kind);
    }
}

fn set_dims(s: &mut State, w: f32, h: f32) {
    if let Some(picker) = picker_mut(s) {
        picker.invoice = Some([w, h].map(|v| TextEdit::new(&v.to_string())));
    }
}

fn dimensions(fields: &[TextEdit; 2]) -> Option<Kind> {
    let mm = |e: &TextEdit| {
        let n = e.text.trim().replace(',', ".").parse::<f32>().ok()?;
        (30.0..=600.0).contains(&n).then(|| (n * 10.).round() as u16)
    };
    Some(Invoice(mm(&fields[0])?, mm(&fields[1])?))
}
fn accept_invoice(s: &mut State) {
    if let Some(kind) = picker_ref(s).and_then(|p| p.invoice.as_ref()).and_then(dimensions) {
        apply(s, kind);
    }
}

fn invoice_dialog(fields: &[TextEdit; 2], k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    let valid = dimensions(fields);
    let mut fields_row = row().w_full().gap(12.);
    for (i, title) in ["Width (mm)", "Height (mm)"].into_iter().enumerate() {
        let field = TextInput::new(&fields[i])
            .label(title)
            .width(None)
            .on_edit_opt(move |s: &mut State| picker_mut(s)?.invoice.as_mut()?.get_mut(i))
            .on_submit(|s: &mut State, _: &mut rune::Tx| accept_invoice(s))
            .build(&settings::fields(k))
            .key(format!("invoice-field-{i}"));
        fields_row = fields_row.child(col().w(0.).grow(1.).gap(5.).child(label(k, title)).child(field));
    }
    let mut body = col().w_full().gap(10.).padding(18.);
    for pair in INVOICES.chunks(2) {
        let mut line = row().w_full().gap(8.);
        for &(title, w, h) in pair {
            let chosen = valid == Some(Invoice((w * 10.).round() as u16, (h * 10.).round() as u16));
            line = line.child(
                Button::new(title)
                    .on_press(move |s: &mut State| set_dims(s, w, h))
                    .dress(k, if chosen { Style::Primary } else { Style::Bordered })
                    .key(format!("invoice-{}x{}", w as u32, h as u32))
                    .w(0.)
                    .grow(1.),
            );
        }
        body = body.child(line);
    }
    body = body.child(fields_row).child(hint(
        k,
        if valid.is_some() {
            "Enter the paper dimensions in either orientation. Output size stays unchanged."
        } else {
            "Enter a width and height between 30 and 600 mm."
        },
    ));
    let footer = row()
        .w_full()
        .gap(8.)
        .justify_end()
        .child(
            Button::new("Back")
                .on_press(|s: &mut State| {
                    if let Some(p) = picker_mut(s) {
                        p.invoice = None;
                    }
                })
                .dress(k, Style::Quiet)
                .key("invoice-back"),
        )
        .child(
            Button::new("Use invoice")
                .disabled(valid.is_none())
                .on_press(accept_invoice)
                .dress(k, Style::Primary)
                .key("invoice-apply"),
        );
    Dialog::new("invoice-dimensions", "Invoice size")
        .width((width - 48.).min(sz(435.)))
        .height((height - 48.).min(sz(434.)))
        .open(true)
        .child(col().w_full().grow(1.).min_h(0.).scroll(ScrollSpec::default()).child(body))
        .footer(footer)
        .on_close(|s: &mut State| s.modal = ActiveModal::None)
        .build(k, layer);
}

/// Two items on one sheet: each can still be turned, swapped or taken off it.
fn joined(p: &doc::Page, k: &Kit) -> El {
    let mut body = col().w_full().gap(14.).child(label(k, "Two items on one sheet"));
    for (n, item) in p.sides.iter().enumerate() {
        let place = ["Upper", "Lower"][n.min(1)];
        let on = sides::allows(p, sides::Change::Turn(n));
        body = body.child(
            row()
                .w_full()
                .center_y()
                .gap(12.)
                .padding(12.)
                .radius(9.)
                .fill(k.c.bg_deep)
                .border(1., k.c.border_muted)
                .child(symbol(k, item.kind, true))
                .child(col().w(0.).grow(1.).gap(2.).child(label(k, place)).child(hint(k, item.kind.title())))
                .child(
                    rune_kit::IconButton::new(&crate::icons::ROTATE_RIGHT)
                        .label(format!("Turn the {} item right", place.to_lowercase()))
                        .on_press(move |s: &mut State| if on { sides::change(s, sides::Change::Turn(n)) })
                        .build(k)
                        .disabled(!on)
                        .opacity(if on { 1.0 } else { 0.35 })
                        .key(format!("turn-side-{n}")),
                ),
        );
    }
    body = body
        .child(
            button(k, Button::new("Swap upper and lower")
                .disabled(!sides::allows(p, sides::Change::Swap))
                .on_press(|s: &mut State| sides::change(s, sides::Change::Swap)), Style::Bordered, Size::Normal)
                .w_full()
                .key("swap-sides"),
        )
        .child(
            Button::new("Separate pages")
                .disabled(!sides::can_separate(p))
                .help("Give each its own page again, as it was")
                .on_press(sides::separate)
                .dress(k, Style::Quiet)
                .key("separate-sides"),
        );
    if !sides::can_separate(p) {
        body = body.child(hint(k, "Undo the crop, marks and redactions on this page to change its items."));
    }
    body
}

/// What choosing a type does to the page, in words.
fn steps(kind: Kind, o: Option<&PageOptions>) -> String {
    let Some(o) = o else { return "Keeps the scan as it is.".into() };
    let mut does = Vec::new();
    if o.crop {
        // A page fills most of the glass.
        let page = matches!(kind, Document | Text | Faded | Notes | Magazine);
        does.push(if page { "trims the edges" } else { "cuts it out" }.to_owned());
    }
    if o.straighten {
        does.push("straightens it".into());
    }
    if o.upright {
        does.push("turns it upright".into());
    }
    if o.clean {
        does.push("whitens the paper".into());
    }
    if o.darken {
        does.push("darkens the text".into());
    }
    if o.filters.descreen {
        does.push("removes printing dots".into());
    }
    if let Some(paper) = o.paper {
        let name = crate::options::PAPERS[crate::options::paper_index(Some(paper))];
        does.push(format!("puts it on {}", if name == "Custom" { "your sheet" } else { name }));
    } else if kind == Photo {
        does.push("keeps its own size".into());
    }
    let last = does.pop().unwrap_or_else(|| "keeps the scan as it is".into());
    let text = if does.is_empty() { last } else { format!("{} and {last}", does.join(", ")) };
    format!("{}{}.", text[..1].to_uppercase(), &text[1..])
}

pub(crate) fn panel(s: &State, k: &Kit) -> El {
    let Some(p) = doc::shown(s) else {
        return hint(k, "Scan a page or open a file to identify its contents.");
    };
    if p.film() {
        return hint(k, "Use Light and color to adjust the film scan.");
    }
    if !p.redactions.is_empty() || !p.marks.is_empty() || !p.marks_aside.is_empty() {
        return hint(
            k,
            "This page has manual marks. Changing its outline could move them. Undo the marks before changing document type.",
        );
    }
    if !p.sides.is_empty() {
        return joined(p, k);
    }
    let mut body = col().w_full().gap(14.);
    if multi::available(p) {
        if multi::reviewing(s) {
            let n = s.multi_items.as_ref().map_or(0, |(_, it)| it.len());
            body = if n < 2 {
                body.child(hint(k, "Several items need some space between them to be found. Add what is missing by hand."))
            } else {
                body.child(label(k, &format!("{n} items found")))
                    .child(hint(k, "Click a number on the scan or an item below to change its type."))
            };
            if let Some((_, items)) = &s.multi_items {
                for (n, c) in items.iter().enumerate() {
                    let title = format!("{}    {}", n + 1, c.kind.info().1);
                    body = body.child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(px(4.))
                            .child(
                                button(k, Button::new(title)
                                    .trailing_with(|c| rune::icon(&rune_kit::glyphs::CHEVRON_RIGHT, px(14.)).color(c))
                                    .on_press(move |s: &mut State| open_item(s, n)), Style::Bordered, Size::Normal)
                                    .w(0.)
                                    .grow(1.)
                                    .key(format!("set-item-{n}")),
                            )
                            .child(
                                rune_kit::IconButton::new(&rune_kit::glyphs::CLOSE)
                                    .label(format!("Leave out item {}", n + 1))
                                    .on_press(move |s: &mut State| multi::remove(s, n))
                                    .build(k)
                                    .key(format!("remove-item-{n}")),
                            ),
                    );
                }
            }
            body = body.child(
                button(k, Button::new("Add an item").help("Draw a box around something that wasn't found").on_press(crate::crop::begin_item), Style::Quiet, Size::Normal)
                    .w_full()
                    .key("add-item"),
            );
            let whole = row().child(button(k, Button::new("Keep as one page").help("The scan stays whole. You can look for its items again later.").on_press(multi::keep_whole), Style::Text, Size::Normal).key("keep-whole"));
            if n < 2 {
                return body.child(whole);
            }
            return body.child(
                button(k, Button::new(format!("Split into {n} pages")).on_press(multi::split), Style::Primary, Size::Normal)
                    .w_full()
                    .key("split-items"),
            ).child(whole);
        }
    }
    let (key, title, _, _) = p.kind.info();
    let (title, detail) = match key {
        "raw" => (title, "Choose what this page is".to_string()),
        _ if p.auto_detected => (title, format!("Recognized. {}", p.kind.detail())),
        _ => (title, p.kind.detail()),
    };
    let l = look(k);
    let wide = |b: Button, key: &'static str| button(k, b, Style::Bordered, Size::Normal).w_full().key(key);
    let quiet = |b: Button, key: &'static str| row().child(button(k, b, Style::Text, Size::Normal).key(key));
    let mut kind = col()
        .w_full()
        .gap(px(10.))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(px(12.))
                .padding(px(12.))
                .radius(px(10.))
                .border(1., l.edge)
                .role("button")
                .label(format!("Document type: {title} {detail}"))
                .help("Paper, receipts, cards and photos, with what each one sets")
                .hover_fill(l.raised)
                .hover_border(l.edge_strong)
                .key("all-types")
                .focusable(true)
                .on_press(open)
                .child(symbol(k, p.kind, true))
                .child(
                    col()
                        .w(0.)
                        .grow(1.)
                        .gap(2.)
                        .child(text(title).font(font(14., 500.)).color(k.c.text_base).a11y_hidden())
                        .child(text(detail)
                            .font(font(13., 400.)).color(k.c.text_muted).wrap().w_full().a11y_hidden()),
                )
                .child(rune::icon(&rune_kit::glyphs::CHEVRON_RIGHT, px(14.)).color(k.c.text_muted)),
        );
    let suggested = p.suggested_kind.filter(|_| key == "raw");
    if let Some(kind) = suggested {
        let mut o = kind.recipe_in(p, doc::binder_paper(s, p.id));
        if let Some(o) = o.as_mut().filter(|_| p.way_up_is_settled()) {
            o.upright = false;
        }
        let does = steps(kind, o.as_ref());
        body = body.child(
            col().w_full().gap(px(10.))
                .child(label(k, &format!("Looks like: {}", kind.title())))
                .child(button(k, Button::new(format!("Set up as {}", kind.title())).on_press(move |s: &mut State| apply(s, kind)), Style::Primary, Size::Normal)
                    .w_full().key("apply-suggested-type"))
                .child(hint(k, format!("{does} You can undo it with Clear type.")).key("suggested-steps"))
                .child(label(k, "Or something else")),
        );
    }
    if key == "raw" {
        if suggested.is_none() {
            kind = kind.child(hint(k, "A type sets the crop, clean-up and sheet that suit it. What you changed by hand stays."));
        }
    } else {
        if p.kind.profile().receipt() && p.opts.is_some_and(|o| o.color != shinscan_image::OutputColor::Color && o.clean) {
            kind = kind.child(hint(
                k,
                "Thermal print · darker ink and monochrome. Switch Color mode to Color in Light and color to keep color.",
            ));
        }
        kind = kind.child(quiet(Button::new("Clear type").on_press(|s: &mut State| apply(s, Raw)), "reset-type"));
    }
    if multi::available(p) {
        kind = kind.child(quiet(Button::new("Split into several pages").help("Finds each card, receipt or photo on the glass, to give each its own page").on_press(multi::find), "find-items"));
        let ov_dpi = p.dpi() * (p.overview.width as f32 / p.original_size.0.max(1) as f32);
        if shinscan_image::detect_book_spread(&p.overview, ov_dpi).is_some() {
            kind = kind.child(quiet(
                Button::new("Split book spread")
                    .help("Splits a two-page open book along its center spine, lifting spine shadow and gently flattening curve")
                    .on_press(doc::split_book_spread),
                "split-book-spread",
            ));
        }
    }
    if multi::can_join(s) {
        kind = kind.child(quiet(Button::new("Undo split").help("Put the items of this scan back on one page").on_press(multi::join), "join-items"));
    }
    if p.outline_uncertain {
        kind = kind.child(hint(k, "Outline uncertain. Check the automatic crop."));
    }
    body = body.child(kind);
    let partners = sides::partners(s);
    // Another page of its size may be another card, so this is offered even then.
    let two_sided = two_sided(p.kind);
    if two_sided || !partners.is_empty() {
        body = body.child(label(k, "Front and back"));
    }
    if two_sided {
        body = body
            .child(hint(k, "Turn the card over on the glass, then scan. Both sides go on one sheet."))
            .child(wide(
                Button::new("Scan other side").disabled(!sides::can_scan(s)).on_press(sides::scan_other),
                "scan-other-side",
            ));
    }
    if partners.is_empty() {
        return body;
    }
    // Pictures even for a single one: it shows which page is meant, and more pages change nothing.
    body.child(hint(k, if two_sided { "Or pick the page to put on one sheet with it." } else { "Pick the page to put on one sheet with it." }))
        .child(col().w_full().gap(8.).children(partners.chunks(3).map(|line| {
            // Empty places keep the last line's pictures as wide as the others.
            let empty = (line.len()..3).map(|_| col().w(0.).grow(1.));
            row().w_full().gap(8.).children(line.iter().map(|&j| partner(s, k, j)).chain(empty))
        })))
}

/// A page to put on one sheet with the shown one.
fn partner(s: &State, k: &Kit, j: usize) -> El {
    let p = &s.pages[j];
    let l = crate::chrome::look(k);
    let h = px(64.);
    let picture = match &p.thumb {
        Some((_, t)) => {
            let (w, th) = (t.size().0 as f32, t.size().1 as f32);
            // Of a whole scan, only the card on it.
            let [x0, y0, x1, y1] = sides::uncut_rect(p).unwrap_or([0., 0., 1., 1.]);
            let (cw, ch) = ((x1 - x0) * w, (y1 - y0) * th);
            let f = (px(84.) / cw).min((h - px(12.)) / ch);
            el().w(cw * f).h(ch * f).clip_rounded(px(2.)).child(el().pixels(t).w(w * f).h(th * f).absolute(-x0 * w * f, -y0 * th * f))
        }
        None => symbol(k, p.kind, false),
    };
    let name = format!("Page {}", j + 1);
    let item = col()
        .key(format!("combine-with-{}", j + 1))
        .w(0.)
        .grow(1.)
        .gap(px(4.))
        .pb(px(6.))
        .radius(px(8.))
        .border(1., l.edge)
        .hover_fill(l.raised)
        .focusable(true)
        .role("button")
        .label(format!("Put on one sheet with page {}", j + 1))
        .help("Both at real size, one above the other in the middle of the sheet")
        .on_press(move |s: &mut State| sides::combine(s, j))
        .child(col().w_full().h(h).center().child(picture))
        .child(row().w_full().justify_center().child(text(name).font(k.ty.text_small).color(k.c.text_base)).a11y_hidden());
    k.focus_ring(k.apply_interaction_motion(item), 2.0, 2.0)
}

/// Kinds that are scanned front and back.
pub(crate) fn two_sided(kind: Kind) -> bool {
    matches!(kind, Id | Business)
}

// Native strokes share one small coordinate system, including the roll's torn edge.
fn symbol(k: &Kit, kind: Kind, active: bool) -> El {
    use rune::{LineCap, Path, Shape, canvas_with};
    let ink = if active { k.c.text_base } else { k.c.text_muted };
    let detail_ink = if kind == Faded { ink.alpha(0.45) } else { k.c.text_muted };
    let scale = sz(1.);
    canvas_with(move |_, _| {
        let point = |x: f32, y: f32| [x * scale, y * scale];
        let path = |points: &[(f32, f32)]| {
            let mut p = Path::new().move_to(point(points[0].0, points[0].1));
            for &(x, y) in &points[1..] {
                p = p.line_to(point(x, y));
            }
            p
        };
        let (outline, detail) = match kind {
            Receipt => {
                let (x, y) = (7., 35.);
                (
                    path(&[(x, 2.), (y, 2.), (y, 37.), (y - 4., 34.), (21., 38.), (x + 4., 34.), (x, 37.)]).close(),
                    path(&[(x + 4., 9.), (y - 4., 9.)])
                        .move_to(point(x + 4., 15.))
                        .line_to(point(y - 4., 15.))
                        .move_to(point(x + 4., 21.))
                        .line_to(point(y - 4., 21.))
                        .move_to(point(21., 28.))
                        .line_to(point(y - 4., 28.)),
                )
            }
            Passport => (
                path(&[(1., 5.), (41., 5.), (41., 35.), (1., 35.)]).close(),
                path(&[(6., 10.), (15., 10.), (15., 22.), (6., 22.)])
                    .close()
                    .move_to(point(21., 12.))
                    .line_to(point(35., 12.))
                    .move_to(point(21., 18.))
                    .line_to(point(30., 18.))
                    .move_to(point(6., 27.))
                    .line_to(point(36., 27.))
                    .move_to(point(6., 31.))
                    .line_to(point(36., 31.)),
            ),
            Id | Business | Photo => {
                let draw = match kind {
                    Id => path(&[(6., 16.), (15., 16.), (15., 25.), (6., 25.)])
                        .close()
                        .move_to(point(21., 17.))
                        .line_to(point(35., 17.))
                        .move_to(point(21., 23.))
                        .line_to(point(30., 23.)),
                    Business => path(&[(7., 15.), (22., 15.)])
                        .move_to(point(7., 21.))
                        .line_to(point(34., 21.))
                        .move_to(point(7., 25.))
                        .line_to(point(27., 25.)),
                    _ => path(&[(5., 28.), (14., 19.), (19., 24.), (28., 14.), (37., 26.)]),
                };
                (path(&[(2., 8.), (40., 8.), (40., 32.), (2., 32.)]).close(), draw)
            }
            _ => {
                let mut marks = Path::new();
                for i in 0..match kind {
                    Raw => 0,
                    Text => 5,
                    _ => 4,
                } {
                    let y = 13. + i as f32 * 4.5;
                    marks = marks.move_to(point(12., y)).line_to(point(if i == 3 { 22. } else { 29. }, y));
                }
                if kind == Notes {
                    marks = path(&[(11., 23.), (16., 16.), (14., 25.), (20., 19.), (22., 24.), (29., 22.)]);
                }
                if kind == Magazine {
                    marks = path(&[(12., 12.), (29., 12.), (29., 21.), (12., 21.)])
                        .close()
                        .move_to(point(12., 26.))
                        .line_to(point(28., 26.));
                }
                if matches!(kind, Invoice(..)) {
                    marks = marks
                        .move_to(point(23., 12.))
                        .line_to(point(23., 27.))
                        .move_to(point(24., 32.))
                        .line_to(point(29., 32.));
                }
                (path(&[(8., 2.), (26., 2.), (34., 10.), (34., 38.), (8., 38.)]).close(), marks)
            }
        };
        Shape::new()
            .fill_path(&outline, ink.alpha(0.06))
            .stroke_path(&outline, 1.35 * scale, LineCap::Round, ink)
            .stroke_path(&detail, 1.35 * scale, LineCap::Round, detail_ink)
    })
    .w(sz(42.))
    .h(sz(40.))
    .a11y_hidden()
}

fn tile(k: &Kit, kind: Kind, current: Kind) -> El {
    let (key, title, detail, settings) = kind.info();
    let active = key == current.info().0;
    let tile = col()
        .w(0.)
        .grow(1.)
        .h(sz(127.))
        .gap(3.)
        .center()
        .radius(10.)
        .key(format!("type-{key}"))
        .fill(if active { k.c.layer_02 } else { k.c.layer_01 })
        .border(1.5, if active { k.c.text_base } else { k.c.border_muted })
        .focusable(true)
        .role("button")
        .label(format!("{title}, {detail}, {settings}"))
        .checked(active)
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            pick(s, kind);
            if matches!(kind, Invoice(..)) {
                tx.focus_when_shown_in("invoice-field-0", "input", false);
            }
        })
        .child(symbol(k, kind, active))
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).a11y_hidden())
        .child(text(detail).font(k.caption()).color(k.c.text_muted).a11y_hidden())
        .child(text(settings).font(k.caption()).color(k.c.text_base).a11y_hidden());
    k.focus_ring(panels::card_feedback(k, tile, active), 2., 2.)
}

pub(crate) fn gallery(s: &State, k: &Kit, layer: &mut Vec<El>, width: f32, height: f32) {
    let (Some(picker), Some(selected)) = (picker_ref(s), current(s)) else {
        return;
    };
    if let Some(fields) = &picker.invoice {
        return invoice_dialog(fields, k, layer, width, height);
    }
    let w = (width - 40.).min(sz(890.));
    let cols = (((w - 40.) / sz(190.)).floor() as usize).clamp(1, 4);
    let tabs = panels::gallery_filters(k, "type-group", "Document category", GROUPS, picker.group, |s, i| {
        if let Some(p) = picker_mut(s) {
            p.group = i;
        }
    });
    let kinds: Vec<_> = TYPES.iter().copied().filter(|t| picker.group == 0 || picker.group == t.group()).collect();
    let mut grid = col().w_full().padding(18.).gap(10.);
    for group in kinds.chunks(cols) {
        let mut line = row().w_full().gap(10.);
        for &kind in group {
            line = line.child(tile(k, kind, selected));
        }
        for _ in group.len()..cols {
            line = line.child(col().w(0.).grow(1.));
        }
        grid = grid.child(line);
    }
    Dialog::new("input-gallery", "Document type")
        .open(true)
        .width(w)
        .height((height - 40.).min(sz(678.)))
        .description(if let Some(i) = picker.item {
            format!("Item {} · Choose the adjustments to apply when splitting.", i + 1)
        } else {
            format!(
                "Page {} · Choose a type to update the preview from the original scan.",
                doc::selected_index(s).unwrap_or(0) + 1
            )
        })
        .child(
            col()
                .w_full()
                .min_h(0.)
                .grow(1.)
                .child(tabs)
                .child(col().w_full().h(1.).fill(k.c.border_muted))
                .child(panels::gallery_grid(
                    col()
                        .key(format!("types-grid-{}", picker.group))
                        .w_full()
                        .min_h(0.)
                        .grow(1.)
                        .scroll(ScrollSpec::default())
                        .child(grid),
                )),
        )
        .on_close(|s: &mut State| s.modal = ActiveModal::None)
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinscan_devices::{ColorMode, ScanRequest, Source};
    use shinscan_image::Image16;
    use std::sync::Arc;

    fn two_items() -> State {
        let mut s = crate::initial_state();
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 100,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let mut img = Image16 {
            width: 800,
            height: 600,
            srgb: true,
            data: vec![65535; 800 * 600 * 4],
        };
        for y in 140..400 {
            for x in 60..320 {
                // Item 0: monochrome receipt on white lid.
                img.data[(y * 800 + x) * 4..][..3].copy_from_slice(&[14000, 14000, 14000]);
            }
            for x in 450..760 {
                // Item 1: vivid blue color photo on white lid.
                img.data[(y * 800 + x) * 4..][..3].copy_from_slice(&[13000, 30000, 50000]);
            }
        }
        let page = doc::new_page(&mut s, img, req, String::new());
        let id = page.id;
        s.pages.push(page);
        doc::render_now(&mut s, id);
        doc::select(&mut s, 0);
        s.panel_tab = crate::workspace::IDENTIFY;
        s
    }

    #[test]
    fn edits_apply_synchronously_to_each_page_and_manual_switches_survive_a_type_change() {
        use crate::page_state::{PageEdit, ToneEdit, edit_page, edit_tone};
        let mut s = two_items();
        let raw_cap = s.pages[0].capture_id;
        let raw_res = s.captures.get(raw_cap).unwrap().resident.clone().unwrap();
        apply(&mut s, Receipt);
        edit_page(&mut s, PageEdit::ToggleStraighten); // Receipt turned it on; now off
        edit_page(&mut s, PageEdit::SetColor(shinscan_image::OutputColor::Color)); // Receipt turned Gray on; now Color
        edit_page(&mut s, PageEdit::SetPaper(Some((158.5, 245.))));
        s.compare = crate::before::Look::Before;
        edit_tone(&mut s, ToneEdit::Exposure(0.75));
        assert_eq!(s.compare, crate::before::Look::After);
        doc::duplicate_selected(&mut s);
        assert_eq!(s.pages[1].capture_id, s.pages[0].capture_id);
        assert_ne!(s.pages[1].id, s.pages[0].id);
        assert_eq!(s.pages[0].opts, s.pages[1].opts);
        assert_eq!(s.pages[0].tone.exposure, 0.75);
        apply(&mut s, Text);
        let copy = s.pages[1].opts.unwrap();
        assert!(!copy.straighten && copy.color == shinscan_image::OutputColor::Color && copy.clean);
        assert_eq!(copy.filters.sharpen, 1);
        assert_eq!(copy.paper, Some((158.5, 245.)));
        edit_page(&mut s, PageEdit::ToggleStraighten); // on for page 1 only
        edit_tone(&mut s, ToneEdit::Exposure(-0.5));
        doc::select(&mut s, 0);
        for i in [0, 1, 0, 1] {
            doc::select(&mut s, i);
            let shown = doc::shown(&s).unwrap();
            assert_eq!(shown.effective_opts().straighten, i == 1);
            assert_eq!(shown.tone.exposure, if i == 0 { 0.75 } else { -0.5 });
            assert_eq!(shown.effective_opts().paper, Some((158.5, 245.)));
            assert_eq!(shown.kind, if i == 0 { Receipt } else { Text });
            assert_eq!(shown.capture_id, raw_cap);
            assert!(Arc::ptr_eq(&raw_res, s.captures.get(shown.capture_id).unwrap().resident.as_ref().unwrap()));
        }
    }

    #[test]
    fn capture_first_and_edit_without_changing_scanner_or_original() {
        let mut s = two_items();
        let cap_id = s.pages[0].capture_id;
        let raw_res = s.captures.get(cap_id).unwrap().resident.clone().unwrap();
        let raw_img = raw_res.native.to_rgba16().unwrap();
        let p = &s.pages[0];
        assert!(p.opts.is_none());
        assert!(crate::wide(&p.image().unwrap()).data == raw_img.data);
        let req = p.req.clone();
        let mut typed = Receipt.recipe(p).unwrap();
        // Full glass contains the vivid blue photo (item 1), so smart color detection preserves Color.
        assert!(typed.color == shinscan_image::OutputColor::Color && typed.clean && typed.crop && typed.straighten);
        typed.paper = Some((210., 297.));
        s.pages[0].opts = Some(typed);
        let p = &s.pages[0];
        let form = Invoice(1540, 2250).recipe(p).unwrap();
        assert_eq!(form.profile, ItemProfile::Fixed(1540, 2250));
        assert_eq!(form.paper, typed.paper);
        assert_eq!(Raw.recipe(p).unwrap().paper, typed.paper);
        assert!(form.color == shinscan_image::OutputColor::Color && !Id.recipe(p).unwrap().clean);
        assert!(Arc::ptr_eq(&raw_res, s.captures.get(p.capture_id).unwrap().resident.as_ref().unwrap()));
        assert_eq!(p.req.resolution, req.resolution);
        assert_eq!(p.req.color_mode, req.color_mode);
    }

    /// Lines of made-up letters with more risers than tails, as in Latin print.
    fn print_page() -> shinscan_image::Image16 {
        let (w, h) = (850usize, 1100usize);
        let mut img = shinscan_image::Image16 { width: w as u32, height: h as u32, data: vec![65535; w * h * 4], srgb: true };
        let mut bar = |x: usize, y: usize, bw: usize, bh: usize| {
            for yy in y..y + bh {
                img.data[(yy * w + x) * 4..(yy * w + x + bw) * 4].chunks_exact_mut(4).for_each(|p| p[..3].fill(0));
            }
        };
        for line in 0..24 {
            let y = 100 + line * 36;
            for n in 0..52 {
                let x = 100 + n * 12;
                bar(x, y, 7, 9);
                match (n + line) % 7 {
                    0 | 2 | 5 => bar(x, y - 6, 2, 6),
                    3 if n % 2 == 0 => bar(x + 5, y + 9, 2, 5),
                    _ => {}
                }
            }
        }
        img
    }

    #[test]
    fn a_page_is_turned_upright_once_and_then_only_by_hand() {
        let mut s = crate::initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 100, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let lying = shinscan_image::rotate_quarters(&print_page(), 2);
        let page = doc::new_page(&mut s, lying, req, String::new());
        let id = page.id;
        s.pages.push(page);
        doc::select(&mut s, 0);
        let way = |s: &State| (s.pages[0].auto_turns, s.pages[0].turns, s.pages[0].look_up);
        doc::render_now(&mut s, id);
        assert_eq!(way(&s), (0, 0, false), "an opened scan lies as it came");
        apply(&mut s, Document);
        assert_eq!(way(&s), (0, 0, true));
        doc::render_now(&mut s, id);
        assert_eq!(way(&s), (2, 0, false));
        // Nothing else looks again, not even with nothing left to read.
        for edit in [PageEdit::ToggleClean, PageEdit::ToggleCrop, PageEdit::ToggleStraighten, PageEdit::ResetSection(crate::workspace::CROP)] {
            edit_page(&mut s, edit);
            assert_eq!(way(&s), (2, 0, false), "{edit:?}");
        }
        s.pages[0].opts.as_mut().unwrap().upright = false;
        doc::render_now(&mut s, id);
        assert_eq!(way(&s), (2, 0, false));
        // Another type looks once more, and without one the scan lies as it came.
        apply(&mut s, Text);
        assert_eq!(way(&s), (2, 0, true));
        doc::render_now(&mut s, id);
        apply(&mut s, Raw);
        assert_eq!(way(&s), (0, 0, false));
        // Turned by hand while it is still looked for: from what is seen, and it stays.
        apply(&mut s, Document);
        doc::rotate(&mut s, 1);
        assert_eq!(way(&s), (0, 1, false));
        for kind in [Text, Raw, Receipt] {
            apply(&mut s, kind);
            doc::render_now(&mut s, id);
            assert_eq!(way(&s), (0, 1, false), "{kind:?}");
        }
    }

    /// Only print is turned by the look of its lines. For anything else they must also be readable.
    #[test]
    fn what_only_looks_like_print_turns_no_photo() {
        let scan = Arc::new(shinscan_image::NativeImage::compact(&shinscan_image::rotate_quarters(&print_page(), 2)));
        let look = |upright| {
            let opts = shinscan_image::PageOptions { upright, ..Default::default() };
            crate::jobs::render_page_axes(&scan, None, Some(opts), crate::jobs::Turns { found: None, own: 0 }, 100.0, (100.0, 100.0)).1.upright
        };
        assert_eq!((look(true), look(false)), (2, 0));
    }

    #[test]
    fn a_black_box_keeps_the_page_from_turning_under_it() {
        let mut s = two_items();
        s.pages[0].redactions.push([0.1, 0.1, 0.2, 0.2]);
        edit_page(&mut s, PageEdit::ApplyKind(Document));
        assert!(!s.pages[0].look_up);
    }

    #[test]
    fn invoice_draft_accepts_decimal_comma_and_cancel_changes_nothing() {
        let fields = |w: &str, h: &str| [TextEdit::new(w), TextEdit::new(h)];
        assert_eq!(dimensions(&fields("155,5", "201.2")), Some(Invoice(1555, 2012)));
        for w in ["", "0", "NaN", "-3", "850", "2e9999"] {
            assert_eq!(dimensions(&fields(w, "210")), None);
        }
        let mut s = two_items();
        open(&mut s);
        pick(&mut s, Invoice(1400, 2100));
        set_dims(&mut s, 148., 210.);
        s.modal = ActiveModal::None;
        assert_eq!(s.pages[0].kind, Raw);
        assert!(s.pages[0].opts.is_none());
    }

    /// An opened scan of a card: setting it up says what it will do and does it, clearing the type
    /// brings the scan back, and Crop alone cuts out the same card and changes nothing else.
    #[test]
    fn a_card_on_an_opened_scan_is_set_up_cleared_and_cropped() {
        let mut s = crate::initial_state();
        let req = ScanRequest { source: Source::Flatbed, resolution: 200, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let page = doc::new_page(&mut s, shinscan_image::synthetic_cards(1700, 2338, 200.0, false), req, String::new());
        s.pages.push(page);
        doc::select(&mut s, 0);
        let render = |s: &mut State| {
            let id = s.pages[0].id;
            doc::render_now(s, id);
            s.pages[0].pending = false;
            let img = s.pages[0].rendered.clone().unwrap();
            [img.width, img.height].map(|v| (v as f32 / 200.0 * 25.4).round() as u32)
        };
        let whole = render(&mut s);
        assert_eq!((whole, s.pages[0].kind, s.pages[0].suggested_kind), ([216, 297], Raw, Some(Id)));
        assert_eq!(steps(Id, Id.recipe(&s.pages[0]).as_ref()), "Cuts it out, straightens it, turns it upright and puts it on A4.");

        apply(&mut s, Id);
        assert_eq!(render(&mut s), [86, 54]);
        assert_eq!(s.pages[0].opts.unwrap().paper, Some((210.0, 297.0)));
        apply(&mut s, Raw);
        assert!(s.pages[0].opts.is_none());
        assert_eq!(render(&mut s), whole);

        // As it lies: on its side.
        edit_page(&mut s, PageEdit::ToggleCrop);
        let [w, h] = render(&mut s);
        assert!((54..=60).contains(&w) && (86..=91).contains(&h) && s.pages[0].opts.unwrap().paper.is_none(), "{w} x {h}");
        edit_page(&mut s, PageEdit::ToggleCrop);
        assert!(s.pages[0].opts.is_none());
        assert_eq!(render(&mut s), whole);

        // By hand it starts around the card.
        crate::crop::begin(&mut s);
        let crate::page_state::CanvasTool::Crop(e) = &s.tool else { panic!("no box") };
        assert!(e.rect[2] - e.rect[0] < 0.5 && e.rect[3] - e.rect[1] < 0.5);
        crate::crop::finish(&mut s, false);

        // A sheet chosen by hand stays.
        edit_page(&mut s, PageEdit::SetPaper(Some((148.0, 210.0))));
        apply(&mut s, Id);
        apply(&mut s, Raw);
        assert_eq!(s.pages[0].opts.unwrap().paper, Some((148.0, 210.0)));
    }

    #[test]
    fn a_new_scan_of_several_things_shows_them_and_splits_only_when_asked() {
        let card = |y: f32| shinscan_image::Item { center: [400., y], size: [337., 212.5], angle_deg: 0. };
        // `fresh`: the first render of a new scan; anything else must leave the page alone.
        let render = |s: &mut State, fresh: bool, cards: Vec<shinscan_image::Item>| {
            let apart = cards.into_iter().map(|it| (it, Id)).collect();
            let img = s.pages[0].rendered.clone().unwrap();
            let small = Arc::new(crate::wide(&img));
            let p = &mut s.pages[0];
            p.auto_identify = fresh;
            p.rendered_size = None;
            let result = crate::jobs::PageResult { apart, suggested_kind: Some(Document), ..Default::default() };
            let ev = crate::jobs::Event::Processed { id: p.id, rev: p.rev, small, image: img, result };
            crate::handle(s, ev);
        };
        for (fresh, cards) in [(false, vec![card(150.), card(450.)]), (true, vec![card(150.)]), (true, vec![])] {
            let mut s = two_items();
            render(&mut s, fresh, cards);
            assert!(s.pages.len() == 1 && !multi::reviewing(&s) && !multi::can_join(&s));
            assert_eq!(s.pages[0].kind, if fresh { Document } else { Raw });
        }

        // An earlier scan has the type it was given, whatever it looks like.
        let mut s = two_items();
        s.pages[0].known_kind = Some(Receipt);
        render(&mut s, true, vec![card(150.), card(450.)]);
        assert!(s.pages[0].kind == Receipt && s.pages[0].opts.is_some() && !multi::reviewing(&s));

        let mut s = two_items();
        s.panel_tab = crate::workspace::CLEAN;
        render(&mut s, true, vec![card(150.), card(450.)]);
        assert!(s.pages.len() == 1 && s.pages[0].kind == Raw && multi::reviewing(&s));
        // One item after all: now it gets the type it looks like.
        multi::keep_whole(&mut s);
        assert!(s.pages[0].kind == Document && s.pages[0].offer.is_none() && !multi::reviewing(&s));

        let mut s = two_items();
        let (id, cap_id) = (s.pages[0].id, s.pages[0].capture_id);
        render(&mut s, true, vec![card(150.), card(450.)]);
        multi::split(&mut s);
        assert_eq!(s.pages.len(), 2);
        assert!(s.pages.iter().all(|p| p.kind == Id && p.region.is_some() && p.capture_id == cap_id));
        assert!(s.pages.iter().all(|p| p.opts.is_some_and(|o| o.upright && !o.clean)));
        assert_eq!(doc::selected_index(&s), Some(0));

        // Either card can get its own back, though the other one lies beside it.
        for i in 0..2 {
            doc::select(&mut s, i);
            let id = s.pages[i].id;
            doc::render_now(&mut s, id);
            s.pages[i].pending = false;
            assert!(two_sided(s.pages[i].kind) && crate::sides::item_mm(&s.pages[i]).is_some());
        }
        doc::select(&mut s, 0);
        // Hand edits would be lost, so they keep the pages apart.
        s.pages[1].crop = Some(shinscan_image::CropRect::default());
        assert!(!multi::can_join(&s));
        s.pages[1].crop = None;
        multi::join(&mut s);
        assert_eq!(s.pages.len(), 1);
        let p = &s.pages[0];
        assert!(p.id == id && p.region.is_none() && p.opts.is_none() && p.kind == Raw && !p.auto_identify);
        assert!(multi::reviewing(&s) && s.multi_items.as_ref().unwrap().1.iter().all(|c| c.kind == Id));
        assert_eq!(doc::selected_index(&s), Some(0));
    }

    #[test]
    fn an_opened_scan_shows_its_items_and_takes_one_drawn_by_hand() {
        let mut s = two_items();
        multi::find(&mut s);
        let found: Vec<_> = s.multi_items.take().unwrap().1.iter().map(|c| (c.region, Id)).collect();
        s.panel_tab = crate::workspace::CLEAN;
        s.pages[0].offer = Some(multi::Offer::new(&found));
        doc::select(&mut s, 0);
        let items = |s: &State| s.multi_items.as_ref().map(|(_, v)| v.iter().map(|c| (c.region, c.kind)).collect::<Vec<_>>());
        assert!(multi::reviewing(&s) && items(&s) == Some(found.clone()) && s.pages.len() == 1);

        // One is left out, and comes back by a loose box around it; giving up adds nothing.
        multi::remove(&mut s, 0);
        let (w, h) = (s.pages[0].original_size.0 as f32, s.pages[0].original_size.1 as f32);
        let it = found[0].0;
        let around = [(it.center[0] - it.size[0] / 2.0 - 9.0) / w, (it.center[1] - it.size[1] / 2.0 - 7.0) / h, (it.center[0] + it.size[0] / 2.0 + 6.0) / w, (it.center[1] + it.size[1] / 2.0 + 8.0) / h];
        for keep in [false, true] {
            crate::crop::begin_item(&mut s);
            let crate::page_state::CanvasTool::Crop(e) = &mut s.tool else { panic!("no box") };
            e.rect = around;
            crate::crop::finish(&mut s, keep);
            assert_eq!(items(&s).unwrap().len(), 1 + usize::from(keep));
        }
        let back = items(&s).unwrap()[1].0;
        assert!((0..2).all(|k| (back.center[k] - it.center[k]).abs() < 10.0 && (back.size[k] - it.size[k]).abs() < 17.0), "{back:?} {it:?}");
        assert!(s.pages[0].crop.is_none());

        // Another panel hides them. Coming back shows them as they were left, until it is one item.
        let left = items(&s);
        crate::ui::select_workspace(&mut s, crate::workspace::CLEAN);
        doc::select(&mut s, 0);
        assert!(s.multi_items.is_none() && s.panel_tab == crate::workspace::CLEAN);
        crate::ui::select_workspace(&mut s, crate::workspace::IDENTIFY);
        assert_eq!(items(&s), left);
        multi::keep_whole(&mut s);
        doc::select(&mut s, 0);
        assert!(s.multi_items.is_none());
    }

    #[test]
    fn numbered_items_keep_independent_recipes_and_share_the_original() {
        let mut s = two_items();
        let cap_id = s.pages[0].capture_id;
        let original = s.captures.get(cap_id).unwrap().resident.clone().unwrap();
        multi::find(&mut s);
        assert_eq!(s.multi_items.as_ref().unwrap().1.len(), 2);
        for (i, kind) in [(0, Receipt), (1, Photo)] {
            open_item(&mut s, i);
            pick(&mut s, kind);
        }
        assert_eq!(s.pages.len(), 1);
        assert_eq!(s.pages[0].kind, Raw);
        multi::split(&mut s);
        assert_eq!(s.pages.len(), 2);
        assert!(s.pages.iter().all(|p| p.region.is_some() && p.capture_id == cap_id));
        assert!(Arc::ptr_eq(s.captures.get(cap_id).unwrap().resident.as_ref().unwrap(), &original));
        assert_eq!(s.pages[0].kind, Receipt);
        assert_eq!(s.pages[0].opts.unwrap().color, shinscan_image::OutputColor::Gray);
        assert_eq!(s.pages[1].kind, Photo);
        assert_eq!(s.pages[1].opts.unwrap().color, shinscan_image::OutputColor::Color);
        assert_eq!(s.pages[1].opts.unwrap().filters.grain, 1);
        assert!(s.multi_items.is_none());
        let photo_rev = s.pages[1].rev;
        apply(&mut s, Document);
        assert_eq!(s.pages[0].kind, Document);
        assert_eq!(s.pages[0].opts.unwrap().color, shinscan_image::OutputColor::Color);
        assert_eq!(s.pages[1].rev, photo_rev);
        assert_eq!(s.pages[1].kind, Photo);
        assert!(s.pages.iter().all(|p| p.capture_id == cap_id));
        assert!(Arc::ptr_eq(s.captures.get(cap_id).unwrap().resident.as_ref().unwrap(), &original));
    }

    #[test]
    fn tilted_white_on_white_receipt_detects_classifies_and_stays_upright() {
        // End-to-end regression for a real-world tilted thermal receipt on a white flatbed lid:
        // 58 × 125 mm cool-white receipt rotated +2.3° on a 216 × 297 mm warm-white bed at 150 dpi,
        // with horizontal all-caps text rows (classic POS receipt).
        let dpi = 150.0f32;
        let ppmm = dpi / 25.4;
        let (w, h) = ((216.0 * ppmm).round() as usize, (297.0 * ppmm).round() as usize);
        let (cx, cy) = (w as f32 * 0.50, h as f32 * 0.42);
        let (hw, hh) = (29.0 * ppmm, 62.5 * ppmm);
        let angle = 2.3f32.to_radians();
        let (cos, sin) = (angle.cos(), angle.sin());
        let mut data = vec![0u16; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let rx = dx * cos + dy * sin;
                let ry = -dx * sin + dy * cos;
                let idx = (y * w + x) * 4;
                if rx.abs() <= hw && ry.abs() <= hh {
                    // Cool-white thermal paper (subtle blue-tinted white vs warm lid).
                    let mut rgb = [62000u16, 62600, 64100];
                    // Draw 16 horizontal lines of block all-caps characters with word gaps.
                    let local_x = rx + hw;
                    let local_y = ry + hh;
                    let margin_x = 5.0 * ppmm;
                    let margin_y = 10.0 * ppmm;
                    if local_x >= margin_x
                        && local_x <= 2.0 * hw - margin_x
                        && local_y >= margin_y
                        && local_y <= 2.0 * hh - margin_y
                    {
                        let line_pitch = 6.2 * ppmm;
                        let in_line = (local_y - margin_y) % line_pitch;
                        let line_idx = ((local_y - margin_y) / line_pitch) as usize;
                        let char_pitch = 2.4 * ppmm;
                        let in_char = (local_x - margin_x) % char_pitch;
                        let char_idx = ((local_x - margin_x) / char_pitch) as usize;
                        let glyph_h = 2.8 * ppmm;
                        if in_line < glyph_h && in_char < 1.5 * ppmm && (char_idx + line_idx) % 7 != 0 {
                            // Vertical stems + top/bottom bars like uppercase thermal print.
                            if in_char < 0.45 * ppmm || in_char > 1.05 * ppmm || in_line < 0.45 * ppmm || in_line > glyph_h - 0.45 * ppmm {
                                rgb = [7500, 7500, 7500];
                            }
                        }
                    }
                    data[idx..idx + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 65535]);
                } else {
                    // Slightly warmer flatbed lid white.
                    data[idx..idx + 4].copy_from_slice(&[64600, 64200, 62800, 65535]);
                }
            }
        }
        let raw = shinscan_image::Image16 { width: w as u32, height: h as u32, data, srgb: true };
        // Mirror jobs::detect_glass_rect: straighten + crop probe on full flatbed.
        let probe = shinscan_image::PageOptions {
            crop: true,
            straighten: true,
            profile: ItemProfile::Automatic,
            ..Default::default()
        };
        let (fit, outlined) = shinscan_image::fit_scan(&raw, dpi, probe);
        assert!(outlined || fit.edges.iter().any(|&e| e), "white-on-white tilted receipt edges must be found");
        let [l, t, r, b] = fit.crop;
        let rect = [
            l as f32 / raw.width as f32,
            t as f32 / raw.height as f32,
            r as f32 / raw.width as f32,
            b as f32 / raw.height as f32,
        ];
        let det_w_mm = (r - l) as f32 / ppmm;
        let det_h_mm = (b - t) as f32 / ppmm;
        assert!((50.0..=66.0).contains(&det_w_mm), "detected receipt width {det_w_mm:.1} mm out of range");
        assert!((112.0..=138.0).contains(&det_h_mm), "detected receipt height {det_h_mm:.1} mm out of range");
        // Classification must recognize Receipt, never Text page.
        let ink = shinscan_image::ink(&raw);
        let kind = classify(&raw, dpi, Some(rect), ink);
        assert_eq!(kind, Some(Receipt), "tilted 58mm receipt should auto-classify as Receipt, got {kind:?}");
        // Full Receipt recipe with upright enabled must NOT rotate it 90° sideways.
        let opts = shinscan_image::PageOptions {
            crop: true,
            straighten: true,
            upright: true,
            clean: true,
            despeckle: true,
            color: shinscan_image::OutputColor::Gray,
            profile: ItemProfile::Receipt,
            ..Default::default()
        };
        let (final_img, final_report) = crate::jobs::render_page(&raw, None, Some(opts), 0, dpi);
        assert_eq!(final_report.upright, 0, "upright all-caps receipt must never be rotated sideways (upright={})", final_report.upright);
        assert!(final_img.height > final_img.width, "receipt output must remain portrait ({}×{})", final_img.width, final_img.height);
    }

    #[test]
    fn document_with_small_color_logo_keeps_color_and_switches_modes_nondestructively() {
        use crate::page_state::{PageEdit, edit_page};
        use shinscan_image::OutputColor;
        // 150 dpi A4 white document with black text + a small red/blue company logo (~0.5% of total area).
        let dpi = 150.0f32;
        let (w, h) = (1240usize, 1754usize);
        let mut data = vec![63500u16; w * h * 4];
        for p in data.chunks_exact_mut(4) {
            p[3] = 65535;
        }
        // Small colored header badge (140 × 80 px = ~0.5% of page).
        for y in 90..170 {
            for x in 100..240 {
                let idx = (y * w + x) * 4;
                data[idx..idx + 4].copy_from_slice(&[54000, 12000, 14000, 65535]);
            }
        }
        // Horizontal black text rows across the page.
        for row_i in 0..24 {
            let y0 = 260 + row_i * 55;
            for y in y0..y0 + 10 {
                for x in 120..1080 {
                    if (x / 18) % 5 != 0 {
                        let idx = (y * w + x) * 4;
                        data[idx..idx + 4].copy_from_slice(&[8000, 8000, 8000, 65535]);
                    }
                }
            }
        }
        let img = shinscan_image::Image16 { width: w as u32, height: h as u32, data, srgb: true };
        assert!(has_meaningful_color(&img, None), "small colored logo on A4 must be detected as meaningful color");
        assert_eq!(classify(&img, dpi, None, shinscan_image::ink(&img)), Some(Document), "color document must NOT be classified as monochrome Text");

        // Switching Color -> Gray -> B&W -> Color must work non-destructively per page from raw original.
        let mut s = crate::initial_state();
        let req = shinscan_devices::ScanRequest {
            source: shinscan_devices::Source::Flatbed,
            resolution: 150,
            color_mode: shinscan_devices::ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        let p = doc::new_page(&mut s, img.clone(), req, "color-doc".into());
        let id = p.id;
        s.pages.push(p);
        s.selection = crate::page_state::Selection::Page(id);
        doc::duplicate_selected(&mut s);

        edit_page(&mut s, PageEdit::SetColor(OutputColor::Gray));
        let raw_cap = s.captures.get(s.pages[1].capture_id).unwrap().resident.as_ref().unwrap().native.to_rgba16().unwrap();
        let (gray_img, _) = crate::jobs::render_page(&raw_cap, None, s.pages[1].opts, 0, dpi);
        let gp = &gray_img.data[(130 * w + 170) * 4..];
        assert_eq!(gp[0], gp[1], "Gray mode must produce neutral RGB channels");
        assert_eq!(gp[1], gp[2]);

        edit_page(&mut s, PageEdit::SetColor(OutputColor::BlackAndWhite));
        let (bw_img, _) = crate::jobs::render_page(&raw_cap, None, s.pages[1].opts, 0, dpi);
        let bp = &bw_img.data[(130 * w + 170) * 4..];
        assert_eq!(bp[0], bp[1]);
        assert!(bp[0] < 15000 || bp[0] > 55000, "B&W mode must push pixels strongly toward black or white");

        // Switching back to Color restores the vivid red logo from the untouched original!
        edit_page(&mut s, PageEdit::SetColor(OutputColor::Color));
        let (col_img, _) = crate::jobs::render_page(&raw_cap, None, s.pages[1].opts, 0, dpi);
        let cp = &col_img.data[(130 * w + 170) * 4..];
        assert!(cp[0] > cp[1] + 25000, "switching back to Color must restore original red logo ({:?})", &cp[..3]);
        assert_eq!(s.pages[0].effective_opts().color, OutputColor::Color);
    }

    #[test]
    fn monochrome_text_on_warm_tinted_paper_has_no_false_color() {
        let dpi = 150.0f32;
        let (w, h) = (1240usize, 1754usize);
        // Slightly warm cream paper (R > G > B) with pure dark grey text.
        let mut data = vec![0u16; w * h * 4];
        for p in data.chunks_exact_mut(4) {
            p.copy_from_slice(&[63800, 62200, 58800, 65535]);
        }
        for row_i in 0..24 {
            let y0 = 200 + row_i * 55;
            for y in y0..y0 + 10 {
                for x in 120..1080 {
                    if (x / 18) % 5 != 0 {
                        let idx = (y * w + x) * 4;
                        data[idx..idx + 4].copy_from_slice(&[9500, 9300, 9000, 65535]);
                    }
                }
            }
        }
        let img = shinscan_image::Image16 { width: w as u32, height: h as u32, data, srgb: true };
        assert!(!has_meaningful_color(&img, None), "warm cream paper with black ink must NOT trigger false color");
        assert_eq!(classify(&img, dpi, None, shinscan_image::ink(&img)), Some(Text));
    }

    /// White paper with a few lines of print, exactly as large as the picture, at 300 dpi.
    fn printed(w_mm: f32, h_mm: f32, paper: [u16; 3]) -> Option<Kind> {
        let px = |mm: f32| (mm * 300.0 / 25.4).round() as u32;
        let (w, h) = (px(w_mm), px(h_mm));
        let data = (0..w * h).flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let ink = (60..w - 200).contains(&x) && (80..h - 120).contains(&y) && y % 60 < 8;
            let [r, g, b] = if ink { [6000; 3] } else { paper };
            [r, g, b, 65535]
        }).collect();
        let img = Image16 { width: w, height: h, data, srgb: true };
        classify(&img, 300.0, None, shinscan_image::ink(&img))
    }

    #[test]
    fn a_white_business_card_is_not_a_receipt_and_a_short_receipt_is_no_card() {
        let white = [63000; 3];
        for (w, h) in [(85.0, 55.0), (55.0, 85.0), (88.9, 50.8)] {
            assert_eq!(printed(w, h, white), Some(Business), "{w} × {h}");
        }
        for (w, h) in [(57.5, 85.0), (57.0, 70.0), (58.0, 140.0), (79.5, 90.0)] {
            assert_eq!(printed(w, h, white), Some(Receipt), "{w} × {h}");
        }
        assert_eq!(printed(85.6, 54.0, [20000, 34000, 60000]), Some(Id), "a colored card stays an ID or bank card");
    }

    #[test]
    fn a_passport_keeps_its_tint_and_a_postcard_is_a_photo() {
        let s = two_items();
        let o = Passport.recipe(&s.pages[0]).unwrap();
        assert!(!o.clean && !o.despeckle && o.color == shinscan_image::OutputColor::Color && o.crop);
        for (w, h) in [(105.0, 148.0), (100.0, 150.0)] {
            assert_eq!(printed(w, h, [20000, 34000, 60000]), Some(Photo), "{w} × {h}");
        }
        assert_eq!(serde_json::from_str::<Kind>("\"Postcard\"").unwrap(), Photo);
    }

    #[test]
    fn a4_document_defaults_to_blend_and_subsequent_receipt_inherits_a4_embed() {
        use crate::page_state::{PageEdit, edit_page};
        use shinscan_image::SheetMode;
        let mut s = crate::initial_state();
        let req = ScanRequest {
            source: Source::Flatbed,
            resolution: 150,
            color_mode: ColorMode::Color,
            bit_depth: 8,
            area_mm: None,
        };
        // Full A4-ish flatbed scan (216 × 297 mm at 150 dpi = 1276 × 1754 px).
        let bed = Image16 { width: 1276, height: 1754, data: vec![64000; 1276 * 1754 * 4], srgb: true };
        let p1 = doc::new_page(&mut s, bed.clone(), req.clone(), "invoice.png".into());
        let p1_id = p1.id;
        s.pages.push(p1);
        doc::select_id(&mut s, p1_id);

        // Receipt scanned FIRST in an empty binder still defaults to A4 + Embed!
        let solo_receipt = Receipt.recipe_in(&s.pages[0], None).unwrap();
        assert_eq!(solo_receipt.paper, Some((210.0, 297.0)), "receipt should default to A4 sheet");
        assert_eq!(solo_receipt.sheet_mode, SheetMode::Embed, "receipt should default to Embed mode");

        // Receipt first -> Document second produces BOTH A4 (Embed on receipt, Blend on document)!
        edit_page(&mut s, PageEdit::ApplyKind(Receipt));
        let o1 = s.pages[0].effective_opts();
        assert_eq!(o1.paper, Some((210.0, 297.0)));
        assert_eq!(o1.sheet_mode, SheetMode::Embed);

        let p2 = doc::new_page(&mut s, bed.clone(), req.clone(), "invoice.png".into());
        let p2_id = p2.id;
        s.pages.push(p2);
        doc::select_id(&mut s, p2_id);
        edit_page(&mut s, PageEdit::ApplyKind(Document));
        let o2 = s.pages[1].effective_opts();
        assert_eq!(o2.paper, Some((210.0, 297.0)), "Document after receipt should also be A4");
        assert_eq!(o2.sheet_mode, SheetMode::Blend, "Document should default to Blend mode");

        // Manual override protection: explicitly choosing Item size on Page 2 survives a type change.
        edit_page(&mut s, PageEdit::SetPaper(None));
        edit_page(&mut s, PageEdit::ApplyKind(Text));
        assert_eq!(s.pages[1].effective_opts().paper, None, "manual Item size choice must survive type change");
        assert_eq!(s.pages[1].effective_opts().sheet_mode, SheetMode::Blend);

        // Using the page layout everywhere updates every page's sheet size while preserving each
        // page's Embed vs Blend mode.
        edit_page(&mut s, PageEdit::SetPaper(Some((148.0, 210.0))));
        edit_page(&mut s, PageEdit::CopySection(crate::workspace::LAYOUT));
        assert_eq!(s.pages[0].effective_opts().paper, Some((148.0, 210.0)));
        assert_eq!(s.pages[0].effective_opts().sheet_mode, SheetMode::Embed);
        assert_eq!(s.pages[1].effective_opts().paper, Some((148.0, 210.0)));
        assert_eq!(s.pages[1].effective_opts().sheet_mode, SheetMode::Blend);
    }

    #[test]
    fn tilted_receipt_with_isolated_glass_dust_speck_detects_straightens_and_classifies() {
        // Real-world regression: a +4.4° tilted 57 × 118 mm thermal receipt on a 216 × 297 mm
        // flatbed lid WITH an isolated 2×2 mm dark lint/dust crumb sitting 55 mm away at (20, 30 mm).
        // Previously the dust crumb inflated content_bounds past 90 mm, disabling receipt outline
        // fitting and local skew measurement so the scan misclassified as Text page and stayed tilted.
        let dpi = 150.0f32;
        let ppmm = dpi / 25.4;
        let (w, h) = ((216.0 * ppmm).round() as usize, (297.0 * ppmm).round() as usize);
        let (cx, cy) = (w as f32 * 0.50, h as f32 * 0.42);
        let (hw, hh) = (28.5 * ppmm, 59.0 * ppmm);
        let angle = 4.4f32.to_radians();
        let (cos, sin) = (angle.cos(), angle.sin());
        let mut data = vec![0u16; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let rx = dx * cos + dy * sin;
                let ry = -dx * sin + dy * cos;
                let idx = (y * w + x) * 4;
                if rx.abs() <= hw && ry.abs() <= hh {
                    let mut rgb = [62000u16, 62600, 64100];
                    let local_x = rx + hw;
                    let local_y = ry + hh;
                    let margin_x = 5.0 * ppmm;
                    let margin_y = 10.0 * ppmm;
                    if local_x >= margin_x
                        && local_x <= 2.0 * hw - margin_x
                        && local_y >= margin_y
                        && local_y <= 2.0 * hh - margin_y
                    {
                        let line_pitch = 6.0 * ppmm;
                        let in_line = (local_y - margin_y) % line_pitch;
                        let line_idx = ((local_y - margin_y) / line_pitch) as usize;
                        let char_pitch = 2.4 * ppmm;
                        let in_char = (local_x - margin_x) % char_pitch;
                        let char_idx = ((local_x - margin_x) / char_pitch) as usize;
                        let glyph_h = 2.8 * ppmm;
                        if in_line < glyph_h && in_char < 1.5 * ppmm && (char_idx + line_idx) % 7 != 0 {
                            if in_char < 0.45 * ppmm || in_char > 1.05 * ppmm || in_line < 0.45 * ppmm || in_line > glyph_h - 0.45 * ppmm {
                                rgb = [7500, 7500, 7500];
                            }
                        }
                    }
                    data[idx..idx + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 65535]);
                } else {
                    data[idx..idx + 4].copy_from_slice(&[64600, 64200, 62800, 65535]);
                }
            }
        }
        // Plant an isolated 2×2 mm dark dust crumb far out on the empty scanner glass at (20, 30 mm).
        let (dx0, dy0) = ((20.0 * ppmm).round() as usize, (30.0 * ppmm).round() as usize);
        let (dx1, dy1) = ((22.0 * ppmm).round() as usize, (32.0 * ppmm).round() as usize);
        for y in dy0..dy1 {
            for x in dx0..dx1 {
                let idx = (y * w + x) * 4;
                data[idx..idx + 4].copy_from_slice(&[9000, 9000, 9000, 65535]);
            }
        }
        let raw = shinscan_image::Image16 { width: w as u32, height: h as u32, data, srgb: true };
        let probe = shinscan_image::PageOptions {
            crop: true,
            straighten: true,
            profile: ItemProfile::Automatic,
            ..Default::default()
        };
        let (fit, outlined) = shinscan_image::fit_scan(&raw, dpi, probe);
        assert!(outlined, "receipt outline must be found despite isolated glass dust crumb (fit={fit:?})");
        assert!((fit.angle_deg - 4.4).abs() < 0.6, "tilted receipt must be straightened to ~4.4° (got {:.2}°)", fit.angle_deg);
        let [l, t, r, b] = fit.crop;
        let rect = [
            l as f32 / raw.width as f32,
            t as f32 / raw.height as f32,
            r as f32 / raw.width as f32,
            b as f32 / raw.height as f32,
        ];
        let kind = classify(&raw, dpi, Some(rect), shinscan_image::ink(&raw));
        assert_eq!(kind, Some(Receipt), "receipt with isolated glass dust must auto-classify as Receipt, got {kind:?}");
    }
}
