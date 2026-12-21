//! The chart view of a result (PLAN-APPINSIGHTS section 7): F4 shows a result set as a chart in
//! the place of its grid, for every engine. Core's `result::chart` says what is drawn (which
//! column is x, which are y, how the rows group into series, what a KQL `render` asks for); this
//! module hands that to the chart widget, keeps which result row each point came from (Enter
//! puts the grid's cursor on it, F3 shows its cell) and copies the chart's data as TSV.
//!
//! A chart draws a fully loaded result only, as sort and filter do: the rows the grid's filter
//! lets through, in the order of x, whatever the grid's sort. The rows are grouped into series
//! once, when the chart opens on a loaded result, its kind changes or the filter's view does
//! ([`ResultView::sync_chart`]), never per arriving chunk or per frame; a large result is
//! grouped on a thread of its own, as a large sort is.
//!
//! What a result shows is its own while the tab is open: whether the chart shows, the kind and
//! stacking picked in the chart's menu, its log scale for y, its zoom and the series shown
//! ([`ChartView`]). The tab keeps two things for the results to come ([`TabChart`]): whether
//! they open as charts, and the kind last picked, which the session keeps.
//!
//! A series keeps its colour when the filter leaves others out: the colours go by the legend's
//! names in the whole result ([`Palette`]), learnt from the chart of every row, or grouped once
//! beside the filtered chart when that was never drawn.
//!
//! The chart shows in the grid's place or over the grid (the split view, [`ChartPane`]); its
//! pane holds the selection strip under the plot, or in the chart's place why there is none
//! and what leads on ([`pane`]). The chart setup picks its columns ([`setup`]).
//!
//! Many small categories of columns, bars or a pie's slices fold into one "Other" as the chart
//! is drawn, by the room the plot has ([`fold_top`]); the chart's menu shows every category again.
//!
//! This file holds [`ChartView`] and its grouping. Around it: `body`, the result's body as the
//! chart and the grid share it ([`ResultView::sync_chart`] and the cursor links); `data`, core's
//! chart as the widget's data ([`data_of`]); and `tsv`, the data as TSV ([`chart_tsv`]). Where a
//! SQL statement's chart hint stands is core's ([`Hints`](core_chart::Hints)).

mod body;
mod data;
pub mod pane;
pub mod setup;
pub mod shifted;
#[cfg(test)]
mod tests;
mod tsv;

use std::collections::HashMap;
use std::iter::once;

use kvero_core::driver::{AbsoluteRange, Column, UtcTime};
use kvero_core::result::ResultSet;
use kvero_core::result::chart::{self as core_chart, Choice, Fold, Kind, NO_ROW, Stacking, TICKS_PER_SECOND, UNIX_EPOCH_TICKS, XKind};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::widgets::chart::{Chart, ChartAction, ChartData, PointRef};
use kvero_ui::widgets::grid::Cell as GridCell;
use kvero_ui::widgets::{Host, Input, Reply, Ui};
use kvero_ui::window::CursorIcon;

use crate::fmt::thousands;
use crate::latest::{Latest, Threads};
use crate::layout::ChartPane;
use pane::{Empty, Pane, PaneHit, Picked};
use shifted::Shift;

pub use data::data_of;
pub use tsv::{TSV_CELLS, TooLarge, chart_tsv};

/// What filtering a result by a series or a category of its chart looks for: `value`, which
/// cells of `column` hold as the grid shows them ([`ChartView::filter_target`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterTarget {
    pub column: String,
    pub value: String,
}

/// What a result's chart leaves for the result of the same statement in the next run, to compare
/// with ([`ChartView::for_next_run`]): its chart of every row, before folding, and the names of
/// its result's columns. Only the points, not the result: a re-run does not keep the whole
/// result before it alive.
#[derive(Clone, Debug)]
pub struct Before {
    chart: core_chart::Chart,
    columns: Vec<String>,
}

/// What a tab keeps for the charts of its results to come.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabChart {
    /// Its results open as charts: the chart showed when the user last chose (F4, Esc, Enter or
    /// the chart's menu).
    pub on: bool,
    /// The kind last picked in the chart's menu, tried first for a result without a render hint
    /// or a pick of its own; one that does not fit draws the default kind. Kept in the session.
    pub kind: Option<Kind>,
    /// The charts show over their grids (Split in the result strip), not in their place: as
    /// `on`, what the user chose last.
    pub split: bool,
    /// The columns, combining and running total last picked in the chart setup, tried first as
    /// the kind is (its kind, stacking and order are not used). Kept in the session.
    pub columns: Choice,
}

