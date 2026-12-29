//! Fit one item on the glass before cleanup can erase faint paper shadows.
//! The profile validates an outline. It never sets the scan area or changes scale.

use rayon::prelude::*;

use crate::{Image16, PageFit, Pixels, Strength, content_bounds, page};

/// Deepen thermal ink after paper cleanup. Keep intermediate tones at the
/// edges of the glyphs. Gentle leaves the usual paper cleanup unchanged.
pub fn deepen_receipt(img: &mut Image16, strength: Strength) {
    let black = match strength {
        Strength::Gentle => return,
        Strength::Normal => 0.18,
        Strength::Strong => 0.25,
    };
    let deeper: Vec<u16> = (0..=u16::MAX)
        .map(|v| match v {
            u16::MAX => v,
            _ => (((v as f32 / 65535.0 - black) / (1.0 - black)).max(0.0).powf(1.06) * 65535.0).round() as u16,
        })
        .collect();
    img.data.par_chunks_mut(1 << 16).for_each(|part| {
        for p in part.as_chunks_mut::<4>().0 {
            p[..3].iter_mut().for_each(|v| *v = deeper[*v as usize]);
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum ItemProfile {
    #[default]
    Automatic,
    /// A roll 57–58 or 80 mm wide. Earlier versions had a profile for each width.
    #[serde(alias = "NarrowReceipt", alias = "WideReceipt")]
    Receipt,
    Card,
    /// Printed card of the European or the American size.
    BusinessCard,
    /// The photo page alone (ISO/IEC 7810 ID-3), or the booklet lying open.
    Passport,
    /// Dimensions in tenths of a millimetre. Either orientation is valid.
    Fixed(u16, u16),
    /// A photo print of any size. Alone on the glass it is cut at its edges; otherwise it is
    /// found like any page.
    Photo,
}

impl ItemProfile {
    /// The sizes an item of this kind can have, short side first, in mm. None for the others.
    pub(crate) fn sizes(self) -> Vec<(f32, f32)> {
        match self {
            Self::Card => vec![(53.98, 85.6)],
            Self::BusinessCard => vec![(55.0, 85.0), (50.8, 88.9)],
            Self::Passport => vec![(88.0, 125.0), (125.0, 176.0)],
            Self::Fixed(a, b) => vec![(a.min(b) as f32 / 10.0, a.max(b) as f32 / 10.0)],
            Self::Automatic | Self::Receipt | Self::Photo => Vec::new(),
        }
    }

    pub fn receipt(self) -> bool {
        self == Self::Receipt
    }
}

#[derive(Clone, Copy, Debug)]
struct Line {
    pos: usize,
    start: usize,
    end: usize,
}

/// Brightness and tint added up over the paper and lid of a strip, without the print. Whole
/// numbers, so taking one sum from another leaves exactly what adding up the rest would give.
#[derive(Clone, Copy, Default)]
struct Surface {
    lum: i64,
    cb: i64,
    cg: i64,
    n: i64,
}

impl Surface {
    fn plus(self, o: Self) -> Self {
        Self { lum: self.lum + o.lum, cb: self.cb + o.cb, cg: self.cg + o.cg, n: self.n + o.n }
    }

    fn minus(self, o: Self) -> Self {
        Self { lum: self.lum - o.lum, cb: self.cb - o.cb, cg: self.cg - o.cg, n: self.n - o.n }
    }

    fn mean(self) -> Option<(f32, f32, f32)> {
        let mean = |v: i64| (v as f64 / self.n as f64) as f32;
        (self.n > 0).then(|| (mean(self.lum), mean(self.cb), mean(self.cg)))
    }
}

/// Straightened search window keeping full 16-bit luma and RGB chroma so
/// white paper on a white scanner lid can be separated by shadow ridges,
/// subtle tint differences (e.g. optical brighteners), or clipped-lid dips.
struct WowGrid {
    w: usize,
    h: usize,
    lum: Vec<u16>,
    /// `(B - R) / 2`: positive for cooler/bluer paper, negative for warmer paper.
    cb: Vec<i16>,
    /// `(2*G - R - B) / 4`: green–magenta chroma axis.
    cg: Vec<i16>,
    gray: Vec<u8>,
    clipped_lid: bool,
    background: u8,
    lid: (f32, f32, f32),
}

impl WowGrid {
    #[inline]
    fn idx(&self, vertical: bool, a: usize, b: usize) -> usize {
        if vertical { a * self.w + b } else { b * self.w + a }
    }

    /// Multi-channel 16-bit difference combining luma and weighted chroma.
    /// For grayscale inputs (`cb == cg == 0`), reduces identically to `|Δlum|`.
    #[inline]
    fn ch_diff(&self, p1: usize, p2: usize) -> u32 {
        let dl = self.lum[p1].abs_diff(self.lum[p2]) as u32;
        let db = (self.cb[p1] as i32 - self.cb[p2] as i32).unsigned_abs();
        let dg = (self.cg[p1] as i32 - self.cg[p2] as i32).unsigned_abs();
        dl.max(db * 2).max(dg * 2)
    }

    /// Dark printed ink says nothing about the brightness and tint of the surface.
    #[inline]
    fn surface(&self, i: usize) -> Surface {
        if self.gray[i] < 190 {
            return Surface::default();
        }
        Surface { lum: self.lum[i] as i64, cb: self.cb[i] as i64, cg: self.cg[i] as i64, n: 1 }
    }

    fn strip_mean(&self, vertical: bool, a0: usize, a1: usize, b0: usize, b1: usize) -> Option<(f32, f32, f32)> {
        let line = |b| (a0..a1).fold(Surface::default(), |sum, a| sum.plus(self.surface(self.idx(vertical, a, b))));
        (b0..b1).fold(Surface::default(), |sum, b| sum.plus(line(b))).mean()
    }

    /// Running totals of the lines `across`, each over `along`: entry `k` holds the first `k`
    /// lines, so a strip of any width is one subtraction. Reads row after row in both directions.
    fn running_totals(&self, vertical: bool, along: std::ops::Range<usize>, across: std::ops::Range<usize>) -> Vec<Surface> {
        let mut lines = vec![Surface::default(); across.len()];
        if vertical {
            for a in along {
                let row = a * self.w;
                for (sum, b) in lines.iter_mut().zip(across.clone()) {
                    *sum = sum.plus(self.surface(row + b));
                }
            }
        } else {
            for (sum, b) in lines.iter_mut().zip(across) {
                *sum = along.clone().fold(*sum, |s, a| s.plus(self.surface(b * self.w + a)));
            }
        }
        let mut total = Surface::default();
        std::iter::once(total)
            .chain(lines.into_iter().map(|line| {
                total = total.plus(line);
                total
            }))
            .collect()
    }
}

#[inline]
fn mean_diff(a: (f32, f32, f32), b: (f32, f32, f32)) -> f32 {
    let dl = (a.0 - b.0).abs();
    let db = (a.1 - b.1).abs() * 2.0;
    let dg = (a.2 - b.2).abs() * 2.0;
    dl.max(db).max(dg)
}

/// Look for a long, coherent edge ridge beyond the print using 16-bit luma + chroma.
/// When multiple valid full-span edges exist (e.g. an interior crease and the true
/// outer paper edge), prefers the outermost valid edge (`outer_low` = true for the
/// top/left search range, false for the bottom/right search range).
fn trace_ridge(
    g: &WowGrid,
    vertical: bool,
    range: std::ops::Range<usize>,
    along_range: std::ops::Range<usize>,
    mm: usize,
    min_span: usize,
    outer_low: bool,
) -> Option<Line> {
    if range.is_empty() || along_range.len() < min_span {
        return None;
    }
    let d = (mm / 4).max(1);
    let thr16: u32 = if g.clipped_lid { 220 } else { 1400 };
    let response = |a: usize, b: usize| {
        let i = g.idx(vertical, a, b);
        let lo = g.idx(vertical, a, b - d);
        let hi = g.idx(vertical, a, b + d);
        g.ch_diff(i, lo).max(g.ch_diff(i, hi)) >= thr16
    };
    let min_score = (15 * mm).min(min_span / 2).max(1);
    let scores: Vec<(usize, usize)> = range.into_par_iter().map(|b| (b, along_range.clone().filter(|&a| response(a, b)).count())).collect();
    let max_score = scores.iter().map(|s| s.1).max().unwrap_or(0);
    if max_score < min_score {
        return None;
    }

    let validate = |peak_pos: usize, peak_score: usize| -> Option<Line> {
        let (mut total, mut weighted) = (0usize, 0usize);
        for &(b, n) in &scores {
            if peak_pos.abs_diff(b) <= mm && n * 4 >= peak_score {
                total += n;
                weighted += n * b;
            }
        }
        if total == 0 {
            return None;
        }
        let pos = (weighted + total / 2) / total;
        let (mut start, mut end, mut best) = (along_range.start, along_range.start, along_range.start..along_range.start);
        for a in along_range.clone() {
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
        (best.len() >= min_span && peak_score * 3 >= best.len()).then_some(Line {
            pos,
            start: best.start,
            end: best.end,
        })
    };

    // Collect local maxima (at least 45% of global max, >= min_score) and prefer the
    // outermost valid paper-to-lid boundary so an interior fold or crease never cuts the item.
    let mut peaks: Vec<(usize, usize)> = Vec::new();
    let keep_floor = (max_score * 9 / 20).max(min_score);
    for i in 0..scores.len() {
        let (b, n) = scores[i];
        if n < keep_floor {
            continue;
        }
        let lo = i.saturating_sub(2 * mm);
        let hi = (i + 2 * mm + 1).min(scores.len());
        if scores[lo..hi].iter().all(|&(_, other)| n >= other) {
            // Avoid duplicate equal-height neighbors within 2*mm.
            if peaks.last().is_none_or(|&(pb, _)| b.abs_diff(pb) > 2 * mm) {
                peaks.push((b, n));
            }
        }
    }
    if !outer_low {
        peaks.reverse();
    }
    for (b, n) in peaks {
        if let Some(line) = validate(b, n) {
            return Some(line);
        }
    }
    let &(best_pos, best_score) = scores.iter().max_by_key(|&&(_, n)| n)?;
    validate(best_pos, best_score)
}

/// White-on-white surface step detector: finds a shadowless paper edge where the
/// paper stock's 16-bit brightness or chroma (tint) differs slightly from the scanner lid.
/// Averaging across the document width boosts SNR by ~20×, revealing edges invisible to
/// single-pixel 8-bit luma gradients.
fn trace_step(
    g: &WowGrid,
    vertical: bool,
    range: std::ops::Range<usize>,
    along_range: std::ops::Range<usize>,
    mm: usize,
    min_span: usize,
    outer_low: bool,
) -> Option<Line> {
    let across = if vertical { g.w } else { g.h };
    let band = (2 * mm).max(3);
    if range.len() < band * 2 || along_range.len() < min_span {
        return None;
    }
    let lo = range.start.max(band);
    let hi = range.end.min(across.saturating_sub(band + 1));
    if lo >= hi {
        return None;
    }
    // The strips of neighbouring positions differ by two lines only, so each line is added up once.
    let from = lo - band;
    let totals = g.running_totals(vertical, along_range.clone(), from..hi + band);
    let strip = |r: &std::ops::Range<usize>| totals[r.end - from].minus(totals[r.start - from]).mean();
    let mut best_pos = 0usize;
    let mut best_step = 0.0f32;
    let mut best_signed = (0.0f32, 0.0f32, 0.0f32);
    let mut candidates: Vec<(usize, f32, (f32, f32, f32))> = Vec::new();
    for b in lo..hi {
        let (out_r, in_r) = if outer_low {
            (b - band..b, b + 1..b + 1 + band)
        } else {
            (b + 1..b + 1 + band, b - band..b)
        };
        let (Some(m_out), Some(m_in)) = (strip(&out_r), strip(&in_r)) else {
            continue;
        };
        let step = mean_diff(m_out, m_in);
        // Outside must be closer to the lid baseline than inside (true paper→lid transition).
        let out_to_lid = mean_diff(m_out, g.lid);
        let in_to_lid = mean_diff(m_in, g.lid);
        if step >= 220.0 && out_to_lid < step * 0.65 && in_to_lid > out_to_lid + step * 0.35 {
            let signed = (m_in.0 - m_out.0, m_in.1 - m_out.1, m_in.2 - m_out.2);
            candidates.push((b, step, signed));
            if step > best_step {
                best_step = step;
                best_pos = b;
                best_signed = signed;
            }
        }
    }
    if best_step < 220.0 {
        return None;
    }
    // Prefer the outermost strong local maximum (>= 55% of best_step).
    if !outer_low {
        candidates.reverse();
    }
    let floor = (best_step * 0.55).max(220.0);
    let picked = candidates
        .iter()
        .find(|&&(b, s, _)| {
            s >= floor
                && candidates
                    .iter()
                    .filter(|&&(ob, _, _)| ob.abs_diff(b) <= 2 * mm)
                    .all(|&(_, os, _)| s >= os)
        })
        .copied()
        .unwrap_or((best_pos, best_step, best_signed));
    let (pos, step, signed) = picked;
    // Measure the coherent span along `along_range` in 2 mm chunks agreeing with the step sign.
    let chunk = (2 * mm).max(2);
    let (out_r, in_r) = if outer_low {
        (pos - band..pos, pos + 1..pos + 1 + band)
    } else {
        (pos + 1..pos + 1 + band, pos - band..pos)
    };
    let dominant_axis = if signed.0.abs() >= signed.1.abs() * 2.0 && signed.0.abs() >= signed.2.abs() * 2.0 {
        0
    } else if signed.1.abs() >= signed.2.abs() {
        1
    } else {
        2
    };
    let sign = match dominant_axis {
        0 => signed.0.signum(),
        1 => signed.1.signum(),
        _ => signed.2.signum(),
    };
    let (mut cur_start, mut cur_end, mut best) = (along_range.start, along_range.start, along_range.start..along_range.start);
    let mut a = along_range.start;
    while a < along_range.end {
        let a_end = (a + chunk).min(along_range.end);
        let ok = match (
            g.strip_mean(vertical, a, a_end, out_r.start, out_r.end),
            g.strip_mean(vertical, a, a_end, in_r.start, in_r.end),
        ) {
            (Some(mo), Some(mi)) => {
                let d = match dominant_axis {
                    0 => (mi.0 - mo.0) * sign,
                    1 => (mi.1 - mo.1) * 2.0 * sign,
                    _ => (mi.2 - mo.2) * 2.0 * sign,
                };
                d >= (step * 0.35).max(120.0)
            }
            _ => false,
        };
        if ok {
            if a > cur_end + chunk {
                cur_start = a;
            }
            cur_end = a_end;
            if cur_end - cur_start > best.len() {
                best = cur_start..cur_end;
            }
        }
        a = a_end;
    }
    (best.len() >= min_span).then_some(Line { pos, start: best.start, end: best.end })
}

/// Fit one page, returning whether a physical outline was found. A missed
/// outline must not discard the angle of the print in favour of the glass.
pub fn fit_scan<'a>(img: impl Into<Pixels<'a>>, dpi: f32, opts: page::PageOptions) -> (PageFit, bool) {
    let img = img.into();
    // Explicit manual tilt always runs in the user's chosen rotated frame directly.
    if opts.manual_angle_deg.is_some() {
        let mut fit = page::find_page_at(img, opts, None);
        crate::keep_printing(&mut fit, img, dpi);
        return (fit, false);
    }
    let outline = |it: crate::Item| {
        let mut fit = it.fit(img.size());
        if !opts.straighten || fit.angle_deg == 0.0 {
            // As it lies, whole pixels are copied, and only ones the scan has.
            let corners = crate::item_corners(&it);
            let bound = |k: usize, end: u32| corners.iter().map(|p| p[k].clamp(0.0, end as f32)).fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v), b.max(v)));
            let ((x0, x1), (y0, y1)) = (bound(0, img.width), bound(1, img.height));
            fit = PageFit { angle_deg: 0.0, crop: [x0, y0, x1, y1], ..fit };
        }
        (fit, true)
    };
    let outlines = opts.crop && !opts.fed && (50.0..=4800.0).contains(&dpi);
    if outlines && let Some(it) = lone_photo_like(img, dpi, opts.profile) {
        return outline(it);
    }
    let mut local_angle = None;
    let guided = !matches!(opts.profile, ItemProfile::Automatic | ItemProfile::Photo);
    if !opts.fed && (opts.straighten || opts.crop) && (50.0..=4800.0).contains(&dpi)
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
            // The sizes of a business card are as telling as the width of a roll.
            let also = (!guided).then_some(ItemProfile::BusinessCard);
            if opts.crop && let Some(fit) = [profile].into_iter().chain(also).find_map(|p| fit_outline(img, dpi, p, opts.straighten, ink, measured)) {
                return (fit, true);
            }
            if (compact || guided) && measured.abs() >= 0.05 {
                local_angle = Some(measured);
            }
        }
    }
    if outlines && opts.profile == ItemProfile::Passport && let Some(it) = rising_passport(img, dpi) {
        return outline(it);
    }
    let mut fit = page::find_page_at(img, opts, local_angle);
    crate::keep_printing(&mut fit, img, dpi);
    (fit, false)
}

