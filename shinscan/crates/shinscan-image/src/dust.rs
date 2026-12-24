//! Dust and hairs on the glass: small or thin dark marks on clean paper that are no part of what
//! is printed or written. There is no strength to choose. What a mark is follows from its shape
//! and from the page's own text, and what could be content stays.

use rayon::prelude::*;

use crate::Image16;
use crate::document::paper;
use crate::runs::{Run, Runs};

/// Longest side of a speck, in mm. A small digit is taller.
const SPECK: f32 = 1.0;
/// Shortest and longest hair, in mm along it.
const HAIR: [f32; 2] = [1.5, 70.0];

struct Mark {
    /// Left, top, right, bottom; the last two are inside.
    b: [usize; 4],
    rows: Vec<(usize, Run)>,
}

impl Mark {
    fn sides(&self) -> (f32, f32) {
        ((self.b[2] - self.b[0] + 1) as f32, (self.b[3] - self.b[1] + 1) as f32)
    }

    fn pixels(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.rows.iter().flat_map(|(y, r)| (r.from as usize..r.to as usize).map(move |x| (x, *y)))
    }
}

/// Where ink is that is no speck or hair, in cells of a third of a millimetre.
struct Ink {
    cell: usize,
    w: usize,
    h: usize,
    set: Vec<bool>,
}

impl Ink {
    fn within(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        let at = |v: f32, n: usize| ((v.max(0.0) as usize) / self.cell).min(n - 1);
        (at(y0, self.h)..=at(y1, self.h)).any(|y| self.set[y * self.w + at(x0, self.w)..=y * self.w + at(x1, self.w)].contains(&true))
    }

    fn near(&self, b: [usize; 4], reach: f32) -> bool {
        self.within(b[0] as f32 - reach, b[1] as f32 - reach, b[2] as f32 + reach, b[3] as f32 + reach)
    }
}

