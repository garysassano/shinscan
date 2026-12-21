//! Blurs and extremes over planes of floats, on all cores.
//!
//! The running sums add and subtract in one fixed order, row by row from the left and column by
//! column from the top, so results don't depend on how the work is split: rows are summed eight
//! side by side, columns a tile of them at a time.

use rayon::prelude::*;

use crate::wide::wide;

/// Columns worked on together: a tile of a band stays in one core's cache.
const TILE: usize = 512;
/// Rows summed side by side.
const SIDE: usize = 8;

wide! {
    /// Means along up to [`SIDE`] rows of `w`, over `2r + 1` values, repeating the ends.
    fn means_along(src: &[f32], dst: &mut [f32], w: usize, r: usize) {
        let rows = src.len() / w;
        let n = (2 * r + 1) as f32;
        let mut turned = vec![[0f32; SIDE]; w];
        for (k, row) in src.chunks_exact(w).enumerate() {
            for (t, v) in turned.iter_mut().zip(row) {
                t[k] = *v;
            }
        }
        let mut sum = [0f32; SIDE];
        for i in -(r as isize)..=r as isize {
            let v = &turned[i.clamp(0, w as isize - 1) as usize];
            sum.iter_mut().zip(v).for_each(|(s, v)| *s += v);
        }
        let mut out = vec![[0f32; SIDE]; w];
        for x in 0..w {
            let add = turned[(x + r + 1).min(w - 1)];
            let sub = turned[x.saturating_sub(r)];
            for k in 0..SIDE {
                out[x][k] = sum[k] / n;
                sum[k] += add[k] - sub[k];
            }
        }
        for (k, row) in dst.chunks_exact_mut(w).enumerate().take(rows) {
            for (v, t) in row.iter_mut().zip(&out) {
                *v = t[k];
            }
        }
    }
}

wide! {
    /// Means down the columns from `x0` on, as wide as the rows of `out`.
    fn means_down(src: &[f32], w: usize, x0: usize, out: &mut [&mut [f32]], r: usize) {
        let (h, n) = (out.len(), (2 * r + 1) as f32);
        let wide = out[0].len();
        let row = |y: usize| &src[y * w + x0..][..wide];
        let mut sum = vec![0f32; wide];
        for y in -(r as isize)..=r as isize {
            sum.iter_mut().zip(row(y.clamp(0, h as isize - 1) as usize)).for_each(|(s, v)| *s += v);
        }
        for (y, dst) in out.iter_mut().enumerate() {
            let (add, sub) = (row((y + r + 1).min(h - 1)), row(y.saturating_sub(r)));
            for (((d, s), a), b) in dst.iter_mut().zip(&mut sum).zip(add).zip(sub) {
                *d = *s / n;
                *s += a - b;
            }
        }
    }
}

/// Calls `f` for tiles of columns: where each starts, and its part of every row.
fn tiles(p: &mut [f32], w: usize, f: impl Fn(usize, &mut [&mut [f32]]) + Sync) {
    let mut tiles: Vec<Vec<&mut [f32]>> = (0..w.div_ceil(TILE)).map(|_| Vec::with_capacity(p.len() / w)).collect();
    for row in p.chunks_exact_mut(w) {
        tiles.iter_mut().zip(row.chunks_mut(TILE)).for_each(|(t, part)| t.push(part));
    }
    tiles.par_iter_mut().enumerate().for_each(|(i, t)| f(i * TILE, t));
}

/// Mean over a (2r+1)² box, repeating the edges, in place. `spare` is working space.
pub fn box_blur(p: &mut [f32], spare: &mut Vec<f32>, w: usize, r: usize) {
    if r == 0 || p.is_empty() {
        return;
    }
    spare.resize(p.len(), 0.0);
    let spare = &mut spare[..p.len()];
    spare.par_chunks_mut(w * SIDE).zip(p.par_chunks(w * SIDE)).for_each(|(d, s)| means_along(s, d, w, r));
    tiles(p, w, |x0, rows| means_down(spare, w, x0, rows, r));
}

