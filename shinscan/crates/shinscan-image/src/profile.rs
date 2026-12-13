//! Fit one item on the glass before cleanup can erase faint paper shadows.
//! The profile validates an outline. It never sets the scan area or changes scale.

use crate::{Image16, PageFit, Strength, content_bounds, page};

/// Deepen thermal ink after paper cleanup. Keep intermediate tones at the
/// edges of the glyphs. Gentle leaves the usual paper cleanup unchanged.
pub fn deepen_receipt(img: &mut Image16, strength: Strength) {
    let black = match strength {
        Strength::Gentle => return,
        Strength::Normal => 0.18,
        Strength::Strong => 0.25,
    };
    for pixel in img.data.chunks_exact_mut(4) {
        for channel in &mut pixel[..3] {
            if *channel != u16::MAX {
                let v = ((*channel as f32 / 65535.0 - black) / (1.0 - black)).max(0.0);
                *channel = (v.powf(1.06) * 65535.0).round() as u16;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[derive(serde::Serialize)]
pub enum ItemProfile {
    #[default]
    Automatic,
    Receipt,
    Card,
    NarrowReceipt,
    WideReceipt,
    /// Dimensions in tenths of a millimetre. Either orientation is valid.
    Fixed(u16, u16),
}

impl ItemProfile {
    pub fn receipt(self) -> bool {
        matches!(self, Self::Receipt | Self::NarrowReceipt | Self::WideReceipt)
    }
}

#[derive(Clone, Copy, Debug)]
struct Line {
    pos: usize,
    start: usize,
    end: usize,
}

// Look for a long, coherent trace beyond the print. On clipped white lids even
// a one-level highlight is evidence if it continues across most of the item.
fn trace(
    pixels: &[u8],
    w: usize,
    vertical: bool,
    range: std::ops::Range<usize>,
    along: usize,
    mm: usize,
    threshold: u8,
) -> Option<Line> {
    let at = |a: usize, b: usize| pixels[if vertical { a * w + b } else { b * w + a }];
    let d = (mm / 4).max(1);
    let response = |a, b| {
        let v = at(a, b);
        v.abs_diff(at(a, b - d)).max(v.abs_diff(at(a, b + d))) >= threshold
    };
    let mut scores = Vec::new();
    let (score, pos) = range
        .clone()
        .map(|b| {
            let count = (0..along).filter(|&a| response(a, b)).count();
            scores.push(count);
            (count, b)
        })
        .max()?;
    if score < 15 * mm {
        return None;
    }
    // Average both flanks of a thin ridge instead of picking its brighter flank.
    let mut total = 0;
    let mut weighted = 0;
    for (b, n) in range.zip(scores) {
        if pos.abs_diff(b) <= mm && n * 4 >= score {
            total += n;
            weighted += n * b;
        }
    }
    let pos = (weighted + total / 2) / total;
    // Use the longest span, allowing short breaks in the tear or shadow.
    let (mut start, mut end, mut best) = (0, 0, 0..0);
    for a in 0..along {
        if (pos - d..=pos + d).any(|b| response(a, b)) {
            if a > end + mm {
                start = a;
            }
            end = a + 1;
            if end - start > best.len() {
                best = start..end;
            }
        }
    }
    (best.len() >= 30 * mm && score * 3 >= best.len()).then_some(Line {
        pos,
        start: best.start,
        end: best.end,
    })
}

/// Fit one page, returning whether a physical outline was found. A missed
/// outline must not discard the angle of the print in favour of the glass.
pub fn fit_scan(img: &Image16, dpi: f32, opts: page::PageOptions) -> (PageFit, bool) {
    let mut local_angle = None;
    let guided = opts.profile != ItemProfile::Automatic;
    if !opts.fed && (opts.straighten || (guided && opts.crop)) && (50.0..=4800.0).contains(&dpi)
        && let Some(ink @ [l, t, r, b]) = content_bounds(img, dpi)
    {
        let (w, h) = ((r - l) as f32, (b - t) as f32);
        let mm = dpi / 25.4;
        // Only try a roll on a small, isolated block of print. A complete
        // page, blank glass or tiny mark should use normal page detection.
        let compact = w * h < 0.4 * img.width as f32 * img.height as f32
            && (20.0..=90.0).contains(&(w.min(h) / mm)) && w.max(h) >= 40.0 * mm;
        if guided || compact {
            let measured = page::item_skew(img, ink);
            let profile = if guided { opts.profile } else { ItemProfile::Receipt };
            if opts.crop && let Some(fit) = fit_outline(img, dpi, profile, opts.straighten, ink, measured) {
                return (fit, true);
            }
            if compact && measured.abs() >= 0.05 {
                local_angle = Some(measured);
            }
        }
    }
    let mut fit = page::find_page_at(img, opts, local_angle);
    crate::keep_printing(&mut fit, img, dpi);
    (fit, false)
}

pub fn fit_profile(img: &Image16, dpi: f32, profile: ItemProfile, straighten: bool) -> Option<PageFit> {
    if profile == ItemProfile::Automatic || !(50.0..=4800.0).contains(&dpi) {
        return None;
    }
    let ink = content_bounds(img, dpi)?;
    fit_outline(img, dpi, profile, straighten, ink, page::item_skew(img, ink))
}

/// A grayscale scan can clip almost all of one torn edge to the lid's
/// brightness. Only accept fragments opposite a strong edge, in separated
/// parts of its span, repeated on adjacent rows. Never invent a roll length.
fn fragmented_edge(
    pixels: &[u8], w: usize, vertical: bool, range: std::ops::Range<usize>,
    opposite: Line, mm: usize, background: u8,
) -> Option<Line> {
    let span = opposite.end - opposite.start;
    let mut scores = Vec::new();
    for b in range {
        let mut count = 0;
        let mut first = opposite.end;
        let mut last = 0;
        for a in opposite.start..opposite.end {
            let v = pixels[if vertical { a * w + b } else { b * w + a }];
            if v != background {
                first = first.min(a);
                last = a;
                count += 1;
            }
        }
        if count >= 2 * mm && last.saturating_sub(first) >= span / 4 {
            scores.push((count, b));
        }
    }
    let &(peak, pos) = scores.iter().max()?;
    let (mut sum, mut weight) = (0, 0);
    for (n, b) in scores {
        if b.abs_diff(pos) <= mm / 2 {
            weight += n;
            sum += b * n;
        }
    }
    (weight >= peak + 2 * mm).then_some(Line { pos: (sum + weight / 2) / weight, ..opposite })
}

fn fit_outline(
    img: &Image16, dpi: f32, profile: ItemProfile, straighten: bool, [l, t, r, b]: [usize; 4], measured: f32,
) -> Option<PageFit> {
    let angle = if straighten { measured } else { 0.0 };
    let (s, c) = angle.to_radians().sin_cos();
    let (fw, fh) = (img.width as usize, img.height as usize);
    let (cx, cy) = (fw as f32 / 2., fh as f32 / 2.);
    let scale = dpi / 25.4;
    let mm = scale.round() as usize;
    let pad = 32 * mm;
    let rotate = |x: usize, y: usize| {
        let (x, y) = (x as f32 - cx, y as f32 - cy);
        [cx + x * c + y * s, cy - x * s + y * c]
    };
    let corners = [rotate(l, t), rotate(l, b), rotate(r, t), rotate(r, b)];
    let extent = |axis: usize, limit: usize| {
        let lo = corners
            .iter()
            .map(|p| p[axis] as usize)
            .min()
            .unwrap()
            .saturating_sub(pad);
        let hi = (corners.iter().map(|p| p[axis] as usize).max().unwrap() + pad).min(limit);
        (lo, hi.saturating_sub(lo))
    };
    let ((ox, w), (oy, h)) = (extent(0, fw), extent(1, fh));
    if w.min(h) < 10 * mm {
        return None;
    }
    let mut gray = vec![255; w * h];
    let mut hist = [0usize; 256];
    let mut bounds = [w, h, 0, 0];
    for y in 0..h {
        let dy = (y + oy) as f32 + 0.5 - cy;
        for x in 0..w {
            let dx = (x + ox) as f32 + 0.5 - cx;
            let (u, v) = (
                (cx + dx * c - dy * s) as isize,
                (cy + dx * s + dy * c) as isize,
            );
            let (u, v) = (u as usize, v as usize);
            if u >= fw || v >= fh {
                continue;
            }
            let p = &img.data[(v * fw + u) * 4..];
            let value = ((p[0] as u32 + 2 * p[1] as u32 + p[2] as u32) / 1028) as u8;
            gray[y * w + x] = value;
            hist[value as usize] += 1;
            if value < 190 && (l..r).contains(&u) && (t..b).contains(&v) {
                bounds = [
                    bounds[0].min(x),
                    bounds[1].min(y),
                    bounds[2].max(x + 1),
                    bounds[3].max(y + 1),
                ];
            }
        }
    }
    if bounds[2] == 0 {
        return None;
    }
    let threshold = if hist[240..].iter().max().copied()? > w * h * 2 / 3 {
        1
    } else {
        6
    };
    for vertical in [false, true] {
        let (along, across, [a, b, c, d]) = if vertical {
            (h, w, [bounds[1], bounds[0], bounds[3], bounds[2]])
        } else {
            (w, h, bounds)
        };
        let find = |range| trace(&gray, w, vertical, range, along, mm, threshold);
        // Keep a printed rule itself out of both edge searches.
        let guard = (mm / 4).max(1);
        let before = mm..b.saturating_sub(guard);
        let after = d + guard..across - mm;
        let fragments = |range, opposite| {
            if !profile.receipt() || threshold != 1 {
                return None;
            }
            let background = (240..=255).max_by_key(|&i| hist[i])? as u8;
            fragmented_edge(&gray, w, vertical, range, opposite, mm, background)
        };
        let (first, last) = match (find(before.clone()), find(after.clone())) {
            (Some(first), Some(last)) => (first, last),
            (None, Some(last)) => {
                let Some(first) = fragments(before, last) else { continue };
                (first, last)
            }
            (Some(first), None) => {
                let Some(last) = fragments(after, first) else { continue };
                (first, last)
            }
            _ => continue,
        };
        let tolerance = 3 * mm;
        if first.start.abs_diff(last.start) > tolerance || first.end.abs_diff(last.end) > tolerance
        {
            continue;
        }
        let start = (first.start + last.start) / 2;
        let end = (first.end + last.end) / 2;
        let span = end - start;
        let depth = last.pos - first.pos;
        let near = |n: usize, target: f32, tol: f32| (n as f32 / scale - target).abs() <= tol;
        let (width, height) = match profile {
            ItemProfile::Receipt if near(span, 57.5, 2.5) || near(span, 79.5, 2.5) => (span, depth),
            ItemProfile::NarrowReceipt if near(span, 57.5, 2.5) => (span, depth),
            ItemProfile::WideReceipt if near(span, 79.5, 2.5) => (span, depth),
            ItemProfile::Card | ItemProfile::Fixed(..) => {
                let (short, long) = match profile {
                    ItemProfile::Fixed(x,y) => (x.min(y) as f32 / 10., x.max(y) as f32 / 10.),
                    _ => (53.98, 85.6),
                };
                let (x, y) = if span < depth {
                    (short, long)
                } else {
                    (long, short)
                };
                // Rounded card corners can shorten each straight run by a few mm.
                if !near(depth, y, 2.)
                    || !near(span, x, if profile == ItemProfile::Card { 8. } else { 3. })
                {
                    continue;
                }
                ((x * scale).round() as usize, (y * scale).round() as usize)
            }
            _ => continue,
        };
        let left = ((start + end).saturating_sub(width)) / 2;
        let top = ((first.pos + last.pos).saturating_sub(height)) / 2;
        let (right, bottom) = (left + width, top + height);
        if left > a || right < c || top > b || bottom < d || right > along || bottom > across {
            continue;
        }
        let (crop, edges) = if vertical {
            (
                [top + ox, left + oy, bottom + ox, right + oy],
                [true, false, true, false],
            )
        } else {
            (
                [left + ox, top + oy, right + ox, bottom + oy],
                [false, true, false, true],
            )
        };
        return Some(PageFit {
            measured_deg: measured,
            angle_deg: angle,
            crop: crop.map(|x| x as f32),
            edges,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{rotate_quarters, straighten};
    const DPI: f32 = 101.6; // four pixels per mm

    #[test]
    fn receipt_curve_preserves_white_antialiasing_and_alpha() {
        let mut img = Image16 { width: 1, height: 1, data: vec![9000, 35000, 65535, 43000], srgb: true };
        let original = img.clone();
        deepen_receipt(&mut img, Strength::Gentle);
        assert_eq!(img.data, original.data);
        deepen_receipt(&mut img, Strength::Normal);
        assert_eq!(img.data[0], 0);
        assert!((1..35000).contains(&img.data[1]));
        assert_eq!(img.data[2..], original.data[2..]);
    }

    fn paper(width: usize, height: usize, corner: usize) -> Image16 {
        let w = width + 160;
        let h = height + 160;
        let mut img = Image16 {
            width: w as u32,
            height: h as u32,
            srgb: true,
            data: vec![65535; w * h * 4],
        };
        for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % w, i / w);
            let ink =
                (120..width + 40).contains(&x) && (134..height + 20).contains(&y) && y % 40 < 6;
            let edge = (80 + corner..width + 80 - corner).contains(&x);
            let level = if ink {
                45
            } else if edge && y == 80 {
                254
            } else if edge && y == 80 + height {
                244
            } else {
                253
            };
            p[..3].fill(level * 257);
        }
        img
    }

    #[test]
    fn clipped_white_lid_bright_top_and_dark_tear() {
        for (w, h) in [(226, 466), (230, 306), (320, 820)] {
            let img = paper(w, h, 0);
            for turns in 0..4 {
                let turned = rotate_quarters(&img, turns);
                let fit = fit_profile(&turned, DPI, ItemProfile::Receipt, true).unwrap();
                let result = straighten(&turned, &fit);
                let target = if turns % 2 == 0 { (w, h) } else { (h, w) };
                assert_eq!((result.width as usize, result.height as usize), target);
                assert_eq!(fit.edges.iter().filter(|&&e| e).count(), 2);
            }
        }
    }

    #[test]
    fn faint_edge_requires_separated_repeated_traces() {
        let mut img = paper(228, 420, 0);
        for patches in [1, 2] {
            for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
                let (x, y) = (i % 388, i / 388);
                if (80..82).contains(&y) {
                    let fragment = (134..142).contains(&x) || (patches == 2 && (230..238).contains(&x));
                    p[..3].fill(if fragment { 254 * 257 } else { 253 * 257 });
                }
            }
            let fit = fit_profile(&img, DPI, ItemProfile::Receipt, true);
            assert_eq!(fit.is_some(), patches == 2);
            if let Some(fit) = fit {
                let (w, h) = straighten(&img, &fit).size();
                assert_eq!(w, 228);
                assert!(h.abs_diff(420) <= 1);
            }
        }
    }

    #[test]
    fn no_edges_means_no_rotation() {
        let img = Image16 { width: 400, height: 500, srgb: true, data: vec![65535; 400 * 500 * 4] };
        let opts = page::PageOptions { straighten: true, ..Default::default() };
        assert_eq!(fit_scan(&img, DPI, opts).0.angle_deg, 0.);
    }

    #[test]
    fn a_missing_outline_does_not_discard_local_tilt() {
        let mut img = Image16 { width: 800, height: 1000, srgb: true, data: vec![65535; 800 * 1000 * 4] };
        for (i, pixel) in img.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % 800, i / 800);
            let offset = (x.saturating_sub(305) as f32 * 0.05).round() as usize;
            if x == 5 || ((305..490).contains(&x) && (280..700).contains(&y) && (y - offset) % 32 < 3) {
                pixel[..3].fill(4000);
            }
        }
        for profile in [ItemProfile::Automatic, ItemProfile::Receipt] {
            let mut opts = page::PageOptions { crop: true, straighten: true, profile, ..Default::default() };
            let (fit, outlined) = fit_scan(&img, DPI, opts);
            assert!(!outlined);
            assert!((fit.angle_deg - 2.86).abs() < 0.35, "{fit:?}");
            opts.straighten = false;
            assert_eq!(fit_scan(&img, DPI, opts).0.angle_deg, 0.);
        }
    }

    #[test]
    fn rounded_card_and_invoice_keep_physical_size() {
        for (profile, w, h, corner) in [
            (ItemProfile::Card, 342, 216, 12),
            (ItemProfile::Fixed(1400, 2100), 560, 840, 0),
            (ItemProfile::Fixed(1720, 1250), 688, 500, 0),
        ] {
            let img = paper(w, h, corner);
            for turns in 0..2 {
                let turned = rotate_quarters(&img, turns);
                let fit = fit_profile(&turned, DPI, profile, true).unwrap();
                let result = straighten(&turned, &fit);
                assert_eq!(
                    (result.width as usize, result.height as usize),
                    if turns == 0 { (w, h) } else { (h, w) }
                );
            }
        }
    }

    #[test]
    fn wrong_profile_and_missing_edge_do_not_force_a_crop() {
        let mut img = paper(228, 420, 0);
        for profile in [
            ItemProfile::Automatic,
            ItemProfile::WideReceipt,
            ItemProfile::Card,
            ItemProfile::Fixed(1400, 2100),
        ] {
            assert!(fit_profile(&img, DPI, profile, true).is_none());
        }
        let row = img.width as usize * 4;
        img.data[80 * row..81 * row].fill(253 * 257);
        assert!(fit_profile(&img, DPI, ItemProfile::Receipt, true).is_none());
        assert!(fit_profile(&img, 0., ItemProfile::Receipt, true).is_none());
    }
}