/// One result's chart: whether it shows, what the user picked for it, the widget, and the series
/// its rows were grouped into.
#[derive(Default)]
pub struct ChartView {
    /// The chart shows in the place of the grid.
    shown: bool,
    /// It shows over the grid (the split view), not in its place.
    split: bool,
    /// In the split view, the grid has the keys (it was clicked, or Enter put its cursor on a
    /// point's row), not the chart.
    grid_keys: bool,
    /// Why the pane shows no chart, while it does not: what the widget's message says, with
    /// the buttons that lead on.
    empty: Option<Empty>,
    /// The pane around the plot as last drawn: its buttons.
    pane: Pane,
    /// The kind and stacking picked in the chart's menu for this result.
    choice: Choice,
    /// The user showed or left the chart, or picked from its menu: neither the tab nor a render
    /// hint that comes later decides any more.
    by_user: bool,
    /// The result showed once in the active tab, and the tab's [`TabChart::on`] was taken.
    opened: bool,
    /// The result's render hint was taken.
    hinted: bool,
    widget: Chart,
    /// The chart's menu's log scale for y, over what the render hint asks; None to follow it.
    log_y: Option<bool>,
    /// The strip's Panels chip, over what the render hint asks; None to follow it.
    panels: Option<bool>,
    /// The chart's menu asked for every category: none is folded into Other.
    every_category: bool,
    /// The chart of the run before of the same statement, which "Compare with the run before"
    /// draws under this one.
    before: Option<Before>,
    /// The run before is drawn under the chart.
    compare: bool,
    /// The chart of the same block run over the range a day or a week before, drawn under this
    /// one in place of the run before ([`ChartView::set_shifted`]); its times are moved
    /// forward onto this one's.
    shifted: Option<(Shift, Before)>,
    /// The pane's size as last drawn, in logical pixels, which decides how many categories fit
    /// ([`fold_top`]); (0, 0) before it was drawn.
    room: (i32, i32),
    /// What the rows were last grouped into, and for what; None before the result was loaded
    /// and grouped.
    grouped: Option<Grouped>,
    /// The legend's names in the whole result, by which the items of a filtered chart take
    /// their colours.
    palette: Option<Palette>,
    /// A large result being grouped on its thread.
    grouping: Grouping,
    /// Where the grid's cursor goes when the grid shows again (Enter on a point): a cell in
    /// display order. The grid learns its rows only as it is drawn, so it is put there then.
    to_grid: Option<GridCell>,
}

/// What a result's chart hands on to the result that runs its block again over its zoom
/// (Alt+Enter, [`ChartView::seed`]): the kind and stacking picked for it and its log scale for
/// y, and whether it showed over its grid. That result shows as this chart, over its whole
/// range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartSeed {
    choice: Choice,
    log_y: Option<bool>,
    panels: Option<bool>,
    /// It showed over its grid.
    split: bool,
}

/// What grouping made for one [`Key`], replaced whole each time the rows are grouped again, so
/// that its parts always belong together: the chart (or why the result gives none), the
/// result's columns as it was drawn, the chart before folding by the room, and what the line
/// above the chart adds to core's notes.
struct Grouped {
    key: Key,
    /// Core's chart as drawn, which knows each point's row, or why the result gives none.
    chart: Result<core_chart::Chart, String>,
    /// The chart of columns or bars over text as grouped, before its small categories were
    /// folded into Other: folded again as the room changes. None for other charts.
    unfolded: Option<core_chart::Chart>,
    /// How many categories the room kept when the chart was folded ([`fold_top`]); None when it
    /// was not folded by the room.
    folded_to: Option<usize>,
    /// The result's columns, as the chart was drawn: the widget's titles and the selection
    /// strip name them.
    columns: Vec<Column>,
    /// What the line above the chart says besides core's notes: that the result stopped early.
    stopped: Option<String>,
}

impl Grouped {
    /// The name of result column `i` as the chart was drawn; empty past the columns.
    fn column_name(&self, i: usize) -> String {
        self.columns.get(i).map(|c| c.name.clone()).unwrap_or_default()
    }
}

/// What a chart was grouped for: when any of it changes, the rows are grouped again.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    rows: u64,
    truncated: bool,
    /// The filter the grid's view was made for: it decides the rows, which the chart draws in
    /// the order of x, so the sort does not count.
    filter: String,
    choice: Choice,
    /// The tab's kind and columns, which count only for a result without a render hint.
    preferred: Option<Choice>,
    /// The result's render hint, which a SQL Server batch's result may take after its rows came.
    render: Option<std::sync::Arc<core_chart::Render>>,
    /// Every category shows, none folded into Other.
    every_category: bool,
}

/// The names of a chart's legend items (its series, or a pie's slices) when it draws every row
/// of the result: the colours go by place in this list, so a filter that leaves a series out
/// changes no other series' colour.
#[derive(Clone, Debug, PartialEq)]
struct Palette {
    /// What the chart of every row was grouped for (its filter empty).
    key: Key,
    kind: Kind,
    names: Vec<String>,
}

/// What grouping made: the chart, and, for a filtered one whose whole result's legend was not
/// known, the kind and legend of the chart of every row; and whether the filter let no row
/// through.
struct Made {
    chart: Result<core_chart::Chart, String>,
    whole: Option<(Kind, Vec<String>)>,
    no_row: bool,
}

/// A large result to group into series on a thread: what for, the result (a copy, which shares
/// its rows), the rows of the grid's view, and whether to group the whole result too.
struct GroupAsk {
    key: Key,
    set: ResultSet,
    rows: Option<Vec<u32>>,
    whole: bool,
}

/// A large result grouped into series on a thread for each ask: grouping has no way to stop,
/// so a newer ask does not wait behind one no longer wanted, whose answer is not taken. It
/// knows what the ask waited for is for, so the same is not asked for again, nor what it
/// could not group.
struct Grouping {
    threads: Latest<GroupAsk, (Key, Made)>,
    /// What the ask waited for groups for.
    key: Option<Key>,
    /// What the last ask that ended without a chart was for.
    failed: Option<Key>,
}

impl Default for Grouping {
    fn default() -> Grouping {
        let threads = Latest::new("chart", Threads::EachAsk, |a: GroupAsk, _: &dyn Fn() -> bool| {
            let made = make(&a.set, a.rows.as_deref(), &a.key.choice, a.key.preferred.as_ref(), a.whole);
            Some((a.key, made))
        });
        Grouping { threads, key: None, failed: None }
    }
}

