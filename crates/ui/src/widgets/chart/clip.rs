//! Marks cut to a box before they are drawn. Zoomed in deep, the points either side of the
//! range shown lie billions of pixels off the plot: in the `f32` the canvas draws with, a
//! position that far is many pixels out, and in an `i32` it overflows. So the lines and areas
//! are cut in `f64` to the clip, widened by more than a line or a dot reaches, where what is
//! cut off would draw nothing; the canvas gets only points near what it draws.

use crate::canvas::Rect;

/// A box in pixels, its sides at `x0`, `x1` and `y0`, `y1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bounds {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Bounds {
    /// `r` widened by `by` on every side.
    pub fn around(r: Rect, by: f64) -> Bounds {
        Bounds { x0: f64::from(r.x) - by, y0: f64::from(r.y) - by, x1: f64::from(r.right()) + by, y1: f64::from(r.bottom()) + by }
    }

    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    /// `p` moved onto the box where rounding left it a hair outside.
    fn snap(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (x.max(self.x0).min(self.x1), y.max(self.y0).min(self.y1))
    }
}

fn small((x, y): (f64, f64)) -> (f32, f32) {
    (x as f32, y as f32)
}

/// Where along the segment from `a` to `b` it is within `r`, as the fractions where it enters
/// and leaves (0 and 1 for an end inside); None when it misses the box. Liang and Barsky's
/// way: each side cuts off the part beyond it.
fn segment(a: (f64, f64), b: (f64, f64), r: &Bounds) -> Option<(f64, f64)> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, a.0 - r.x0), (dx, r.x1 - a.0), (-dy, a.1 - r.y0), (dy, r.y1 - a.1)] {
        if !p.is_finite() || !q.is_finite() {
            return None;
        }
        if p == 0.0 {
            // Parallel to this side: all of it beyond it, or none.
            if q < 0.0 {
                return None;
            }
        } else if p < 0.0 {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

/// The line through `pts` within `r`, in parts: each from where it comes into the box (or its
/// first point) to where it leaves (or its last). A line of one point is that point when it is
/// inside.
pub(super) fn line(pts: &[(f64, f64)], r: Bounds) -> Vec<Vec<(f32, f32)>> {
    let mut parts = Vec::new();
    if let [p] = pts {
        if r.contains(*p) {
            parts.push(vec![small(*p)]);
        }
        return parts;
    }
    let mut part: Vec<(f32, f32)> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        // An end inside stays as it is; a point where the segment crosses a side goes onto it.
        let at = |t: f64| {
            if t <= 0.0 {
                a
            } else if t >= 1.0 {
                b
            } else {
                r.snap((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)))
            }
        };
        let Some((t0, t1)) = segment(a, b, &r) else {
            if !part.is_empty() {
                parts.push(std::mem::take(&mut part));
            }
            continue;
        };
        if t0 > 0.0 || part.is_empty() {
            if !part.is_empty() {
                parts.push(std::mem::take(&mut part));
            }
            part.push(small(at(t0)));
        }
        part.push(small(at(t1)));
        if t1 < 1.0 {
            parts.push(std::mem::take(&mut part));
        }
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

/// The polygon through `pts` (closed back to the first) cut to `r`, one side after another
/// (Sutherland and Hodgman's way): where it went beyond a side, it runs along that side. Where
/// it went out and in again, the edges along the side cancel in the fill, which is beyond the
/// clip there anyway.
pub(super) fn polygon(pts: &[(f64, f64)], r: Bounds) -> Vec<(f32, f32)> {
    let mut poly: Vec<(f64, f64)> = pts.to_vec();
    // Each side: which coordinate it bounds, where, and whether inside is above that.
    for (axis, at, above) in [(0, r.x0, true), (0, r.x1, false), (1, r.y0, true), (1, r.y1, false)] {
        if poly.is_empty() {
            break;
        }
        let coord = |p: (f64, f64)| if axis == 0 { p.0 } else { p.1 };
        let inside = |p: (f64, f64)| if above { coord(p) >= at } else { coord(p) <= at };
        let cross = |s: (f64, f64), e: (f64, f64)| {
            let t = (at - coord(s)) / (coord(e) - coord(s));
            if axis == 0 { (at, s.1 + t * (e.1 - s.1)) } else { (s.0 + t * (e.0 - s.0), at) }
        };
        let mut out = Vec::with_capacity(poly.len() + 4);
        let mut s = poly[poly.len() - 1];
        for &e in &poly {
            match (inside(s), inside(e)) {
                (true, true) => out.push(e),
                (true, false) => out.push(cross(s, e)),
                (false, true) => {
                    out.push(cross(s, e));
                    out.push(e);
                }
                (false, false) => {}
            }
            s = e;
        }
        poly = out;
    }
    poly.into_iter().map(small).collect()
}
