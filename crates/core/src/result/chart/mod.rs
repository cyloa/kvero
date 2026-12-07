//! What a chart of a result draws (PLAN-APPINSIGHTS section 7): which column gives x, which give
//! y, how the rows group into series, and what KQL's `render` asks for, turned into series of
//! points for the chart widget, which knows labels, numbers and times only.
//!
//! The rules look at what the columns hold ([`ColumnKind`] and the cells), never at the engine,
//! so a PostgreSQL `GROUP BY date_trunc('hour', …)` draws as a KQL `summarize … by bin(…, 1h)`.
//! They are Azure Monitor's, kind by kind ([`Kind`]), so a query written for the portal draws
//! the same here; the `render` properties that name columns (`xColumn`, `yColumns`, `series`)
//! override them, with Azure Data Explorer's meaning ([`Render`]); a SQL statement asks the same
//! in a comment ([`Render::from_sql`]). What the user picks ([`Choice`]: the kind, the columns,
//! combining repeated x, the order of categories) overrides the query, property by property.
//! Nothing beyond that is guessed: a result that gives no x or no y gets an explanation of which
//! column is missing, and [`fits`] says it for every kind at once.
//!
//! [`build`] groups the rows into series once, when the chart opens or the grid's filter
//! changes, never per arriving chunk.
//!
//! - `kinds`: the words of a chart (its kind, stacking, combining, order, scales) and the
//!   user's [`Choice`].
//! - `classify`: what each column holds, and the kind a result draws as by default.
//! - `layout`: which columns are x, the values and the series, by one set of rules for the
//!   chart, its menu ([`fits`]) and its setup ([`roles`]).
//! - `series`: the rows into series of points.
//! - `fold`: small categories into one "Other" ([`fold_other`]).
//! - `render`: the render hint of a KQL answer or a SQL comment ([`Render`]).
//! - `hint`: which comment lines a SQL statement's hint stands on, and where writing one puts it,
//!   from its text cut once for all of a run's results ([`Hints`]).

mod classify;
mod fold;
mod hint;
mod kinds;
mod layout;
mod render;
mod series;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;

pub use self::classify::default_kind;
use self::classify::{Class, Elements, classes, default_for};
pub use self::fold::{Fold, fold_other};
pub use self::hint::Hints;
pub use self::kinds::{Axis, Choice, Combine, Kind, Legend, Order, Stacking, YSplit};
use self::layout::{Layout, layout};
pub use self::layout::{Named, Roles, fits, roles};
pub use self::render::{Prop, Render};
use super::ResultSet;
use crate::collate;
use crate::driver::{Column, ColumnKind};
use crate::value::Cell;

/// [`Point::row`] of a point that stands for no one row: Other's ([`fold_other`]).
pub const NO_ROW: u32 = u32::MAX;

/// What the x axis of a chart is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XKind {
    /// Times: [`Point::x`] is ticks after [`Chart::time_base`].
    Time,
    /// Numbers: [`Point::x`] is the value.
    Number,
    /// Categories: [`Point::x`] is an index into [`Chart::categories`].
    Text,
}

/// One point of a series.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Where on the x axis, as [`XKind`] says.
    pub x: f64,
    /// The value, None for a NULL or what is no finite number: a gap.
    pub y: Option<f64>,
    /// The result row it comes from, which the grid selects and the cell viewer opens: of
    /// combined points the first of them, of Other's [`NO_ROW`].
    pub row: u32,
}

/// One line, area, set of bars or of slices.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    /// The legend's text: the values of the series columns, the y column's name, or both.
    pub name: String,
    /// The result column its values come from.
    pub y_column: usize,
    /// The values of the series columns that name it, one per column of
    /// [`Chart::series_columns`], as the grid shows them: what a filter for this series looks
    /// for. Empty without series columns.
    pub values: Vec<String>,
    /// In the order they are drawn: by x for line, time and area charts unless the query
    /// sorted them, else in the result's order.
    pub points: Vec<Point>,
}