impl Grouping {
    /// Asks for `ask` in place of what was asked for before. False without a thread: the caller
    /// groups the rows itself.
    fn ask(&mut self, ask: GroupAsk) -> bool {
        let key = ask.key.clone();
        let asked = self.threads.ask(ask);
        self.key = asked.then_some(key);
        self.failed = None;
        asked
    }

    /// Whether the grouping waited for is for `key`, or the last that ended without a chart
    /// was: it is not asked for again until something else was.
    fn asked(&self, key: &Key) -> bool {
        (self.threads.waiting() && self.key.as_ref() == Some(key)) || self.failed.as_ref() == Some(key)
    }

    fn waiting(&self) -> bool {
        self.threads.waiting()
    }

    /// Waits for nothing, and forgets what failed: what shows now was grouped otherwise, or is
    /// not wanted.
    fn forget(&mut self) {
        self.threads.forget();
        self.key = None;
        self.failed = None;
    }

    /// The grouping waited for, once it is ready, with what it is for. When the wait ends
    /// without it, this is `None` and [`Grouping::waiting`] false, and what it was for is not
    /// asked for again at once ([`Grouping::asked`]).
    fn take(&mut self) -> Option<(Key, Made)> {
        let got = self.threads.take();
        if !self.threads.waiting() {
            // A wait that ended now, not one that ended before: the window looks every frame.
            if let Some(key) = self.key.take()
                && got.is_none()
            {
                self.failed = Some(key);
            }
        }
        got
    }
}

impl ChartView {
    /// Whether the chart shows in the place of the grid.
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// The widget, for tests and for what it shows (its message, its data, its picture).
    pub fn widget(&self) -> &Chart {
        &self.widget
    }

    /// The widget, to zoom it and to show its series alone or all again (the chart's menu).
    pub fn widget_mut(&mut self) -> &mut Chart {
        &mut self.widget
    }

    /// The chart's menu: the values on a log scale, or a linear one again, for this result
    /// whatever the render hint asks. Whether it is a log scale now.
    pub fn toggle_log_y(&mut self) -> bool {
        let on = !self.widget.y_log();
        self.log_y = Some(on);
        self.widget.set_y_log(on);
        on
    }

    /// The times a chart over time is zoomed into, in whole seconds: from the second its start
    /// falls in to the one after its end, so every point shown is within, and within the years
    /// 1 to 9999 (the axis pads a time by an hour either side, past them at their ends), which
    /// is what a range as the tab's is read back as from the session and the history. Its end
    /// after its start. None unless x holds times and the chart is zoomed in.
    pub fn zoomed_range(&self) -> Option<AbsoluteRange> {
        let c = self.drawn_chart()?;
        if c.x_kind != XKind::Time || c.kind == Kind::Pie {
            return None;
        }
        let (lo, hi) = self.widget.zoom()?;
        let since_1970 = |x: f64| c.ticks(x).saturating_sub(UNIX_EPOCH_TICKS);
        let start = since_1970(lo.floor()).div_euclid(TICKS_PER_SECOND).clamp(UtcTime::MIN.0, UtcTime::MAX.0 - 1);
        let end = (-(-since_1970(hi.ceil())).div_euclid(TICKS_PER_SECOND)).clamp(start + 1, UtcTime::MAX.0);
        Some(AbsoluteRange { start: UtcTime(start), end: UtcTime(end) })
    }

    /// What was drawn last: core's chart, or why the result gives none; None before the result
    /// was loaded and grouped.
    pub fn built(&self) -> Option<&Result<core_chart::Chart, String>> {
        self.grouped.as_ref().map(|g| &g.chart)
    }

    /// The kind and stacking drawn, once the chart was grouped.
    pub fn drawn(&self) -> Option<(Kind, Stacking)> {
        self.drawn_chart().map(|c| (c.kind, c.stacking))
    }

    /// What was picked for this result in the chart's menu, its strip and its setup.
    pub fn choice(&self) -> &Choice {
        &self.choice
    }

    /// Changes what was picked for this result (the chart setup): the chart shows, drawn
    /// again as the choice says.
    pub fn edit_choice(&mut self, f: impl FnOnce(&mut Choice)) {
        f(&mut self.choice);
        self.show(true);
    }

    /// The strip's Panels chip: one panel per series, or one plot again. Whether panels are on.
    pub fn toggle_panels(&mut self) -> bool {
        let on = !self.widget.panels();
        self.panels = Some(on);
        self.widget.set_panels(on);
        on
    }

    /// Whether the chart could show its series in panels: lines, areas or dots of more than one
    /// series.
    pub fn has_panels(&self) -> bool {
        self.widget.data().series.len() > 1 && self.drawn().is_some_and(|(k, _)| matches!(k, Kind::Time | Kind::Line | Kind::Area | Kind::Scatter))
    }

    /// How many categories are folded into Other (0: none).
    pub fn folded(&self) -> usize {
        self.drawn_chart().map_or(0, |c| c.other)
    }

    /// Whether the chart's menu asked for every category.
    pub fn every_category(&self) -> bool {
        self.every_category
    }

    /// The chart's menu: every category shows, or the small ones fold into Other again.
    pub fn show_every_category(&mut self, on: bool) {
        self.every_category = on;
    }

