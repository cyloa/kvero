//! Where the parts of a chart go, for its size: the title line, the legend (at the right, in
//! one line over the plot, or for one series in the title line), the plot or its panels, the
//! names at the lines' ends, the ticks of its axes with their labels, and the overview under
//! a zoom. Made again when the size, the text, the data, the series shown, the zoom, the
//! scales or the look change (see `Chart::update`), never per frame.
//!
//! The names under a column chart's categories take the room their slots give them: whole
//! where they fit, cut short with an ellipsis while that leaves enough of them, turned a
//! quarter to read upward where they do not fit across (a little room between them is enough
//! before that), and only then every second, third… of them, the first and the last always.
//!
//! The legend says what its numbers are: a header with the split column's name and the figure
//! ("host · Last ▾"), which follows the kind (the total for columns, bars and pies, the last
//! value for lines and areas, the count of points for dots) over the range shown. One series
//! has its swatch and figure in the title line and no legend; two to four in a short pane get a
//! legend in one line over the plot; more, the scrolling legend at the right. Up to eight
//! series on a line or area chart are named at their lines' ends as well, moved apart where
//! they would overlap. A pie is a ring with its total in the middle and its legend beside it in
//! shares. With panels, each series has a plot of its own over one x axis, with its own value
//! axis, sharing the zoom and the crosshair.

use super::axis::{self, tick_label, ticks_between, time_label, time_step, time_ticks, widest_time_label};
use super::{Chart, ChartKind, Stack, XScale, values};
use crate::canvas::Rect;
use crate::metrics::{GAP, MARK_GAP, PANE_PAD};
use crate::text::Face;
use crate::widgets::Ui;
use std::sync::LazyLock;

/// Logical sizes: a legend swatch's side and the room left of it for the mark of the series
/// in focus; the least room between value ticks; the least width a chart keeps a legend at.
pub(super) const SWATCH: f32 = 10.0;
pub(super) const FOCUS_ROOM: f32 = 8.0;
const VALUE_TICK_ROOM: f32 = 40.0;
const LEGEND_FROM_WIDTH: f32 = 360.0;
/// The room between the labels of a horizontal axis of numbers or times, and between the
/// names of categories, which are turned only when less than this is left between them.
const LABEL_ROOM: f32 = 16.0;
const CATEGORY_ROOM: f32 = 7.0;
/// Logical pixels: the widest a category's name stands across when names crowd, the least it
/// is cut to (a few letters and the ellipsis), and the longest it reaches down turned.
const ACROSS_MAX: f32 = 120.0;
const SHORT_LABEL: f32 = 40.0;
const TURNED_MAX: f32 = 120.0;
/// How much of a line's height a turned name's letters take across: two turned names this far
/// apart touch at most with the tails of their letters.
pub(super) const TURNED_INK: f64 = 0.8;
/// How far under the plot the x axis's labels start, past its tick marks.
pub(super) const TICK_LEN: f32 = 4.0;
/// A pane lower than this, with two to four series, has its legend in one line over the plot.
const SHORT_PANE: f32 = 280.0;
/// At most this many series are named at their lines' ends.
pub(super) const MAX_END_NAMES: usize = 8;
/// What the legend says under its rows of a click on them: in one line, or narrower, its
/// parts each on their own lines.
pub(super) const LEGEND_FOOT: &str = "Click hides · double click shows alone";
pub(super) const LEGEND_FOOT_LINES: [(&str, [&str; 2]); 2] =
    [("Click hides", ["Click", "hides"]), ("Double click shows alone", ["Double click", "shows alone"])];
/// The same where a click on a row chooses its series ([`Chart::set_chooses`]).
pub(super) const CHOOSING_FOOT: &str = "Click chooses · double click shows alone · Ctrl+click hides";
pub(super) const CHOOSING_FOOT_LINES: [(&str, [&str; 2]); 3] =
    [("Click chooses", ["Click", "chooses"]), ("Double click shows alone", ["Double click", "shows alone"]), ("Ctrl+click hides", ["Ctrl+click", "hides"])];
/// Where a name at a line's end starts, past the plot and the short mark before it.
pub(super) const END_NAME_INSET: f32 = 12.0;
/// The overview's height under a zoom, and a panel's least height.
const OVERVIEW_H: f32 = 6.0;
const PANEL_MIN: f32 = 56.0;
const PANEL_GAP: f32 = 8.0;
/// Logical pixels: how long a decade of a log axis is to have a faint line at each of its steps,
/// and the share of that from which it has a few.
const MINOR_ROOM: f32 = 120.0;
const FEW_MINOR: f64 = 0.4;

