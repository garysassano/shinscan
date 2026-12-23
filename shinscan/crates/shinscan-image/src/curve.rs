//! The tone curve: a monotone cubic Hermite spline (Fritsch–Carlson) through up to
//! [`CURVE_MAX`] points, applied last in development, on all three channels.
//!
//! Why Fritsch–Carlson and not a natural cubic (Photoshop) or Catmull-Rom: both overshoot between
//! close points, so a curve can dip below 0 or rise above 1 and has to be clipped. This one never
//! overshoots: between two points it stays inside their y range, and at a local extremum the
//! slope is 0. Ported from the G6 spike (`spikes/rune-curves-g6/src/spline.rs`).
//!
//! `Curve` is `Copy` (a fixed array) so it lives in [`crate::Tone`]; the tangents are worked out
//! once when the points change, and the GPU gets the points and tangents as they are
//! ([`crate::Params::curve`]), so the view and the export evaluate the same segments.

/// Most points a curve holds.
pub const CURVE_MAX: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(into = "Vec<[f32; 2]>", from = "Vec<[f32; 2]>")]
pub struct Curve {
    /// Points in use; fewer than 2 means no curve (identity).
    n: u8,
    pts: [[f32; 2]; CURVE_MAX],
    /// Tangent (dy/dx) at each point.
    ms: [f32; CURVE_MAX],
}

/// Saved as its points alone; fewer than 2 mean no curve.
impl From<Curve> for Vec<[f32; 2]> {
    fn from(c: Curve) -> Self {
        c.pts[..c.n as usize].to_vec()
    }
}

impl From<Vec<[f32; 2]>> for Curve {
    fn from(pts: Vec<[f32; 2]>) -> Self {
        Curve::new(&pts)
    }
}

impl Default for Curve {
    fn default() -> Self {
        Curve { n: 0, pts: [[0.0; 2]; CURVE_MAX], ms: [0.0; CURVE_MAX] }
    }
}

