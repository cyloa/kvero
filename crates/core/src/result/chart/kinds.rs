//! The words of a chart: its kind, how its series stack, how points at one x combine, the order
//! of its categories, the scales of its axes, its legend and its panels, each a word a render
//! hint writes ([`Keyword`](crate::words::Keyword)); and what the user picked of them
//! ([`Choice`]).

use crate::words::keywords;

/// A kind of chart: those of KQL's `render` in Azure Monitor, `linechart` (a numeric x, which
/// Azure Data Explorer has and the natural chart of a SQL result), and `table`, which is no
/// chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Lines over a time x (`timechart`).
    Time,
    /// Filled areas over a numeric or time x (`areachart`).
    Area,
    /// Vertical bars over text, numbers or times (`columnchart`).
    Column,
    /// Horizontal bars, a column chart on its side (`barchart`).
    Bar,
    /// Slices: the first column names them, the second is their size (`piechart`).
    Pie,
    /// Points over a numeric or time x (`scatterchart`).
    Scatter,
    /// Lines over a numeric or time x (`linechart`).
    Line,
    /// The grid (`table`).
    Table,
}

// The names `render` gives the kinds.
keywords!(Kind {
    Kind::Time => ["timechart"],
    Kind::Line => ["linechart"],
    Kind::Area => ["areachart"],
    Kind::Column => ["columnchart"],
    Kind::Bar => ["barchart"],
    Kind::Scatter => ["scatterchart"],
    Kind::Pie => ["piechart"],
    Kind::Table => ["table"],
});

impl Kind {
    /// The kinds that are charts, in the order a menu lists them.
    pub const CHARTS: [Kind; 7] = [Kind::Time, Kind::Line, Kind::Area, Kind::Column, Kind::Bar, Kind::Scatter, Kind::Pie];

    /// What a sentence calls it, and the article it takes: ("time chart", "a"), ("area chart",
    /// "an").
    fn phrase(self) -> (&'static str, &'static str) {
        match self {
            Kind::Time => ("time chart", "a"),
            Kind::Area => ("area chart", "an"),
            Kind::Column => ("column chart", "a"),
            Kind::Bar => ("bar chart", "a"),
            Kind::Pie => ("pie chart", "a"),
            Kind::Scatter => ("scatter chart", "a"),
            Kind::Line => ("line chart", "a"),
            Kind::Table => ("table", "a"),
        }
    }

    /// What a sentence calls it: "time chart", "pie chart".
    pub fn words(self) -> &'static str {
        self.phrase().0
    }

    /// The words with their article: "a time chart", "an area chart".
    pub fn a_words(self) -> String {
        let (words, article) = self.phrase();
        format!("{article} {words}")
    }

    /// The words with their article, to start a sentence: "A time chart", "An area chart".
    pub fn a_words_capital(self) -> String {
        let w = self.a_words();
        format!("A{}", &w[1..])
    }

    /// Whether it stacks its series (`kind=stacked`, `stacked100`): area, column and bar charts.
    pub fn stacks(self) -> bool {
        matches!(self, Kind::Area | Kind::Column | Kind::Bar)
    }

    /// Whether its points are drawn in the order of x: lines and areas join them in that order.
    pub(super) fn sorted_by_x(self) -> bool {
        matches!(self, Kind::Time | Kind::Line | Kind::Area)
    }
}

/// How the series of an area, column or bar chart stand: `render`'s `kind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Stacking {
    /// Each series on its own (`default`, `unstacked`).
    #[default]
    Unstacked,
    /// The series atop one another.
    Stacked,
    /// Atop one another, and each x stretched to the same total, 100 %.
    Stacked100,
}

// The names `render`'s `kind` gives the stackings: `default` and `unstacked` are one.
keywords!(Stacking {
    Stacking::Unstacked => ["unstacked", "default"],
    Stacking::Stacked => ["stacked"],
    Stacking::Stacked100 => ["stacked100"],
});

/// How the points of one series at one x combine into one: a raw `SELECT *` repeats x, where a
/// `GROUP BY` would have given one row per x.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Combine {
    Sum,
    /// The mean of the values.
    Avg,
    /// How many rows have a value.
    Count,
    Min,
    Max,
}