/// The names of categories' face, and the face of numbers and times along the axes: in a
/// monospace face, so their digits line up.
pub(super) const TICK_FACE: Face = Face::Tiny;
pub(super) const NUM_FACE: Face = Face::MonoTiny;
/// The legend's names, and its numbers.
pub(super) const LEGEND_FACE: Face = Face::Small;
pub(super) const LEGEND_NUM: Face = Face::MonoSmall;

/// A map from data along an axis to pixels: `d0` goes to `p0`, `d1` to `p1`, the values
/// between in proportion, or on a log axis their logarithms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Map {
    pub d0: f64,
    pub d1: f64,
    pub p0: f64,
    pub p1: f64,
    pub log: bool,
}

impl Map {
    /// `v` as the axis spaces it: itself, or its logarithm (zero and below, which a log axis
    /// has no place for, far under its start).
    fn scaled(&self, v: f64) -> f64 {
        match self.log {
            false => v,
            true if v > 0.0 => v.log10(),
            true => f64::NEG_INFINITY,
        }
    }

    pub fn px(&self, v: f64) -> f64 {
        let (a, b) = (self.scaled(self.d0), self.scaled(self.d1));
        let span = b - a;
        if span == 0.0 || !span.is_finite() {
            return self.p0;
        }
        let mut t = (self.scaled(v) - a) / span;
        if self.log {
            // What lies far off a log axis (zero, the base of its bars) stays within an axis's
            // length of it, where the clip cuts it, not at an infinity.
            t = t.clamp(-1.0, 2.0);
        }
        self.p0 + t * (self.p1 - self.p0)
    }

    pub fn value(&self, p: f64) -> f64 {
        let span = self.p1 - self.p0;
        let (a, b) = (self.scaled(self.d0), self.scaled(self.d1));
        let v = if span == 0.0 { a } else { a + (p - self.p0) / span * (b - a) };
        if self.log { 10f64.powf(v) } else { v }
    }

    /// How many pixels a length `d` along the data is, on a linear axis.
    pub fn len(&self, d: f64) -> f64 {
        let span = self.d1 - self.d0;
        if span == 0.0 { 0.0 } else { (d / span * (self.p1 - self.p0)).abs() }
    }
}

/// A plot of one series' own, with panels: where it is, its value axis and its ticks.
#[derive(Clone, Debug, Default)]
pub(super) struct Panel {
    pub series: usize,
    pub rect: Rect,
    pub val: Map,
    pub ticks: Vec<(f64, String)>,
}

/// The chart laid out, in pixels from its top left.
#[derive(Clone, Debug, Default)]
pub(super) struct Layout {
    pub size: (i32, i32),
    /// The title line; empty without a title, a note or a series' figure.
    pub title: Rect,
    /// With one series, its swatch in the title line, its figure after it.
    pub heading: Option<Rect>,
    pub plot: Rect,
    /// The legend at the right; empty when it is elsewhere, hidden, or the chart too narrow.
    pub legend: Rect,
    /// Its header (the split column's name and the figure), and over its rows when items are
    /// hidden, how many show.
    pub legend_head: Rect,
    pub legend_note: Option<String>,
    /// The top of the legend's first row, a row's height, and how many rows fit.
    pub legend_top: i32,
    pub legend_row: i32,
    pub legend_rows: usize,
    /// Under the legend's rows, when all of them fit with room to spare, where [`LEGEND_FOOT`]
    /// (or [`CHOOSING_FOOT`]) says what a click on a row does: in one line, or a line per part where the legend is
    /// narrower.
    pub legend_foot: Rect,
    pub legend_foot_lines: Vec<&'static str>,
    /// The legend in one line over the plot: each item's place.
    pub inline: Vec<(usize, Rect)>,
    /// The figure's label a press on opens the figure menu ("Last ▾"), wherever it is.
    pub figure_at: Rect,
    /// What the plot holds: axes, or a pie's ring.
    pub body: Body,
}

/// What a chart's plot holds, as laid out.
#[derive(Clone, Debug)]
pub(super) enum Body {
    Axes(Box<Axes>),
    Pie(Ring),
}

impl Default for Body {
    fn default() -> Body {
        Body::Axes(Box::default())
    }
}

/// A pie's ring: its centre and radius, and its hole's radius.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Ring {
    pub centre: (f64, f64),
    pub radius: f64,
    pub hole: f64,
}

