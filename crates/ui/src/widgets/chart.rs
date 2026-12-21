//! Charts: lines over time or numbers, areas, columns, bars, pies and scatter plots, with their
//! axes, a legend, a crosshair and a tooltip. The chart knows series of points, their labels,
//! the kind of chart and the theme's palette, and nothing of databases or results: the caller
//! turns a result into a [`ChartData`] (which columns are x, y and series is its business).
//!
//! # Using it
//!
//! The chart is a widget as the others are (see [`widgets`](super)): the caller owns it, gives
//! it data with [`Chart::set_data`], draws it every frame it shows with [`Chart::draw`] and
//! hands it input with [`Chart::handle`]. The caller sets [`Chart::focused`] as the chart gains
//! and loses the keyboard. [`Chart::picture`] is the chart as last drawn without the crosshair,
//! for copying it as a picture, and [`Chart::svg`] the same as an SVG document.
//!
//! The keys it takes are Left and Right (the point before or after on the series in focus), Up
//! and Down (the series in focus, which is singled out), Home and End, Alt+Left (zoom out a
//! step) and Alt+S (the series in focus alone, and all again); the others are left to the
//! caller (Enter, F3, the filter's typing), which reads [`Chart::selected`] for the point under
//! the crosshair and [`Chart::cursor_point`] for the one the keys or a click chose. A chart that
//! picks ([`Chart::set_picks`]) takes Space too, which picks the column (or the x) under the
//! crosshair ([`ChartAction::Picked`]), and Shift with Left and Right, which moves the crosshair
//! and picks everything from the column the first of them started at to there, again at every
//! step. Without a crosshair these only put it where a plain arrow does; a plain arrow, Home,
//! End, a click on the plot and new data end the pick being extended.
//!
//! The mouse:
//!
//! - Over a line, a point, a bar or a legend row, that series is singled out: the plot is
//!   washed towards the background and the series drawn again over it, a little thicker. The
//!   legend's column of figures shows the values at the crosshair while it shows.
//! - A click on a legend row shows or hides its series; with Alt, or a double click, shows it
//!   alone; with Ctrl it is [`ChartAction::Filter`]. Ctrl and a click on a bar or a pie's slice
//!   is a `Filter` too. On a chart whose legend chooses ([`Chart::set_chooses`]) a click on a row
//!   is [`ChartAction::Chosen`] instead, a double click's first one as well, and with Ctrl it
//!   shows or hides the series.
//! - A click on the plot puts the keyboard's crosshair where the pointer's is; a double click
//!   on a point is [`ChartAction::Activate`], on the empty plot it shows the whole range.
//! - A drag along x over the plot or under it, over the x axis, zooms into the range it spans,
//!   with a pill naming its bounds, its span and what the series in focus does over it; let go
//!   off the plot, it only measured. Ctrl and the wheel zoom around the pointer, Shift and the
//!   wheel (or a touchpad's sideways swipe) pan. While zoomed, a thin overview under the x
//!   axis shows the range within the whole, and dragging its thumb pans. On a chart that picks
//!   the drag picks its range ([`ChartAction::Picked`]) and does not zoom.
//! - A press on an axis title is [`ChartAction::AxisTitle`], on the legend's figure ("Last ▾")
//!   [`ChartAction::FigureMenu`], and a right click [`ChartAction::Menu`]. For a caller without
//!   those menus and a filter ([`Chart::set_menus`]) the titles and the figure ("Last") are text
//!   like any other, and Ctrl and a click is a plain click.
//!
//! The same moves are methods ([`Chart::step`], [`Chart::step_series`], [`Chart::home`],
//! [`Chart::end`], [`Chart::hover`], [`Chart::leave`], [`Chart::toggle`], [`Chart::alone`],
//! [`Chart::select`], [`Chart::zoom_to`], [`Chart::zoom_out`], [`Chart::set_y_log`]), for
//! callers that route keys and menus themselves. What the caller chooses from its menus is
//! set here too: the legend's figure ([`Chart::set_figure`]), UTC or local time
//! ([`Chart::set_local_time`]), one panel per series ([`Chart::set_panels`]), a reference
//! line ([`Chart::set_reference`]) and the run before, drawn dashed under this one
//! ([`Chart::set_previous`]).
//!
//! What the caller knows of its data it says as well: that the values are durations
//! ([`Chart::set_values`]), which series stands for all the others and is grey
//! ([`Chart::set_neutral`]), and what the user chose on the page around the chart: the series
//! singled out while the pointer singles out none ([`Chart::set_chosen`]) and the range shaded
//! ([`Chart::set_shaded`]).
//!
//! When there is nothing to chart, [`Chart::set_message`] has it draw a short line in the
//! middle instead ("no numeric column for y").
//!
//! What it draws is said where it is laid out (`layout`), its log scales where the view is made
//! (`view`), and what drawing it costs where it is drawn (`draw`).

pub mod axis;
mod bars;
mod clip;
mod data;
mod draw;
mod input;
mod layout;
mod legend;
mod memo;
mod overlay;
mod paint;
mod pick;
mod pie;
mod reduce;
mod svg;
mod time;
mod values;
mod view;

#[cfg(test)]
mod tests;

pub use data::{ChartAction, ChartData, ChartKind, Figure, PointInfo, PointRef, Reference, SeriesData, Stacking, XScale};
use data::{Layer, Pt, Slots, Stack, sort_by_x};
use time::Zone;
pub use values::{Values, duration};

use crate::canvas::{Canvas, Rect};
use crate::theme::Theme;
use crate::widgets::Ui;
use layout::Layout;
use memo::Memo;

/// At most this many series (or a pie's slices) are drawn at first: the largest by their
/// totals. The others are listed in the legend, hidden, until they are switched on there.
pub const MAX_DRAWN: usize = 20;

/// Logical pixels a drag has to span to zoom: less is a click.
const ZOOM_DRAG: f32 = 6.0;