/// Whether all that a small box `[x0, y0, x1, y1)` holds is hair, apart from specks. For telling
/// what lies on the glass from the dirt on it, so ask only about marks that stand alone.
pub(crate) fn only_hair(img: crate::Pixels, dpi: f32, [x0, y0, x1, y1]: [usize; 4], paper: f32) -> bool {
    let mm = dpi / 25.4;
    let asked = [x0, y0, x1, y1];
    // A hair can go on, fainter, where the box ends.
    let around = (12.0 * mm) as usize;
    let (x0, y0) = (x0.saturating_sub(around), y0.saturating_sub(around));
    let (x1, y1) = ((x1 + around).min(img.width as usize), (y1 + around).min(img.height as usize));
    if dpi < 190.0 || x1 <= x0 || y1 <= y0 || (x1 - x0).max(y1 - y0) as f32 > (HAIR[1] + 24.0) * mm {
        return false;
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let mut data = Vec::with_capacity(w * h * 4);
    let mut room = Vec::new();
    for y in y0..y1 {
        data.extend_from_slice(img.row(y, x0, x1, &mut room));
    }
    let page = Page { data: &data, w, h, paper, mm };
    let runs = Runs::new(w, h, |y, out| out.iter_mut().enumerate().for_each(|(x, o)| *o = (page.dark(x, y) > 0.1) as u8), |_| ());
    let first = runs.marks();
    let mut marks: std::collections::BTreeMap<u32, Mark> = std::collections::BTreeMap::new();
    for y in 0..h {
        for i in runs.row(y) {
            let r = runs.runs[i];
            let m = marks.entry(first[i]).or_insert(Mark { b: [usize::MAX, usize::MAX, 0, 0], rows: Vec::new() });
            m.b = [m.b[0].min(r.from as usize), m.b[1].min(y), m.b[2].max(r.to as usize - 1), y];
            m.rows.push((y, r));
        }
    }
    let mut hairs = 0;
    let reaches = |m: &&Mark| m.b[0] + x0 < asked[2] && m.b[2] + x0 >= asked[0] && m.b[1] + y0 < asked[3] && m.b[3] + y0 >= asked[1];
    marks.values().filter(reaches).all(|m| {
        let (a, b) = m.sides();
        let hair = a.max(b) > 1.5 * SPECK * mm;
        hairs += hair as usize;
        !hair || matches!(page.shape(m), Shape::Hair { .. }) && page.on_paper(m, true)
    }) && hairs > 0
}

/// Whitens dust, specks, hairs and fibres. Run after [`crate::clean_document`]. Returns how many
/// marks were removed. The holes of a pulled staple stay: nothing tells them from two small
/// characters, so they are for the brush.
pub fn remove_dust(img: &mut Image16, dpi: f32) -> usize {
    let (w, h) = (img.width as usize, img.height as usize);
    let mm = dpi / 25.4;
    let (paper, fill) = paper((&*img).into());
    if paper < 0.2 || w == 0 || h == 0 {
        return 0;
    }
    let faint = if dpi >= 190.0 { remove_faint(img, mm, paper, &fill) } else { 0 };
    let lum = |p: &[u16]| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
    // With their soft edges, so that a faint thin line stays in one piece.
    let runs = Runs::new(w, h, |y, out| {
        for (p, out) in img.data[y * w * 4..][..w * 4].as_chunks::<4>().0.iter().zip(out) {
            *out = (lum(p) < paper * 0.85) as u8 + (lum(p) < paper * 0.5) as u8;
        }
    }, |_| ());
    let first = runs.marks();
    let mut boxes = vec![[u32::MAX, u32::MAX, 0, 0]; first.len()];
    let mut area = vec![0u32; first.len()];
    for y in 0..h {
        for i in runs.row(y) {
            let (r, m) = (runs.runs[i], first[i] as usize);
            let b = &mut boxes[m];
            *b = [b[0].min(r.from), b[1].min(y as u32), b[2].max(r.to - 1), y as u32];
            area[m] += r.to - r.from;
        }
    }
    let longest = |m: usize| (boxes[m][2] - boxes[m][0] + 1).max(boxes[m][3] - boxes[m][1] + 1) as f32 / mm;
    // The usual stroke of the page's text: the darkness across its letters, which is their width
    // in pixels at any resolution, in eighths of a pixel.
    let mut widths = vec![0u32; (1.5 * mm * 8.0) as usize + 2];
    for y in 0..h {
        for i in runs.row(y) {
            let (r, m) = (runs.runs[i], first[i] as usize);
            let tall = (boxes[m][3] - boxes[m][1] + 1) as f32 / mm;
            if (1.2..12.0).contains(&tall) && longest(m) < 25.0 {
                let dark = img.data[(y * w + r.from as usize) * 4..(y * w + r.to as usize) * 4].as_chunks::<4>().0.iter().map(|p| (1.0 - lum(p) / paper).max(0.0)).sum::<f32>();
                if let Some(n) = widths.get_mut((dark * 8.0) as usize) {
                    *n += 1;
                }
            }
        }
    }
    let all: u32 = widths.iter().sum();
    let mut seen = 0;
    let stroke = widths.iter().position(|n| { seen += n; seen * 2 > all }).filter(|_| all >= 200).map_or(0.3 * mm, |n| (n as f32 / 8.0).clamp(0.12 * mm, 0.9 * mm));

    // Marks small or thin enough to be looked at; the rest is content.
    let maybe = |m: usize| {
        let (long, a) = (longest(m), area[m] as f32 / (mm * mm));
        long <= SPECK * 1.15 || (dpi >= 190.0 && long >= HAIR[0] * 0.5 && long <= HAIR[1] && a <= 0.4 * 3.0 * long + 0.1)
    };
    let mut number = vec![u32::MAX; first.len()];
    let mut marks: Vec<Mark> = Vec::new();
    let cell = (mm / 3.0).ceil().max(1.0) as usize;
    let mut ink = Ink { cell, w: w.div_ceil(cell), h: h.div_ceil(cell), set: Vec::new() };
    ink.set = vec![false; ink.w * ink.h];
    let put = |ink: &mut Ink, y: usize, r: Run| {
        let row = y / cell * ink.w;
        ink.set[row + r.from as usize / cell..=row + (r.to as usize - 1) / cell].fill(true);
    };
    for y in 0..h {
        for i in runs.row(y) {
            let (r, m) = (runs.runs[i], first[i] as usize);
            if !maybe(m) {
                put(&mut ink, y, r);
                continue;
            }
            if m == i {
                number[m] = marks.len() as u32;
                marks.push(Mark { b: boxes[m].map(|v| v as usize), rows: Vec::new() });
            }
            marks[number[m] as usize].rows.push((y, r));
        }
    }
    drop((runs, first, boxes, area, number));

    let page = Page { data: &img.data, w, h, paper, mm };
    let shapes: Vec<Shape> = marks.par_iter().with_min_len(64).map(|m| page.shape(m)).collect();
    // What is neither goes back to the content, before anything is judged by what is near it.
    for (m, s) in marks.iter().zip(&shapes) {
        if matches!(s, Shape::Other | Shape::Line) {
            m.rows.iter().for_each(|&(y, r)| put(&mut ink, y, r));
        }
    }
    let middle = |m: &Mark| [(m.b[0] + m.b[2]) as f32 / 2.0, (m.b[1] + m.b[3]) as f32 / 2.0];
    // Dashes, dot leaders, halftones, charts and contours repeat; dust does not.
    let near = 2.0 * mm;
    let mut grid: std::collections::HashMap<[usize; 2], Vec<usize>> = std::collections::HashMap::new();
    let mut thin = Vec::new();
    for (i, m) in marks.iter().enumerate() {
        match shapes[i] {
            Shape::Speck { .. } | Shape::Faint { .. } => grid.entry(middle(m).map(|v| (v / near) as usize)).or_default().push(i),
            Shape::Hair { .. } | Shape::Line => thin.push(i),
            Shape::Other => {}
        }
    }
    // Three others close by, or two of its size in an even row with it: at both sides, or one
    // after the other. Dust lies in clusters too, but not evenly.
    let specks_repeat = |i: usize| {
        let [x, y] = middle(&marks[i]);
        let (gx, gy) = ((x / near) as usize, (y / near) as usize);
        let size = |i: usize| if let Shape::Speck { size, .. } | Shape::Faint { size } = shapes[i] { size } else { 0.0 };
        let (mut close, mut row) = (0, Vec::new());
        for cy in gy.saturating_sub(3)..=gy + 3 {
            for cx in gx.saturating_sub(3)..=gx + 3 {
                for &j in grid.get(&[cx, cy]).map_or(&[][..], Vec::as_slice).iter().filter(|j| **j != i) {
                    let o = middle(&marks[j]);
                    let far = [o[0] - x, o[1] - y];
                    close += (matches!(shapes[j], Shape::Speck { .. }) && far[0].hypot(far[1]) <= near) as usize;
                    if close > 2 {
                        return true;
                    }
                    if (0.65..1.55).contains(&(size(j) / size(i))) {
                        row.push((far, matches!(shapes[j], Shape::Faint { .. })));
                    }
                }
            }
        }
        // One of the two may be hardly darker than the paper; two are just its grain.
        row.iter().enumerate().any(|(n, (a, pale))| {
            let long = a[0].hypot(a[1]);
            let even = |b: &[f32; 2], k: f32| long <= 3.0 * mm && (b[0] - k * a[0]).hypot(b[1] - k * a[1]) <= (0.12 * long).max(1.5);
            row.iter().enumerate().any(|(m, (b, too))| m != n && !(*pale && *too) && (even(b, -1.0) || even(b, 2.0)))
        })
    };
    let gap = |a: [usize; 4], b: [usize; 4]| {
        let along = |a0: usize, a1: usize, b0: usize, b1: usize| b0.saturating_sub(a1).max(a0.saturating_sub(b1)) as f32;
        along(a[0], a[2], b[0], b[2]).hypot(along(a[1], a[3], b[1], b[3]))
    };
    let hairs_repeat = |i: usize| thin.iter().filter(|&&j| j != i && gap(marks[i].b, marks[j].b) <= 5.0 * mm).nth(1).is_some();
    let dirt: Vec<bool> = (0..marks.len()).into_par_iter().with_min_len(64).map(|i| {
        let m = &marks[i];
        match shapes[i] {
            Shape::Speck { size, dot } => {
                // Smaller than the page's own full stops: dirt even between its words.
                let crumb = size < 0.6 * stroke;
                page.on_paper(m, crumb) && (crumb || !(ink.near(m.b, 1.2 * mm) || dot && in_line(&ink, m, mm))) && !specks_repeat(i)
            }
            // A pen or the page's own thin lines are never this much thinner than its text. A
            // short one level with words could be a dash or an accent.
            Shape::Hair { width } => width < 0.6 * stroke && page.on_paper(m, true) && !(m.sides().0.max(m.sides().1) < 4.0 * mm && beside(&ink, m, mm)) && !hairs_repeat(i),
            _ => false,
        }
    }).collect();
    let edge = (0.05 * mm).ceil().max(1.0) as usize;
    let mut removed = faint;
    for (m, _) in marks.iter().zip(dirt).filter(|(_, d)| *d) {
        removed += 1;
        for &(y, r) in &m.rows {
            for y in y.saturating_sub(edge)..(y + edge + 1).min(h) {
                let (x0, x1) = ((r.from as usize).saturating_sub(edge), (r.to as usize + edge).min(w));
                img.data[(y * w + x0) * 4..(y * w + x1) * 4].as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(&fill));
            }
        }
    }
    removed
}