/// A chart's axes laid out: x along the plot's bottom (down its left side for bars across) and
/// the values up it (or along the bottom), their ticks and titles, the panels, the names at
/// the lines' ends and the overview.
#[derive(Clone, Debug, Default)]
pub(super) struct Axes {
    /// Bars lie across: x goes down the plot's left side and the values to the right.
    pub horizontal: bool,
    /// x to pixels along its axis, and the values to pixels along theirs.
    pub cat: Map,
    pub val: Map,
    /// The ticks of the values and of x (in data), with their labels; and the faint lines
    /// between a log axis's labelled ticks.
    pub val_ticks: Vec<(f64, String)>,
    pub val_minor: Vec<f64>,
    pub cat_ticks: Vec<(f64, String)>,
    /// The width a category's label may take (its length, turned).
    pub cat_room: i32,
    /// How far under the plot the categories' names reach when they stand turned a quarter to
    /// read upward; 0 when they stand across.
    pub cat_turned: i32,
    /// The axes' titles: the one under the plot (x's, the values' for bars), and the one over
    /// it (the values', x's for bars); and where each title's text is, which a press on asks
    /// the caller about.
    pub title_under: Rect,
    pub title_over: Rect,
    pub x_title_at: Rect,
    pub y_title_at: Rect,
    /// With panels, those shown, top down; none otherwise.
    pub panels: Vec<Panel>,
    /// The width right of the plot where the series are named at their lines' ends; 0 for
    /// none.
    pub end_names: i32,
    /// The overview under the x axis while zoomed; empty otherwise.
    pub overview: Rect,
    /// Whether the bars have their values at their ends.
    pub bar_values: bool,
}

impl Layout {
    /// The axes; for a pie, none, as an empty set of them (as before the chart is laid out).
    pub fn axes(&self) -> &Axes {
        static NONE: LazyLock<Axes> = LazyLock::new(Axes::default);
        match &self.body {
            Body::Axes(a) => a,
            Body::Pie(_) => &NONE,
        }
    }

    /// A pie's ring; for axes, one of no size.
    pub fn ring(&self) -> Ring {
        match &self.body {
            Body::Pie(r) => *r,
            Body::Axes(_) => Ring::default(),
        }
    }
}

impl Axes {
    /// `(along, across)` as a point: along x and along the values when bars stand, swapped when
    /// they lie across. As the swap is its own inverse, a point gives x and the value back.
    pub fn xy<T>(&self, along: T, across: T) -> (T, T) {
        if self.horizontal { (across, along) } else { (along, across) }
    }

    /// The rect from `along` on x for `along_len`, and from `across` on the values for
    /// `across_len`.
    pub fn rect(&self, along: i32, across: i32, along_len: i32, across_len: i32) -> Rect {
        let ((x, y), (w, h)) = (self.xy(along, across), self.xy(along_len, across_len));
        Rect::new(x, y, w, h)
    }

    /// Where `r` starts along x, and its length there.
    pub fn span(&self, r: Rect) -> (i32, i32) {
        if self.horizontal { (r.y, r.h) } else { (r.x, r.w) }
    }

    /// The part of `r` from `from` along x for `len`, all the way across it.
    pub fn band(&self, r: Rect, from: i32, len: i32) -> Rect {
        if self.horizontal { Rect::new(r.x, from, r.w, len) } else { Rect::new(from, r.y, len, r.h) }
    }
}

impl Chart {
    /// What the plot holds as laid out, while the layout is of the kind shown: none between a
    /// change to or from a pie and the next layout.
    pub(super) fn body(&self) -> Option<&Body> {
        match (&self.layout.body, self.data.kind.has_axes()) {
            (b @ Body::Axes(_), true) | (b @ Body::Pie(_), false) => Some(b),
            _ => None,
        }
    }

