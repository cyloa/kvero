//! What a chart is given and gives back: its kind, its x, its series, the points as the caller
//! numbers them, the legend's figures, a reference line, what it tells its caller; and the
//! shapes made of the data once it comes: the series sorted by x, the slots bars and stacks
//! stand on, the stacks.

use super::axis;

/// What is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChartKind {
    /// A line per series: KQL's `timechart` (x is a time) and `linechart` (x is a number).
    #[default]
    Line,
    /// A filled area under each series' line, or stacked.
    Area,
    /// Vertical bars at each x, side by side per series or stacked.
    Column,
    /// Horizontal bars: x goes down the left side, the values to the right.
    Bar,
    /// A ring of wedges: the first series' values are their sizes, its x (the categories)
    /// their names.
    Pie,
    /// A dot per point.
    Scatter,
}

impl ChartKind {
    /// Whether it has axes: every kind but a pie, which is a ring with no x and no values
    /// along an axis. Without them there is no zoom, log scale, reference line or series
    /// singled out, and the legend's items are the slices (the first series' points), not the
    /// series.
    pub fn has_axes(self) -> bool {
        self != ChartKind::Pie
    }

    /// Whether the series are bars, standing on slots (the distinct x values): columns, and
    /// bars across.
    pub fn bars(self) -> bool {
        matches!(self, ChartKind::Column | ChartKind::Bar)
    }

    /// Whether the series are lines: lines, and areas, which are lines with their fill.
    pub fn lines(self) -> bool {
        matches!(self, ChartKind::Line | ChartKind::Area)
    }

    /// Whether a point stands where its x is along a scale, not in a slot: lines, areas and
    /// dots. These are the kinds with a log x and with panels.
    pub fn has_x_scale(self) -> bool {
        matches!(self, ChartKind::Line | ChartKind::Area | ChartKind::Scatter)
    }

    /// Whether the series stand on a base (zero) and so may stack: areas and bars.
    pub fn stacks(self) -> bool {
        matches!(self, ChartKind::Area | ChartKind::Column | ChartKind::Bar)
    }
}

/// How the series of an area, column or bar chart stand to each other, as KQL's render
/// `kind` says. Other charts ignore it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stacking {
    /// Each stands on its own: what KQL's render page gives for `default` too.
    #[default]
    Unstacked,
    /// Each series on top of the ones before it (negative values below zero, for bars).
    Stacked,
    /// Stacked, and every x stretched to 100%.
    Stacked100,
}

/// What x is.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum XScale {
    /// A time: x is in ticks of 100 ns from `base`, which is in ticks since
    /// 0001-01-01T00:00:00Z (.NET's and KQL's). Ticks since the year 1 do not fit an `f64` to
    /// the tick, so the base is whole and only the offsets are `f64`. Labelled in UTC, or in
    /// local time ([`Chart::set_local_time`]).
    Time { base: i64 },
    /// A number.
    #[default]
    Number,
    /// Text: x is the index of the category's name here (0.0, 1.0, …).
    Category(Vec<String>),
}

/// One series: its name and its points. A `NaN` y is a gap: a line breaks there, a bar is left
/// out. A point whose x is `NaN` is not drawn. The points need not be sorted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeriesData {
    pub label: String,
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
}

/// Everything a chart draws.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartData {
    pub kind: ChartKind,
    pub stacking: Stacking,
    pub x: XScale,
    pub series: Vec<SeriesData>,
    /// Over the chart, in bold; empty for none.
    pub title: String,
    /// Under the x axis and over the y axis; empty for none.
    pub x_title: String,
    pub y_title: String,
    /// Whether the legend shows (KQL's `legend=hidden` turns it off).
    pub legend_visible: bool,
    /// The legend's header: what names the series (the split column, "host"). Empty for none.
    pub legend_title: String,
    /// The y axis's ends, when fixed (KQL's `ymin`, `ymax`); otherwise they follow the data.
    pub y_min: Option<f64>,
    pub y_max: Option<f64>,
    /// Log scales (KQL's `xAxis=log`, `yAxis=log`): x's, drawn when x holds numbers on a line,
    /// area or scatter chart, and the values', drawn on every kind but a pie. Points at zero
    /// or below are left out of a log axis.
    pub x_log: bool,
    pub y_log: bool,
    /// One panel per series (KQL's `ySplit=panels`), on a line, area or scatter chart with
    /// more than one series shown; [`Chart::set_panels`] changes it.
    pub panels: bool,
    /// The last category (of columns and bars) or slice (of a pie) is "Other": the small ones
    /// folded into one. It is drawn in grey, not as a category of its own colour.
    pub other: bool,
    /// The palette's colour of each legend item (a series, or a pie's slice), by its place in
    /// the whole result, so a filter that leaves a series out does not change the others'
    /// colours. An item it does not reach takes the colour of its place here.
    pub colors: Vec<usize>,
    /// A line after the title, quieter: what the chart could not do ("ySplit ignored"). Empty
    /// for none.
    pub note: String,
}