/// Hairs and specks clearly fainter than the page's ink. At any one darkness they fall into pieces, of
/// which some would look like a hair and some like nothing, so here all that lies close together is
/// one mark, and goes or stays as a whole.
fn remove_faint(img: &mut Image16, mm: f32, paper: f32, fill: &[u16; 3]) -> usize {
    let (w, h) = (img.width as usize, img.height as usize);
    let page = Page { data: &img.data, w, h, paper, mm };
    // What is darker than the grain of the paper.
    let step = (w * h / 100_000).max(1);
    let mut grain: Vec<f32> = (0..w * h).step_by(step).map(|i| page.dark(i % w, i / w)).filter(|d| *d < 0.15).collect();
    if grain.len() < 1000 {
        return 0;
    }
    grain.sort_unstable_by(f32::total_cmp);
    let (half, most) = (grain[grain.len() / 2], grain[grain.len() * 3 / 4]);
    let limit = (half + 7.0 * (most - half)).max(0.035);
    if limit > 0.1 {
        return 0;
    }
    let cell = (mm / 3.0).ceil() as usize;
    let (cw, ch) = (w.div_ceil(cell), h.div_ceil(cell));
    let mut peaks = vec![0f32; cw * ch];
    peaks.par_chunks_mut(cw).enumerate().for_each(|(cy, row)| {
        for y in cy * cell..((cy + 1) * cell).min(h) {
            for (cx, peak) in row.iter_mut().enumerate() {
                for x in cx * cell..((cx + 1) * cell).min(w) {
                    *peak = peak.max(page.dark(x, y));
                }
            }
        }
    });
    let runs = Runs::new(cw, ch, |y, out| out.iter_mut().zip(&peaks[y * cw..]).for_each(|(o, p)| *o = (*p > limit) as u8), |_| ());
    let first = runs.marks();
    let mut number = vec![usize::MAX; first.len()];
    let mut marks: Vec<(Mark, f32, usize)> = Vec::new();
    for y in 0..ch {
        for i in runs.row(y) {
            let (r, m) = (runs.runs[i], first[i] as usize);
            let (from, to) = (r.from as usize, r.to as usize);
            if m == i {
                number[m] = marks.len();
                marks.push((Mark { b: [from, y, to - 1, y], rows: Vec::new() }, 0.0, 0));
            }
            let (mark, peak, n) = &mut marks[number[m]];
            mark.b = [mark.b[0].min(from), mark.b[1], mark.b[2].max(to - 1), y];
            mark.rows.push((y, r));
            *peak = peaks[y * cw + from..y * cw + to].iter().copied().fold(*peak, f32::max);
            *n += to - from;
        }
    }
    let small = |m: &Mark| m.sides().0.max(m.sides().1) * cell as f32 <= 8.0 * mm;
    // How dark the page's own ink is. Where all of it is faint, as in pencil or on an old receipt,
    // a faint mark is no different from it.
    let mut ink: Vec<(f32, usize)> = marks.iter().filter(|(m, p, n)| !small(m) || *p > 0.4 && *n > 6).map(|(_, p, n)| (*p, *n)).collect();
    ink.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let (all, mut seen) = (ink.iter().map(|i| i.1).sum::<usize>(), 0);
    let usual = ink.iter().find(|i| { seen += i.1; seen * 2 >= all }).map_or(1.0, |i| i.0);
    // A longer one is only followed when it is nothing but a thread.
    let thread = |m: &Mark, n: usize| {
        let long = m.sides().0.max(m.sides().1);
        long * cell as f32 <= HAIR[1] * mm && n as f32 <= 4.0 * long
            && only_hair((&*img).into(), mm * 25.4, [m.b[0] * cell, m.b[1] * cell, ((m.b[2] + 1) * cell).min(w), ((m.b[3] + 1) * cell).min(h)], paper)
    };
    let maybe: Vec<bool> = marks.par_iter().with_min_len(64).map(|(m, peak, n)| *peak < 0.7 * usual && if small(m) { page.wispy(m, cell, limit) } else { thread(m, *n) }).collect();
    let mut content = vec![false; cw * ch];
    for ((m, ..), _) in marks.iter().zip(&maybe).filter(|(_, maybe)| !**maybe) {
        m.rows.iter().for_each(|&(y, r)| content[y * cw + r.from as usize..y * cw + r.to as usize].fill(true));
    }
    // Alone on the paper. What lies in a row or a field is a pattern: it stays, to its last mark.
    let reach = (1.8 * mm / cell as f32) as usize;
    let alone = |m: &Mark| (m.b[1].saturating_sub(reach)..=(m.b[3] + reach).min(ch - 1)).all(|y| !content[y * cw + m.b[0].saturating_sub(reach)..=y * cw + (m.b[2] + reach).min(cw - 1)].contains(&true));
    let left: Vec<usize> = (0..marks.len()).filter(|&i| maybe[i] && marks[i].1 > limit * 1.5 && alone(&marks[i].0)).collect();
    let apart = (2.5 * mm / cell as f32) as usize;
    let mut grid: std::collections::HashMap<[usize; 2], Vec<usize>> = std::collections::HashMap::new();
    let block = (8.0 * mm / cell as f32) as usize + apart;
    for &i in &left {
        grid.entry([marks[i].0.b[0] / block, marks[i].0.b[1] / block]).or_default().push(i);
    }
    let mut done = vec![false; marks.len()];
    let mut gone = Vec::new();
    for &start in &left {
        if std::mem::replace(&mut done[start], true) {
            continue;
        }
        let mut group = vec![start];
        let mut next = 0;
        while let Some(&i) = group.get(next) {
            next += 1;
            let a = marks[i].0.b;
            for by in (a[1] / block).saturating_sub(1)..=a[1] / block + 1 {
                for bx in (a[0] / block).saturating_sub(1)..=a[0] / block + 1 {
                    for &j in grid.get(&[bx, by]).map_or(&[][..], Vec::as_slice) {
                        let b = marks[j].0.b;
                        let near = a[0] <= b[2] + apart && b[0] <= a[2] + apart && a[1] <= b[3] + apart && b[1] <= a[3] + apart;
                        if near && !std::mem::replace(&mut done[j], true) {
                            group.push(j);
                        }
                    }
                }
            }
        }
        if group.len() <= 4 {
            gone.extend(group);
        }
    }
    for &i in &gone {
        for &(cy, r) in &marks[i].0.rows {
            for y in (cy * cell).saturating_sub(1)..((cy + 1) * cell + 1).min(h) {
                let (x0, x1) = ((r.from as usize * cell).saturating_sub(1), (r.to as usize * cell + 1).min(w));
                img.data[(y * w + x0) * 4..(y * w + x1) * 4].as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(fill));
            }
        }
    }
    gone.len()
}