    /// Lays the chart out at `w`x`h`.
    pub(super) fn make_layout(&self, ui: &mut Ui, (w, h): (i32, i32)) -> Layout {
        let d = &self.data;
        let (under, over) = self.axis_titles();
        let mut l = Layout { size: (w, h), ..Layout::default() };
        let (pad, gap) = (ui.px(PANE_PAD), ui.px(GAP));
        let tick_h = ui.line_h(TICK_FACE).max(ui.line_h(NUM_FACE));
        let items = self.items();
        let pie = !d.kind.has_axes();
        let legend_on = d.legend_visible && items > 0;
        let heading = legend_on && !pie && items == 1;
        let mut top = gap;
        if !d.title.is_empty() || !self.note().is_empty() || heading {
            l.title = Rect::new(pad, top, (w - 2 * pad).max(0), ui.line_h(Face::Bold));
            top = l.title.bottom() + gap;
            if heading {
                let mut x = pad;
                if !d.title.is_empty() {
                    x += ui.text.measure(&d.title, Face::Bold).ceil() as i32 + ui.px(GAP);
                }
                let side = ui.px(SWATCH);
                let sw = Rect::new(x, l.title.y + (l.title.h - side) / 2, side, side);
                let fx = sw.right() + ui.px(MARK_GAP);
                let fw = self.heading_width(ui);
                l.heading = Some(sw);
                l.figure_at = Rect::new(fx, l.title.y, fw, l.title.h);
            }
        }
        let mut right = w - pad;
        let inline_w = self.inline_width(ui);
        let short = h < ui.px(SHORT_PANE);
        if legend_on && !heading && !pie && (2..=4).contains(&items) && short && inline_w <= w - 2 * pad {
            self.lay_inline(ui, &mut l, pad, top);
            top = l.inline.first().map_or(top, |r| r.1.bottom()) + gap;
        } else if legend_on && !heading && !pie && w >= ui.px(LEGEND_FROM_WIDTH) {
            let lw = self.legend_width(ui, w);
            self.lay_legend(ui, &mut l, Rect::new(w - pad - lw, top, lw, (h - top - pad).max(0)));
            right = l.legend.x - pad;
        }
        if pie {
            self.lay_pie(ui, &mut l, legend_on && w >= ui.px(LEGEND_FROM_WIDTH * 0.75), top);
            return l;
        }
        let mut a = Axes { horizontal: d.kind == ChartKind::Bar, ..Axes::default() };
        if self.end_names_on() {
            // As wide as the longest name in bold (as the series singled out has it), past the
            // mark before it, up to a quarter of the chart.
            let names = (0..items)
                .filter(|&s| !self.is_hidden(s))
                .map(|s| {
                    let label = self.item_label(s);
                    ui.text.measure(&label, LEGEND_FACE).max(ui.text.measure(&label, Face::SmallBold))
                })
                .fold(0f32, f32::max);
            let want = (names.ceil() as i32 + ui.px(END_NAME_INSET + 4.0)).min(w / 4);
            // Not at the cost of the plot: a narrow chart with its legend keeps the room.
            if right - pad - want >= (w * 45 / 100).max(ui.px(240.0)) {
                a.end_names = want;
                right -= want;
            }
        }
        a.bar_values = self.bar_values_fit();
        if a.bar_values && a.horizontal {
            right -= self.widest_bar_value(ui) + gap;
        }
        if !over.is_empty() {
            a.title_over = Rect::new(pad, top, (right - pad).max(0), ui.line_h(Face::Small));
            top = a.title_over.bottom() + ui.px(MARK_GAP);
        }
        if a.bar_values && !a.horizontal {
            top += tick_h;
        }
        // Half a label over the plot, so the top tick's label is not cut.
        top += tick_h / 2;
        let mut bottom = h - gap - tick_h - ui.px(TICK_LEN + 2.0);
        if !under.is_empty() {
            let th = ui.line_h(Face::Small);
            bottom -= th + ui.px(MARK_GAP);
            a.title_under = Rect::new(0, h - gap - th, 0, th);
        }
        let overview = !self.view.zoom.is_empty() && !a.horizontal;
        if overview {
            bottom -= ui.px(OVERVIEW_H + MARK_GAP);
        }
        let plot_h = (bottom - top).max(1);
        if a.horizontal {
            // x down the left side, cut to a third of the chart; the values along the bottom.
            let names = self.cat_names(ui, plot_h);
            let room = names.iter().map(|(_, s)| ui.text.measure(s, TICK_FACE).ceil() as i32).max().unwrap_or(0);
            let cat_w = room.min((right - pad) / 3);
            a.cat_room = cat_w;
            l.plot = Rect::new(pad + cat_w + gap, top, (right - pad - cat_w - gap).max(1), plot_h);
            a.cat_ticks = names;
            let (lo, hi, ticks) = self.value_ticks(l.plot.w / ui.px(72.0).max(1));
            a.val_ticks = ticks;
            a.val = Map { d0: lo, d1: hi, p0: l.plot.x as f64, p1: l.plot.right() as f64, log: self.y_log() };
            a.cat = Map { d0: self.shown.x_range.0, d1: self.shown.x_range.1, p0: l.plot.y as f64, p1: l.plot.bottom() as f64, log: false };
        } else {
            // Names turned under the plot reach further down than a line: laid out again once,
            // with that room taken from the plot.
            let mut extra = 0;
            for _ in 0..2 {
                let plot_h = (bottom - extra - top).max(1);
                let left = if self.panels_on() {
                    a.panels = self.lay_panels(ui, top, plot_h);
                    a.panels.iter().flat_map(|p| &p.ticks).map(|(_, s)| ui.text.measure(s, NUM_FACE).ceil() as i32).max().unwrap_or(0)
                } else {
                    let (lo, hi, ticks) = self.value_ticks(plot_h / ui.px(VALUE_TICK_ROOM).max(1));
                    let left = ticks.iter().map(|(_, s)| ui.text.measure(s, NUM_FACE).ceil() as i32).max().unwrap_or(0);
                    a.val_ticks = ticks;
                    a.val = Map { d0: lo, d1: hi, p0: 0.0, p1: 0.0, log: self.y_log() };
                    left
                } + ui.px(MARK_GAP);
                l.plot = Rect::new(pad + left, top, (right - pad - left).max(1), plot_h);
                a.val.p0 = l.plot.bottom() as f64;
                a.val.p1 = l.plot.y as f64;
                for p in &mut a.panels {
                    p.rect = Rect::new(l.plot.x, p.rect.y, l.plot.w, p.rect.h);
                }
                a.cat = Map { d0: self.shown.x_range.0, d1: self.shown.x_range.1, p0: l.plot.x as f64, p1: l.plot.right() as f64, log: self.x_log() };
                a.cat_ticks = self.x_ticks(ui, &mut a, l.plot, h);
                let need = a.cat_turned - tick_h;
                if need <= extra {
                    break;
                }
                extra = need;
            }
            if let Some(p) = a.panels.first() {
                a.val = p.val;
            }
            if overview {
                let y = l.plot.bottom() + ui.px(TICK_LEN + 2.0) + tick_h.max(a.cat_turned) + ui.px(MARK_GAP);
                a.overview = Rect::new(l.plot.x, y, l.plot.w, ui.px(OVERVIEW_H));
            }
        }
        if self.y_log() && a.panels.is_empty() {
            let room = ui.px(MINOR_ROOM) as f64;
            a.val_minor = match self.axis_ms() {
                Some(ms) => values::minor_log_lines(&a.val, &a.val_ticks, ms, room * FEW_MINOR),
                None => minor_log_lines(&a.val, &a.val_ticks, room),
            };
        }
        a.title_under = Rect::new(l.plot.x, a.title_under.y, l.plot.w, a.title_under.h);
        let under_at = text_rect(ui, a.title_under, &under, true);
        let over_at = text_rect(ui, a.title_over, &over, false);
        (a.x_title_at, a.y_title_at) = a.xy(under_at, over_at);
        l.body = Body::Axes(Box::new(a));
        l
    }