    /// The chart of the run before of the same statement, to compare with
    /// ([`ChartView::toggle_compare`]).
    pub fn set_before(&mut self, before: Before) {
        self.before = Some(before);
    }

    /// What this chart leaves for the result of the same statement in the next run to compare
    /// with: its chart of every row (none while filtered), before folding. `take` moves it out,
    /// for a result that goes; otherwise it is copied, for one that stays on screen. Taken, the
    /// chart is no longer built for anything, so a next sync builds it again rather than
    /// finding its key unchanged and showing nothing.
    pub fn for_next_run(&mut self, take: bool) -> Option<Before> {
        let whole = self.grouped.as_ref().is_some_and(|g| g.key.filter.is_empty());
        if !whole || self.drawn_chart().is_none() {
            return None;
        }
        let names = |g: &Grouped| g.columns.iter().map(|c| c.name.clone()).collect();
        if take {
            let g = self.grouped.take()?;
            let columns = names(&g);
            let chart = match g.unfolded {
                Some(c) => c,
                None => g.chart.ok()?,
            };
            return Some(Before { chart, columns });
        }
        let g = self.grouped.as_ref()?;
        let chart = g.unfolded.clone().or_else(|| g.chart.as_ref().ok().cloned())?;
        Some(Before { chart, columns: names(g) })
    }

    /// Whether there is a run before to compare with, of the columns drawn now, grouped alike.
    pub fn can_compare(&self) -> bool {
        self.before_data().is_some()
    }

    /// Whether the run before is drawn under the chart.
    pub fn comparing(&self) -> bool {
        self.compare
    }

    /// "Compare with the run before": its chart, of the same columns, is drawn under this one,
    /// or no longer; in place of a comparison with the day or the week before. Whether it is
    /// now.
    pub fn toggle_compare(&mut self) -> bool {
        self.compare = !self.compare && self.can_compare();
        if self.compare {
            self.shifted = None;
        }
        self.compare_again();
        self.compare
    }

    /// The comparison with the day or the week before that is drawn, or would be where its
    /// chart is of the columns drawn now.
    pub fn shifted(&self) -> Option<Shift> {
        self.shifted.as_ref().map(|(shift, _)| *shift)
    }

    /// Draws under this chart the result `set` of its block run over the range `shift`
    /// before, `secs` back ([`Shift::secs_from`]): grouped as this chart was, its times moved
    /// forward by as much onto this one's, in place of the run before. Whether its series show;
    /// why not where it gives no chart.
    pub fn set_shifted(&mut self, shift: Shift, secs: i64, set: &ResultSet) -> Result<bool, String> {
        let g = self.grouped.as_ref().ok_or("the chart is not drawn")?;
        let mut chart = group(set, None, &g.key.choice, g.key.preferred.as_ref())?;
        if chart.x_kind != XKind::Time {
            return Err("its x holds no times".into());
        }
        chart.time_base = chart.time_base.saturating_add(secs * TICKS_PER_SECOND);
        let columns = set.columns().iter().map(|c| c.name.clone()).collect();
        self.shifted = Some((shift, Before { chart, columns }));
        self.compare = false;
        self.compare_again();
        Ok(!self.widget.previous_series().is_empty())
    }

    /// The comparison with the day or the week before is no longer drawn.
    pub fn clear_shifted(&mut self) {
        if self.shifted.take().is_some() {
            self.compare_again();
        }
    }

    /// The chart of the run before as the widget draws it under this one, where it was drawn of
    /// the same x, y and series columns, combined and summed up alike.
    fn before_data(&self) -> Option<ChartData> {
        self.like_drawn(self.before.as_ref()?)
    }

    /// The chart of another run `b` as the widget draws it under this one, where it was drawn
    /// of the same x, y and series columns, combined and summed up alike.
    fn like_drawn(&self, b: &Before) -> Option<ChartData> {
        let (c, g) = (self.drawn_chart()?, self.grouped.as_ref()?);
        let before = |cols: &[usize]| cols.iter().map(|i| b.columns.get(*i).cloned().unwrap_or_default()).collect::<Vec<_>>();
        let now = |cols: &[usize]| cols.iter().map(|i| g.column_name(*i)).collect::<Vec<_>>();
        let alike = b.chart.x_name == c.x_name
            && b.chart.x_kind == c.x_kind
            && (b.chart.kind == Kind::Pie) == (c.kind == Kind::Pie)
            && before(&b.chart.y_columns) == now(&c.y_columns)
            && before(&b.chart.series_columns) == now(&c.series_columns)
            && b.chart.combine == c.combine
            && b.chart.accumulate == c.accumulate;
        alike.then(|| data_of(&b.chart, &[], &[]))
    }

    /// Hands the widget the chart of the run before, or of the day or the week before, or
    /// none.
    fn compare_again(&mut self) {
        if let Some((shift, b)) = &self.shifted {
            let data = self.like_drawn(b);
            return self.widget.set_previous_named(data, Some(shift.name()));
        }
        let previous = if self.compare { self.before_data() } else { None };
        self.widget.set_previous(previous);
    }

    /// Core's chart as drawn, while it shows: what every question about the chart drawn (its
    /// kind, its zoom, its points, its data) asks. None while the pane says why there is none
    /// (loading, no row, no chart).
    pub fn drawn_chart(&self) -> Option<&core_chart::Chart> {
        if self.widget.message().is_some() {
            return None;
        }
        self.grouped.as_ref()?.chart.as_ref().ok()
    }