// The names a chart hint gives the ways to combine (`combine=avg`), in the order a menu lists
// them; `average` is `avg`.
keywords!(Combine {
    Combine::Sum => ["sum"],
    Combine::Avg => ["avg", "average"],
    Combine::Count => ["count"],
    Combine::Min => ["min"],
    Combine::Max => ["max"],
});

impl Combine {
    /// The words a heading says it with: "sum", "average", "count", "minimum", "maximum".
    pub(super) fn words(self) -> &'static str {
        match self {
            Combine::Sum => "sum",
            Combine::Avg => "average",
            Combine::Count => "count",
            Combine::Min => "minimum",
            Combine::Max => "maximum",
        }
    }

    /// The combined value of what `acc` gathered: None without a value (a count is then 0), or
    /// when a sum is beyond what an `f64` holds.
    pub(super) fn value(self, acc: &Acc) -> Option<f64> {
        let y = match self {
            Combine::Count => return Some(acc.n as f64),
            _ if acc.n == 0 => return None,
            Combine::Sum => acc.sum,
            Combine::Avg => acc.sum / acc.n as f64,
            Combine::Min => acc.min,
            Combine::Max => acc.max,
        };
        y.is_finite().then_some(y)
    }
}

/// The values of a group of points, gathered for [`Combine::value`].
pub(super) struct Acc {
    n: usize,
    sum: f64,
    min: f64,
    max: f64,
}

impl Acc {
    pub(super) fn new() -> Acc {
        Acc { n: 0, sum: 0.0, min: f64::INFINITY, max: f64::NEG_INFINITY }
    }

    pub(super) fn add(&mut self, y: Option<f64>) {
        if let Some(y) = y {
            self.n += 1;
            self.sum += y;
            self.min = self.min.min(y);
            self.max = self.max.max(y);
        }
    }
}

/// The order of a text x's categories (the columns, bars or slices): as the rows give them, or
/// by their total over the series, which a `GROUP BY` without `ORDER BY` leaves to chance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Order {
    /// In the order they first appear in the result.
    #[default]
    Query,
    /// The largest total first.
    ValueDesc,
    /// The smallest total first.
    ValueAsc,
}

// The names a chart hint gives the orders (`order=desc`).
keywords!(Order {
    Order::Query => ["query"],
    Order::ValueDesc => ["desc", "descending", "valuedesc"],
    Order::ValueAsc => ["asc", "ascending", "valueasc"],
});

/// The scale of an axis: `render`'s `xAxis` and `yAxis`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Axis {
    #[default]
    Linear,
    Log,
}

keywords!(Axis {
    Axis::Linear => ["linear"],
    Axis::Log => ["log"],
});

/// Whether the legend shows: `render`'s `legend`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Legend {
    #[default]
    Visible,
    Hidden,
}

keywords!(Legend {
    Legend::Visible => ["visible"],
    Legend::Hidden => ["hidden"],
});

/// How the series share the values' axis: `render`'s `ySplit`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum YSplit {
    /// One plot, one y axis for every series.
    #[default]
    None,
    /// One plot, a y axis per series, which the chart does not draw.
    Axes,
    /// A plot per series.
    Panels,
}

keywords!(YSplit {
    YSplit::None => ["none"],
    YSplit::Axes => ["axes"],
    YSplit::Panels => ["panels"],
});

/// What the user picked over what the query asks for (F4, the chart's menu, the chart setup);
/// None takes the query's render hint, and without one what the rules infer
/// ([`default_kind`](super::default_kind), unstacked, the columns by the kind's rules, points as
/// the rows give them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// [`Kind::Table`], which is no chart, counts as None.
    pub kind: Option<Kind>,
    pub stacking: Option<Stacking>,
    /// The column x comes from, over the hint's `xColumn`.
    pub x_column: Option<String>,
    /// The columns of the values, over the hint's `yColumns`.
    pub y_columns: Option<Vec<String>>,
    /// The columns whose values name series, over the hint's `series`; an empty list for no
    /// series column at all, though a text column would be one.
    pub series: Option<Vec<String>>,
    /// Running totals, over the hint's `accumulate`.
    pub accumulate: Option<bool>,
    /// How points of one series at one x combine; None leaves them separate points, as the
    /// rows give them (a pie adds them up).
    pub combine: Option<Combine>,
    /// The order of a text x's categories; None takes the hint's, else the query's.
    pub order: Option<Order>,
}