    /// The panels shown, from `top` down `h`: one per series shown from the panels' scroll,
    /// as many as fit at their least height, each with its own value axis.
    fn lay_panels(&self, ui: &mut Ui, top: i32, h: i32) -> Vec<Panel> {
        let shown: Vec<usize> = self.visible_series().collect();
        let pgap = ui.px(PANEL_GAP);
        let fit = ((h + pgap) / (ui.px(PANEL_MIN) + pgap)).max(1) as usize;
        let n = shown.len().min(fit);
        let from = self.view.panel_scroll.min(shown.len() - n);
        let ph = ((h - pgap * (n as i32 - 1)) / n as i32).max(1);
        let name_h = ui.line_h(LEGEND_FACE);
        shown[from..from + n]
            .iter()
            .enumerate()
            .map(|(k, &s)| {
                let rect = Rect::new(0, top + k as i32 * (ph + pgap), 0, ph);
                let room = (ph - name_h).max(1);
                let (lo, hi, ticks) = self.value_ticks_of(self.series_y_extent(s), (room / ui.px(VALUE_TICK_ROOM * 0.8).max(1)).max(2), false);
                let val = Map { d0: lo, d1: hi, p0: rect.bottom() as f64, p1: (rect.y + name_h) as f64, log: self.y_log() };
                Panel { series: s, rect, val, ticks }
            })
            .collect()
    }

    /// Whether the series are named at their lines' ends: two to eight on a line or area chart
    /// standing in one plot, unstacked.
    pub(super) fn end_names_on(&self) -> bool {
        let n = self.visible_series().count();
        self.data.kind.lines() && self.stack() == Stack::Off && !self.panels_on() && (2..=MAX_END_NAMES).contains(&n)
    }

    /// The value axis's ends and ticks for at most `max` ticks.
    fn value_ticks(&self, max: i32) -> (f64, f64, Vec<(f64, String)>) {
        self.value_ticks_of(self.shown.y_range, max, true)
    }

