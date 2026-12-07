//! What the chart widget draws of core's chart: core's kinds, x scale and series as the
//! widget's, with the titles and notes.

use kvero_core::driver::Column;
use kvero_core::result::chart::{self as core_chart, Kind, Stacking, XKind};
use kvero_ui::widgets::chart::{ChartData, ChartKind, SeriesData, Stacking as Stack, XScale};

/// What the widget draws of core's chart `c` of a result with `columns`: the kind (a time chart
/// and a line chart are both lines, over a time x and over a number), the x scale, a series per
/// series with its points in core's order (so the widget's point indexes are core's, by which a
/// point's row is found), the titles, and core's notes then `more` on the line after the title.
/// An x axis without a title of its own is named after its column, a y axis after the one
/// column all series take their values from, unless the legend says that already; the legend
/// after the columns that name the series, or "Values" over several value columns.
pub fn data_of(c: &core_chart::Chart, columns: &[Column], more: &[String]) -> ChartData {
    let kind = match c.kind {
        Kind::Time | Kind::Line | Kind::Table => ChartKind::Line,
        Kind::Area => ChartKind::Area,
        Kind::Column => ChartKind::Column,
        Kind::Bar => ChartKind::Bar,
        Kind::Pie => ChartKind::Pie,
        Kind::Scatter => ChartKind::Scatter,
    };
    let stacking = match c.stacking {
        Stacking::Unstacked => Stack::Unstacked,
        Stacking::Stacked => Stack::Stacked,
        Stacking::Stacked100 => Stack::Stacked100,
    };
    // A pie's slices are named by the first column, whatever it holds.
    let x = match (c.kind, c.x_kind) {
        (Kind::Pie, _) | (_, XKind::Text) => XScale::Category(c.categories.clone()),
        (_, XKind::Time) => XScale::Time { base: c.time_base },
        (_, XKind::Number) => XScale::Number,
    };
    let series = c
        .series
        .iter()
        .map(|s| SeriesData {
            label: s.name.clone(),
            xs: s.points.iter().map(|p| p.x).collect(),
            ys: s.points.iter().map(|p| p.y.unwrap_or(f64::NAN)).collect(),
        })
        .collect();
    let y_title = c.y_title.clone().unwrap_or_else(|| {
        let y = c.series.first().map(|s| s.y_column);
        match y.and_then(|y| columns.get(y)) {
            Some(col) if c.series.iter().all(|s| Some(s.y_column) == y) && c.series.iter().any(|s| s.name != col.name) => col.name.clone(),
            _ => String::new(),
        }
    });
    // The legend is headed by the columns that name its series, or says that it lists the
    // value columns.
    let legend_title = if c.series_columns.is_empty() && c.y_columns.len() > 1 && c.kind != Kind::Pie {
        "Values".to_string()
    } else {
        c.series_columns.iter().filter_map(|i| columns.get(*i)).map(|col| col.name.as_str()).collect::<Vec<_>>().join(", ")
    };
    ChartData {
        kind,
        stacking,
        x,
        series,
        // The query's title, else what the chart shows in words ("n by ts, per host").
        title: c.title.clone().unwrap_or_else(|| core_chart::heading(c, columns)),
        x_title: c.x_title.clone().unwrap_or_else(|| c.x_name.clone()),
        y_title,
        legend_visible: !c.legend_hidden,
        legend_title,
        y_min: c.y_min,
        y_max: c.y_max,
        x_log: c.x_log,
        y_log: c.y_log,
        panels: c.panels,
        other: c.other > 0,
        colors: Vec::new(),
        note: c.notes.iter().chain(more).map(String::as_str).collect::<Vec<_>>().join(" "),
    }
}
