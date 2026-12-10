//! Monotone cubic Hermite interpolation (Fritsch–Carlson) for tone curves.
//!
//! Why not a natural cubic (Photoshop) or Catmull-Rom: both overshoot between close points, so a
//! curve can dip below 0 or rise above 1 and has to be clipped. Fritsch–Carlson never overshoots:
//! between two points the curve stays inside their y range, and at a local extremum the slope is 0.

/// A curve through points sorted by x. Outside the first and last point it is flat.
#[derive(Clone, Debug, PartialEq)]
pub struct Spline {
    xs: Vec<f32>,
    ys: Vec<f32>,
    /// Tangent (dy/dx) at each point.
    ms: Vec<f32>,
}

impl Spline {
    /// `pts` sorted by strictly increasing x, at least one point.
    pub fn new(pts: &[[f32; 2]]) -> Spline {
        let n = pts.len();
        let xs: Vec<f32> = pts.iter().map(|p| p[0]).collect();
        let ys: Vec<f32> = pts.iter().map(|p| p[1]).collect();
        if n < 2 {
            return Spline { xs, ys, ms: vec![0.0; n] };
        }
        // Secant slopes.
        let d: Vec<f32> = (0..n - 1).map(|i| (ys[i + 1] - ys[i]) / (xs[i + 1] - xs[i]).max(1e-6)).collect();
        let mut ms = vec![0.0; n];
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
        Spline { xs, ys, ms }
    }

    /// y at `x` (flat outside the points).
    pub fn eval(&self, x: f32) -> f32 {
        let n = self.xs.len();
        if n == 0 {
            return x;
        }
        if n == 1 || x <= self.xs[0] {
            return self.ys[0];
        }
        if x >= self.xs[n - 1] {
            return self.ys[n - 1];
        }
        let i = self.xs.partition_point(|&v| v <= x).saturating_sub(1).min(n - 2);
        let h = self.xs[i + 1] - self.xs[i];
        let t = (x - self.xs[i]) / h;
        let (t2, t3) = (t * t, t * t * t);
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        h00 * self.ys[i] + h10 * h * self.ms[i] + h01 * self.ys[i + 1] + h11 * h * self.ms[i + 1]
    }

    #[allow(dead_code)] // the app's LUT upload
    /// `n` samples over 0..=1, clamped to 0..1: the LUT a shader reads.
    pub fn lut(&self, n: usize) -> Vec<f32> {
        (0..n).map(|i| self.eval(i as f32 / (n - 1).max(1) as f32).clamp(0.0, 1.0)).collect()
    }

    /// The exact curve as cubic Béziers, one per segment: `(p0, c1, c2, p1)`. A Hermite segment
    /// with tangents m0, m1 over width h has controls p0 + (h/3, m0·h/3) and p1 − (h/3, m1·h/3),
    /// so drawing needs no sampling.
    pub fn beziers(&self) -> Vec<[[f32; 2]; 4]> {
        (0..self.xs.len().saturating_sub(1))
            .map(|i| {
                let (x0, x1, y0, y1) = (self.xs[i], self.xs[i + 1], self.ys[i], self.ys[i + 1]);
                let h = (x1 - x0) / 3.0;
                [[x0, y0], [x0 + h, y0 + self.ms[i] * h], [x1 - h, y1 - self.ms[i + 1] * h], [x1, y1]]
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_straight() {
        let s = Spline::new(&[[0.0, 0.0], [1.0, 1.0]]);
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((s.eval(x) - x).abs() < 1e-6);
        }
    }

    #[test]
    fn passes_through_points() {
        let pts = [[0.0, 0.0], [0.25, 0.4], [0.6, 0.55], [1.0, 1.0]];
        let s = Spline::new(&pts);
        for p in pts {
            assert!((s.eval(p[0]) - p[1]).abs() < 1e-5);
        }
    }

    #[test]
    fn monotone_data_gives_monotone_curve_without_overshoot() {
        // Close points with a steep step: a natural cubic overshoots here.
        let s = Spline::new(&[[0.0, 0.0], [0.45, 0.1], [0.5, 0.9], [1.0, 1.0]]);
        let lut = s.lut(1024);
        assert!(lut.windows(2).all(|w| w[1] >= w[0] - 1e-6));
        let raw: Vec<f32> = (0..1024).map(|i| s.eval(i as f32 / 1023.0)).collect();
        assert!(raw.iter().all(|&v| (-1e-6..=1.0 + 1e-6).contains(&v)));
    }

    #[test]
    fn extremum_stays_inside_neighbours() {
        let s = Spline::new(&[[0.0, 0.2], [0.5, 0.9], [1.0, 0.3]]);
        for i in 0..=100 {
            assert!(s.eval(i as f32 / 100.0) <= 0.9 + 1e-6);
        }
    }

    #[test]
    fn beziers_match_eval() {
        let s = Spline::new(&[[0.0, 0.05], [0.3, 0.5], [0.7, 0.6], [1.0, 0.95]]);
        for [p0, c1, c2, p1] in s.beziers() {
            for k in 1..10 {
                let t = k as f32 / 10.0;
                let u = 1.0 - t;
                let b = |i: usize| u * u * u * p0[i] + 3.0 * u * u * t * c1[i] + 3.0 * u * t * t * c2[i] + t * t * t * p1[i];
                assert!((s.eval(b(0)) - b(1)).abs() < 1e-4);
            }
        }
    }
}
