//! The result's body when its chart shows: the chart brought up to date as the result shows,
//! the grouping off the window thread taken in, the grid's cursor and the chart's crosshair
//! kept on one row in the split view, and the body drawn, pointed at and held as the chart and
//! the grid share it.

use kvero_core::result::ResultState;
use kvero_core::result::chart::Choice;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::widgets::grid::Cell as GridCell;
use kvero_ui::widgets::{Host, Input, Ui};
use kvero_ui::window::{CursorIcon, MouseButton};

use super::pane::Empty;
use super::{GroupAsk, Key, TabChart, make};
use crate::fmt::thousands;
use crate::layout::ChartPane;
use crate::results::{BACKGROUND_ROWS, ResultView};

impl ResultView {
    /// Brings the chart of this result up to date as it shows in the active tab (`tab` is the
    /// tab's [`TabChart`], `loading_rest` whether the rest of a paused result is being loaded):
    /// whether it shows, and once every row is here, its series, grouped again only when the
    /// rows, the filter's view or the kind changed. Until then it says what it waits for.
    /// Whether it shows differently.
    pub fn sync_chart(&mut self, tab: TabChart, loading_rest: bool) -> bool {
        let ResultView { set, view, chart, .. } = self;
        let was = chart.shown;
        chart.open(tab.clone(), set);
        if !chart.shown {
            return was;
        }
        if !set.is_settled() {
            let rows = thousands(set.rows());
            let wait = if set.state() == ResultState::Paused && !loading_rest { Empty::Paused(rows) } else { Empty::Loading(rows) };
            return chart.say(Some(wait)) || !was;
        }
        let spec = view.made_for();
        let (filter, rows) = if spec.filter.is_empty() { (String::new(), None) } else { (spec.filter.clone(), view.order()) };
        let preferred = Choice { kind: tab.kind, ..tab.columns.clone() };
        let key = Key {
            rows: set.rows(),
            truncated: set.state() == ResultState::Truncated,
            filter,
            choice: chart.choice.clone(),
            preferred: (set.render().is_none() && preferred != Choice::default()).then_some(preferred),
            render: set.render().cloned(),
            every_category: chart.every_category,
        };
        if chart.grouped.as_ref().is_some_and(|g| g.key == key) {
            chart.grouping.forget();
            return !was;
        }
        if chart.grouping.asked(&key) {
            return !was;
        }
        let whole = !chart.knows_palette(&key);
        if set.rows() >= BACKGROUND_ROWS {
            let ask = GroupAsk { key: key.clone(), set: set.clone(), rows: rows.map(<[u32]>::to_vec), whole };
            if chart.grouping.ask(ask) {
                // The chart grouped before shows until the new one is ready.
                if chart.grouped.is_none() {
                    chart.say(Some(Empty::Grouping(thousands(set.rows()))));
                }
                return true;
            }
        }
        let made = make(set, rows, &key.choice, key.preferred.as_ref(), whole);
        chart.grouping.forget();
        chart.take(key, made, set);
        true
    }

    /// Takes in a chart grouped on its thread, or says it could not be grouped: the rows are
    /// not grouped again until the result, its filter or the chart asked for changed. Whether
    /// it shows differently.
    pub(in crate::results) fn poll_chart(&mut self) -> bool {
        let was_waiting = self.chart.grouping.waiting();
        if let Some((key, made)) = self.chart.grouping.take() {
            self.chart.take(key, made, &self.set);
            return true;
        }
        if was_waiting && !self.chart.grouping.waiting() {
            return self.chart.not_grouped(thousands(self.set.rows()));
        }
        false
    }

    /// The grid's cell of the point under the chart's crosshair: its row in display order (in
    /// the sorted or filtered view's place) and its column.
    fn chart_cell(&self) -> Option<GridCell> {
        let (row, col) = self.chart.selected_cell()?;
        Some(GridCell { row: self.view.display_of(row)?, col })
    }

    /// Enter on the chart (or its Open row): the grid's cursor goes on the point's row in the
    /// point's column. The chart alone gives way to the grid, and the tab's results to come
    /// open as grids; over the grid (the split view) it stays, and the grid takes the keys.
    /// Whether there was a point.
    pub fn chart_to_grid(&mut self) -> bool {
        let cell = self.chart_cell();
        self.chart.to_grid = cell;
        if self.chart.split {
            self.chart.grid_keys = cell.is_some();
        } else {
            self.chart.show(false);
        }
        cell.is_some()
    }