/// What a chart draws, ready for a widget that knows labels, numbers and an `i64` time base.
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    /// Never [`Kind::Table`].
    pub kind: Kind,
    /// Unstacked for the kinds that do not stack ([`Kind::stacks`]).
    pub stacking: Stacking,
    pub x_kind: XKind,
    /// The result column x comes from, and its name, the x axis's title when the query gives
    /// none.
    pub x_column: usize,
    pub x_name: String,
    /// For a time x, the ticks of the earliest point, which every [`Point::x`] counts from:
    /// ticks since the year 1 are beyond what an `f64` holds to the tick, offsets within a
    /// result are not. Zero for another x.
    pub time_base: i64,
    /// For a text x, the categories in the order they first appear; empty for another x.
    pub categories: Vec<String>,
    pub series: Vec<Series>,
    pub title: Option<String>,
    pub x_title: Option<String>,
    pub y_title: Option<String>,
    pub legend_hidden: bool,
    /// A fixed end of the y axis, where the query sets one.
    pub y_min: Option<f64>,
    pub y_max: Option<f64>,
    /// Log scales the query asks for (`xAxis=log`, `yAxis=log`) and the chart draws: x's when
    /// x holds numbers on a line, area or scatter chart, the values' on every kind but a pie.
    pub x_log: bool,
    pub y_log: bool,
    /// What the chart does not draw as asked, one short sentence each, for the line above it:
    /// a property it ignores, a log scale it cannot draw, rows without an x.
    pub notes: Vec<String>,
    /// The result columns the values come from, in the order the series take them.
    pub y_columns: Vec<usize>,
    /// The result columns whose values name the series; empty for none.
    pub series_columns: Vec<usize>,
    /// The columns the choice or the hint named ([`Render::of`] writes them again).
    pub named: Named,
    /// Whether an x comes more than once within a series in the rows drawn: a raw `SELECT *`,
    /// where combining ([`Combine`]) applies. Before combining; never for `make-series` arrays.
    pub x_repeats: bool,
    /// How the points of one series at one x were combined, when they were asked to be; a pie
    /// always adds them up.
    pub combine: Option<Combine>,
    /// Running totals are drawn.
    pub accumulate: bool,
    /// The order asked for a text x's categories; only a text x is put in it.
    pub order: Order,
    /// The query asks for one panel per series (`ySplit=panels`).
    pub panels: bool,
    /// How many categories were folded into one "Other", the last ([`fold_other`]); 0 for none.
    pub other: usize,
}

impl Chart {
    /// The ticks of a time x ([`Point::x`] of a chart whose [`XKind`] is a time).
    pub fn ticks(&self, x: f64) -> i64 {
        self.time_base.saturating_add(x.round() as i64)
    }
}

/// Ticks, the unit of a time x: 100 ns, as KQL's and .NET's `datetime` count them.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// The ticks of 1970-01-01T00:00:00Z: ticks count from 0001-01-01T00:00:00Z.
pub const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

/// The time a cell of a `kind` column holds, in ticks since 0001-01-01T00:00:00Z: a date or
/// timestamp sent as text (KQL's `2018-02-01T17:33:09.788Z` among them), a value with an offset by
/// its instant (`TimestampTz`), one without by its wall-clock time as UTC (`Date`, `Timestamp`).
/// None for other cells and kinds, for the infinities, and for a time beyond what ticks count in
/// an `i64` (about 29,000 years).
pub fn time_ticks(kind: ColumnKind, cell: Cell<'_>) -> Option<i64> {
    match (kind, cell) {
        (ColumnKind::Date | ColumnKind::Timestamp, Cell::Text(t)) => text_ticks(t, false),
        (ColumnKind::TimestampTz, Cell::Text(t)) => text_ticks(t, true),
        _ => None,
    }
}

/// The ticks of a date or timestamp text, by its instant or by its wall-clock time
/// ([`collate::point_nanos`]); the dates and times the grid sorts are the ones a chart places.
fn text_ticks(t: &str, instant: bool) -> Option<i64> {
    let nanos = collate::point_nanos(t, instant)?;
    i64::try_from(nanos.div_euclid(100)).ok()?.checked_add(UNIX_EPOCH_TICKS)
}