wide! {
    /// Lowest and highest values within `r` of each place of a row.
    pub fn extremes_along(row: &[f32], r: usize, lo: &mut [f32], hi: &mut [f32]) {
        let w = row.len();
        lo.copy_from_slice(row);
        hi.copy_from_slice(row);
        for d in 1..=r.min(w - 1) {
            for (out, v) in [(0..w - d, d..w), (d..w, 0..w - d)] {
                for ((lo, hi), v) in lo[out.clone()].iter_mut().zip(&mut hi[out]).zip(&row[v]) {
                    *lo = if *v < *lo { *v } else { *lo };
                    *hi = if *v > *hi { *v } else { *hi };
                }
            }
        }
    }
}

wide! {
    pub fn lower(into: &mut [f32], other: &[f32]) {
        into.iter_mut().zip(other).for_each(|(a, b)| *a = if *b < *a { *b } else { *a });
    }
}

wide! {
    pub fn higher(into: &mut [f32], other: &[f32]) {
        into.iter_mut().zip(other).for_each(|(a, b)| *a = if *b > *a { *b } else { *a });
    }
}

/// Highest value in a (2r+1)² box, clipped at the edges.
pub fn dilate(p: &[f32], along: &mut Vec<f32>, out: &mut Vec<f32>, w: usize, r: usize) {
    along.resize(p.len(), 0.0);
    out.resize(p.len(), 0.0);
    let (along, h) = (&mut along[..p.len()], p.len() / w);
    along.par_chunks_mut(w).zip(p.par_chunks(w)).for_each_init(|| vec![0f32; w], |lo, (hi, row)| extremes_along(row, r, lo, hi));
    let along = &*along;
    out[..p.len()].par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let from = y.saturating_sub(r);
        out.copy_from_slice(&along[from * w..][..w]);
        for yy in from + 1..=(y + r).min(h - 1) {
            higher(out, &along[yy * w..][..w]);
        }
    });
}

wide! {
    /// Brightness of RGBA samples, 0..1.
    pub fn brightness(rgba: &[u16], out: &mut [f32]) {
        for (p, out) in rgba.as_chunks::<4>().0.iter().zip(out) {
            *out = (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 65535.0;
        }
    }
}

wide! {
    /// Channel `c` of RGBA samples, 0..1.
    pub fn channel(rgba: &[u16], c: usize, out: &mut [f32]) {
        let c = c & 3;
        for (p, out) in rgba.as_chunks::<4>().0.iter().zip(out) {
            *out = p[c] as f32 / 65535.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize) -> Vec<f32> {
        (0..n as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 7) as f32 / (1u32 << 25) as f32).collect()
    }

    /// The plain way, in the same order.
    fn plain(p: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
        let line = |at: &dyn Fn(usize) -> f32, len: usize| -> Vec<f32> {
            let at = |i: isize| at(i.clamp(0, len as isize - 1) as usize);
            let r = r as isize;
            let mut sum = 0f32;
            (-r..=r).for_each(|i| sum += at(i));
            (0..len as isize)
                .map(|i| {
                    let v = sum / (2 * r + 1) as f32;
                    sum += at(i + r + 1) - at(i - r);
                    v
                })
                .collect()
        };
        let along: Vec<f32> = (0..h).flat_map(|y| line(&|x| p[y * w + x], w)).collect();
        let down: Vec<Vec<f32>> = (0..w).map(|x| line(&|y| along[y * w + x], h)).collect();
        (0..w * h).map(|i| down[i % w][i / w]).collect()
    }

    #[test]
    fn splitting_the_work_changes_no_bit() {
        for (w, h) in [(1, 1), (5, 30), (9, 8), (TILE + 3, 17), (40, 3), (1300, 21)] {
            let p = noise(w * h);
            for r in [1, 2, 5, 12] {
                let mut fast = p.clone();
                box_blur(&mut fast, &mut Vec::new(), w, r);
                assert!(fast.iter().zip(&plain(&p, w, h, r)).all(|(a, b)| a.to_bits() == b.to_bits()), "{w}×{h}, r {r}");

                let (mut along, mut out) = (Vec::new(), Vec::new());
                dilate(&p, &mut along, &mut out, w, r);
                for i in 0..w * h {
                    let (x, y) = (i % w, i / w);
                    let ys = y.saturating_sub(r)..(y + r + 1).min(h);
                    let most = ys.flat_map(|y| &p[y * w + x.saturating_sub(r)..y * w + (x + r + 1).min(w)]).fold(0f32, |a, &b| a.max(b));
                    assert_eq!(out[i], most, "{w}×{h}, r {r}, at {x},{y}");
                }
            }
        }
    }
}