    /// The ends and ticks of a value axis over `(lo, hi)` for at most `max` ticks: steps of 1,
    /// 2 and 5 (on a log axis powers of ten, with 2 and 5 between while they fit), the ends
    /// rounded out to a tick unless the data fixes them (when `fixed` lets it). Stacked to
    /// 100%, they say so. An axis of durations steps in round numbers of a unit ([`values`]).
    fn value_ticks_of(&self, (lo, hi): (f64, f64), max: i32, fixed: bool) -> (f64, f64, Vec<(f64, String)>) {
        let percent = if self.stack() == Stack::Percent { "%" } else { "" };
        let (y_min, y_max) = if fixed { (self.data.y_min, self.data.y_max) } else { (None, None) };
        if let Some(ms) = self.axis_ms() {
            let most = max.max(2) as usize;
            let free = |v: Option<f64>| !v.is_some_and(|v| v.is_finite() && (!self.y_log() || v > 0.0));
            let round = (free(y_min), free(y_max));
            return if self.y_log() { values::log_ticks(lo, hi, most, ms, round) } else { values::ticks(lo, hi, most, ms, round) };
        }
        if self.y_log() {
            let step = axis::log_step(lo, hi, max.max(2) as usize);
            let (down, up) = axis::log_round_out(lo, hi, step);
            let fixed = |v: Option<f64>| v.is_some_and(|v| v.is_finite() && v > 0.0);
            let lo = if fixed(y_min) { lo } else { down };
            let hi = if fixed(y_max) { hi } else { up };
            let ticks = axis::log_labels(lo, hi, step, max.max(2) as usize).into_iter().map(|(v, s)| (v, s + percent)).collect();
            return (lo, hi, ticks);
        }
        let step = axis::nice_step_range(lo, hi, max.max(2) as usize);
        // Rounded out to a tick, where a hair past one is that tick (kept finite near f64::MAX).
        let lo = if y_min.is_some_and(f64::is_finite) {
            lo
        } else {
            let r = (lo / step + 1e-9).floor() * step;
            if r.is_finite() { r } else { lo }
        };
        let hi = if y_max.is_some_and(f64::is_finite) {
            hi
        } else {
            let r = (hi / step - 1e-9).ceil() * step;
            if r.is_finite() { r } else { hi }
        };
        let ticks = ticks_between(lo, hi, step).into_iter().map(|v| (v, tick_label(v, step) + percent)).collect();
        (lo, hi, ticks)
    }

    /// The ticks along x under the plot: round times (in the time zone shown), steps of
    /// numbers whose labels fit (on a log axis powers of ten and what fits between), or the
    /// categories in the range shown, across, cut short or turned as their room allows (see
    /// the module), every second, third… of them only when they do not fit turned either.
    fn x_ticks(&self, ui: &mut Ui, a: &mut Axes, plot: Rect, h: i32) -> Vec<(f64, String)> {
        let width = plot.w as f64;
        let room = ui.px(LABEL_ROOM);
        let (lo, hi) = self.shown.x_range;
        a.cat_turned = 0;
        match &self.data.x {
            XScale::Time { base } => {
                // The round times are those of the wall clock in the zone shown, each put back
                // where it is in UTC with its own offset; one the clocks skip when they go
                // forward (02:00 on the night summer time starts) is no tick.
                let (a, b) = (self.shown(base.saturating_add(lo.ceil() as i64)), self.shown(base.saturating_add(hi.floor() as i64)));
                let step = time_step(a, b, |unit| width / (ui.text.measure(widest_time_label(unit), NUM_FACE) as f64 + room as f64));
                time_ticks(a, b, step)
                    .into_iter()
                    .filter_map(|t| {
                        let utc = self.unshown(t);
                        (self.shown(utc) == t).then(|| ((utc - base) as f64, time_label(t, step)))
                    })
                    .collect()
            }
            XScale::Number => {
                let log = self.x_log();
                let mut n = (plot.w / ui.px(60.0).max(1)).max(2) as usize;
                loop {
                    let ticks: Vec<(f64, String)> = if log {
                        axis::log_labels(lo, hi, axis::log_step(lo, hi, n), n)
                    } else {
                        let step = axis::nice_step_range(lo, hi, n);
                        ticks_between(lo, hi, step).into_iter().map(|v| (v, tick_label(v, step))).collect()
                    };
                    let widest = ticks.iter().map(|(_, s)| ui.text.measure(s, NUM_FACE)).fold(0f32, f32::max);
                    if n <= 2 || (widest + room as f32) * ticks.len() as f32 <= width as f32 {
                        return ticks;
                    }
                    n = n * 2 / 3;
                }
            }
            XScale::Category(_) => {
                let names = self.categories(lo, hi);
                let room = ui.px(CATEGORY_ROOM);
                // A slot's room: under a pixel when there are more categories than columns.
                let slot = a.cat.len(1.0);
                let widest = names.iter().take(500).map(|(_, s)| ui.text.measure(s, TICK_FACE)).fold(0f32, f32::max) as f64;
                let across = slot - room as f64;
                // Across, whole, or cut short while that keeps half of the longest name.
                if across >= widest.min(ui.px(ACROSS_MAX) as f64) || across >= (ui.px(SHORT_LABEL) as f64).max(widest.min(ui.px(ACROSS_MAX) as f64) / 2.0) {
                    a.cat_room = across as i32;
                    return names;
                }
                // Turned: as long as the name up to a cap, each standing in its slot, then every
                // k-th only where the turned names truly collide: k slots as wide as the
                // letters are tall (a line's height less the room above and below them),
                // however narrow a slot is (with no room at all, k is past every name but the
                // ends).
                let line = (ui.line_h(TICK_FACE) as f64 * TURNED_INK).max(1.0);
                a.cat_turned = (widest.ceil() as i32).min(ui.px(TURNED_MAX)).min(h * 2 / 5).max(1);
                a.cat_room = a.cat_turned;
                every_kth(names, (line / slot).ceil().max(1.0) as usize)
            }
        }
    }