/// What a chart of `result` draws: of the rows `rows` (those the grid's filter lets through, in
/// any order; None for every row), as `choice` and the result's render hint
/// ([`ResultSet::render`]) ask, the choice over the hint property by property. Err is a sentence
/// saying why the result gives no chart: which column is missing for x or y, or which column a
/// property names that the result does not have.
pub fn build(result: &ResultSet, rows: Option<&[u32]>, choice: Choice) -> Result<Chart, String> {
    let columns = result.columns();
    let classes = classes(result);
    let hint = result.render().map(|r| &**r);
    let resolved = resolve(choice, hint, columns, &classes)?;
    let drawn = series::draw(result, &series::rows_in_order(result, rows), &resolved, &classes);
    let Resolved { kind, stacking, named, layout, x_kind, combine, order, accumulate, legend_hidden, x_log, y_log, panels, mut notes, .. } = resolved;
    match drawn.skipped {
        0 => {}
        1 => notes.push("1 row has no x value and is not drawn.".to_string()),
        n => notes.push(format!("{n} rows have no x value and are not drawn.")),
    }
    Ok(Chart {
        kind,
        stacking,
        x_kind,
        x_column: layout.x,
        x_name: columns[layout.x].name.clone(),
        time_base: if x_kind == XKind::Time { drawn.time_base } else { 0 },
        categories: drawn.categories,
        series: drawn.series,
        title: hint.and_then(|r| r.title.clone()),
        x_title: hint.and_then(|r| r.x_title.clone()),
        y_title: hint.and_then(|r| r.y_title.clone()),
        legend_hidden,
        y_min: hint.and_then(|r| r.y_min),
        y_max: hint.and_then(|r| r.y_max),
        x_log,
        y_log,
        notes,
        y_columns: layout.ys,
        series_columns: layout.series,
        named,
        x_repeats: drawn.x_repeats,
        combine,
        accumulate,
        order,
        panels,
        other: 0,
    })
}

/// What a chart draws, decided from the result's columns, the choice and the hint before a row
/// is read ([`resolve`]); the rows then give its points ([`series::draw`]).
struct Resolved {
    kind: Kind,
    stacking: Stacking,
    named: Named,
    layout: Layout,
    x_kind: XKind,
    combine: Option<Combine>,
    order: Order,
    /// The points are sorted by x: lines and areas, unless the query sorted the rows.
    sort: bool,
    accumulate: bool,
    legend_hidden: bool,
    x_log: bool,
    y_log: bool,
    panels: bool,
    /// What is not drawn as asked, in the order the line above the chart says it.
    notes: Vec<String>,
}

