mod hint;
mod layout;
mod render;
mod series;

use std::sync::Arc;

use super::*;
use crate::driver::Engine;
use crate::result::{CHUNK_BYTES, ChunkBuilder, ResultState};

use ColumnKind as K;

/// Ticks in an hour, as a point's offset counts them.
const H: f64 = 3_600.0 * TICKS_PER_SECOND as f64;

/// A complete result of `columns` (name and kind) holding `rows`, in chunks of two rows, so that
/// cells are found across chunks.
fn result(columns: &[(&str, ColumnKind)], rows: &[Vec<Cell<'_>>]) -> ResultSet {
    let mut rs = ResultSet::new(columns.iter().map(|(n, k)| Column::new(*n, format!("{k:?}").to_lowercase(), *k)).collect());
    let mut b = ChunkBuilder::with_limits(columns.len(), 2, CHUNK_BYTES);
    for row in rows {
        for c in row {
            b.push(*c);
        }
        b.end_row();
        if b.is_full() {
            rs.push(b.take().unwrap());
        }
    }
    if let Some(c) = b.take() {
        rs.push(c);
    }
    rs.set_state(ResultState::Complete);
    rs
}

/// `rs` with the render object `json` attached, as the driver attaches it.
fn rendered(mut rs: ResultSet, json: &str) -> ResultSet {
    rs.set_render(Render::from_json(&serde_json::from_str(json).unwrap()).map(Arc::new));
    rs
}

fn draw(rs: &ResultSet) -> Chart {
    build(rs, None, Choice::default()).unwrap()
}

fn draw_as(rs: &ResultSet, kind: Kind) -> Result<Chart, String> {
    build(rs, None, Choice { kind: Some(kind), stacking: None, ..Choice::default() })
}

/// A series' name and its points (x, y).
type Line<'a> = (&'a str, Vec<(f64, Option<f64>)>);

fn lines(chart: &Chart) -> Vec<Line<'_>> {
    chart.series.iter().map(|s| (s.name.as_str(), s.points.iter().map(|p| (p.x, p.y)).collect())).collect()
}

fn t(s: &str) -> Cell<'_> {
    Cell::Text(s)
}

/// The render object of `render-la` (A1), as the workspace API sent it for
/// `… | render timechart with (series=s, title="T", ysplit=panels, kind=stacked)`.
const RENDER_LA: &str = r#"{"visualization":"timechart","title":"T","accumulate":false,"isQuerySorted":false,"kind":"stacked","legend":null,"series":["s"],"yMin":"NaN","yMax":"NaN","xAxis":null,"xColumn":null,"xTitle":null,"yAxis":null,"yColumns":null,"ySplit":"panels","yTitle":null,"anomalyColumns":null}"#;

/// The render object of an answer to a query without `render` (`q-data`, A1).
const NO_RENDER: &str = r#"{"visualization":null,"title":null,"accumulate":false,"isQuerySorted":false,"kind":null,"legend":null,"series":null,"yMin":"NaN","yMax":"NaN","xAxis":null,"xColumn":null,"xTitle":null,"yAxis":null,"yColumns":null,"ySplit":null,"yTitle":null,"anomalyColumns":null}"#;

/// `SELECT region, q1, q2, q3, q4 FROM sales`: a row per region, a column per quarter.
fn sales() -> ResultSet {
    let rows = [("North", [10, 20, 30, 40]), ("South", [5, 5, 5, 5]), ("East", [50, 0, 0, 0])];
    let rows: Vec<Vec<Cell>> = rows.iter().map(|(r, q)| [t(r)].into_iter().chain(q.iter().map(|&v| Cell::Int(v))).collect()).collect();
    result(&[("region", K::Text), ("q1", K::Integer), ("q2", K::Integer), ("q3", K::Integer), ("q4", K::Integer)], &rows)
}

/// A raw `SELECT ts, host, n FROM hits`: a host comes more than once at one time, and one of
/// its values is NULL.
fn hits() -> ResultSet {
    let rows = [
        ("2026-12-03 08:00:00", "web-1", Cell::Int(3)),
        ("2026-12-03 08:00:00", "web-1", Cell::Int(5)),
        ("2026-12-03 08:00:00", "web-2", Cell::Int(2)),
        ("2026-12-03 09:00:00", "web-1", Cell::Int(4)),
        ("2026-12-03 09:00:00", "web-2", Cell::Null),
        ("2026-12-03 09:00:00", "web-2", Cell::Int(6)),
    ];
    let rows: Vec<Vec<Cell>> = rows.iter().map(|(ts, h, n)| vec![t(ts), t(h), *n]).collect();
    result(&[("ts", K::Timestamp), ("host", K::Text), ("n", K::Integer)], &rows)
}

fn names(c: &Chart) -> Vec<&str> {
    c.series.iter().map(|s| s.name.as_str()).collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