/// Has ink level with it, within 3 mm to the left or right.
fn beside(ink: &Ink, m: &Mark, mm: f32) -> bool {
    ink.within(m.b[0] as f32 - 3.0 * mm, m.b[1] as f32, m.b[2] as f32 + 3.0 * mm, m.b[3] as f32)
}

/// A dot in front of a line of text, or between two words: a bullet or a separator.
fn in_line(ink: &Ink, m: &Mark, mm: f32) -> bool {
    let y = (m.b[1] + m.b[3]) as f32 / 2.0;
    let (y0, y1) = (y - 0.7 * mm, y + 0.7 * mm);
    let (l, r) = (m.b[0] as f32, m.b[2] as f32);
    let right = |d: f32| ink.within(r + 0.4 * mm, y0, r + d * mm, y1);
    let left = |d: f32| l > 0.4 * mm && ink.within(l - d * mm, y0, l - 0.4 * mm, y1);
    right(10.0) && !left(3.0) || right(6.0) && left(6.0)
}

#[derive(Clone, Copy, Debug)]
enum Shape {
    /// `size` is the side of a square with as much darkness, in pixels. `dot`: round and solid.
    Speck { size: f32, dot: bool },
    /// Curved, thin, of one width and without branches.
    Hair { width: f32 },
    /// The grain of the paper: hardly darker than it. `size` as for a speck.
    Faint { size: f32 },
    /// Thin, but straight, bent like a letter or branching.
    Line,
    Other,
}

struct Page<'a> {
    data: &'a [u16],
    w: usize,
    h: usize,
    paper: f32,
    mm: f32,
}