    /// The result's render hint is another one now: it is taken as one that came with the
    /// result ([`ChartView::open`]), unless the user chose already. What the chart draws follows
    /// it by itself, as the hint is part of what it was grouped for.
    pub fn hint_changed(&mut self) {
        self.hinted = false;
    }

    /// F4, Esc or Enter: the chart shows or the grid does, by the user's choice. A zoom being
    /// dragged over the chart ends: its release goes to the grid now.
    pub fn show(&mut self, on: bool) {
        self.shown = on;
        self.by_user = true;
        self.opened = true;
        self.widget.cancel_drag();
    }

    /// The switch in the result strip: the grid, the chart in its place, or the chart over it.
    /// The chart has the keys as it comes.
    pub fn show_pane(&mut self, pane: ChartPane) {
        match pane {
            ChartPane::None => self.show(false),
            ChartPane::Alone | ChartPane::Split => {
                self.split = pane == ChartPane::Split;
                self.grid_keys = false;
                self.show(true);
            }
        }
    }

    /// How the result shows: its grid, its chart in the grid's place, or both.
    pub fn pane(&self) -> ChartPane {
        match (self.shown, self.split) {
            (false, _) => ChartPane::None,
            (true, false) => ChartPane::Alone,
            (true, true) => ChartPane::Split,
        }
    }

    /// Whether the chart takes the keys: it shows, and in the split view the grid was not
    /// clicked last.
    pub fn has_keys(&self) -> bool {
        self.shown && !(self.split && self.grid_keys)
    }

    /// In the split view, the keys go to the grid (`true`) or the chart. Whether that changed.
    pub fn give_keys_to_grid(&mut self, grid: bool) -> bool {
        let to = grid && self.split;
        std::mem::replace(&mut self.grid_keys, to) != to
    }

    /// Why the pane shows no chart, while it does not.
    pub fn empty(&self) -> Option<&Empty> {
        self.empty.as_ref().filter(|_| self.widget.message().is_some())
    }

    /// The pane's button under (x, y), as last drawn.
    pub fn pane_hit(&self, x: f64, y: f64) -> Option<PaneHit> {
        self.pane.hit(x, y)
    }

    /// Where the pane's button `hit` was drawn, for tests.
    pub fn pane_button(&self, hit: PaneHit) -> Option<Rect> {
        self.pane.button(hit)
    }

    /// The pane's rect, as last drawn.
    pub fn pane_rect(&self) -> Rect {
        self.pane.rect
    }

    /// The pointer moved to (x, y): the pane's button under it is lit. Whether that changed.
    pub fn pane_pointer(&mut self, x: f64, y: f64) -> bool {
        self.pane.pointer_move(x, y)
    }

    /// The range the chart is zoomed into, as the result strip says it: `3 Dec · 08:00–16:00`
    /// over times (in the time zone shown), the first and last category over text, the ends over
    /// numbers. None while not zoomed.
    pub fn zoom_label(&self) -> Option<String> {
        self.drawn_chart()?;
        self.widget.zoom_label()
    }

    /// The point picked (by the keys or a click, not the pointer passing over) as the selection
    /// strip names it: its series, x and value as the chart labels them, the value after its
    /// column's name, and its row (None for Other's, which stands for many).
    pub fn picked(&self, theme: &kvero_ui::theme::Theme) -> Option<Picked> {
        let p = self.widget.cursor_point()?;
        let info = self.widget.describe(p)?;
        let c = self.drawn_chart()?;
        let s = c.series.get(p.series)?;
        let point = s.points.get(p.index)?;
        let y_name = self.grouped.as_ref()?.column_name(s.y_column);
        let value = if point.y.is_none() { "NULL".to_string() } else { info.value.clone() };
        let row = (point.row != NO_ROW).then(|| u64::from(point.row) + 1);
        Some(Picked { color: self.widget.item_color(theme, info.item), series: info.series, x: info.x, value: format!("{y_name} = {value}"), row })
    }

    /// What a filter by the point picked looks for (the selection strip's Filter): see
    /// [`ChartView::filter_target`].
    pub fn picked_filter(&self) -> Option<FilterTarget> {
        let p = self.widget.cursor_point()?;
        self.filter_target(None, Some(p))
    }

    /// The text filtering the result by legend item `item` or by point `point` puts into the
    /// filter (a Ctrl+click, the selection strip's Filter): [`FilterTarget::value`].
    pub fn filter_text(&self, item: Option<usize>, point: Option<PointRef>) -> Option<String> {
        self.filter_target(item, point).map(|t| t.value)
    }

    /// What filtering the result by legend item `item` or by point `point` looks for: one value
    /// that cells of the result hold, and its column. A series named by one column is filtered
    /// by that column's value; a pie's slice, or another point over text x, by its category. None where no one value stands for it: Other, a series named by
    /// several columns or by its y column only, a point over numbers or times.
    pub fn filter_target(&self, item: Option<usize>, point: Option<PointRef>) -> Option<FilterTarget> {
        let (c, g) = (self.drawn_chart()?, self.grouped.as_ref()?);
        let column = |i: usize| g.column_name(i);
        let category = |x: f64| -> Option<FilterTarget> {
            let name = c.categories.get(x as usize)?;
            let other = c.other > 0 && x as usize + 1 == c.categories.len();
            (!other).then(|| FilterTarget { column: column(c.x_column), value: name.clone() })
        };
        // The value of the one column that names series `s`.
        let series = |s: &core_chart::Series| -> Option<FilterTarget> {
            match (c.series_columns.as_slice(), s.values.as_slice()) {
                ([col], [value]) => Some(FilterTarget { column: column(*col), value: value.clone() }),
                _ => None,
            }
        };
        if let Some(p) = point {
            let s = c.series.get(p.series)?;
            let pt = s.points.get(p.index)?;
            let by_series = if c.kind == Kind::Pie { None } else { series(s) };
            return by_series.or_else(|| if c.kind == Kind::Pie || c.x_kind == XKind::Text { category(pt.x) } else { None });
        }
        let item = item?;
        if c.kind == Kind::Pie {
            let mut xs: Vec<f64> = c.series.first()?.points.iter().map(|p| p.x).collect();
            xs.sort_by(f64::total_cmp);
            return category(*xs.get(item)?);
        }
        series(c.series.get(item)?)
    }