/// The photo that lies alone on the glass, when that is what the type is about and it has the
/// type's size.
fn lone_photo_like(img: Pixels, dpi: f32, profile: ItemProfile) -> Option<crate::Item> {
    let sizes = profile.sizes();
    if profile == ItemProfile::Card || (sizes.is_empty() && profile != ItemProfile::Photo) {
        return None;
    }
    // A booklet lifts the lid, and its shadow is no part of it.
    let booklet = (profile == ItemProfile::Passport).then(|| crate::apart::lone_solid(img, dpi)).flatten();
    booklet.into_iter().chain(crate::items::lone_photo(img, dpi)).find(|it| {
        let mm = |v: f32| v * 25.4 / dpi;
        let (short, long) = (mm(it.size[0].min(it.size[1])), mm(it.size[0].max(it.size[1])));
        sizes.is_empty() || sizes.iter().any(|(a, b)| (short - a).abs() <= 3.0 && (long - b).abs() <= 3.0)
    })
}

/// A passport's photo page with the other half standing up from the glass: it fades out where
/// that half rises, so it looks deeper than it is. The soft strip stays, rather than guess
/// where the page ends and cut into it.
fn rising_passport(img: Pixels, dpi: f32) -> Option<crate::Item> {
    crate::items::lone_photo(img, dpi).filter(|it| {
        let mm = |v: f32| v * 25.4 / dpi;
        let (depth, width) = (mm(it.size[0].min(it.size[1])), mm(it.size[0].max(it.size[1])));
        (width - 125.0).abs() <= 3.0 && (85.0..=110.0).contains(&depth)
    })
}