/// How much a turn of the wheel with Ctrl zooms (the range shown shrinks to this share of
/// itself, or grows by its inverse), and how much of the range shown one with Shift pans.
const WHEEL_ZOOM: f64 = 0.8;
const WHEEL_PAN: f64 = 0.12;

/// What a series draws, as reduced for the plot's width (see [`reduce`]): indexes into its
/// points (a line, dots), or into the slots for the edges of a stacked area.
#[derive(Clone, Debug, Default)]
struct Reduced {
    points: Vec<u32>,
    /// The bottom edge of a stacked area.
    lo: Vec<u32>,
}

/// The reduction of every series drawn, and of the run before's.
#[derive(Clone, Debug, Default)]
struct Reduction {
    series: Vec<Reduced>,
    previous: Vec<Vec<u32>>,
}

/// A drag along x that zooms into what it spans: where it started and where the pointer is, in
/// pixels along x from the chart's top left (down from it for bars across), within the plot;
/// and whether the pointer is over the plot, where letting go zooms (elsewhere it measured).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Drag {
    from: f64,
    to: f64,
    inside: bool,
}

/// What a press on the chart started, which its pointer's moves carry on until the release.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Gesture {
    #[default]
    Idle,
    /// A zoom being dragged.
    Zoom(Drag),
    /// The overview's thumb being dragged, taken `grab` pixels from its start.
    Pan { grab: f64 },
}

/// A legend item shown alone, and which items were hidden before, to show them again.
type Alone = (usize, Vec<bool>);

/// The run before, as drawn under this one: per series of this run, the one of the same name
/// with its x put on this run's scale, sorted by x; and what that run is called where it is not
/// simply the run before ("a day before"), which its series are named with.
#[derive(Clone, Debug, Default)]
struct Previous {
    data: Option<ChartData>,
    series: Vec<Option<SeriesData>>,
    name: Option<String>,
}

/// What is made of the data when it comes, and again when the kind or a scale changes, which
/// `generation` counts.
#[derive(Default)]
struct Model {
    /// Per series, the index each point had in the data as given, when sorting moved them.
    orig: Vec<Option<Vec<u32>>>,
    /// The points a log axis sets aside, as series, index and value: gaps while it shows.
    set_aside: Vec<(u32, u32, f64)>,
    /// Per series, whether at least one point has a finite y (after log set-aside): avoids O(N)
    /// scans on all-NaN series during hover picking.
    has_finite: Vec<bool>,
    slots: Option<Slots>,
    /// Per legend item (a series, or a pie's slice): its total.
    totals: Vec<f64>,
    previous: Previous,
    generation: u64,
}

/// What the user chose to see: which legend items show, the zoom, the legend's figure, the
/// time zone, the reference line and the panels' scroll.
#[derive(Default)]
struct ViewState {
    /// Per legend item, whether it is hidden; and the one shown alone, if one is.
    hidden: Vec<bool>,
    alone: Option<Alone>,
    /// The ranges along x zoomed into, the innermost last; none for the whole range.
    zoom: Vec<(f64, f64)>,
    /// The figure asked for; None for the kind's own.
    figure: Option<Figure>,
    /// The zone times are shown in; None for UTC.
    zone: Option<Zone>,
    reference: Option<Reference>,
    /// With panels, the first panel shown, when they do not all fit.
    panel_scroll: usize,
    /// Counts changes of which series show, the zoom and the run before; and of the look alone
    /// (the figure, the time zone, the panels' scroll), which draws the picture again without
    /// reducing.
    generation: u64,
    look: u64,
}

/// What the keyboard and the pointer point at, and where the legend is scrolled to: started
/// over with new data, and when the legend's items change from series to slices.
#[derive(Default)]
struct PointerState {
    /// The keyboard's point, and the pointer's.
    cursor: Option<Pt>,
    hover: Option<Pt>,
    /// The legend item under the pointer.
    legend_hover: Option<usize>,
    /// What a click on a legend row changed, to undo when it turns out to be a double click:
    /// the item, the hidden items and the one alone before it.
    legend_click: Option<(usize, Vec<bool>, Option<Alone>)>,
    /// The legend's first row shown, and fractional pixel remainder from touchpad scrolling.
    legend_scroll: usize,
    legend_wheel_rem: f64,
    /// The x a pick made with the keys started at, while Shift and the arrows extend it.
    anchor: Option<f64>,
}

/// The series and the range shown, as made for the data and the view: the visible data's
/// extent before the axes round it, along x and the values; the whole extent along x, unzoomed,
/// which wheel zooms and pans stay within; how many points a log axis leaves out of it; and
/// per legend item the figure the legend shows over it.
#[derive(Clone, Debug)]
struct Shown {
    x_range: (f64, f64),
    y_range: (f64, f64),
    full_x: (f64, f64),
    left_out: usize,
    figures: Vec<f64>,
}

impl Default for Shown {
    fn default() -> Shown {
        Shown { x_range: (0.0, 1.0), y_range: (0.0, 1.0), full_x: (0.0, 1.0), left_out: 0, figures: Vec::new() }
    }
}

/// What the overview's line was made for: the data's generation, the series it follows (none
/// while none shows) and the whole range along x it spans, which the series shown set: the
/// thumb is placed on that range, so the line has to be drawn on it too.
type OverviewKey = (u64, Option<usize>, (f64, f64));

/// What the layout was made for: the data's and the view's generations, the look's, the size,
/// the scale (its bits) and the text's generation.
#[derive(Clone, Debug, PartialEq)]
struct LayoutKey {
    generation: u64,
    view: u64,
    look: u64,
    size: (i32, i32),
    scale: u32,
    text: u64,
}

/// What the reduction was made for: the data, the view, the plot's width (and height and scale
/// for dots), whether it reduces, and the visible panels (with panels).
#[derive(Clone, Debug, PartialEq)]
struct ReductionKey {
    generation: u64,
    view: u64,
    width: i32,
    height: i32,
    scale: u32,
    reduce: bool,
    panels: Option<(usize, usize)>,
}