    /// The point of result row `row` (and of column `col`, the grid cursor's, where a series
    /// takes its values from it), in core's order, as the widget numbers its points: where the
    /// grid's cursor puts the chart's crosshair in the split view. A row in several series
    /// (several y columns) is found in the column's, else in the first.
    pub fn point_of_cell(&self, row: u64, col: usize) -> Option<PointRef> {
        let c = self.drawn_chart()?;
        let row = u32::try_from(row).ok().filter(|r| *r != NO_ROW)?;
        let mut first = None;
        for (si, s) in c.series.iter().enumerate() {
            if let Some(index) = s.points.iter().position(|p| p.row == row) {
                let p = PointRef { series: si, index };
                if s.y_column == col {
                    return Some(p);
                }
                first = first.or(Some(p));
            }
        }
        first
    }

    /// What the result that runs this one's block again over the zoom takes from this chart
    /// (see [`ChartSeed`]).
    pub fn seed(&self) -> ChartSeed {
        ChartSeed { choice: self.choice.clone(), log_y: self.log_y, panels: self.panels, split: self.split }
    }

    /// Shows as the chart `seed` came from: its kind, stacking and log scale, over the render
    /// hint and the tab's kind.
    pub fn show_as(&mut self, seed: ChartSeed) {
        self.choice = seed.choice;
        self.log_y = seed.log_y;
        self.panels = seed.panels;
        self.split = seed.split;
        self.show(true);
    }

    /// The chart's menu: drawn as `kind`; the chart shows.
    pub fn pick_kind(&mut self, kind: Kind) {
        self.choice.kind = Some(kind);
        self.show(true);
    }

    /// The chart's menu: its series stacked as `stacking`; the chart shows.
    pub fn pick_stacking(&mut self, stacking: Stacking) {
        self.choice.stacking = Some(stacking);
        self.show(true);
    }

    /// Whether a large result is being grouped on its thread.
    pub fn working(&self) -> bool {
        self.grouping.waiting()
    }

    /// The grouping under way is not wanted (the result is kept only to be drawn, stale).
    pub fn stop(&mut self) {
        self.grouping.forget();
    }

    /// The result row and the column of the point under the crosshair (the pointer's, else the
    /// keyboard's): the cell Enter puts the grid's cursor on and the cell viewer shows.
    pub fn selected_cell(&self) -> Option<(u64, usize)> {
        let p = self.widget.selected()?;
        let c = self.drawn_chart()?;
        let s = c.series.get(p.series)?;
        let row = s.points.get(p.index)?.row;
        // Other's point stands for many rows.
        (row != NO_ROW).then_some((u64::from(row), s.y_column))
    }