impl Default for ChartData {
    fn default() -> ChartData {
        ChartData {
            kind: ChartKind::Line,
            stacking: Stacking::Unstacked,
            x: XScale::Number,
            series: Vec::new(),
            title: String::new(),
            x_title: String::new(),
            y_title: String::new(),
            legend_visible: true,
            legend_title: String::new(),
            y_min: None,
            y_max: None,
            x_log: false,
            y_log: false,
            panels: false,
            other: false,
            colors: Vec::new(),
            note: String::new(),
        }
    }
}

/// A point as the data gave it: the series' index in [`ChartData::series`] and the point's
/// index in that series' `xs` and `ys`, as they were before the chart sorted them by x.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PointRef {
    pub series: usize,
    pub index: usize,
}

/// What the legend's column of numbers shows for each series, over the range shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Figure {
    /// The sum: for columns, bars and pies, where the parts add up.
    Total,
    /// The last value: for lines and areas over time, where now matters.
    Last,
    Avg,
    Min,
    Max,
    /// How many points: for dots, whose values rarely add up to anything.
    Count,
}

impl Figure {
    pub const ALL: [Figure; 6] = [Figure::Total, Figure::Last, Figure::Avg, Figure::Min, Figure::Max, Figure::Count];

    /// The word the legend's header and the figure menu say.
    pub fn label(self) -> &'static str {
        match self {
            Figure::Total => "Total",
            Figure::Last => "Last",
            Figure::Avg => "Avg",
            Figure::Min => "Min",
            Figure::Max => "Max",
            Figure::Count => "Count",
        }
    }
}

/// A line across the plot at a value of the series in focus, dashed, named in a pill at its
/// right end: to read the series against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reference {
    Mean,
    Median,
    /// The 95th percentile.
    P95,
    /// A value the user typed.
    Value(f64),
}

impl Reference {
    /// What the pill calls it.
    pub fn label(self) -> &'static str {
        match self {
            Reference::Mean => "Mean",
            Reference::Median => "Median",
            Reference::P95 => "P95",
            Reference::Value(_) => "Line",
        }
    }
}

/// A point told in words, for the strip under the chart that names the selected point: its
/// legend item, the series' name, its x and its value as the chart labels them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointInfo {
    pub item: usize,
    pub series: String,
    pub x: String,
    pub value: String,
}

/// What the chart tells its caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChartAction {
    /// A double click on a point: the caller does what Enter does (selects its row).
    Activate(PointRef),
    /// A right click at `at`, over legend item `item` if it was one: the caller shows the
    /// chart's menu (with what it offers for that item).
    Menu { at: (i32, i32), item: Option<usize> },
    /// Ctrl and a click on a legend row (`item`), or on a bar or a pie's slice (`point`, and
    /// its legend item): the caller filters the result by it.
    Filter { item: Option<usize>, point: Option<PointRef> },
    /// A press on an axis's title at `at`: x's when `x`, else the values'. The caller offers
    /// what that axis can change (the columns, UTC or local time).
    AxisTitle { at: (i32, i32), x: bool },
    /// A press on the legend's figure ("Last ▾") at `at`: the caller shows the figures to
    /// choose from ([`Figure`], [`Chart::set_figure`]).
    FigureMenu { at: (i32, i32) },
    /// A drag along x let go over the plot of a chart that picks ([`Chart::set_picks`]): the
    /// range of x it spans, `from` up to `to`. On columns it is the columns the drag covers the
    /// middle of, from the first one's x to where the one after the last would stand. Picked with
    /// the keys it is the same, from the point the pick started at to the crosshair's; for one
    /// point of a line, `from` and `to` are its x.
    Picked { from: f64, to: f64 },
    /// A click on legend item `item`, shown or hidden, of a chart whose legend chooses
    /// ([`Chart::set_chooses`]): the caller makes it its choice.
    Chosen { item: usize },
}

/// A point by its place in the chart's sorted series: series, then index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pt {
    pub series: usize,
    pub index: usize,
}

/// The distinct x values of all series, which the bars of a column or bar chart and the
/// stacks of a stacked chart stand on.
#[derive(Clone, Debug, Default)]
pub(super) struct Slots {
    pub xs: Vec<f64>,
    /// Per series, per point, its slot.
    pub of: Vec<Vec<u32>>,
    /// The least distance between two slots, in x: a bar's room.
    pub width: f64,
}

/// Where a visible series of a stacked chart lies in the stacks, per slot: from `lo` to `hi`.
#[derive(Clone, Debug, Default)]
pub(super) struct Layer {
    pub lo: Vec<f64>,
    pub hi: Vec<f64>,
}

/// How the series stand to each other as drawn (see `Chart::stack`): each on its own, each on
/// top of the ones before it, or that with every x stretched to 100 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stack {
    Off,
    Sum,
    Percent,
}