    /// The categories in the range shown down a horizontal chart's left side, every k-th
    /// (the first and the last always) when rows are too low for each to have one: x, then
    /// the name.
    fn cat_names(&self, ui: &mut Ui, plot_h: i32) -> Vec<(f64, String)> {
        let (lo, hi) = self.shown.x_range;
        let names = self.categories(lo, hi);
        let span = (hi - lo).max(1e-9);
        // A row's height, under a pixel when there are more categories than rows of pixels: k
        // rows a line and a bit at least (with no room at all, k is past every name but the ends).
        let row = plot_h as f64 * self.slot_width() / span;
        let k = ((ui.line_h(TICK_FACE) as f64 * 1.2) / row).ceil().max(1.0) as usize;
        every_kth(names, k)
    }

    /// The slots' room along x: one for categories, else the least distance between two.
    fn slot_width(&self) -> f64 {
        self.model.slots.as_ref().map_or(1.0, |s| s.width)
    }

    /// Every x a bar stands on from `lo` to `hi`, with its name: the categories, or the slots'
    /// times or numbers. Only those are named: zoomed into a few of 500,000, naming them all
    /// would cost what the zoom saves.
    fn categories(&self, lo: f64, hi: f64) -> Vec<(f64, String)> {
        match &self.data.x {
            XScale::Category(names) => {
                let first = lo.ceil().max(0.0).min(names.len() as f64) as usize;
                let end = (hi.floor() + 1.0).max(0.0).min(names.len() as f64) as usize;
                names[first..end.max(first)].iter().enumerate().map(|(i, n)| ((first + i) as f64, n.clone())).collect()
            }
            _ => {
                let Some(s) = &self.model.slots else { return Vec::new() };
                let (first, end) = (s.xs.partition_point(|&x| x < lo), s.xs.partition_point(|&x| x <= hi));
                s.xs[first..end.max(first)].iter().map(|&x| (x, self.x_short(x))).collect()
            }
        }
    }

    /// The line after the title: the data's note, what the dashed lines of a run with a name
    /// are, then how many points a log axis leaves out.
    pub(super) fn note(&self) -> String {
        let mut note = self.data.note.clone();
        // A run under this one with a name says what its dashed lines are.
        if let Some(name) = self.previous_name() {
            let drawn = self.previous_series();
            let what = match drawn.as_slice() {
                [] => None,
                [one] => Some(format!("Dashed: {one}.")),
                _ => Some(format!("Dashed: each series {name}.")),
            };
            if let Some(what) = what {
                if !note.is_empty() {
                    note.push(' ');
                }
                note.push_str(&what);
            }
        }
        if self.shown.left_out > 0 {
            if !note.is_empty() {
                note.push(' ');
            }
            let n = self.shown.left_out;
            note.push_str(&format!("{n} point{} at 0 or below left out of the log scale.", if n == 1 { "" } else { "s" }));
        }
        note
    }

    /// x's title as drawn: on a time axis, with the time zone it is shown in ("Time (UTC)"
    /// where x has no name, rather than a zone alone).
    pub(super) fn x_title(&self) -> String {
        let t = &self.data.x_title;
        if !matches!(self.data.x, XScale::Time { .. }) {
            return t.clone();
        }
        let zone = if self.local_time() { "local" } else { "UTC" };
        let bare = t.trim_end_matches(" (UTC)").trim_end_matches("(UTC)").trim_end();
        if bare.is_empty() { format!("Time ({zone})") } else { format!("{bare} ({zone})") }
    }

