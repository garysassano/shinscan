//! Marks on a page: pixels that touch, found by joining the runs of set pixels in each row.

use rayon::prelude::*;

/// Set pixels `from..to` of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub from: u32,
    pub to: u32,
}

/// All runs of a page, from top to bottom and left to right, each with a note about it.
pub struct Runs<T> {
    pub runs: Vec<Run>,
    pub notes: Vec<T>,
    /// Where the runs of each row start; one more at the end.
    rows: Vec<usize>,
}

impl<T: Send + Copy> Runs<T> {
    /// `mark` sets the pixels of a row that belong to marks to something other than 0. `note`
    /// gets what it wrote for a run.
    pub fn new(w: usize, h: usize, mark: impl Fn(usize, &mut [u8]) + Sync, note: impl Fn(&[u8]) -> T + Sync) -> Self {
        let parts: Vec<(Vec<Run>, Vec<T>, Vec<usize>)> = (0..h.div_ceil(32))
            .into_par_iter()
            .map(|part| {
                let mut row = vec![0u8; w];
                let (mut runs, mut notes, mut counts) = (Vec::new(), Vec::new(), Vec::new());
                for y in part * 32..((part + 1) * 32).min(h) {
                    mark(y, &mut row);
                    let before = runs.len();
                    let mut x = 0;
                    while let Some(from) = next(&row, x) {
                        let to = row[from..].iter().position(|&v| v == 0).map_or(w, |n| from + n);
                        runs.push(Run { from: from as u32, to: to as u32 });
                        notes.push(note(&row[from..to]));
                        x = to;
                    }
                    counts.push(runs.len() - before);
                }
                (runs, notes, counts)
            })
            .collect();
        let n = parts.iter().map(|p| p.0.len()).sum();
        let mut all = Self { runs: Vec::with_capacity(n), notes: Vec::with_capacity(n), rows: vec![0] };
        for (runs, notes, counts) in parts {
            all.runs.extend(runs);
            all.notes.extend(notes);
            for n in counts {
                all.rows.push(all.rows[all.rows.len() - 1] + n);
            }
        }
        all
    }

    /// The runs of row `y`, as positions in `runs`.
    pub fn row(&self, y: usize) -> std::ops::Range<usize> {
        self.rows[y]..self.rows[y + 1]
    }

    pub fn height(&self) -> usize {
        self.rows.len() - 1
    }

    /// For each run the first run of its mark. Pixels touch at corners too.
    pub fn marks(&self) -> Vec<u32> {
        self.joined(1)
    }

    /// For each run the first run of its part, where pixels touch only at their sides.
    pub fn parts(&self) -> Vec<u32> {
        self.joined(0)
    }

    fn joined(&self, reach: u32) -> Vec<u32> {
        let mut first: Vec<u32> = (0..self.runs.len() as u32).collect();
        fn find(first: &mut [u32], mut i: u32) -> u32 {
            while first[i as usize] != i {
                first[i as usize] = first[first[i as usize] as usize];
                i = first[i as usize];
            }
            i
        }
        for y in 1..self.height() {
            let (mut above, end) = (self.row(y - 1).start, self.row(y - 1).end);
            for i in self.row(y) {
                let run = self.runs[i];
                while above < end && self.runs[above].to + reach <= run.from {
                    above += 1;
                }
                let mut j = above;
                while j < end && self.runs[j].from < run.to + reach {
                    let (a, b) = (find(&mut first, i as u32), find(&mut first, j as u32));
                    first[a.max(b) as usize] = a.min(b);
                    j += 1;
                }
            }
        }
        // A run's mark starts at or before it, so one pass from the start settles all.
        for i in 0..first.len() {
            first[i] = first[first[i] as usize];
        }
        first
    }
}

/// The first set pixel at or after `x`.
fn next(row: &[u8], mut x: usize) -> Option<usize> {
    while let Some(eight) = row.get(x..x + 8) {
        let word = u64::from_le_bytes(eight.try_into().unwrap());
        if word != 0 {
            return Some(x + word.trailing_zeros() as usize / 8);
        }
        x += 8;
    }
    row[x..].iter().position(|&v| v != 0).map(|n| x + n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_the_pixels_that_touch() {
        let mut seed = 1u32;
        for (w, h, density) in [(1, 1, 50), (7, 5, 50), (64, 40, 30), (65, 70, 45), (200, 90, 60), (33, 100, 5)] {
            let set: Vec<u8> = (0..w * h)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 16) as u8 % 100
                })
                .map(|v| (v < density) as u8 * 7)
                .collect();
            let runs = Runs::new(w, h, |y, row| row.copy_from_slice(&set[y * w..][..w]), <[u8]>::len);
            let marks = runs.marks();
            let mut of = vec![u32::MAX; w * h];
            for y in 0..h {
                for i in runs.row(y) {
                    let r = runs.runs[i];
                    assert_eq!(runs.notes[i], (r.to - r.from) as usize);
                    of[y * w + r.from as usize..y * w + r.to as usize].fill(marks[i]);
                }
            }
            assert!(set.iter().zip(&of).all(|(s, m)| (*s != 0) == (*m != u32::MAX)));
            // Flood from every pixel not yet seen: one mark each, and never the same one twice.
            let (mut seen, mut used) = (vec![false; w * h], std::collections::HashSet::new());
            for start in 0..w * h {
                if set[start] == 0 || seen[start] {
                    continue;
                }
                assert!(used.insert(of[start]));
                let mut stack = vec![start];
                seen[start] = true;
                while let Some(i) = stack.pop() {
                    assert_eq!(of[i], of[start]);
                    let (x, y) = (i % w, i / w);
                    for yy in y.saturating_sub(1)..(y + 2).min(h) {
                        for xx in x.saturating_sub(1)..(x + 2).min(w) {
                            if set[yy * w + xx] != 0 && !std::mem::replace(&mut seen[yy * w + xx], true) {
                                stack.push(yy * w + xx);
                            }
                        }
                    }
                }
            }
        }
    }
}