impl Page<'_> {
    /// How much darker than the paper a pixel is, 0 to 1.
    fn dark(&self, x: usize, y: usize) -> f32 {
        let p = &self.data[(y * self.w + x) * 4..][..3];
        (1.0 - (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0 / self.paper).max(0.0)
    }

    /// Whether nearly everything around the mark is as bright as the paper. Dots of printed greys
    /// and texture in photos have darker surroundings. `close`: only right around it.
    fn on_paper(&self, m: &Mark, close: bool) -> bool {
        let reach = ((if close { 0.2 } else { 0.4 }) * self.mm).ceil().max(2.0) as usize;
        let (x0, y0) = (m.b[0].saturating_sub(reach), m.b[1].saturating_sub(reach));
        let (x1, y1) = ((m.b[2] + reach).min(self.w - 1), (m.b[3] + reach).min(self.h - 1));
        let w = x1 - x0 + 1;
        // 1: around the mark, 2: the mark itself with its last faint pixels.
        let mut around = vec![0u8; w * (y1 - y0 + 1)];
        for (value, reach) in [(1, reach), (2, 1)] {
            for &(y, r) in &m.rows {
                for y in y.saturating_sub(reach).max(y0)..=(y + reach).min(y1) {
                    around[(y - y0) * w..][(r.from as usize).saturating_sub(reach).max(x0) - x0..=(r.to as usize - 1 + reach).min(x1) - x0].fill(value);
                }
            }
        }
        let (mut n, mut bright) = (0usize, 0usize);
        for (i, _) in around.iter().enumerate().filter(|(_, v)| **v == 1) {
            n += 1;
            bright += (self.dark(x0 + i % w, y0 + i / w) <= 0.15) as usize;
        }
        n > 0 && bright * 100 >= n * 96
    }

    /// Whether a faint mark, given in cells, is made of threads or crumbs only: gray, never as wide
    /// as the thinnest pen or pencil, and no straight line along the page.
    fn wispy(&self, m: &Mark, cell: usize, limit: f32) -> bool {
        let (x0, y0) = (m.b[0] * cell, m.b[1] * cell);
        let (w, h) = (((m.b[2] + 1) * cell).min(self.w) - x0, ((m.b[3] + 1) * cell).min(self.h) - y0);
        // Sums over all above and to the left, so that any box takes four of them.
        let mut sums = vec![0f32; (w + 1) * (h + 1)];
        let (mut b, mut mass, mut colour) = ([usize::MAX, usize::MAX, 0, 0], 0.0, [0f32; 3]);
        for y in 0..h {
            let mut row = 0.0;
            for x in 0..w {
                let d = self.dark(x0 + x, y0 + y);
                if d > limit {
                    row += d;
                    mass += d;
                    b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
                    let p = &self.data[((y0 + y) * self.w + x0 + x) * 4..][..3];
                    (0..3).for_each(|c| colour[c] += d * p[c] as f32 / 65535.0);
                }
                sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
            }
        }
        let tint = colour.iter().fold(0.0f32, |a, b| a.max(*b)) - colour.iter().fold(f32::MAX, |a, b| a.min(*b));
        if mass == 0.0 || tint > 0.06 * mass {
            return false;
        }
        let (long, short) = ((b[2] - b[0] + 1).max(b[3] - b[1] + 1) as f32, (b[2] - b[0] + 1).min(b[3] - b[1] + 1) as f32);
        if long > 1.2 * self.mm && short < (0.15 * long).max(0.25 * self.mm) {
            return false;
        }
        let side = (0.34 * self.mm).round().max(2.0) as usize;
        let at = |x: usize, y: usize| sums[y.min(h) * (w + 1) + x.min(w)];
        let thickest = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| at(x + side, y + side) - at(x, y + side) - at(x + side, y) + at(x, y)).fold(0.0, f32::max);
        thickest <= 0.17 * (side * side) as f32
    }

    fn shape(&self, m: &Mark) -> Shape {
        let peak = m.pixels().map(|(x, y)| self.dark(x, y)).fold(0.0, f32::max);
        if peak < 0.22 {
            return Shape::Faint { size: m.pixels().map(|(x, y)| self.dark(x, y)).sum::<f32>().sqrt() };
        }
        // Its extent and area where it is at least half as dark as at its darkest.
        let (mut b, mut n) = ([usize::MAX, usize::MAX, 0, 0], 0usize);
        let mass: f32 = m.pixels().map(|(x, y)| self.dark(x, y)).sum();
        for (x, y) in m.pixels().filter(|&(x, y)| self.dark(x, y) >= peak * 0.5) {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            n += 1;
        }
        let (bw, bh) = ((b[2] - b[0] + 1) as f32, (b[3] - b[1] + 1) as f32);
        let (long, short) = (bw.max(bh), bw.min(bh));
        if long <= SPECK * self.mm {
            let solid = n as f32 >= 0.55 * bw * bh;
            // A lone dash or a tick, a ring, a comma: they could mean something.
            if long > 0.55 * self.mm && (!solid || long > 1.9 * short) {
                return self.hair(m, mass).unwrap_or(Shape::Other);
            }
            return Shape::Speck { size: mass.sqrt(), dot: solid && long <= 1.6 * short };
        }
        self.hair(m, mass).unwrap_or(Shape::Other)
    }

    /// Follows the mark from one end to the other.
    fn hair(&self, m: &Mark, mass: f32) -> Option<Shape> {
        let mm = self.mm;
        let (sw, sh) = m.sides();
        let (w, h) = (sw as usize + 2, sh as usize + 2);
        if w * h > 6_000_000 {
            return None;
        }
        let mut on = vec![false; w * h];
        let (mut n, mut colour) = (0usize, [0f32; 3]);
        for (x, y) in m.pixels() {
            on[(y - m.b[1] + 1) * w + x - m.b[0] + 1] = true;
            n += 1;
            let p = &self.data[(y * self.w + x) * 4..][..3];
            (0..3).for_each(|c| colour[c] += p[c] as f32 / 65535.0);
        }
        // Colored lines are drawn or printed.
        let tint = colour.iter().fold(0.0f32, |a, b| a.max(*b)) - colour.iter().fold(f32::MAX, |a, b| a.min(*b));
        if tint / n as f32 > 0.14 || n > 60_000 {
            return Some(Shape::Other);
        }
        let start = on.iter().position(|v| *v)?;
        let (end, _, _) = walk(&on, w, start);
        let (other, from, length) = walk(&on, w, end);
        let width = mass / length.max(1.0);
        if !(HAIR[0] * mm..=HAIR[1] * mm).contains(&length) || width > 0.13 * mm {
            return Some(Shape::Other);
        }
        // Faint, but as wide as a pencil's stroke.
        let peak = m.pixels().map(|(x, y)| self.dark(x, y)).fold(0.0, f32::max);
        let wide = m.pixels().filter(|&(x, y)| self.dark(x, y) >= peak * 0.5).count() as f32 / length;
        if peak < 0.5 && wide > (0.24 * mm).max(2.1) {
            return Some(Shape::Other);
        }
        let mut path = vec![other];
        while let Some(&i) = path.last().filter(|i| from[**i] != u32::MAX) {
            path.push(from[i] as usize);
        }
        // Everything lies along that way: no branches, as letters and drawings have.
        let soft = n as f32 / length;
        let reach = (soft * 0.9).max(2.0).ceil() as usize;
        let mut along = vec![false; w * h];
        for &i in &path {
            let (x, y) = (i % w, i / w);
            for y in y.saturating_sub(reach)..=(y + reach).min(h - 1) {
                along[y * w + x.saturating_sub(reach)..=y * w + (x + reach).min(w - 1)].fill(true);
            }
        }
        let off = on.iter().zip(&along).filter(|(on, along)| **on && !**along).count();
        if off * 100 > n * 4 {
            return Some(Shape::Line);
        }
        // Points every third of a millimetre, smoothed over as much again.
        let step = ((mm / 3.0) as usize).max(4);
        let at = |i: usize| {
            let part = &path[i.saturating_sub(step / 2)..(i + step / 2 + 1).min(path.len())];
            let sum = part.iter().fold([0f32; 2], |s, p| [s[0] + (p % w) as f32, s[1] + (p / w) as f32]);
            sum.map(|v| v / part.len() as f32)
        };
        let points: Vec<[f32; 2]> = (0..path.len()).step_by(step).map(at).chain([at(path.len() - 1)]).collect();
        let (a, z) = (points[0], points[points.len() - 1]);
        let chord = (z[0] - a[0]).hypot(z[1] - a[1]);
        let bend = points.iter().map(|p| ((z[0] - a[0]) * (p[1] - a[1]) - (z[1] - a[1]) * (p[0] - a[0])).abs() / chord.max(1.0)).fold(0.0, f32::max);
        // A ruled line, or a closed ring.
        if bend < (0.05 * length).max(0.1 * mm).max(1.2) {
            // Unless it lies at an angle no one rules lines at, and is far too thin for a pen.
            let slope = (z[0] - a[0]).abs().min((z[1] - a[1]).abs()) / chord.max(1.0);
            if slope < 0.15 || width > 0.09 * mm || length > 20.0 * mm {
                return Some(Shape::Line);
            }
        }
        // Only hairs that thin curl up; a ring that a pen drew is thicker.
        if chord < 0.2 * length && width > 0.09 * mm {
            return Some(Shape::Line);
        }
        // A corner, as in a tick or a letter. The ends are too short to have a direction.
        let turn = |i: usize| {
            let [p, q, r] = [points[i - 1], points[i], points[i + 1]];
            let (u, v) = ([q[0] - p[0], q[1] - p[1]], [r[0] - q[0], r[1] - q[1]]);
            (u[0] * v[1] - u[1] * v[0]).atan2(u[0] * v[0] + u[1] * v[1]).abs()
        };
        if (1..points.len().saturating_sub(2)).any(|i| turn(i) > 1.0) {
            return Some(Shape::Line);
        }
        Some(Shape::Hair { width })
    }
}

