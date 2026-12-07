//! Many small categories of a chart over text folded into one "Other", so that they do not
//! crowd the plot.

use super::kinds::Acc;
use super::{Chart, Combine, Kind, NO_ROW, Point, XKind};

/// Which categories [`fold_other`] keeps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fold {
    /// The this many largest by their total over the series (columns and bars).
    Top(usize),
    /// Those whose total is at least this share of the whole (a pie's slices: 0.015).
    Share(f64),
}

/// Folds the small categories of a chart over a text x (columns, bars, a pie) into one named
/// "Other", the last, so that many of them do not crowd the plot: the categories `fold` keeps
/// stay in their order, and each series gets one point of Other combining its points of the rest
/// as the chart combines (a sum, else the mean, least or greatest), its row [`NO_ROW`]. Nothing
/// is folded on another x, on running totals, or when it would fold fewer than two categories.
/// Sets [`Chart::other`] and returns it: how many categories Other holds.
pub fn fold_other(chart: &mut Chart, fold: Fold) -> usize {
    if chart.other > 0 || chart.x_kind != XKind::Text || chart.accumulate || !matches!(chart.kind, Kind::Column | Kind::Bar | Kind::Pie) {
        return chart.other;
    }
    let n = chart.categories.len();
    let mut totals = vec![0.0; n];
    for p in chart.series.iter().flat_map(|s| &s.points) {
        if let Some(y) = p.y
            && let Some(t) = totals.get_mut(p.x as usize)
        {
            *t += y;
        }
    }
    let keep: Vec<bool> = match fold {
        Fold::Top(top) => {
            let mut by: Vec<usize> = (0..n).collect();
            by.sort_by(|&a, &b| totals[b].total_cmp(&totals[a]));
            let mut keep = vec![false; n];
            for &c in by.iter().take(top) {
                keep[c] = true;
            }
            keep
        }
        Fold::Share(share) => {
            let whole: f64 = totals.iter().filter(|t| **t > 0.0).sum();
            if whole <= 0.0 || !whole.is_finite() {
                return 0;
            }
            totals.iter().map(|t| *t >= share * whole).collect()
        }
    };
    let folded = keep.iter().filter(|k| !**k).count();
    if folded < 2 {
        return 0;
    }
    let mut place = vec![None; n];
    let mut categories = Vec::with_capacity(n - folded + 1);
    for (c, name) in std::mem::take(&mut chart.categories).into_iter().enumerate() {
        if keep[c] {
            place[c] = Some(categories.len() as f64);
            categories.push(name);
        }
    }
    let other = categories.len() as f64;
    categories.push("Other".to_string());
    let how = match chart.combine {
        Some(c @ (Combine::Avg | Combine::Min | Combine::Max)) => c,
        _ => Combine::Sum,
    };
    for s in &mut chart.series {
        let mut acc = Acc::new();
        let mut any = false;
        s.points.retain_mut(|p| match place.get(p.x as usize).copied().flatten() {
            Some(x) => {
                p.x = x;
                true
            }
            None => {
                any = true;
                acc.add(p.y);
                false
            }
        });
        if any {
            s.points.push(Point { x: other, y: how.value(&acc), row: NO_ROW });
        }
    }
    chart.categories = categories;
    chart.other = folded;
    folded
}