/// What the picture of the plot was drawn for: when any of it changes it is drawn again. The
/// legend's scroll is not part of it: a scroll draws the legend alone again (see
/// [`Chart::update`]).
#[derive(Clone, Debug, PartialEq)]
struct ImageKey {
    generation: u64,
    view: u64,
    look: u64,
    size: (i32, i32),
    scale: u32,
    text: u64,
    reduced: bool,
    theme: Theme,
}

pub struct Chart {
    data: ChartData,
    model: Model,
    view: ViewState,
    pointer: PointerState,
    gesture: Gesture,
    /// The ranges and figures of the series and the range shown, for the data's and the view's
    /// generations.
    shown: Memo<(u64, u64), Shown>,
    /// Per series, its layer of the stacks, for a stacked chart's visible series, for the data's
    /// generation and the hidden items: a zoom does not change them.
    stacks: Memo<(u64, Vec<bool>), Vec<Option<Layer>>>,
    /// The reference line's value per series, for the data's and the view's generations and the
    /// reference: a median or a percentile sorts the series' values, once.
    reference_values: Memo<(u64, u64, Reference), Vec<(usize, f64)>>,
    layout: Memo<LayoutKey, Layout>,
    reduced: Memo<ReductionKey, Reduction>,
    /// The picture of the axes, the marks and the legend, the chart's size; `drawn` counts the
    /// times it changed (also by a scroll of the legend).
    image: Memo<ImageKey, Vec<u32>>,
    drawn: u64,
    /// The picture with its plot washed towards the background and a series singled out drawn
    /// over it, for the picture, the series and whether it is the one in focus (a series the
    /// caller chose washes the others less); and the picture washed alone.
    washed: Memo<(u64, usize, bool), Vec<u32>>,
    wash_base: Memo<(u64, bool), Vec<u32>>,
    /// What the picture holds under the legend, row after row, and the legend's scroll it was
    /// drawn at: a scroll puts that back and draws the legend over it, not the whole picture.
    under_legend: Vec<u32>,
    legend_for: Option<usize>,
    /// The overview's line under a zoom: the points of one series over the whole range, x and
    /// y from 0 to 1, for the data, the series and the whole range.
    overview: Memo<OverviewKey, Vec<(f32, f32)>>,
    /// Where the names at the lines' ends were drawn: series and the middle of its name, in
    /// pixels down from the chart's top.
    end_names: Vec<(usize, i32)>,
    message: Option<String>,
    /// Whether drawing goes through the reduction (see [`Chart::set_reduction`]).
    reduce: bool,
    /// Where the chart was drawn last, at what scale, and where the pointer is.
    rect: Rect,
    scale: f32,
    pointer_at: Option<(f64, f64)>,
    /// Whether the chart has the keyboard, which the caller sets (true when made): the legend
    /// marks the series in focus in the accent then, in a faint colour otherwise.
    pub focused: bool,
    /// A drag along x picks its range for the caller ([`ChartAction::Picked`]) and does not
    /// zoom ([`Chart::set_picks`]).
    picks: bool,
    /// The series the caller chose: singled out as the one under the pointer is, while the
    /// pointer singles out none ([`Chart::set_chosen`]).
    chosen: Option<usize>,
    /// A range of x shaded across the plot, as the caller picked it ([`Chart::set_shaded`]).
    shaded: Option<(f64, f64)>,
    /// A click on a legend row chooses its series for the caller and does not hide it
    /// ([`Chart::set_chooses`]).
    chooses: bool,
    /// The caller has menus for the legend's figure and the axes' titles, and a filter
    /// ([`Chart::set_menus`]).
    menus: bool,
    /// The series drawn in grey, not in a colour of its own ([`Chart::set_neutral`]).
    neutral: Option<usize>,
    /// What the values measure ([`Chart::set_values`]).
    values: Values,
}

impl Default for Chart {
    fn default() -> Chart {
        Chart::new()
    }
}

impl Chart {
    pub fn new() -> Chart {
        Chart {
            data: ChartData::default(),
            model: Model::default(),
            view: ViewState::default(),
            pointer: PointerState::default(),
            gesture: Gesture::Idle,
            shown: Memo::default(),
            stacks: Memo::default(),
            reference_values: Memo::default(),
            layout: Memo::default(),
            reduced: Memo::default(),
            image: Memo::default(),
            drawn: 0,
            washed: Memo::default(),
            wash_base: Memo::default(),
            under_legend: Vec::new(),
            legend_for: None,
            overview: Memo::default(),
            end_names: Vec::new(),
            message: None,
            reduce: true,
            rect: Rect::default(),
            scale: 1.0,
            pointer_at: None,
            focused: true,
            picks: false,
            chosen: None,
            shaded: None,
            chooses: false,
            menus: true,
            neutral: None,
            values: Values::Number,
        }
    }

    /// Shows `data`: a new result, or the rows the filter lets through. Each series is sorted
    /// by x here (once, not per frame); every series shows again, or the [`MAX_DRAWN`] largest
    /// when there are more; the crosshair goes and a message set goes. A zoom stays where x is
    /// still a time or a number (the filtered rows of the same result): the same times, though
    /// they count from another base now. The run before, if one is set, is matched to the new
    /// series by name again.
    pub fn set_data(&mut self, mut data: ChartData) {
        let shift = match (&self.data.x, &data.x) {
            (XScale::Time { base: was }, XScale::Time { base }) => Some(was.saturating_sub(*base) as f64),
            (XScale::Number, XScale::Number) => Some(0.0),
            _ => None,
        };
        // A pie has no zoom: `changed_kind` drops it.
        match shift {
            Some(d) => self.view.zoom.iter_mut().for_each(|z| *z = (z.0 + d, z.1 + d)),
            None => self.view.zoom.clear(),
        }
        // What was set aside belongs to the data before.
        self.model.set_aside.clear();
        self.model.orig = data.series.iter_mut().map(sort_by_x).collect();
        self.data = data;
        self.message = None;
        self.pointer = PointerState::default();
        self.gesture = Gesture::Idle;
        self.view.panel_scroll = 0;
        self.reset_hidden();
        self.changed_kind();
        self.match_previous();
    }

