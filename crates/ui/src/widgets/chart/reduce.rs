//! Fewer points that draw the same picture. A line through many points per pixel column covers,
//! in each column, the pixels from its lowest point to its highest, and comes in from the left
//! at its first and leaves to the right at its last: so of each column's points the first, the
//! lowest, the highest and the last draw the same line as all of them. 500,000 points come down
//! to at most four per column of the plot, a few thousand, which a frame has time for.
//!
//! A scatter chart's points are dots, not a line: of the points that fall on one pixel the
//! first is kept, which draws the same dots.
//!
//! Both give indexes into the series, so values, hover and the selected point stay those of
//! the full series.

/// The points of a series sorted by x (`xs`) to draw a line through: of the points in each
/// pixel column (`column(x)`), the first, the lowest and the highest in the order they come,
/// and the last, as indexes into `xs` and `ys`, into `out`. A value that is not finite is a gap
/// in the line: the first of a run of them is kept, where the line breaks.
pub fn line(xs: &[f64], ys: &[f64], column: impl Fn(f64) -> i64, out: &mut Vec<u32>) {
    out.clear();
    let mut group: Option<Group> = None;
    let mut gap = false;
    for (i, (&x, &y)) in xs.iter().zip(ys).enumerate() {
        let i = i as u32;
        if !y.is_finite() {
            if let Some(g) = group.take() {
                g.flush(out);
            }
            if !gap {
                out.push(i);
                gap = true;
            }
            continue;
        }
        gap = false;
        let col = column(x);
        match &mut group {
            Some(g) if g.col == col => g.add(i, y),
            _ => {
                if let Some(g) = group.take() {
                    g.flush(out);
                }
                group = Some(Group { col, first: i, last: i, min: (i, y), max: (i, y) });
            }
        }
    }
    if let Some(g) = group {
        g.flush(out);
    }
}

/// The points of one pixel column so far.
struct Group {
    col: i64,
    first: u32,
    last: u32,
    min: (u32, f64),
    max: (u32, f64),
}

impl Group {
    fn add(&mut self, i: u32, y: f64) {
        self.last = i;
        if y < self.min.1 {
            self.min = (i, y);
        }
        if y > self.max.1 {
            self.max = (i, y);
        }
    }

    /// The column's points in the order they came, each once.
    fn flush(&self, out: &mut Vec<u32>) {
        let (a, b) = if self.min.0 <= self.max.0 { (self.min.0, self.max.0) } else { (self.max.0, self.min.0) };
        for i in [self.first, a, b, self.last] {
            if out.last() != Some(&i) {
                out.push(i);
            }
        }
    }
}

/// The points of a scatter series to draw as dots: of those that fall on the same pixel
/// (`pixel(x, y)`, None off the plot), the first, as indexes, into `out`. `seen` is one flag
/// per pixel of the plot, `w`x`h`, all clear; it is left clear.
pub fn dots(xs: &[f64], ys: &[f64], pixel: impl Fn(f64, f64) -> Option<(i32, i32)>, w: i32, seen: &mut [bool], out: &mut Vec<u32>) {
    out.clear();
    for (i, (&x, &y)) in xs.iter().zip(ys).enumerate() {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        let Some((px, py)) = pixel(x, y) else { continue };
        let k = (py * w + px) as usize;
        if let Some(s) = seen.get_mut(k)
            && !*s
        {
            *s = true;
            out.push(i as u32);
        }
    }
    for &i in out.iter() {
        if let Some((px, py)) = pixel(xs[i as usize], ys[i as usize]) {
            seen[(py * w + px) as usize] = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::chart::tests::walk;

    /// Of each pixel column the reduction keeps the first, the lowest, the highest and the last
    /// point, at most four, and every gap.
    #[test]
    fn reduction_keeps_each_columns_ends_and_extremes() {
        let n = 100_000;
        let mut s = walk("w", n, 0.0, 1.0, 100.0, 7);
        for k in [500, 501, 502, 40_000, 99_999] {
            s.ys[k] = f64::NAN;
        }
        let column = |x: f64| (x / n as f64 * 300.0).floor() as i64;
        let mut kept = Vec::new();
        line(&s.xs, &s.ys, column, &mut kept);
        assert!(kept.len() <= 4 * 300 + 2 * 5, "{} kept", kept.len());
        assert!(kept.windows(2).all(|w| w[0] < w[1]), "in order, each once");
        // Per column and between gaps: the same ends and extremes as all the points.
        let pieces = |idx: &mut dyn Iterator<Item = usize>| {
            let mut out: std::collections::BTreeMap<(i64, usize), (usize, usize, f64, f64)> = Default::default();
            let (mut run, mut gap) = (0, false);
            for i in idx {
                if !s.ys[i].is_finite() {
                    run += usize::from(!gap);
                    gap = true;
                    continue;
                }
                gap = false;
                let e = out.entry((column(s.xs[i]), run)).or_insert((i, i, f64::INFINITY, f64::NEG_INFINITY));
                *e = (e.0.min(i), e.1.max(i), e.2.min(s.ys[i]), e.3.max(s.ys[i]));
            }
            out
        };
        let full = pieces(&mut (0..n));
        let reduced = pieces(&mut kept.iter().map(|&i| i as usize));
        assert_eq!(full, reduced);
        for k in [500, 40_000, 99_999] {
            assert!(kept.contains(&k), "the gap at {k}");
        }
        assert!(!kept.contains(&501), "a run of gaps once");
        // Few points per column: every one is kept.
        let few = walk("f", 50, 0.0, 1.0, 1.0, 3);
        line(&few.xs, &few.ys, |x| (x * 10.0) as i64, &mut kept);
        assert_eq!(kept, (0..50).collect::<Vec<u32>>());
        // Dots on one pixel are drawn once.
        let mut seen = vec![false; 100];
        dots(&[0.1, 0.2, 5.0, 0.3], &[0.1, 0.4, 5.0, f64::NAN], |x, y| Some((x as i32, y as i32)), 10, &mut seen, &mut kept);
        assert_eq!(kept, [0, 2]);
        assert!(seen.iter().all(|&s| !s), "left clear");
    }
}