/// The decisions of [`build`] that need no row: the kind (the choice's, the hint's, else the
/// default for the columns), its stacking, the columns it draws from, how points combine, the
/// order of categories, running totals, the scales and panels; and a note for each property
/// of the hint that is not drawn as asked. Err when the columns give no chart of the kind.
fn resolve(choice: Choice, hint: Option<&Render>, columns: &[Column], classes: &[Class]) -> Result<Resolved, String> {
    let mut notes = Vec::new();
    let kind = match (choice.kind.filter(|k| *k != Kind::Table), hint.and_then(Render::kind).filter(|k| *k != Kind::Table)) {
        (Some(k), _) => k,
        (None, Some(k)) => {
            if hint.is_some_and(Render::is_anomaly_chart) {
                notes.push("anomalychart is drawn as a time chart, without its anomalies.".to_string());
            }
            k
        }
        (None, None) => {
            let k = default_for(classes);
            if let Some(r) = hint.filter(|r| r.kind().is_none()) {
                notes.push(format!("{} is not drawn here: shown as {}.", r.visualization.trim(), k.a_words()));
            }
            k
        }
    };
    let stacking = if kind.stacks() { choice.stacking.or_else(|| hint.and_then(Render::stacking)).unwrap_or_default() } else { Stacking::Unstacked };
    if choice.stacking.is_none()
        && let Some(asked) = word("kind", hint.and_then(|r| r.kind.as_ref()), &mut notes)
        && asked != Stacking::Unstacked
        && !kind.stacks()
    {
        notes.push(format!("kind={} stacks area, column and bar charts only: this {} is not stacked.", asked.key(), kind.words()));
    }

    let named = Named::of(&choice, hint);
    let layout = layout(kind, columns, classes, &named)?;
    if kind == Kind::Pie {
        let more: Vec<String> = if named.ys.len() > 1 {
            named.ys[1..].iter().map(|n| n.trim().to_string()).collect()
        } else if named.ys.is_empty() {
            (0..columns.len()).filter(|&i| i != layout.x && i != layout.ys[0] && classes[i] == Class::Number).map(|i| columns[i].name.clone()).collect()
        } else {
            Vec::new()
        };
        if !more.is_empty() {
            let verb = if more.len() == 1 { "is" } else { "are" };
            notes.push(format!("A pie chart shows one number column ({}); {} {verb} left out.", columns[layout.ys[0]].name, and_list(&more)));
        }
    }
    let x_kind = if kind == Kind::Pie {
        XKind::Text
    } else {
        match classes[layout.x] {
            Class::Time | Class::Array(Elements::Times) => XKind::Time,
            Class::Number | Class::Array(Elements::Numbers) => XKind::Number,
            _ => XKind::Text,
        }
    };

    let combine = choice.combine.or_else(|| word("combine", hint.and_then(|r| r.combine.as_ref()), &mut notes));
    // A pie adds up the sizes of the rows that name one slice, unless asked otherwise.
    let combine = if kind == Kind::Pie { Some(combine.unwrap_or(Combine::Sum)) } else { combine };
    let order = choice.order.or_else(|| word("order", hint.and_then(|r| r.order.as_ref()), &mut notes)).unwrap_or_default();
    let sort = kind.sorted_by_x() && !hint.is_some_and(|r| r.is_query_sorted);
    let accumulate = kind != Kind::Pie && choice.accumulate.unwrap_or_else(|| hint.is_some_and(|r| r.accumulate));

    let log = |axis: fn(&Render) -> &Prop<Axis>| hint.is_some_and(|r| *axis(r) == Some(Ok(Axis::Log)));
    let (mut x_log, mut y_log) = (log(|r| &r.x_axis), log(|r| &r.y_axis));
    if x_log && kind == Kind::Pie {
        notes.push("xAxis=log has no axis to draw on in a pie chart.".to_string());
        x_log = false;
    } else if x_log && x_kind != XKind::Number {
        notes.push("xAxis=log needs numbers along x: the x axis is linear.".to_string());
        x_log = false;
    } else if x_log && !matches!(kind, Kind::Time | Kind::Line | Kind::Area | Kind::Scatter) {
        notes.push(format!("xAxis=log is drawn on line, area and scatter charts: this {} has a linear x axis.", kind.words()));
        x_log = false;
    }
    if y_log && kind == Kind::Pie {
        notes.push("yAxis=log has no axis to draw on in a pie chart.".to_string());
        y_log = false;
    }
    let mut panels = false;
    if let Some(r) = hint {
        match &r.y_split {
            None | Some(Ok(YSplit::None)) => {}
            Some(Ok(YSplit::Panels)) => panels = true,
            Some(split) => notes.push(format!("ySplit={} is not drawn: the series share one y axis.", render::written(split))),
        }
        if !r.anomaly_columns.is_empty() {
            notes.push(format!("anomalyColumns ({}) is not drawn.", r.anomaly_columns.join(", ")));
        }
    }
    let legend_hidden = hint.is_some_and(|r| r.legend == Some(Ok(Legend::Hidden)));
    Ok(Resolved { kind, stacking, named, layout, x_kind, combine, order, sort, accumulate, legend_hidden, x_log, y_log, panels, notes })
}

/// The value of a property of the hint that takes one of a few words (`kind`, `combine`,
/// `order`), as `asked`; a word it does not know is not drawn, which a note says.
fn word<T: Copy>(property: &str, asked: Option<&Result<T, String>>, notes: &mut Vec<String>) -> Option<T> {
    match asked? {
        Ok(v) => Some(*v),
        Err(written) => {
            notes.push(format!("{property}={written} is not drawn."));
            None
        }
    }
}

/// `items` joined as a sentence lists them: "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The heading of a chart whose query gives it no title, from its columns (`columns`, the
/// result's): "n by ts, per host"; "sum of n by ts" when points at one x were combined;
/// "q1, q2, q3, q4 by region"; "running total of n by ts".
pub fn heading(chart: &Chart, columns: &[Column]) -> String {
    let name = |i: &usize| columns.get(*i).map_or("", |c| c.name.as_str());
    let ys = chart.y_columns.iter().map(name).collect::<Vec<_>>().join(", ");
    let mut out = String::new();
    if chart.accumulate {
        out.push_str("running total of ");
    }
    if let Some(c) = chart.combine.filter(|_| chart.x_repeats) {
        let _ = write!(out, "{} of ", c.words());
    }
    out.push_str(&ys);
    if !ys.is_empty() {
        out.push_str(" by ");
    }
    out.push_str(&chart.x_name);
    if !chart.series_columns.is_empty() {
        let _ = write!(out, ", per {}", chart.series_columns.iter().map(name).collect::<Vec<_>>().join(", "));
    }
    out
}