impl Curve {
    /// A curve through `pts` (sorted by strictly increasing x, values 0..1; at most
    /// [`CURVE_MAX`] are kept). Points on the diagonal are kept (an editor may be dragging one).
    pub fn new(pts: &[[f32; 2]]) -> Curve {
        let n = pts.len().min(CURVE_MAX);
        let mut c = Curve::default();
        if n < 2 {
            return c;
        }
        c.n = n as u8;
        c.pts[..n].copy_from_slice(&pts[..n]);
        let (xs, ys): (Vec<f32>, Vec<f32>) = pts[..n].iter().map(|p| (p[0], p[1])).unzip();
        // Secant slopes.
        let d: Vec<f32> = (0..n - 1).map(|i| (ys[i + 1] - ys[i]) / (xs[i + 1] - xs[i]).max(1e-6)).collect();
        let ms = &mut c.ms;
        ms[0] = d[0];
        ms[n - 1] = d[n - 2];
        for i in 1..n - 1 {
            // Zero at a local extremum, else the mean of the secants.
            ms[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) * 0.5 };
        }
        // Fritsch–Carlson: limit tangents so each segment stays monotone.
        for i in 0..n - 1 {
            if d[i] == 0.0 {
                ms[i] = 0.0;
                ms[i + 1] = 0.0;
                continue;
            }
            let a = ms[i] / d[i];
            let b = ms[i + 1] / d[i];
            let s = a * a + b * b;
            if s > 9.0 {
                let t = 3.0 / s.sqrt();
                ms[i] = t * a * d[i];
                ms[i + 1] = t * b * d[i];
            }
        }
        c
    }

    /// No curve, or every point on the diagonal.
    pub fn is_identity(&self) -> bool {
        self.n < 2 || self.pts[..self.n as usize].iter().all(|p| (p[0] - p[1]).abs() < 1e-6)
    }

    /// The points (the two ends of the diagonal when there is no curve).
    pub fn points(&self) -> Vec<[f32; 2]> {
        if self.n < 2 { vec![[0.0, 0.0], [1.0, 1.0]] } else { self.pts[..self.n as usize].to_vec() }
    }

    /// y at `x`, flat outside the first and last point; `x` itself when there is no curve.
    pub fn eval(&self, x: f32) -> f32 {
        let n = self.n as usize;
        if n < 2 {
            return x;
        }
        let (p, m) = (&self.pts, &self.ms);
        if x <= p[0][0] {
            return p[0][1];
        }
        if x >= p[n - 1][0] {
            return p[n - 1][1];
        }
        let i = p[..n].partition_point(|q| q[0] <= x).saturating_sub(1).min(n - 2);
        let h = p[i + 1][0] - p[i][0];
        let t = (x - p[i][0]) / h;
        let (t2, t3) = (t * t, t * t * t);
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        h00 * p[i][1] + h10 * h * m[i] + h01 * p[i + 1][1] + h11 * h * m[i + 1]
    }

    /// The exact curve as cubic Béziers, one per segment: `(p0, c1, c2, p1)`. A Hermite segment
    /// with tangents m0, m1 over width h has controls p0 + (h/3, m0·h/3) and p1 − (h/3, m1·h/3).
    pub fn beziers(&self) -> Vec<[[f32; 2]; 4]> {
        let n = self.n as usize;
        (0..n.saturating_sub(1))
            .map(|i| {
                let ([x0, y0], [x1, y1]) = (self.pts[i], self.pts[i + 1]);
                let h = (x1 - x0) / 3.0;
                [[x0, y0], [x0 + h, y0 + self.ms[i] * h], [x1 - h, y1 - self.ms[i + 1] * h], [x1, y1]]
            })
            .collect()
    }

    /// For the shaders: (x, y, tangent, 0) per point, and the count.
    pub fn packed(&self) -> ([[f32; 4]; CURVE_MAX], f32) {
        let mut out = [[0.0; 4]; CURVE_MAX];
        for i in 0..self.n as usize {
            out[i] = [self.pts[i][0], self.pts[i][1], self.ms[i], 0.0];
        }
        (out, self.n as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_straight_line_changes_nothing() {
        let c = Curve::new(&[[0.0, 0.0], [0.4, 0.4], [1.0, 1.0]]);
        assert!(c.is_identity());
        assert!((c.eval(0.3) - 0.3).abs() < 1e-6);
        assert_eq!(c.points().len(), 3);
    }

    #[test]
    fn passes_through_its_points() {
        let pts = [[0.0, 0.0], [0.25, 0.4], [0.6, 0.55], [1.0, 1.0]];
        let c = Curve::new(&pts);
        for p in pts {
            assert!((c.eval(p[0]) - p[1]).abs() < 1e-5);
        }
        assert_eq!(c.points(), pts.to_vec());
    }

    #[test]
    fn a_steep_step_stays_monotone_without_overshoot() {
        // Close points with a steep step: a natural cubic overshoots here.
        let c = Curve::new(&[[0.0, 0.0], [0.45, 0.1], [0.5, 0.9], [1.0, 1.0]]);
        let v: Vec<f32> = (0..1024).map(|i| c.eval(i as f32 / 1023.0)).collect();
        assert!(v.windows(2).all(|w| w[1] >= w[0] - 1e-6));
        assert!(v.iter().all(|&y| (-1e-6..=1.0 + 1e-6).contains(&y)));
    }

    #[test]
    fn an_extremum_stays_inside_its_neighbours() {
        let c = Curve::new(&[[0.0, 0.2], [0.5, 0.9], [1.0, 0.3]]);
        assert!((0..=100).all(|i| c.eval(i as f32 / 100.0) <= 0.9 + 1e-6));
    }

    #[test]
    fn the_drawn_beziers_are_the_curve() {
        let c = Curve::new(&[[0.0, 0.05], [0.3, 0.5], [0.7, 0.6], [1.0, 0.95]]);
        for [p0, c1, c2, p1] in c.beziers() {
            for k in 1..10 {
                let t = k as f32 / 10.0;
                let u = 1.0 - t;
                let b = |i: usize| u * u * u * p0[i] + 3.0 * u * u * t * c1[i] + 3.0 * u * t * t * c2[i] + t * t * t * p1[i];
                assert!((c.eval(b(0)) - b(1)).abs() < 1e-4);
            }
        }
    }
}