    /// What is shown, its series sorted by x.
    pub fn data(&self) -> &ChartData {
        &self.data
    }

    /// Draws as `kind` stacked as `stacking`, keeping the data, which series show, the zoom
    /// and the crosshair: the chart's menu. A pie's legend lists slices, not series, so going
    /// to or from a pie shows every item again, and a pie has no zoom.
    pub fn set_kind(&mut self, kind: ChartKind, stacking: Stacking) {
        let items_change = self.data.kind.has_axes() != kind.has_axes();
        self.data.kind = kind;
        self.data.stacking = stacking;
        if items_change {
            self.pointer = PointerState::default();
            self.reset_hidden();
        }
        self.changed_kind();
        self.forget_gone_points();
    }

    /// Draws `message` in the middle instead of the chart (what is missing for one), or the
    /// chart again with None.
    pub fn set_message(&mut self, message: Option<String>) {
        if message.is_some() {
            self.gesture = Gesture::Idle;
        }
        self.message = message;
    }

    /// Draws the values on a log scale, or on a linear one again: the chart's menu, over what
    /// the data asked for. Points at zero or below are set aside meanwhile (see the module).
    /// Whether that changed anything.
    pub fn set_y_log(&mut self, on: bool) -> bool {
        if self.data.y_log == on {
            return false;
        }
        self.data.y_log = on;
        self.changed_kind();
        self.forget_gone_points();
        true
    }

    /// Whether the values are drawn on a log scale: asked for, and the chart has values along
    /// an axis (not a pie).
    pub fn y_log(&self) -> bool {
        self.data.y_log && self.data.kind.has_axes()
    }

    /// Whether x is drawn on a log scale: asked for, x holds numbers, and the chart is a line,
    /// area or scatter chart (bars stand on evenly spaced slots).
    pub fn x_log(&self) -> bool {
        self.data.x_log && self.data.x == XScale::Number && self.data.kind.has_x_scale()
    }

    /// Shows the legend's figure `figure` over the range shown, or with None the kind's own
    /// (the total for columns, bars and pies, the last value for lines and areas, the count of
    /// points for dots).
    pub fn set_figure(&mut self, figure: Option<Figure>) {
        if self.view.figure != figure {
            self.view.figure = figure;
            self.shown.forget();
            self.view.look += 1;
        }
    }

    /// The legend's figure as shown: the one asked for while this chart offers it (see
    /// [`Chart::figures`]), else the kind's own.
    pub fn figure(&self) -> Figure {
        let own = match self.data.kind {
            ChartKind::Column | ChartKind::Bar | ChartKind::Pie => Figure::Total,
            ChartKind::Scatter => Figure::Count,
            ChartKind::Line | ChartKind::Area => Figure::Last,
        };
        self.view.figure.filter(|&f| self.offers(f)).unwrap_or(own)
    }

    /// The figures the legend can show for this chart, each with the name its menu gives it.
    /// Stacked to 100 %, where the axis is in shares, the total is each series' share of the
    /// whole ("Share"), and a count of points, alike for every series, is not offered.
    pub fn figures(&self) -> Vec<(Figure, &'static str)> {
        Figure::ALL.into_iter().filter(|&f| self.offers(f)).map(|f| (f, self.figure_name(f))).collect()
    }

    /// Whether the legend can show figure `f` for this chart.
    fn offers(&self, f: Figure) -> bool {
        !(f == Figure::Count && self.hundred())
    }