/// The pixel farthest from `start` along the mark, how each was reached, and how far it is.
fn walk(on: &[bool], w: usize, start: usize) -> (usize, Vec<u32>, f32) {
    let mut far = vec![u32::MAX; on.len()];
    let mut from = vec![u32::MAX; on.len()];
    let mut open = std::collections::BinaryHeap::from([std::cmp::Reverse((0u32, start))]);
    far[start] = 0;
    let mut last = (start, 0);
    while let Some(std::cmp::Reverse((d, i))) = open.pop() {
        if d > far[i] {
            continue;
        }
        last = (i, d);
        for (j, cost) in [(i - 1, 10), (i + 1, 10), (i - w, 10), (i + w, 10), (i - w - 1, 14), (i - w + 1, 14), (i + w - 1, 14), (i + w + 1, 14)] {
            if on[j] && d + cost < far[j] {
                (far[j], from[j]) = (d + cost, i as u32);
                open.push(std::cmp::Reverse((d + cost, j)));
            }
        }
    }
    (last.0, from, last.1 as f32 / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up page, drawn in millimetres with soft edges, as a scanner sees it.
    struct Sheet {
        img: Image16,
        mm: f32,
    }

    impl Sheet {
        fn new(dpi: f32) -> Self {
            let mm = dpi / 25.4;
            let (w, h) = ((80.0 * mm) as u32, (70.0 * mm) as u32);
            let mut s = Self { img: Image16 { width: w, height: h, data: vec![u16::MAX; (w * h * 4) as usize], srgb: true }, mm };
            // Four lines of text: stems 0.3 mm wide, joined in pairs, with dots over some.
            for line in 0..4 {
                for n in 0..18 {
                    let (x, y) = (10.0 + n as f32 * 2.2, 8.0 + line as f32 * 5.0);
                    s.line(&[[x, y], [x, y + 2.0], [x + 1.0, y + 2.0], [x + 1.0, y]], 0.3);
                    if n % 4 == 0 {
                        s.dot(x, y - 0.75, 0.36); // of an i
                    }
                    if n % 7 == 6 {
                        s.dot(x + 1.6, y + 2.0, 0.36); // full stop, decimal point
                    }
                }
            }
            s
        }

        fn line(&mut self, points: &[[f32; 2]], width: f32) {
            self.colored(points, width, [0.05; 3]);
        }

        fn dot(&mut self, x: f32, y: f32, width: f32) {
            self.line(&[[x, y], [x, y]], width);
        }

        fn colored(&mut self, points: &[[f32; 2]], width: f32, color: [f32; 3]) {
            let (mm, w, h) = (self.mm, self.img.width as usize, self.img.height as usize);
            for ends in points.windows(2) {
                let [a, b] = [ends[0].map(|v| v * mm), ends[1].map(|v| v * mm)];
                let reach = width * mm / 2.0 + 2.0;
                let span = |i: usize, n: usize| (a[i].min(b[i]) - reach).max(0.0) as usize..((a[i].max(b[i]) + reach) as usize + 1).min(n);
                for y in span(1, h) {
                    for x in span(0, w) {
                        let (p, d) = ([x as f32 + 0.5 - a[0], y as f32 + 0.5 - a[1]], [b[0] - a[0], b[1] - a[1]]);
                        let t = ((p[0] * d[0] + p[1] * d[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-6)).clamp(0.0, 1.0);
                        let off = (p[0] - t * d[0]).hypot(p[1] - t * d[1]);
                        // A line thinner than a pixel is as much fainter.
                        let cover = (width * mm / 2.0 + 0.5 - off).clamp(0.0, 1.0).min(width * mm);
                        for c in 0..3 {
                            let v = &mut self.img.data[(y * w + x) * 4 + c];
                            *v = (*v).min(((1.0 - cover * (1.0 - color[c])) * 65535.0) as u16);
                        }
                    }
                }
            }
        }
    }

    fn curve(x: f32, y: f32, long: f32, bend: f32, tilt: f32) -> Vec<[f32; 2]> {
        let (mut p, mut a) = ([x, y], tilt);
        let mut all = vec![p];
        for _ in 0..(long / 0.2) as usize {
            a += bend * 0.2;
            p = [p[0] + 0.2 * a.cos(), p[1] + 0.2 * a.sin()];
            all.push(p);
        }
        all
    }

    const DPI: [f32; 3] = [200.0, 300.0, 600.0];

    #[test]
    fn dust_and_hairs_go_and_the_text_is_not_touched() {
        for dpi in DPI {
            let clean = Sheet::new(dpi);
            let mut s = Sheet::new(dpi);
            s.line(&curve(12.0, 32.0, 9.0, 0.25, 0.3), 0.08); // hairs
            s.line(&curve(60.0, 30.0, 16.0, -0.2, 1.2), 0.08);
            s.line(&curve(30.0, 50.0, 4.0, 0.4, -0.8), 0.08);
            s.dot(40.0, 40.0, 0.2); // dust, alone and in a loose cluster
            s.dot(20.0, 60.0, 0.4);
            s.dot(50.0, 62.0, 0.2);
            s.dot(51.2, 62.9, 0.25);
            s.dot(50.3, 60.7, 0.15);
            s.dot(25.6, 11.9, 0.12); // and a crumb between two lines of text
            assert!(s.img.data != clean.img.data);
            let n = remove_dust(&mut s.img, dpi);
            let left = s.img.data.iter().zip(&clean.img.data).filter(|(a, b)| a.abs_diff(**b) > 12_000).count();
            assert_eq!((n, left), (9, 0), "{dpi} dpi");
        }
    }

    #[test]
    fn what_could_be_content_stays() {
        for dpi in DPI {
            let mut s = Sheet::new(dpi);
            s.dot(6.0, 9.0, 0.5); // a bullet in front of a line
            (0..14).for_each(|n| s.dot(10.0 + n as f32 * 1.6, 30.0, 0.3)); // a dot leader
            (0..12).for_each(|n| s.line(&[[40.0 + n as f32 * 2.0, 30.0], [41.0 + n as f32 * 2.0, 30.0]], 0.12)); // dashes
            s.line(&[[10.0, 34.0], [11.2, 34.0]], 0.3); // a dash alone
            s.line(&[[20.0, 34.0], [21.0, 35.5], [23.5, 32.5]], 0.25); // a tick
            s.line(&[[30.0, 36.0], [70.0, 36.0]], 0.09); // a ruled hairline
            s.line(&[[30.0, 38.0], [30.0, 48.0]], 0.09);
            (0..4).for_each(|n| s.line(&curve(34.0, 40.0 + n as f32 * 2.0, 25.0, 0.02, -0.2), 0.09)); // contours
            s.line(&curve(10.0, 42.0, 14.0, 0.3, -0.6), 0.3); // a pen stroke
            s.colored(&curve(12.0, 58.0, 12.0, 0.2, -0.5), 0.09, [0.9, 0.1, 0.1]); // a thin red line
            s.line(&curve(50.0, 58.0, 12.56, 0.5, 0.0), 0.2); // a circle
            let before = s.img.data.clone();
            assert_eq!(remove_dust(&mut s.img, dpi), 0, "{dpi} dpi");
            assert!(s.img.data == before);
        }
    }

    /// Fainter than any one limit all along, forked, and close to a bar: as a scanner saw one.
    #[test]
    fn a_faint_forked_hair_goes_whole_or_not_at_all() {
        let gray = |v: f32| [1.0 - v; 3];
        for dpi in DPI {
            let mut s = Sheet::new(dpi);
            s.line(&[[10.0, 40.0], [30.0, 40.0]], 5.0);
            let clean = s.img.data.clone();
            for (n, v) in [0.1, 0.2, 0.3, 0.2, 0.08, 0.25, 0.12].into_iter().enumerate() {
                let x = 35.3 + n as f32 * 0.35;
                s.colored(&[[x, 40.0 - n as f32 * 0.1], [x + 0.35, 39.9 - n as f32 * 0.1]], 0.08, gray(v));
            }
            s.colored(&[[36.0, 39.8], [36.6, 39.0], [37.4, 38.8]], 0.08, gray(0.2));
            s.colored(&[[45.0, 45.0], [45.0, 45.0]], 0.1, gray(0.3)); // a faint speck
            // Darker, but broken by faint stretches.
            for (n, ends) in curve(60.0, 50.0, 2.6, 0.7, 1.0).windows(2).enumerate() {
                s.colored(ends, 0.08, gray(if n % 4 == 3 { 0.1 } else { 0.5 }));
            }
            remove_dust(&mut s.img, dpi);
            let left = s.img.data.iter().zip(&clean).filter(|(a, b)| a.abs_diff(**b) > 1500).count();
            assert_eq!(left, 0, "{dpi} dpi");
        }
    }

    #[test]
    fn a_long_faint_hair_goes_and_a_long_faint_line_stays() {
        let gray = [0.76; 3];
        for dpi in DPI {
            let mut s = Sheet::new(dpi);
            s.line(&[[10.0, 30.0], [30.0, 30.0]], 5.0);
            let clean = s.img.data.clone();
            s.colored(&curve(42.0, 48.0, 24.0, 0.06, -0.5), 0.08, gray);
            remove_dust(&mut s.img, dpi);
            let left = s.img.data.iter().zip(&clean).filter(|(a, b)| a.abs_diff(**b) > 1500).count();
            // At 200 dpi it is no darker than the grain of paper.
            assert!(left == 0 || dpi < 300.0, "{dpi} dpi");
            s.colored(&[[10.0, 45.0], [34.0, 45.0]], 0.08, gray); // a hairline rule
            s.colored(&curve(42.0, 48.0, 24.0, 0.06, -0.5), 0.35, gray); // a pencil's curve
            s.colored(&[[70.0, 40.0], [75.0, 52.0], [80.0, 40.0]], 0.08, gray); // a corner
            let before = s.img.data.clone();
            remove_dust(&mut s.img, dpi);
            assert!(s.img.data == before, "{dpi} dpi");
        }
    }

    #[test]
    fn faint_content_stays() {
        for dpi in DPI {
            let mut s = Sheet::new(dpi);
            let gray = [0.65; 3];
            s.colored(&[[10.0, 34.0], [10.8, 35.0], [12.5, 33.0]], 0.3, gray); // a pencil tick
            s.colored(&[[60.0, 60.0], [60.0, 62.0], [61.2, 62.0], [61.2, 60.0]], 0.25, gray); // a light gray letter
            (0..12).for_each(|n| s.colored(&[[10.0 + n as f32 * 1.6, 45.0]; 2], 0.12, gray)); // a dotted line
            s.colored(&[[40.0, 45.0], [44.0, 45.0]], 0.09, gray); // a short rule
            s.colored(&[[50.0, 34.0], [51.0, 35.0], [53.0, 34.2]], 0.09, [0.95, 0.6, 0.6]); // a thin red stroke
            let before = s.img.data.clone();
            assert_eq!(remove_dust(&mut s.img, dpi), 0, "{dpi} dpi");
            assert!(s.img.data == before);
        }
        // Everything on it is faint and thin.
        let mut s = Sheet::new(300.0);
        s.img.data.fill(u16::MAX);
        for n in 0..12 {
            let x = 10.0 + n as f32 * 4.5;
            s.colored(&[[x, 20.0], [x + 0.5, 22.0], [x + 1.2, 20.3], [x + 1.6, 22.0]], 0.1, [0.6; 3]);
        }
        let before = s.img.data.clone();
        remove_dust(&mut s.img, 300.0);
        assert!(s.img.data == before);
    }

    #[test]
    fn blank_dark_and_tiny_pages_are_left_alone() {
        for (w, h, v) in [(1, 1, 60_000), (3, 200, 60_000), (200, 200, u16::MAX), (200, 200, 0)] {
            let mut img = Image16 { width: w, height: h, data: vec![v; (w * h * 4) as usize], srgb: true };
            assert_eq!(remove_dust(&mut img, 300.0), 0);
        }
    }
}