    /// Takes one input for the chart (its keys, the pointer over it), which the widget handles.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<ChartAction> {
        self.widget.handle(ui, host, input)
    }

    /// The pointer's shape at (x, y): a hand over the legend, which is clicked.
    pub fn cursor_icon(&self, x: f64, y: f64) -> CursorIcon {
        self.widget.cursor_icon(x, y)
    }

    /// The chart's data as TSV for a spreadsheet (see [`chart_tsv`]) and how many rows it has,
    /// or how large it would be past [`TSV_CELLS`]; None without a chart.
    pub fn tsv(&self, header: bool) -> Option<Result<(String, usize), TooLarge>> {
        Some(chart_tsv(self.drawn_chart()?, header))
    }

    /// Draws the chart's pane into `r`: the chart with the selection strip under it, or why
    /// there is no chart and what leads on; `focused` while the chart has the keyboard, which
    /// the legend marks.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, focused: bool) {
        self.draw_in(c, ui, r, focused, true);
    }

    /// As [`ChartView::draw`], without the strip under the plot: for a chart that is a part of
    /// a page, whose own lines say what a click on it does.
    pub fn draw_bare(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, focused: bool) {
        self.draw_in(c, ui, r, focused, false);
    }

    fn draw_in(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, focused: bool, with_strip: bool) {
        self.widget.focused = focused;
        self.pane.begin(r);
        let logical = |v: i32| (v as f32 / ui.scale.max(0.01)) as i32;
        self.room = (logical(r.w), logical(r.h));
        self.refold();
        if let Some(empty) = self.empty.as_ref().filter(|_| self.widget.message().is_some()) {
            // The widget learns where it is, for the pointer, though the pane draws in its place.
            self.widget.draw(c, ui, Rect::new(r.x, r.y, r.w, 0));
            return self.pane.draw_empty(c, ui, r, empty);
        }
        let drawn = self.widget.message().is_none() && !self.widget.data().series.is_empty();
        let strip = if drawn && with_strip { Pane::strip_height(ui, r) } else { 0 };
        self.widget.draw(c, ui, Rect::new(r.x, r.y, r.w, r.h - strip));
        if strip > 0 {
            let picked = self.picked(ui.theme);
            let alone = picked.is_some() && self.widget.alone_item().is_some() && self.widget.alone_item() == self.widget.focus_item();
            let filter = self.picked_filter();
            let kind = self.drawn().map(|d| d.0);
            self.pane.draw_strip(c, ui, Rect::new(r.x, r.bottom() - strip, r.w, strip), kind, picked.as_ref(), alone, filter.as_ref());
        }
    }

    /// Shows why there is no chart in its place, or the chart again with None. Whether that
    /// changed what shows.
    fn say(&mut self, empty: Option<Empty>) -> bool {
        let message = empty.as_ref().map(Empty::message);
        if self.widget.message() == message.as_deref() && self.empty == empty {
            return false;
        }
        self.widget.set_message(message);
        self.empty = empty;
        true
    }

    /// As the result shows in the active tab: the first time, the tab's charts open it; and a
    /// render hint, once there, opens it as its chart, unless the user chose already. A hint
    /// asking for a table shows the grid.
    fn open(&mut self, tab: TabChart, set: &ResultSet) {
        if !self.opened {
            self.opened = true;
            if !self.by_user && tab.on {
                self.shown = true;
                self.split = tab.split;
            }
        }
        if !self.hinted
            && !self.by_user
            && let Some(hint) = set.render()
        {
            self.hinted = true;
            self.shown = hint.kind() != Some(Kind::Table);
        }
    }

    /// Grouping `rows` rows on the thread ended without a chart: the pane says so in place of
    /// the chart, which was for other rows. Whether that changed what shows.
    fn not_grouped(&mut self, rows: String) -> bool {
        self.grouped = None;
        self.widget.set_data(ChartData::default());
        self.say(Some(Empty::NotGrouped(rows)))
    }

    /// The whole result's legend is known for `key` (whatever its filter).
    fn knows_palette(&self, key: &Key) -> bool {
        self.palette.as_ref().is_some_and(|p| p.key == Key { filter: String::new(), ..key.clone() })
    }

    /// Takes what grouping made for `key` of `set`: the widget shows the chart, its items in
    /// the colours of their places in the whole result, its small categories folded into Other
    /// (a pie's now, columns' and bars' as the room asks, [`ChartView::refold`]), or says why
    /// there is none and which kinds would draw. A filter that lets no row through (for a
    /// moment, as it is typed) leaves the widget what it drew, with its zoom, behind a line
    /// saying so: a zoom stays over the filter.
    fn take(&mut self, key: Key, made: Made, set: &ResultSet) {
        let whole = Key { filter: String::new(), ..key.clone() };
        if let Some((kind, names)) = made.whole {
            self.palette = Some(Palette { key: whole.clone(), kind, names });
        }
        let stopped = key.truncated.then(|| format!("The result stopped early: the chart draws the {} rows that came.", thousands(set.rows())));
        let mut g = Grouped { key, chart: made.chart, unfolded: None, folded_to: None, columns: set.columns().to_vec(), stopped };
        let mut show = false;
        match &mut g.chart {
            Ok(_) if made.no_row => {
                self.say(Some(Empty::NoRow));
            }
            Ok(c) => {
                if g.key.filter.is_empty() {
                    self.palette = Some(Palette { key: whole.clone(), kind: c.kind, names: legend_names(c) });
                }
                if !g.key.every_category {
                    if c.kind == Kind::Pie {
                        core_chart::fold_other(c, Fold::Share(SLICE_LEAST));
                    } else if matches!(c.kind, Kind::Column | Kind::Bar) && c.x_kind == XKind::Text && !c.accumulate && c.categories.len() > 3 {
                        g.unfolded = Some(c.clone());
                        g.folded_to = fold_top(c, self.room);
                        if let Some(top) = g.folded_to {
                            core_chart::fold_other(c, Fold::Top(top));
                        }
                    }
                }
                show = true;
            }
            Err(e) => {
                self.widget.set_data(ChartData::default());
                let kinds = core_chart::fits(set, &self.choice).into_iter().filter(|(_, fit)| fit.is_ok()).map(|(k, _)| k).take(2).collect();
                self.say(Some(Empty::NoChart { why: e.clone(), kinds }));
            }
        }
        self.grouped = Some(g);
        if show {
            self.show_built();
        }
        if self.compare || self.shifted.is_some() {
            self.compare_again();
        }
    }

    /// Hands the widget the chart built: its data with the notes, the colours of the whole
    /// result's legend, and the log scale and panels picked for this result.
    fn show_built(&mut self) {
        let Some(g) = &self.grouped else { return };
        let Ok(c) = &g.chart else { return };
        let mut more: Vec<String> = g.stopped.iter().cloned().collect();
        if c.other > 0 {
            more.push(format!("{} small categories are in Other: the chart's menu shows every one.", thousands(c.other as u64)));
        }
        let mut data = data_of(c, &g.columns, &more);
        let whole = Key { filter: String::new(), ..g.key.clone() };
        if let Some(p) = self.palette.as_ref().filter(|p| p.key == whole && p.kind == c.kind) {
            data.colors = colors(&legend_names(c), &p.names);
        }
        if let Some(on) = self.log_y {
            data.y_log = on;
        }
        if let Some(on) = self.panels {
            data.panels = on;
        }
        self.widget.set_data(data);
        self.empty = None;
    }

    /// Folds the columns or bars over text into Other again when the room has changed enough
    /// to keep another number of them ([`fold_top`]); a chart not folded before the room was
    /// known is folded once it is.
    fn refold(&mut self) {
        if self.drawn_chart().is_none() {
            return;
        }
        let Some(g) = &mut self.grouped else { return };
        let Some(unfolded) = &g.unfolded else { return };
        let top = fold_top(unfolded, self.room);
        if top == g.folded_to {
            return;
        }
        let mut c = unfolded.clone();
        if let Some(top) = top {
            core_chart::fold_other(&mut c, Fold::Top(top));
        }
        g.folded_to = top;
        g.chart = Ok(c);
        self.show_built();
        if self.compare || self.shifted.is_some() {
            self.compare_again();
        }
    }
}