    /// Figure `f`'s name in the legend's header and its menu.
    fn figure_name(&self, f: Figure) -> &'static str {
        if f == Figure::Total && self.hundred() { "Share" } else { f.label() }
    }

    /// Whether the chart stacks to 100 %.
    fn hundred(&self) -> bool {
        self.stack() == Stack::Percent
    }

    /// One panel per series, or one plot for all of them again.
    pub fn set_panels(&mut self, on: bool) {
        if self.data.panels != on {
            self.data.panels = on;
            self.view.panel_scroll = 0;
            self.changed_kind();
        }
    }

    /// Whether panels were asked for (they show on line, area and scatter charts with more
    /// than one series shown).
    pub fn panels(&self) -> bool {
        self.data.panels
    }

    /// Whether panels show: asked for, on a kind that has them, with more than one series.
    fn panels_on(&self) -> bool {
        self.data.panels && self.data.kind.has_x_scale() && self.visible_series().nth(1).is_some()
    }

    /// Draws a reference line for the series in focus (or the one series shown), or none.
    pub fn set_reference(&mut self, r: Option<Reference>) {
        self.view.reference = r;
        self.reference_values.forget();
    }

    pub fn reference(&self) -> Option<Reference> {
        self.view.reference
    }

    /// Draws `previous`, the run before this one, dashed and faint under this one's series:
    /// each with this run's series of the same name, in its colour, on a line or area chart.
    /// None takes it away.
    pub fn set_previous(&mut self, previous: Option<ChartData>) {
        self.set_previous_named(previous, None);
    }

    /// As [`Chart::set_previous`], for another run than the run before, called `name` ("a day
    /// before"): its series are named with it, "web-6 (a day before)", in the tooltip and in
    /// the line above the chart. Its x is put on this run's as given: a run of other times is
    /// handed over moved onto them.
    pub fn set_previous_named(&mut self, previous: Option<ChartData>, name: Option<&str>) {
        self.model.previous.data = previous;
        self.model.previous.name = name.map(str::to_string);
        self.match_previous();
    }

    /// What the run drawn under this one is called, where it was given a name.
    pub fn previous_name(&self) -> Option<&str> {
        self.model.previous.name.as_deref()
    }

    /// The names of the series of the run before that are drawn under this run's: each one's
    /// own, and with the run's name after it where it has one ("web-6 (a day before)"). Empty
    /// while none is drawn.
    pub fn previous_series(&self) -> Vec<String> {
        if !self.previous_shown() {
            return Vec::new();
        }
        self.model.previous.series.iter().flatten().map(|p| self.previous_label(&p.label)).collect()
    }

    /// Series `label` of the run before as the chart names it.
    fn previous_label(&self, label: &str) -> String {
        match &self.model.previous.name {
            Some(name) => format!("{label} ({name})"),
            None => label.to_string(),
        }
    }

    /// Whether a run before is set.
    pub fn has_previous(&self) -> bool {
        self.model.previous.data.is_some()
    }

    /// Matches the run before to the series shown by name, its x put on their scale: a time by
    /// its base, a category by its name (one this run lacks is left out).
    fn match_previous(&mut self) {
        let Some(prev) = &self.model.previous.data else {
            self.model.previous.series.clear();
            self.view.generation += 1;
            return;
        };
        let shift: Option<Box<dyn Fn(f64) -> f64>> = match (&prev.x, &self.data.x) {
            (XScale::Time { base: was }, XScale::Time { base }) => {
                let d = was.saturating_sub(*base) as f64;
                Some(Box::new(move |x| x + d))
            }
            (XScale::Number, XScale::Number) => Some(Box::new(|x| x)),
            (XScale::Category(was), XScale::Category(now)) => {
                let at: Vec<f64> = was.iter().map(|n| now.iter().position(|m| m == n).map_or(f64::NAN, |i| i as f64)).collect();
                Some(Box::new(move |x| at.get(x as usize).copied().unwrap_or(f64::NAN)))
            }
            _ => None,
        };
        self.model.previous.series = self
            .data
            .series
            .iter()
            .map(|s| {
                let shift = shift.as_ref()?;
                let p = prev.series.iter().find(|p| p.label == s.label)?;
                let mut out = SeriesData { label: p.label.clone(), xs: p.xs.iter().map(|&x| shift(x)).collect(), ys: p.ys.clone() };
                sort_by_x(&mut out);
                Some(out)
            })
            .collect();
        self.view.generation += 1;
    }

    /// Whether the run before is drawn: set, on a line or area chart standing unstacked in one
    /// plot.
    fn previous_shown(&self) -> bool {
        self.model.previous.data.is_some() && self.data.kind.lines() && self.stack() == Stack::Off && !self.panels_on()
    }

    /// How many points a log axis leaves out of the series and the range shown.
    pub fn left_out(&self) -> usize {
        self.shown.left_out
    }

    /// The range along x the chart is zoomed into, in x as the data has it; None for the
    /// whole range.
    pub fn zoom(&self) -> Option<(f64, f64)> {
        self.view.zoom.last().copied()
    }

    /// Where the plot is, in window pixels, as last drawn: within the axes, where the marks
    /// are, and where a drag along x zooms.
    pub fn plot(&self) -> Rect {
        let p = self.layout.plot;
        Rect::new(p.x + self.rect.x, p.y + self.rect.y, p.w, p.h)
    }

    /// How many zooms deep the chart is: Alt+Left steps back through them.
    pub fn zoom_depth(&self) -> usize {
        self.view.zoom.len()
    }

    /// The chart as last drawn, without the crosshair, the tooltip or a zoom's band: its title,
    /// axes, marks and legend, `w`x`h` pixels as `0x00RRGGBB` row after row. What the chart is
    /// copied as. None before it was drawn, and while it shows a message instead.
    pub fn picture(&self) -> Option<(i32, i32, &[u32])> {
        let (w, h) = self.layout.size;
        (self.drawn_now() && w > 0 && h > 0 && self.image.len() == (w * h) as usize).then_some((w, h, &self.image[..]))
    }

    /// Whether the picture shows the chart: drawn, and no message instead.
    fn drawn_now(&self) -> bool {
        self.image.is_made() && self.message.is_none() && !self.data.series.is_empty()
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Whether drawing goes through the reduction to four points per pixel column (the
    /// default). Off, every point is drawn: for comparing the two, and measuring.
    pub fn set_reduction(&mut self, on: bool) {
        self.reduce = on;
    }

    /// Where the chart was drawn last, in physical pixels.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The pictures of the plot drawn, and the reductions made, since the chart was made: a
    /// frame that only moves the crosshair adds to neither.
    pub fn work_done(&self) -> (u64, u64) {
        (self.image.made(), self.reduced.made())
    }

    /// The legend's items: the series, or a pie's slices. They follow the kind, not the body
    /// laid out: the layout counts them before there is one.
    pub fn items(&self) -> usize {
        if self.data.kind.has_axes() { self.data.series.len() } else { self.slices() }
    }

    /// Whether legend item `item` (a series, or a pie's slice) is hidden.
    pub fn is_hidden(&self, item: usize) -> bool {
        self.view.hidden.get(item).copied().unwrap_or(false)
    }

    /// Shows or hides legend item `item`. Whether that changed anything. An item shown alone is
    /// not any more: which show is the user's from here.
    pub fn set_hidden(&mut self, item: usize, hidden: bool) -> bool {
        let Some(h) = self.view.hidden.get_mut(item) else { return false };
        if *h == hidden {
            return false;
        }
        *h = hidden;
        self.view.generation += 1;
        self.view.alone = None;
        self.forget_gone_points();
        true
    }

    /// Shows legend item `item` alone, every other hidden; on the item shown alone already,
    /// shows again what showed before ([`Chart::show_all`]). Whether that changed anything.
    pub fn alone(&mut self, item: usize) -> bool {
        let n = self.items();
        if item >= n {
            return false;
        }
        if self.view.alone.as_ref().is_some_and(|a| a.0 == item) {
            return self.show_all();
        }
        let before = match self.view.alone.take() {
            Some((_, before)) => before,
            None => self.view.hidden.clone(),
        };
        self.view.hidden = (0..n).map(|i| i != item).collect();
        self.view.alone = Some((item, before));
        self.view.generation += 1;
        self.forget_gone_points();
        true
    }

    /// The legend item shown alone, if one is.
    pub fn alone_item(&self) -> Option<usize> {
        self.view.alone.as_ref().map(|a| a.0)
    }

    /// Shows again what showed before an item was shown alone; with none alone, every item.
    /// Whether that changed anything.
    pub fn show_all(&mut self) -> bool {
        let hidden = match self.view.alone.take() {
            Some((_, before)) => before,
            None => vec![false; self.items()],
        };
        if hidden == self.view.hidden {
            return false;
        }
        self.view.hidden = hidden;
        self.view.generation += 1;
        self.forget_gone_points();
        true
    }

    /// The legend item of the point under the crosshair: its series, or a pie's slice.
    pub fn focus_item(&self) -> Option<usize> {
        let p = self.pointer.hover.or(self.pointer.cursor)?;
        Some(self.item_of(p))
    }

    /// The legend item point `p` belongs to: its series, or a pie's slice.
    fn item_of(&self, p: Pt) -> usize {
        if self.data.kind.has_axes() { p.series } else { p.index }
    }

    /// The legend item singled out: the legend's row under the pointer, else that of the point
    /// under the pointer, else the keyboard's; one that shows.
    pub(super) fn focus(&self) -> Option<usize> {
        let item = self.pointer.legend_hover.or_else(|| self.pointer.hover.or(self.pointer.cursor).map(|p| self.item_of(p)))?;
        (!self.is_hidden(item)).then_some(item)
    }

    /// The series washed over and drawn again: the one in focus, else the one the caller chose,
    /// when it is one of several drawn in one plot (a pie pulls its slice out instead).
    pub(super) fn single_out(&self) -> Option<usize> {
        if !self.data.kind.has_axes() || self.panels_on() || matches!(self.gesture, Gesture::Zoom(_)) {
            return None;
        }
        let chosen = self.chosen.filter(|&s| s < self.data.series.len() && !self.is_hidden(s));
        self.focus().or(chosen).filter(|_| self.visible_series().nth(1).is_some())
    }

    /// Whether a drag along x picks its range for the caller ([`ChartAction::Picked`]) in the
    /// place of zooming into it, and whether Space and Shift with Left and Right pick with the
    /// keys (see the module). Ctrl and the wheel still zoom.
    pub fn set_picks(&mut self, on: bool) {
        self.picks = on;
    }

    /// Whether a click on a legend row chooses its series for the caller
    /// ([`ChartAction::Chosen`]) in the place of hiding it, which Ctrl and a click does then (off
    /// when made). The line under the legend's rows says what the clicks do either way.
    pub fn set_chooses(&mut self, on: bool) {
        if self.chooses != on {
            self.chooses = on;
            self.pointer.legend_click = None;
            self.view.look += 1;
        }
    }

    /// Whether the caller has menus for the legend's figure and the axes' titles, and filters by
    /// what is pressed with Ctrl (true when made). Without, the figure has no "▾", those places
    /// are text like any other, and Ctrl and a click is a plain click.
    pub fn set_menus(&mut self, on: bool) {
        if self.menus != on {
            self.menus = on;
            self.view.look += 1;
        }
    }

    /// Draws series `series` in the grey a folded Other has ([`ChartData::other`]), in the place
    /// of a colour of its own: one that stands for all the others. It is the series at that
    /// place in whatever data shows, so a caller whose data changes says it again. A pie has
    /// slices, not series, and leaves it.
    pub fn set_neutral(&mut self, series: Option<usize>) {
        if self.neutral != series {
            self.neutral = series;
            self.view.look += 1;
        }
    }

    /// Singles out series `series` while the pointer singles out none: it keeps its colour and
    /// the others are washed towards the background, less than under the pointer, as the choice
    /// stays and the others are still to be read. None: no series. A new choice takes the
    /// keyboard's crosshair away, which would single out its own series.
    pub fn set_chosen(&mut self, series: Option<usize>) {
        if self.chosen != series {
            self.chosen = series;
            self.set_cursor(None);
        }
    }

    /// Puts the keyboard's crosshair on `to`, or takes it away: a pick being extended with the
    /// keys ends, as it started from where the crosshair was.
    fn set_cursor(&mut self, to: Option<Pt>) {
        self.pointer.cursor = to;
        self.pointer.anchor = None;
    }

    /// The series the caller chose ([`Chart::set_chosen`]).
    pub fn chosen(&self) -> Option<usize> {
        self.chosen
    }

    /// Shades the range of x from `from` up to `to` across the plot; on columns, the columns
    /// whose x is in it. None: nothing.
    pub fn set_shaded(&mut self, range: Option<(f64, f64)>) {
        self.shaded = range;
    }

    /// The range shaded ([`Chart::set_shaded`]).
    pub fn shaded(&self) -> Option<(f64, f64)> {
        self.shaded
    }

    /// The range a drag between `a` and `b` (values along x) picks: on columns, from the first
    /// column whose middle it covers to where the one after the last would stand; elsewhere
    /// what it spans. None on columns where it covers no column's middle.
    pub(super) fn picked_range(&self, a: f64, b: f64) -> Option<(f64, f64)> {
        let (lo, hi) = (a.min(b), a.max(b));
        if !self.data.kind.bars() {
            return Some((lo, hi));
        }
        let slots = self.model.slots.as_ref()?;
        let mut covered = slots.xs.iter().copied().filter(|&x| x >= lo && x <= hi);
        let first = covered.next()?;
        let last = covered.next_back().unwrap_or(first);
        Some((first, last + slots.width))
    }

    /// The columns whose x is in `range`, as a range of x from the first one's left edge to the
    /// last one's right edge; on other kinds the range itself. None where no column is in it.
    pub(super) fn shaded_span(&self, (from, to): (f64, f64)) -> Option<(f64, f64)> {
        if !self.data.kind.bars() {
            return Some((from, to));
        }
        let slots = self.model.slots.as_ref()?;
        let mut inside = slots.xs.iter().copied().filter(|&x| x >= from && x < to);
        let first = inside.next()?;
        let last = inside.next_back().unwrap_or(first);
        let half = slots.width / 2.0;
        Some((first - half, last + half))
    }

    /// The crosshair does not stay on what is hidden or set aside.
    fn forget_gone_points(&mut self) {
        let keep = |p: &Pt| !self.is_hidden(self.item_of(*p)) && self.data.series.get(p.series).and_then(|s| s.ys.get(p.index)).is_some_and(|y| y.is_finite());
        let (cursor, hover) = (self.pointer.cursor.filter(keep), self.pointer.hover.filter(keep));
        if cursor != self.pointer.cursor {
            self.set_cursor(cursor);
        }
        self.pointer.hover = hover;
    }

    /// Shows a hidden legend item or hides a shown one: a click on its row.
    pub fn toggle(&mut self, item: usize) -> bool {
        let hidden = self.is_hidden(item);
        self.set_hidden(item, !hidden)
    }

    /// The caller's index of point `p` (sorted): where it was in the data as given.
    fn point_ref(&self, p: Pt) -> Option<PointRef> {
        let index = match self.model.orig.get(p.series).and_then(Option::as_ref) {
            Some(orig) => *orig.get(p.index)? as usize,
            None => p.index,
        };
        Some(PointRef { series: p.series, index })
    }

    /// The point (sorted) the caller calls `p`.
    fn pt_of(&self, p: PointRef) -> Option<Pt> {
        let s = self.data.series.get(p.series)?;
        let index = match self.model.orig.get(p.series).and_then(Option::as_ref) {
            Some(orig) => orig.iter().position(|&i| i as usize == p.index)?,
            None => p.index,
        };
        (index < s.xs.len()).then_some(Pt { series: p.series, index })
    }

    /// The point under the crosshair: the pointer's while it is over the plot, else the
    /// keyboard's. For Enter (its row) and F3 (its cell).
    pub fn selected(&self) -> Option<PointRef> {
        self.point_ref(self.pointer.hover.or(self.pointer.cursor)?)
    }

    /// The point the keys or a click chose, whatever the pointer is over: the one the strip
    /// under the chart names.
    pub fn cursor_point(&self) -> Option<PointRef> {
        self.point_ref(self.pointer.cursor?)
    }

    /// Puts the keyboard's crosshair on `p` (as the caller numbers it): shown if its series
    /// was hidden, and a zoom moved over to it, at its width, when it lies outside. The grid's
    /// cursor moving the chart's in a split view. Whether that changed what shows.
    pub fn select(&mut self, p: PointRef) -> bool {
        let Some(pt) = self.pt_of(p) else { return false };
        let y = self.data.series[pt.series].ys[pt.index];
        if !y.is_finite() || (!self.data.kind.has_axes() && (pt.series != 0 || y <= 0.0)) {
            return false;
        }
        let mut changed = false;
        let item = self.item_of(pt);
        if self.is_hidden(item) {
            changed |= self.set_hidden(item, false);
        }
        let x = self.data.series[pt.series].xs[pt.index];
        if let Some((lo, hi)) = self.zoom()
            && !(x >= lo && x <= hi)
        {
            let half = (hi - lo) / 2.0;
            changed |= self.zoom_in_place(x - half, x + half);
        }
        if self.panels_on() {
            self.show_panel_of(pt.series);
        }
        changed |= self.pointer.cursor != Some(pt);
        self.set_cursor(Some(pt));
        self.pointer.hover = None;
        changed
    }

    /// Point `p` (as the caller numbers it) in words: its series, its x and its value as the
    /// chart labels them, times in the time zone shown.
    pub fn describe(&self, p: PointRef) -> Option<PointInfo> {
        let pt = self.pt_of(p)?;
        let s = &self.data.series[pt.series];
        let item = self.item_of(pt);
        let value = s.ys[pt.index];
        // A pie's slice is its x (a category): the series is the measure it splits.
        let (series, x) =
            if self.data.kind.has_axes() { (self.item_label(pt.series), self.x_label(s.xs[pt.index])) } else { (s.label.clone(), self.slice_label(item)) };
        Some(PointInfo { item, series, x, value: self.value_text(value) })
    }

    /// Where point `p` (as the caller numbers it) is drawn, in the window's pixels: for tests
    /// that click on a point.
    pub fn point_position(&self, p: PointRef) -> Option<(f64, f64)> {
        let (x, y) = self.point_px(self.pt_of(p)?)?;
        Some((x + f64::from(self.rect.x), y + f64::from(self.rect.y)))
    }

    /// The palette's colour `index`: the palette starts over past its end.
    pub fn color(theme: &Theme, index: usize) -> u32 {
        theme.series[index % theme.series.len()]
    }

    /// The colour of legend item `item` (a series, or a pie's slice): the one the data gives it
    /// ([`ChartData::colors`], its place in the whole result), else by its place here, not
    /// among those shown. So a series keeps its colour when others are hidden, and when a
    /// filter leaves others out. A pie's Other slice is grey, and so is the series that stands
    /// for all others ([`Chart::set_neutral`]).
    pub fn item_color(&self, theme: &Theme, item: usize) -> u32 {
        let grey = if self.data.kind.has_axes() { self.neutral == Some(item) } else { self.is_other(item as f64) };
        if grey {
            return theme.fg_faint;
        }
        Chart::color(theme, self.data.colors.get(item).copied().unwrap_or(item))
    }

    /// Whether x (a category, or a pie's slice by its x) is the Other the data folded.
    fn is_other(&self, x: f64) -> bool {
        if !self.data.other {
            return false;
        }
        match &self.data.x {
            XScale::Category(names) => !names.is_empty() && x == (names.len() - 1) as f64,
            _ => false,
        }
    }

    /// A legend item's name: the series', or a pie slice's x.
    pub fn item_name(&self, item: usize) -> String {
        if item < self.items() { self.item_label(item) } else { String::new() }
    }

    /// Takes the scale of `ui`, the first thing a draw or an input does.
    fn take_ui(&mut self, ui: &Ui) {
        self.scale = ui.scale;
    }

    /// The series shown, in their order (none for a pie, whose items are slices).
    fn visible_series(&self) -> impl Iterator<Item = usize> + '_ {
        let series = self.data.kind.has_axes();
        (0..self.data.series.len()).filter(move |&s| series && !self.is_hidden(s))
    }

    /// How the series stand to each other as drawn: the stacking asked for, on a kind that
    /// stacks. Panels stand each series on its own.
    fn stack(&self) -> Stack {
        let kind = self.data.kind;
        if !kind.stacks() || (self.data.panels && kind.has_x_scale()) {
            return Stack::Off;
        }
        match self.data.stacking {
            Stacking::Unstacked => Stack::Off,
            Stacking::Stacked => Stack::Sum,
            Stacking::Stacked100 => Stack::Percent,
        }
    }

    /// Totals and hidden flags start over for the items there are: all shown, or past
    /// [`MAX_DRAWN`] the largest. None is alone.
    fn reset_hidden(&mut self) {
        self.view.alone = None;
        let n = self.items();
        let series = self.data.kind.has_axes();
        // A series' total is of its values; a slice's is its value.
        self.model.totals = if series { self.data.series.iter().map(|s| s.ys.iter().filter(|v| v.is_finite()).sum()).collect() } else { self.slice_values() };
        self.view.hidden = vec![false; n];
        if n > MAX_DRAWN {
            let mut order: Vec<usize> = (0..n).collect();
            // The largest first: a series by how far its total is from zero, a slice by its
            // value (one below zero has none).
            let size = |i: usize| {
                if !self.model.totals[i].is_finite() {
                    0.0
                } else if series {
                    self.model.totals[i].abs()
                } else {
                    self.model.totals[i].max(0.0)
                }
            };
            order.sort_by(|&a, &b| size(b).total_cmp(&size(a)));
            for &i in &order[MAX_DRAWN..] {
                self.view.hidden[i] = true;
            }
        }
        self.view.generation += 1;
    }

    /// The data, the kind or a scale changed: what a log axis sets aside, the slots, the view
    /// and the picture are made again. A pie has no zoom.
    fn changed_kind(&mut self) {
        self.model.generation += 1;
        if !self.data.kind.has_axes() {
            self.view.zoom.clear();
            self.gesture = Gesture::Idle;
        } else if self.x_log() {
            self.view.zoom.retain(|&(lo, hi)| lo > 0.0 && hi > lo);
        }
        self.set_aside_for_log();
        self.model.has_finite = self.data.series.iter().map(|s| s.ys.iter().any(|y| y.is_finite())).collect();
        let needs = self.data.kind.bars() || self.stack().on();
        self.model.slots = needs.then(|| Slots::of(&self.data));
    }

    /// Lays the chart out for its size, reduces what it draws and draws its picture, each only
    /// when what it depends on changed. A scroll of the legend alone draws the legend again,
    /// over what lay under it: drawing the marks of 500,000 points per turn of the wheel would
    /// not keep up with it.
    fn update(&mut self, ui: &mut Ui) {
        self.update_view();
        let size = (self.rect.w, self.rect.h);
        let (generation, view, look) = (self.model.generation, self.view.generation, self.view.look);
        let (scale, text) = (ui.scale.to_bits(), ui.text.generation());
        let key = LayoutKey { generation, view, look, size, scale, text };
        if !self.layout.is_for(&key) {
            let layout = self.make_layout(ui, size);
            self.layout.set(key, layout);
            self.pointer.legend_scroll = self.pointer.legend_scroll.min(self.max_legend_scroll());
        }
        let plot = self.layout.plot;
        let scatter = self.data.kind == ChartKind::Scatter;
        let ax_panels = &self.layout.axes().panels;
        let panels = ax_panels.first().map(|p| (p.series, ax_panels.len()));
        let key = ReductionKey {
            generation,
            view,
            width: plot.w,
            height: if scatter { plot.h } else { 0 },
            scale: if scatter || panels.is_some() { scale } else { 0 },
            reduce: self.reduce,
            panels,
        };
        if !self.reduced.is_for(&key) {
            let reduction = self.make_reduction();
            self.reduced.set(key, reduction);
        }
        if !self.layout.axes().overview.is_empty() {
            self.make_overview();
        }
        let key = ImageKey { generation, view, look, size, scale, text, reduced: self.reduce, theme: ui.theme.clone() };
        if !self.image.is_for(&key) {
            let image = self.paint(ui);
            self.image.set(key, image);
            self.drawn += 1;
        } else if self.legend_for != Some(self.pointer.legend_scroll) {
            self.paint_legend_again(ui);
            self.drawn += 1;
        }
    }

    /// Draws the chart into `r` (physical pixels) and remembers `r` for the pointer: its
    /// picture, kept from the last draw unless something it shows changed (washed, under a
    /// series singled out), then what follows the pointer over it.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        self.take_ui(ui);
        self.rect = r;
        let was = c.narrow_clip(r);
        if r.is_empty() {
            c.set_clip(was);
            return;
        }
        if let Some(msg) = &self.message {
            c.fill(r, ui.theme.bg);
            draw::centered(c, ui, r, msg);
        } else if self.data.series.is_empty() {
            c.fill(r, ui.theme.bg);
            draw::centered(c, ui, r, "Nothing to chart");
        } else {
            self.update(ui);
            if let Some(s) = self.single_out() {
                self.wash(ui, s);
                c.blit(r.x, r.y, r.w, r.h, &self.washed);
            } else {
                c.blit(r.x, r.y, r.w, r.h, &self.image);
            }
            // The reference line's value, for the series the overlay draws it for.
            if let Some(s) = self.reference_series() {
                self.reference_value(s);
            }
            self.draw_overlay(c, ui);
        }
        c.set_clip(was);
    }
}