pub fn fit_profile<'a>(img: impl Into<Pixels<'a>>, dpi: f32, profile: ItemProfile, straighten: bool) -> Option<PageFit> {
    let img = img.into();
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
    img: Pixels, dpi: f32, profile: ItemProfile, straighten: bool, [l, t, r, b]: [usize; 4], measured: f32,
) -> Option<PageFit> {
    let angle = if straighten { measured } else { 0.0 };
    let (s, c) = angle.to_radians().sin_cos();
    let (fw, fh) = (img.width as usize, img.height as usize);
    let (cx, cy) = (fw as f32 / 2., fh as f32 / 2.);
    let scale = dpi / 25.4;
    let mm = scale.round().max(1.0) as usize;
    // Generous search margin (60 mm) so long blank receipt headers/tails are never truncated.
    let pad = 60 * mm;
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
    let mut lum = vec![65535u16; w * h];
    let mut cb = vec![0i16; w * h];
    let mut cg = vec![0i16; w * h];
    let mut gray = vec![255u8; w * h];
    let rim = (3 * mm).min(w / 6).min(h / 6).max(1);
    let rows = lum.par_chunks_mut(w).zip(cb.par_chunks_mut(w)).zip(cg.par_chunks_mut(w)).zip(gray.par_chunks_mut(w)).enumerate();
    let empty = || ([0usize; 256], [w, h, 0, 0], Surface::default());
    let (hist, bounds, lid) = rows.with_min_len(16).fold(empty, |(mut hist, mut bounds, mut lid), (y, (((lum, cb), cg), gray))| {
        let dy = (y + oy) as f32 + 0.5 - cy;
        let on_rim_y = y < rim || y + rim >= h;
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
            let p = img.at(u, v);
            let (pr, pg, pb) = (p[0] as i32, p[1] as i32, p[2] as i32);
            let l16 = ((pr + 2 * pg + pb) / 4) as u16;
            let b16 = ((pb - pr) / 2) as i16;
            let g16 = ((2 * pg - pr - pb) / 4) as i16;
            let value = ((pr as u32 + 2 * pg as u32 + pb as u32) / 1028) as u8;
            lum[x] = l16;
            cb[x] = b16;
            cg[x] = g16;
            gray[x] = value;
            hist[value as usize] += 1;
            if (on_rim_y || x < rim || x + rim >= w) && value >= 190 {
                lid = lid.plus(Surface { lum: l16 as i64, cb: b16 as i64, cg: g16 as i64, n: 1 });
            }
            if value < 190 && (l..r).contains(&u) && (t..b).contains(&v) {
                bounds = [
                    bounds[0].min(x),
                    bounds[1].min(y),
                    bounds[2].max(x + 1),
                    bounds[3].max(y + 1),
                ];
            }
        }
        (hist, bounds, lid)
    }).reduce(empty, |(mut hist, p, lid), (more, q, other)| {
        hist.iter_mut().zip(more).for_each(|(n, k)| *n += k);
        (hist, [p[0].min(q[0]), p[1].min(q[1]), p[2].max(q[2]), p[3].max(q[3])], lid.plus(other))
    });
    if bounds[2] == 0 {
        return None;
    }
    let clipped_lid = hist[240..].iter().max().copied()? > w * h * 2 / 3;
    let background = (240..=255).max_by_key(|&i| hist[i]).unwrap_or(255) as u8;
    let lid = lid.mean().unwrap_or((background as f32 * 257.0, 0.0, 0.0));
    let grid = WowGrid { w, h, lum, cb, cg, gray, clipped_lid, background, lid };

    let d_stencil = (mm / 4).max(1);
    // Strict ink-clearance guard (>= 2 mm and strictly wider than `d_stencil`) so the
    // finite-difference stencil can NEVER reach into printed text/headers like a top logo.
    let guard = (2 * mm).max(d_stencil + mm / 2 + 2);
    let near = |n: usize, target: f32, tol: f32| (n as f32 / scale - target).abs() <= tol;
    let matches_roll = |n: usize| match profile {
        ItemProfile::Receipt => near(n, 57.5, 2.5) || near(n, 79.5, 2.5),
        _ => false,
    };

    // Helper: find one edge using ridge first, then shadowless white-on-white surface step.
    let find_edge = |vertical: bool, range: std::ops::Range<usize>, along_r: std::ops::Range<usize>, min_span: usize, outer_low: bool| {
        trace_ridge(&grid, vertical, range.clone(), along_r.clone(), mm, min_span, outer_low)
            .or_else(|| trace_step(&grid, vertical, range, along_r, mm, min_span, outer_low))
    };

    // Pass A (Receipts): Long factory-cut roll edges FIRST!
    // On a thermal receipt, the two long parallel roll edges run the entire length of the
    // receipt and have far stronger signal than a torn white-on-white top/bottom edge.
    if profile.receipt() {
        for vertical in [true, false] {
            let (along, across, [a, b, c, d_ink]) = if vertical {
                (h, w, [bounds[1], bounds[0], bounds[3], bounds[2]])
            } else {
                (w, h, bounds)
            };
            let before = mm..b.saturating_sub(guard);
            let after = d_ink + guard..across.saturating_sub(mm);
            let min_long = (35 * mm).min(c.saturating_sub(a) + 4 * mm).max(20 * mm);
            let (Some(first), Some(last)) = (
                find_edge(vertical, before, 0..along, min_long, true),
                find_edge(vertical, after, 0..along, min_long, false),
            ) else {
                continue;
            };
            let roll_w = last.pos.saturating_sub(first.pos);
            if !matches_roll(roll_w) {
                continue;
            }
            // Found the two long parallel roll edges! Now search strictly between them
            // for the top/bottom cut edges using ridge + white-on-white surface step + fragments.
            let span_in = (first.pos + mm)..last.pos.saturating_sub(mm);
            let min_short = (roll_w * 2 / 3).max(20 * mm);
            let perp = !vertical;
            // Along the glass's own ends lies the scanner's frame, and not the end of a slip.
            let (from, all) = if perp { (ox, fw) } else { (oy, fh) };
            let frame = (2.5 * scale) as usize;
            let p_before = mm.max(frame.saturating_sub(from))..a.saturating_sub(guard);
            let p_after = c + guard..along.saturating_sub(mm).min(all.saturating_sub(frame + from));
            let mut p_first = find_edge(perp, p_before.clone(), span_in.clone(), min_short, true);
            let mut p_last = find_edge(perp, p_after.clone(), span_in.clone(), min_short, false);
            if p_first.is_none() && grid.clipped_lid {
                if let Some(opp) = p_last {
                    p_first = fragmented_edge(&grid.gray, w, perp, p_before.clone(), opp, mm, grid.background);
                }
            }
            if p_last.is_none() && grid.clipped_lid {
                if let Some(opp) = p_first {
                    p_last = fragmented_edge(&grid.gray, w, perp, p_after.clone(), opp, mm, grid.background);
                }
            }
            // If a torn edge was completely clipped white-on-white, the termination of the
            // two long parallel roll edges (when they agree) still gives the paper corner!
            let tol = 4 * mm;
            let (top_pos, top_found) = match p_first {
                Some(l) => (l.pos, true),
                None if first.start.abs_diff(last.start) <= tol && first.start.min(last.start) <= a.saturating_sub(guard) => {
                    ((first.start + last.start) / 2, false)
                }
                None => (a.saturating_sub(10 * mm), false),
            };
            let (bot_pos, bot_found) = match p_last {
                Some(l) => (l.pos, true),
                None if first.end.abs_diff(last.end) <= tol && first.end.max(last.end) >= c + guard => {
                    ((first.end + last.end) / 2, false)
                }
                None => ((c + 10 * mm).min(along), false),
            };
            if top_pos > a || bot_pos < c || first.pos > b || last.pos < d_ink || bot_pos <= top_pos {
                continue;
            }
            let (crop, edges) = if vertical {
                ([first.pos + ox, top_pos + oy, last.pos + ox, bot_pos + oy], [true, top_found, true, bot_found])
            } else {
                ([top_pos + ox, first.pos + oy, bot_pos + ox, last.pos + oy], [top_found, true, bot_found, true])
            };
            return Some(PageFit {
                measured_deg: measured,
                angle_deg: angle,
                crop: crop.map(|x| x as f32),
                edges,
            });
        }
    }

    // Pass B: Opposite cut edges whose span matches the profile width (cards, fixed formats,
    // or receipts whose side edges had zero contrast against the lid).
    for vertical in [false, true] {
        let (along, across, [a, b, c, d_ink]) = if vertical {
            (h, w, [bounds[1], bounds[0], bounds[3], bounds[2]])
        } else {
            (w, h, bounds)
        };
        let before = mm..b.saturating_sub(guard);
        let after = d_ink + guard..across.saturating_sub(mm);
        let min_span = 30 * mm;
        let fragments = |range, opposite| {
            if !profile.receipt() || !grid.clipped_lid {
                return None;
            }
            fragmented_edge(&grid.gray, w, vertical, range, opposite, mm, grid.background)
        };
        let (first, last) = match (
            find_edge(vertical, before.clone(), 0..along, min_span, true),
            find_edge(vertical, after.clone(), 0..along, min_span, false),
        ) {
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
        let agree = |p: usize, q: usize| p.abs_diff(q) <= tolerance;
        // Dust beside a corner makes a line longer, never shorter, and a known size tells.
        let sized = !profile.sizes().is_empty();
        if !sized && !(agree(first.start, last.start) && agree(first.end, last.end)) {
            continue;
        }
        let start = if agree(first.start, last.start) { (first.start + last.start) / 2 } else { first.start.max(last.start) };
        let end = if agree(first.end, last.end) { (first.end + last.end) / 2 } else { first.end.min(last.end) };
        if end <= start {
            continue;
        }
        let span = end - start;
        let depth = last.pos - first.pos;
        let (width, height) = match profile {
            ItemProfile::Receipt if near(span, 57.5, 2.5) || near(span, 79.5, 2.5) => (span, depth),
            ItemProfile::Card | ItemProfile::BusinessCard | ItemProfile::Passport | ItemProfile::Fixed(..) => {
                // Rounded card corners can shorten each straight run by a few mm.
                let run = if profile == ItemProfile::Card { 8. } else { 3. };
                let off = |n: usize, mm: f32| (n as f32 / scale - mm).abs();
                let Some((x, y)) = profile.sizes().into_iter()
                    .map(|(short, long)| if span < depth { (short, long) } else { (long, short) })
                    .filter(|&(x, y)| near(depth, y, 2.) && near(span, x, run))
                    .min_by(|p, q| (off(span, p.0) + off(depth, p.1)).total_cmp(&(off(span, q.0) + off(depth, q.1))))
                else {
                    continue;
                };
                ((x * scale).round() as usize, (y * scale).round() as usize)
            }
            _ => continue,
        };
        let left = ((start + end).saturating_sub(width)) / 2;
        let top = ((first.pos + last.pos).saturating_sub(height)) / 2;
        let (right, bottom) = (left + width, top + height);
        // A speck on the very edge looks like print beside it.
        let slack = if sized { mm } else { 0 };
        if left > a + slack || right + slack < c || top > b + slack || bottom + slack < d_ink || right > along || bottom > across {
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
            (ItemProfile::Fixed(1480, 2150), 592, 860, 0),
            (ItemProfile::BusinessCard, 340, 220, 0),
            (ItemProfile::BusinessCard, 356, 203, 0),
            (ItemProfile::Passport, 500, 704, 0),
            (ItemProfile::Passport, 500, 352, 0),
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

    /// A passport's photo page, 125 × 88 mm, in the middle of the glass. Behind its upper edge
    /// the other half rises, fading out over `rise` mm.
    fn passport(lid: u16, rise: f32, tilt: f32) -> Image16 {
        let (w, h) = (864usize, 1188usize);
        let (sin, cos) = tilt.to_radians().sin_cos();
        let mut data = vec![65535u16; w * h * 4];
        for (i, p) in data.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % w) as f32 / 4.0 - 100.0, (i / w) as f32 / 4.0 - 130.0);
            let (x, y) = (x * cos + y * sin, y * cos - x * sin);
            let noise = ((i * 7919) % 5) as u16;
            let tint = [214, 222, 208].map(|t| t + noise);
            let on = |x0: f32, x1: f32, y0: f32, y1: f32| (x0..x1).contains(&x) && (y0..y1).contains(&y);
            let color = if on(-55.0, -22.0, -30.0, 12.0) {
                [120, 96, 84]
            } else if on(-15.0, 50.0, -32.0, 10.0) && (y + 40.0) % 6.0 < 1.5 || on(-58.0, 58.0, 24.0, 38.0) && y % 7.0 < 2.5 {
                [36; 3]
            } else if on(-62.5, 62.5, -44.0, 44.0) {
                tint
            } else if on(-62.5, 62.5, -44.0 - rise, -44.0) {
                let lit = 1.0 - (-44.0 - y) / rise;
                tint.map(|t| (lid as f32 + (t as f32 - lid as f32) * lit * lit * 0.92) as u16)
            } else {
                [lid + noise; 3]
            };
            p[..3].copy_from_slice(&color.map(|c| c * 257));
        }
        Image16 { width: w as u32, height: h as u32, srgb: true, data }
    }

    #[test]
    fn a_passport_page_is_cut_whole_while_the_other_half_stands_up() {
        for (lid, rise) in [(14, 0.0), (14, 6.0), (14, 18.0), (244, 0.0), (244, 18.0)] {
            for tilt in [0.0, 2.0] {
                let opts = page::PageOptions { crop: true, straighten: true, profile: ItemProfile::Passport, ..Default::default() };
                let (fit, found) = fit_scan(&passport(lid, rise, tilt), DPI, opts);
                let [l, t, r, b] = fit.crop.map(|v| v / 4.0);
                let what = format!("lid {lid}, rising over {rise} mm, tilt {tilt}: {fit:?}");
                assert!(found && (fit.angle_deg - tilt).abs() < 0.3, "{what}");
                assert!((r - l - 125.0).abs() < 1.0 && (87.0..=88.0 + rise).contains(&(b - t)), "{what}");
                // Of the soft edge only extra is allowed, never less.
                assert!(rise == 0.0 || b - t >= 87.9, "{what}");
            }
        }
    }

    #[test]
    fn choosing_passport_for_something_else_does_not_cut_it_to_size() {
        for (w, h) in [(420, 592), (592, 840)] {
            assert!(!fit_scan(&paper(w, h, 0), DPI, page::PageOptions { crop: true, profile: ItemProfile::Passport, ..Default::default() }).1);
        }
    }

    #[test]
    fn wrong_profile_and_missing_edge_do_not_force_a_crop() {
        let mut img = paper(228, 420, 0);
        for profile in [
            ItemProfile::Automatic,
            ItemProfile::Card,
            ItemProfile::BusinessCard,
            ItemProfile::Passport,
            ItemProfile::Fixed(1400, 2100),
        ] {
            assert!(fit_profile(&img, DPI, profile, true).is_none());
        }
        // Between the two roll widths there is no receipt.
        assert!(fit_profile(&paper(270, 420, 0), DPI, ItemProfile::Receipt, true).is_none());
        let row = img.width as usize * 4;
        img.data[80 * row..81 * row].fill(253 * 257);
        assert!(fit_profile(&img, DPI, ItemProfile::Receipt, true).is_none());
        assert!(fit_profile(&img, 0., ItemProfile::Receipt, true).is_none());
    }

    #[test]
    fn heavy_header_ink_never_tricks_top_edge_detection() {
        // Reproduces the real-world bug: a wide, dark header ("INTESA SANPAOLO") spanning
        // almost the full receipt width 12 mm below a faint 1-level top tear must NOT pull
        // the top crop down onto the header ink.
        let (rw, rh) = (230usize, 480usize); // 57.5 × 120 mm at 4 px/mm
        let (w, h) = (rw + 200, rh + 240);
        let (ox, oy) = (100usize, 120usize);
        let mut img = Image16 { width: w as u32, height: h as u32, srgb: true, data: vec![253 * 257; w * h * 4] };
        for y in 0..h {
            for x in 0..w {
                let p = &mut img.data[(y * w + x) * 4..];
                let in_x = (ox..ox + rw).contains(&x);
                let in_y = (oy..oy + rh).contains(&y);
                let wide_header = (ox + 12..ox + rw - 12).contains(&x) && (oy + 48..oy + 64).contains(&y);
                let body_ink = (ox + 28..ox + rw - 28).contains(&x) && (oy + 100..oy + rh - 80).contains(&y) && y % 28 < 5;
                let level = if wide_header || body_ink {
                    35u16
                } else if in_x && y == oy {
                    254 // faint 1-level top tear
                } else if in_x && y == oy + rh {
                    246 // bottom tear
                } else if in_y && (x == ox || x == ox + rw) {
                    251 // faint vertical roll edges
                } else {
                    253
                };
                p[..3].fill(level * 257);
            }
        }
        let fit = fit_profile(&img, DPI, ItemProfile::Receipt, false).unwrap();
        let out = straighten(&img, &fit);
        assert!(out.width.abs_diff(rw as u32) <= 2, "width {} vs expected {rw}", out.width);
        assert!(out.height.abs_diff(rh as u32) <= 2, "height {} vs expected {rh} (top margin must not be chopped!)", out.height);
        assert_eq!(fit.edges, [true, true, true, true]);
    }

    /// Lines of print on a lid, and under them paper that differs from it by a tint alone, or none.
    fn tinted(paper: bool) -> Image16 {
        let (w, h) = (470usize, 760usize);
        let mut img = Image16 { width: w as u32, height: h as u32, srgb: true, data: vec![65535; w * h * 4] };
        for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % w, i / w);
            let color = if (150..320).contains(&x) && (288..560).contains(&y) && y % 30 < 5 {
                [40; 3]
            } else if paper && (120..350).contains(&x) && (120..640).contains(&y) {
                [251, 253, 255]
            } else {
                [254, 253, 250]
            };
            p[..3].copy_from_slice(&color.map(|c| c * 257));
        }
        img
    }

    #[test]
    fn white_on_white_chroma_tint_detects_all_four_edges_without_shadows() {
        for turns in 0..2 {
            let opts = page::PageOptions { crop: true, straighten: true, ..Default::default() };
            let (fit, outlined) = fit_scan(&rotate_quarters(&tinted(true), turns), DPI, opts);
            assert!(outlined && fit.edges == [true; 4], "{fit:?}");
            let (short, long) = if turns == 0 { ([fit.crop[0], fit.crop[2]], [fit.crop[1], fit.crop[3]]) } else { ([fit.crop[1], fit.crop[3]], [fit.crop[0], fit.crop[2]]) };
            assert!((short[1] - short[0] - 230.0).abs() <= 2.0 && (long[1] - long[0] - 520.0).abs() <= 2.0, "{fit:?}");
        }
    }

    /// A box of a business card's size, with print in it and `below` it.
    #[test]
    fn a_printed_box_is_not_cut_out_as_a_business_card() {
        let (w, h) = (864usize, 1188usize);
        let mut img = Image16 { width: w as u32, height: h as u32, data: vec![65535; w * h * 4], srgb: true };
        for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % w, i / w);
            let frame = (200..540).contains(&x) && (300..520).contains(&y) && !(202..538).contains(&x) | !(302..518).contains(&y);
            let print = (230..500).contains(&x) && ((330..480).contains(&y) || (700..850).contains(&y)) && y % 24 < 9 && x % 7 < 3;
            if frame || print {
                p[..3].fill(9000);
            }
        }
        let (fit, _) = fit_scan(&img, DPI, page::PageOptions { crop: true, straighten: true, ..Default::default() });
        assert!(fit.crop[3] - fit.crop[1] > 560.0, "{fit:?}");
    }

    #[test]
    fn print_without_an_edge_stays_whole_crisp_and_upright() {
        for turns in 0..2 {
            let img = rotate_quarters(&tinted(false), turns);
            let (fit, outlined) = fit_scan(&img, DPI, page::PageOptions { crop: true, straighten: true, ..Default::default() });
            assert!(!outlined && fit.is_noop(&img), "{fit:?}");
            assert!(straighten(&img, &fit).data == img.data);
        }
    }

    #[test]
    fn running_totals_give_every_strip_its_own_mean() {
        let (w, h) = (23usize, 17usize);
        let any = |i: usize, k: usize| (i * 7919 + k * 104_729) % 65_521;
        let g = WowGrid {
            w,
            h,
            lum: (0..w * h).map(|i| any(i, 1) as u16).collect(),
            cb: (0..w * h).map(|i| any(i, 2) as u16 as i16).collect(),
            cg: (0..w * h).map(|i| any(i, 3) as u16 as i16).collect(),
            // The first lines are all print, which leaves nothing to average.
            gray: (0..w * h).map(|i| if i % w < 6 || i / w < 6 { 40 } else { 150 + (any(i, 4) % 100) as u8 }).collect(),
            clipped_lid: false,
            background: 253,
            lid: (0.0, 0.0, 0.0),
        };
        for (vertical, along, across) in [(true, 2..h - 1, 1..w), (false, 3..w, 2..h - 2)] {
            let totals = g.running_totals(vertical, along.clone(), across.clone());
            for from in across.clone() {
                for to in from..=across.end {
                    let strip = totals[to - across.start].minus(totals[from - across.start]).mean();
                    assert_eq!(strip, g.strip_mean(vertical, along.start, along.end, from, to), "{vertical} {from}..{to}");
                }
            }
        }
    }
}