    /// In the split view, the grid's cursor follows the chart's crosshair as a key or a click
    /// moves it: the row of the point picked shows under the chart. Whether it moves.
    pub fn grid_follows_chart(&mut self) -> bool {
        if !(self.chart.shown && self.chart.split) {
            return false;
        }
        let Some(cell) = self.chart_cell() else { return false };
        if self.grid.cursor() == cell {
            return false;
        }
        self.chart.to_grid = Some(cell);
        true
    }

    /// In the split view, the chart's crosshair follows the grid's cursor as a key or a click
    /// moves it: on the point of the cursor's row (in its column's series, where it has one).
    /// Whether it moved.
    pub fn chart_follows_grid(&mut self) -> bool {
        if !(self.chart.shown && self.chart.split) {
            return false;
        }
        let cur = self.grid.cursor();
        let Some(row) = self.row_at(cur.row) else { return false };
        let Some(p) = self.chart.point_of_cell(row, cur.col) else { return false };
        if self.chart.widget.cursor_point() == Some(p) {
            return false;
        }
        self.chart.widget.select(p)
    }

    /// Draws the result's body: the chart's pane in `chart` where it shows, and the grid in
    /// `grid_r` where it shows (the grid's place, or under the chart in the split view), with
    /// the cursor put where Enter on the chart asked, and its times as they read now. The part
    /// with the keys is drawn focused.
    pub fn draw_body(&mut self, c: &mut Canvas, ui: &mut Ui, chart: Rect, grid_r: Rect, focused: bool) {
        if self.chart.shown {
            let keys = self.chart.has_keys();
            self.chart.draw(c, ui, chart, focused && keys);
            if !self.chart.split {
                return;
            }
        }
        let to = self.chart.to_grid.take();
        let keys = !self.chart.has_keys();
        self.sync_times(ui.text);
        let (grid, src) = self.grid_and_source();
        grid.focused = focused && keys;
        if let Some(cell) = to {
            // The grid learns its rows (filtered while the chart showed) as it draws; then the
            // cursor goes to the cell, and it is drawn again to show it there.
            grid.draw(c, ui, grid_r, &src);
            grid.select_cell(cell, ui.now);
        }
        grid.draw(c, ui, grid_r, &src);
    }

    /// Whether (x, y) is over the chart's pane: anywhere in the body while the chart shows
    /// alone, its top over the grid in the split view.
    pub fn over_chart(&self, x: f64, y: f64) -> bool {
        self.chart.shown && (!self.chart.split || self.chart.pane.rect.contains(x, y))
    }

    /// The pointer's shape over the result's body at (x, y): the chart's (a hand over the
    /// pane's buttons) or the grid's.
    pub fn body_cursor_icon(&self, x: f64, y: f64) -> CursorIcon {
        let chart = self.chart.shown && self.chart.widget.dragging();
        let grid = self.chart.pane() != ChartPane::Alone && self.grid.held();
        if chart || (!grid && self.over_chart(x, y)) {
            if self.chart.pane.hit(x, y).is_some() {
                return CursorIcon::Pointer;
            }
            self.chart.cursor_icon(x, y)
        } else {
            self.grid.cursor_icon()
        }
    }

    /// Whether the body holds a press it took, the grid's or a zoom dragged over the chart: its
    /// drag follows the pointer wherever it goes, and the release ends it.
    pub fn body_held(&self) -> bool {
        (self.chart.shown && self.chart.widget.dragging()) || (self.chart.pane() != ChartPane::Alone && self.grid.held())
    }

    /// The press the body holds lost its release (it went to another window): a press came
    /// while it held. A zoom being dragged ends without zooming, the grid's drag where it got
    /// to, by a release off the grid, which sorts by nothing.
    pub fn end_hold(&mut self, ui: &mut Ui, host: &mut dyn Host) {
        self.chart.widget.cancel_drag();
        if self.grid.held() {
            let (grid, src) = self.grid_and_source();
            grid.handle(ui, host, &Input::Release { x: -1.0, y: -1.0, button: MouseButton::Left }, &src);
        }
    }
}