impl Stack {
    /// Whether the series stack, to their sum or to 100 %.
    pub fn on(self) -> bool {
        self != Stack::Off
    }
}

pub(super) fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

/// Where a series' line crosses `x`, between the points either side of it, when both have a
/// value: where a zoomed plot's edge cuts the line.
pub(super) fn crossing(s: &SeriesData, x: f64) -> f64 {
    let k = s.xs.partition_point(|&v| v < x);
    if k == 0 || k >= s.xs.len() {
        return f64::NAN;
    }
    let (x0, x1, y0, y1) = (s.xs[k - 1], s.xs[k], s.ys[k - 1], s.ys[k]);
    if x1 > x0 { y0 + (y1 - y0) * (x - x0) / (x1 - x0) } else { y1 }
}

/// Sorts a series' points by x, those with the same x in the order they came, and leaves out
/// those without an x; the index each point had, when that moved any. A series whose xs and
/// ys differ in length keeps the points that have both.
pub(super) fn sort_by_x(s: &mut SeriesData) -> Option<Vec<u32>> {
    let n = s.xs.len().min(s.ys.len());
    s.xs.truncate(n);
    s.ys.truncate(n);
    if s.xs.iter().all(|x| x.is_finite()) && s.xs.windows(2).all(|w| w[0] <= w[1]) {
        return None;
    }
    let mut order: Vec<u32> = (0..n as u32).filter(|&i| s.xs[i as usize].is_finite()).collect();
    order.sort_by(|&a, &b| s.xs[a as usize].total_cmp(&s.xs[b as usize]));
    s.xs = order.iter().map(|&i| s.xs[i as usize]).collect();
    s.ys = order.iter().map(|&i| s.ys[i as usize]).collect();
    Some(order)
}

impl Slots {
    pub(super) fn of(data: &ChartData) -> Slots {
        let xs: Vec<f64> = match &data.x {
            XScale::Category(names) => {
                let last = data.series.iter().filter_map(|s| s.xs.last()).fold(-1.0f64, |a, &b| a.max(b));
                let extra = if last >= 0.0 && last.is_finite() { last.ceil() as usize + 1 } else { 0 };
                (0..names.len().max(extra)).map(|i| i as f64).collect()
            }
            _ => {
                let mut xs: Vec<f64> = data.series.iter().flat_map(|s| s.xs.iter().copied()).collect();
                if data.series.len() > 1 {
                    xs.sort_by(f64::total_cmp);
                }
                xs.dedup();
                xs
            }
        };
        let last_slot = xs.len().saturating_sub(1);
        let of = data.series.iter().map(|s| s.xs.iter().map(|x| xs.partition_point(|v| v < x).min(last_slot) as u32).collect()).collect();
        let gap = xs.windows(2).map(|w| w[1] - w[0]).filter(|&d| d > 0.0).fold(f64::INFINITY, f64::min);
        let width = match data.x {
            XScale::Category(_) => 1.0,
            _ if gap.is_finite() => gap,
            XScale::Time { .. } => axis::HOUR as f64,
            _ => 1.0,
        };
        Slots { xs, of, width }
    }
}

/// The stacks of the series `shown`, in their order, per slot: each series from the top of
/// the ones before it. With `split` (bars), negative values stack down from zero apart from
/// the positive ones; with `hundred`, every slot is stretched to 100. A series without a value
/// at a slot adds nothing there.
pub(super) fn stack_series(data: &ChartData, slots: &Slots, shown: &[usize], split: bool, hundred: bool) -> Vec<(usize, Layer)> {
    let n = slots.xs.len();
    let values: Vec<Vec<f64>> = shown
        .iter()
        .map(|&s| {
            let mut v = vec![0.0; n];
            for (i, &y) in data.series[s].ys.iter().enumerate() {
                if y.is_finite() {
                    v[slots.of[s][i] as usize] += y;
                }
            }
            v
        })
        .collect();
    let scale: Vec<f64> = (0..n)
        .map(|j| {
            if !hundred {
                return 1.0;
            }
            let total: f64 = values.iter().map(|v| v[j].abs()).sum();
            if total > 0.0 { 100.0 / total } else { 0.0 }
        })
        .collect();
    let (mut pos, mut neg) = (vec![0.0; n], vec![0.0; n]);
    shown
        .iter()
        .zip(values)
        .map(|(&s, v)| {
            let mut stack = Layer { lo: vec![0.0; n], hi: vec![0.0; n] };
            for j in 0..n {
                let y = v[j] * scale[j];
                if split && y < 0.0 {
                    (stack.lo[j], stack.hi[j]) = (neg[j] + y, neg[j]);
                    neg[j] += y;
                } else {
                    (stack.lo[j], stack.hi[j]) = (pos[j], pos[j] + y);
                    pos[j] += y;
                }
            }
            (s, stack)
        })
        .collect()
}
