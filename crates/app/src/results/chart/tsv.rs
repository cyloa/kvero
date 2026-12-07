//! The chart's data as TSV for a spreadsheet ("Copy the data"): x, then a column per series,
//! built from core's chart alone, up to a bound on the cells.

use std::iter::once;

use kvero_core::export::{ExportSink, RowFormat};
use kvero_core::result::chart::{self as core_chart, Kind, XKind};
use kvero_core::value::Cell;
use kvero_ui::widgets::chart::axis;

/// The most cells [`chart_tsv`] writes: a line of x and a cell per series for each x. A chart
/// with a series per row (a text column that differs in every row) has as many lines as
/// columns, and all of it would be built on the UI thread: 50,000 rows would come to 2.5
/// billion cells.
pub const TSV_CELLS: u64 = 10_000_000;

/// The chart's data has more cells than [`TSV_CELLS`]: how many lines of how many columns.
#[derive(Debug, PartialEq, Eq)]
pub struct TooLarge {
    pub lines: u64,
    pub columns: u64,
}

/// Core's chart `c` as TSV for a spreadsheet, as the grid copies (a value with a tab, a line
/// break or a quote quoted): x, then a column per series; a line per x in the order of x, or
/// more where a series has several points at one x; a gap is an empty cell. With `header`, the
/// x column's and the series' names first. The lines of values beside it. Past [`TSV_CELLS`]
/// nothing is written: how large it would be instead.
pub fn chart_tsv(c: &core_chart::Chart, header: bool) -> Result<(String, usize), TooLarge> {
    // Every point by x, then by series; a stable sort keeps a series' points at one x in order.
    let mut points: Vec<(f64, usize, Option<f64>)> = c.series.iter().enumerate().flat_map(|(s, se)| se.points.iter().map(move |p| (p.x, s, p.y))).collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    // The points at each x, and the lines they take: as many as one series has points there.
    let mut groups: Vec<(std::ops::Range<usize>, usize)> = Vec::new();
    let mut i = 0;
    while i < points.len() {
        let x = points[i].0;
        let end = i + points[i..].iter().position(|p| p.0.total_cmp(&x).is_ne()).unwrap_or(points.len() - i);
        let mut depth = 0;
        let mut j = i;
        while j < end {
            let run = points[j..end].iter().position(|p| p.1 != points[j].1).unwrap_or(end - j);
            depth = depth.max(run);
            j += run;
        }
        groups.push((i..end, depth));
        i = end;
    }
    let lines: usize = groups.iter().map(|g| g.1).sum();
    let columns = c.series.len() as u64 + 1;
    if (lines as u64 + u64::from(header)).saturating_mul(columns) > TSV_CELLS {
        return Err(TooLarge { lines: lines as u64, columns });
    }

    let mut sink = ExportSink::new(Vec::new(), RowFormat::SpreadsheetTsv { header: false });
    if header {
        sink.row(once(Cell::Text(&c.x_name)).chain(c.series.iter().map(|s| Cell::Text(&s.name))));
    }
    let category = c.kind == Kind::Pie || c.x_kind == XKind::Text;
    let mut at_x: Vec<Vec<Option<f64>>> = vec![Vec::new(); c.series.len()];
    let mut label = String::new();
    for (range, depth) in groups {
        let x = points[range.start].0;
        at_x.iter_mut().for_each(Vec::clear);
        for &(_, s, y) in &points[range] {
            at_x[s].push(y);
        }
        label.clear();
        if category {
            label.push_str(c.categories.get(x as usize).map_or("", String::as_str));
        } else if c.x_kind == XKind::Time {
            label.push_str(&axis::full_time(c.ticks(x)));
        }
        for k in 0..depth {
            let x_cell = if category || c.x_kind == XKind::Time { Cell::Text(&label) } else { Cell::Float(x) };
            let values = at_x.iter().map(|ys| match ys.get(k) {
                Some(Some(y)) => Cell::Float(*y),
                _ => Cell::Null,
            });
            sink.row(once(x_cell).chain(values));
        }
    }
    // Writing into memory does not fail.
    let bytes = sink.finish().map(|(b, _)| b).unwrap_or_default();
    Ok((String::from_utf8(bytes).unwrap_or_default(), lines))
}