/// The room a category takes at the least, logical pixels: columns or bars narrower than this
/// fold into Other.
const SLOT_LEAST: i32 = 4;

/// The share of the whole a pie's slice has at the least: smaller ones fold into Other.
const SLICE_LEAST: f64 = 0.015;

/// How many categories of the columns or bars `c` keep beside Other in a pane of `room`
/// (logical width and height): as many as fit at [`SLOT_LEAST`] pixels each, rounded down to
/// one of 2, 3, 4, 6, 8, 12, 16 … so that resizing the window folds again only now and then.
/// None where every category fits, and while the room is not known (the pane was not drawn).
fn fold_top(c: &core_chart::Chart, room: (i32, i32)) -> Option<usize> {
    let along = if c.kind == Kind::Bar { room.1 } else { room.0 };
    if along <= 0 {
        return None;
    }
    let fit = ((along / SLOT_LEAST) as usize).saturating_sub(1).max(2);
    let top = if fit < 3 {
        2
    } else {
        let p = 1usize << (usize::BITS - 1 - fit.leading_zeros());
        if fit >= p + p / 2 { p + p / 2 } else { p }
    };
    // Other takes a slot of its own, and folding one category into it gains nothing.
    (c.categories.len() > top + 1).then_some(top)
}

/// Groups the rows of `set` (`rows`, None for all) as `choice` and the result's render hint
/// ask; without either, the tab's `preferred` kind and columns are tried first, and what the
/// rules infer drawn when they do not fit. With `whole`, for a filtered chart, the legend of the
/// chart of every row too.
fn make(set: &ResultSet, rows: Option<&[u32]>, choice: &Choice, preferred: Option<&Choice>, whole: bool) -> Made {
    let chart = group(set, rows, choice, preferred);
    let whole = (whole && rows.is_some()).then(|| group(set, None, choice, preferred).ok()).flatten().map(|c| (c.kind, legend_names(&c)));
    Made { chart, whole, no_row: rows.is_some_and(<[u32]>::is_empty) }
}

/// See [`make`]: what the user picked for the result, then what the tab prefers where the user
/// picked nothing: its kind with its columns, else its kind alone (the columns of another
/// result need not be this one's), else neither.
fn group(set: &ResultSet, rows: Option<&[u32]>, choice: &Choice, preferred: Option<&Choice>) -> Result<core_chart::Chart, String> {
    if let Some(p) = preferred {
        let kind = Choice { kind: choice.kind.or(p.kind), ..choice.clone() };
        let merged = Choice {
            x_column: choice.x_column.clone().or_else(|| p.x_column.clone()),
            y_columns: choice.y_columns.clone().or_else(|| p.y_columns.clone()),
            series: choice.series.clone().or_else(|| p.series.clone()),
            accumulate: choice.accumulate.or(p.accumulate),
            combine: choice.combine.or(p.combine),
            ..kind.clone()
        };
        let kind = (kind != merged).then_some(kind);
        for c in once(merged).chain(kind).filter(|c| c != choice) {
            if let Ok(chart) = core_chart::build(set, rows, c) {
                return Ok(chart);
            }
        }
    }
    core_chart::build(set, rows, choice.clone())
}

/// The names of the legend's items of core's chart `c` as the widget lists them: the series,
/// or a pie's slices in the order of x.
fn legend_names(c: &core_chart::Chart) -> Vec<String> {
    if c.kind != Kind::Pie {
        return c.series.iter().map(|s| s.name.clone()).collect();
    }
    let mut xs: Vec<f64> = c.series.first().map(|s| s.points.iter().map(|p| p.x).collect()).unwrap_or_default();
    xs.sort_by(f64::total_cmp);
    xs.iter().map(|&x| c.categories.get(x as usize).cloned().unwrap_or_default()).collect()
}

/// The palette's colour of each of `names`: its first place among `palette`, the legend of the
/// whole result; a name not there takes the places after it, in turn. Looked up by name, not
/// searched for: a result whose text column holds a value per row has as many series (or a
/// pie as many slices) as rows, and a search per item would hold the window for seconds.
pub(crate) fn colors(names: &[String], palette: &[String]) -> Vec<usize> {
    let mut first: HashMap<&str, usize> = HashMap::with_capacity(palette.len());
    for (i, p) in palette.iter().enumerate() {
        first.entry(p.as_str()).or_insert(i);
    }
    let mut after = palette.len();
    names
        .iter()
        .map(|n| {
            first.get(n.as_str()).copied().unwrap_or_else(|| {
                after += 1;
                after - 1
            })
        })
        .collect()
}