    /// The axes' titles as drawn: under the plot and over it. Bars lie across, so there the
    /// values' title goes under the plot and x's over it, beside the categories.
    pub(super) fn axis_titles(&self) -> (String, String) {
        let d = &self.data;
        if d.kind == ChartKind::Bar { (d.y_title.clone(), self.x_title()) } else { (self.x_title(), d.y_title.clone()) }
    }

    /// What x says in the tooltip, the selection strip and the legend: a time as
    /// [`Chart::format_time`] says it (`3 Dec 18:00`, in the time zone shown), a number, a
    /// category's name.
    pub(super) fn x_label(&self, x: f64) -> String {
        match &self.data.x {
            XScale::Time { base } => self.format_time(base.saturating_add(x.round() as i64)),
            XScale::Number => axis::grouped(x),
            XScale::Category(names) => names.get(x.max(0.0) as usize).cloned().unwrap_or_default(),
        }
    }

    /// What x says in a pill and the legend's header: a time short (`18:00`, or with its day
    /// when the range shown spans days), else as [`Chart::x_label`].
    pub(super) fn x_short(&self, x: f64) -> String {
        match &self.data.x {
            XScale::Time { base } => {
                let at = |v: f64| self.shown(base.saturating_add(v.round() as i64));
                let (lo, hi) = self.shown.x_range;
                if axis::same_day(at(lo), at(hi)) { axis::clock(at(x)) } else { axis::short_time(at(x)) }
            }
            _ => self.x_label(x),
        }
    }

    /// A legend item's name: the series', or a pie slice's x.
    pub(super) fn item_label(&self, item: usize) -> String {
        if !self.data.kind.has_axes() {
            return self.slice_label(item);
        }
        let label = &self.data.series[item].label;
        if label.is_empty() { format!("Series {}", item + 1) } else { label.clone() }
    }
}

/// Where `text` is drawn in `r`: centred when `centre`, else from its left.
fn text_rect(ui: &mut Ui, r: Rect, text: &str, centre: bool) -> Rect {
    if r.is_empty() || text.is_empty() {
        return Rect::default();
    }
    let tw = (ui.text.measure(text, Face::Small).ceil() as i32).min(r.w);
    let x = if centre { r.x + (r.w - tw) / 2 } else { r.x };
    Rect::new(x, r.y, tw, r.h)
}

/// The faint lines of a log axis between its labelled ticks: at 2 to 9 times each power of ten
/// where a decade is at least `room` pixels long, at 2 and 5 where it is two fifths of that,
/// none where it is shorter (they would crowd into a band).
fn minor_log_lines(m: &Map, ticks: &[(f64, String)], room: f64) -> Vec<f64> {
    let (lo, hi) = (m.d0.min(m.d1), m.d0.max(m.d1));
    if !(lo > 0.0 && hi.is_finite() && hi > lo) {
        return Vec::new();
    }
    let decades = hi.log10() - lo.log10();
    let decade = (m.p1 - m.p0).abs() / decades.max(f64::MIN_POSITIVE);
    let steps: &[u32] = if decade >= room {
        &[2, 3, 4, 5, 6, 7, 8, 9]
    } else if decade >= room * FEW_MINOR {
        &[2, 5]
    } else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let first = lo.log10().floor() as i32;
    for e in first..=(hi.log10().ceil() as i32).min(first + 400) {
        let p = 10f64.powi(e);
        for &d in steps {
            let v = f64::from(d) * p;
            if v > lo && v < hi && !ticks.iter().any(|t| (t.0 / v - 1.0).abs() < 1e-9) {
                out.push(v);
            }
        }
    }
    out
}

/// Every `k`-th of `items`, the first and the last always: where the last would stand nearer
/// than `k` to the one before it, it takes that one's place.
pub(super) fn every_kth<T>(items: Vec<T>, k: usize) -> Vec<T> {
    let n = items.len();
    if k <= 1 || n <= 2 {
        return items;
    }
    let mut keep = vec![false; n];
    let mut last = 0;
    for i in (0..n).step_by(k) {
        keep[i] = true;
        last = i;
    }
    if last != n - 1 {
        if last > 0 && n - 1 - last < k {
            keep[last] = false;
        }
        keep[n - 1] = true;
    }
    items.into_iter().zip(keep).filter_map(|(item, kept)| kept.then_some(item)).collect()
}
