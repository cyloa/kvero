//! The results pane of a query tab: one grid per result set over core's [`ResultSet`], the
//! messages of the run ([`messages`]), and the strip of sub-tabs that switches between them
//! ([`strip`]). A result's tab is named after the table its statement reads first ("orders",
//! "orders (2)" for a second one in the same run, "Result 3" when there is none), its row count
//! after it, dimmed. F4 shows a result as a chart in the place of its grid ([`chart`]). A row
//! opens under itself to show its columns, and inside a JSON column its members ([`details`]).
//! Times with an offset line up their fractions of a second, and show in local time when asked
//! ([`times`]): in the grid's cells only.

pub mod chart;
pub mod details;
pub mod messages;
pub mod strip;
pub mod times;
mod view;

use std::fmt::Write as _;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use kvero_core::driver::{Engine, RunRange};
use kvero_core::export::{RowFormat, copy_selection, try_copy_selection};
use kvero_core::query::first_table;
use kvero_core::result::{ResultSet, ResultState};
use kvero_core::value::number;
use kvero_core::value::{Cell, write_display};
use kvero_engine::RunId;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{BAR_FIELD_INSET, BAR_FIELD_MIN_WIDTH, BAR_PAD, Bar, CLOSE_SIZE, PANE_PAD};
use kvero_ui::text::Face;
use kvero_ui::widgets::grid::{Align, CELL_BYTES, CellKind, DetailLine, Grid, GridSource};
use kvero_ui::widgets::textfield::TextField;
use kvero_ui::widgets::{Host, Ui};

use crate::fmt::thousands;
use crate::tab::ProfileMark;
pub use messages::{Excerpt, MessageLine, Messages};
pub use strip::ResultTabs;
pub use view::Asked;
use view::ViewState;

/// A result set as the grid reads it: in its own order, or through a view (`order`, display row
/// to result row) when it is sorted or filtered; its times as `times` shows them, else as sent.
pub struct SetSource<'a> {
    pub set: &'a ResultSet,
    pub order: Option<&'a [u32]>,
    pub sort: Option<(usize, bool)>,
    pub times: Option<&'a times::Times>,
}

impl<'a> SetSource<'a> {
    /// The set in its own order, every value as sent.
    pub fn plain(set: &'a ResultSet) -> SetSource<'a> {
        SetSource { set, order: None, sort: None, times: None }
    }

    /// The result row shown at display row `display`.
    fn row(&self, display: u64) -> Option<u64> {
        view::row_at(self.order, display, self.set.rows())
    }
}

impl GridSource for SetSource<'_> {
    fn row_count(&self) -> u64 {
        match self.order {
            Some(o) => o.len() as u64,
            None => self.set.rows(),
        }
    }

    fn column_count(&self) -> usize {
        self.set.columns().len()
    }

    fn column_name(&self, col: usize) -> &str {
        &self.set.columns()[col].name
    }

    fn column_align(&self, col: usize) -> Align {
        if self.set.columns()[col].kind.is_numeric() { Align::Right } else { Align::Left }
    }

    /// A column that is no number by its type (SQLite gives a computed one none) has its numbers
    /// at the right all the same, each for itself: its head stands over the first value there is.
    /// Only the first rows are looked at, in the result's own order, and rows are only ever added
    /// after them: more rows, a sort or a filter never move the head.
    fn head_align(&self, col: usize) -> Align {
        let kind = self.set.columns()[col].kind;
        let first = || (0..HEAD_ROWS.min(self.set.rows())).filter_map(|row| self.set.cell(row, col)).find(|c| !matches!(c, Cell::Null));
        if kind.is_numeric() || first().is_some_and(|c| number(kind, c).is_some()) { Align::Right } else { Align::Left }
    }

    /// The type as the source names it; for times shown in local time, saying so.
    fn column_type(&self, col: usize) -> &str {
        let ty = &self.set.columns()[col].type_name;
        self.times.map_or(ty, |t| t.column_type(col, ty))
    }

    fn look(&self) -> u64 {
        self.times.map_or(0, times::Times::look)
    }

    fn column_sort(&self, col: usize) -> Option<bool> {
        self.sort.filter(|(c, _)| *c == col).map(|(_, desc)| desc)
    }

    /// A cell's text and kind ([`cell_text`]). A column of numbers aligns right as a whole
    /// ([`Self::column_align`]), also where a cell of it is no number (`$5.00`). A time with an
    /// offset as [`times`] shows it: here alone, as the row's details and what reads the cells
    /// (copy, export, the filter) keep it as sent.
    fn cell(&self, row: u64, col: usize, out: &mut String) -> CellKind {
        let Some(row) = self.row(row) else { return CellKind::Null };
        if let Some(times) = self.times
            && let Some(Cell::Text(t)) = self.set.cell(row, col)
            && times.write(col, t, out)
        {
            return CellKind::Text;
        }
        cell_text(self.set, row, col, out)
    }

    /// The row's columns, and the members of the JSON one holds ([`details::nodes`]).
    fn details(&self, row: u64, out: &mut Vec<DetailLine>) {
        if let Some(row) = self.row(row) {
            out.extend(details::nodes(self.set, row).into_iter().map(|n| n.line));
        }
    }
}

/// The rows [`SetSource::head_align`] looks for a column's first value in: few enough to look at
/// for every frame, and all of the first page of any result.
const HEAD_ROWS: u64 = 200;

/// The text of cell (`row`, `col`) of `set` (a row of its own order) as the grid shows it, into
/// `out`, and its kind: a number is what core's [`number`] says is one, which sorts and exports
/// as a number too; binary is hex, cut, with its length after it.
pub fn cell_text(set: &ResultSet, row: u64, col: usize, out: &mut String) -> CellKind {
    let Some(cell) = set.cell(row, col) else { return CellKind::Null };
    match cell {
        Cell::Null => CellKind::Null,
        Cell::Bytes(b) => {
            // Hex, cut to what a cell shows, and the length, which the cut hides: after a
            // space, which the grid draws it from in a small, faint face of its own.
            write_display(cell, out, 2 + 2 * 32);
            let _ = write!(out, " {} byte{}", b.len(), if b.len() == 1 { "" } else { "s" });
            CellKind::Binary
        }
        _ => {
            write_display(cell, out, CELL_BYTES);
            if number(set.columns()[col].kind, cell).is_some() { CellKind::Number } else { CellKind::Text }
        }
    }
}

/// Results of at least this many rows are sorted, filtered and charted on a thread of their own,
/// and a filter being typed waits for a pause in the typing: on the window's thread a sort or a
/// scan of every cell would freeze it. Smaller ones are done at once.
pub const BACKGROUND_ROWS: u64 = 50_000;

/// Names one [`ResultView`] for as long as it lives, also once it is stale, as the engine names
/// its result set: the run it came from, and its place among that run's result sets. What a
/// menu or a dialog was opened on is found again by it, and a result put in its place does not
/// answer to it; so are the late events of a run that is no longer the tab's current one
/// (what the schema says of its columns, an MCP tab's earlier results). Its index among the
/// tab's results does not do: a run clears them, and an MCP tab drops its oldest, which moves
/// the others. The application numbers its runs once each, so no two results share a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResultKey {
    pub run: RunId,
    /// Its place among the run's result sets, from 0.
    pub set: u32,
}

/// What a result came from, and what follows from that: its key, the statement it came from and
/// the SQL that gives it again, its name on its sub-tab and its place in the editor, the time
/// range its run was sent with, whether the tab's profile still connects where it came from,
/// and the database its session was in. The tab works it out as the result's columns come, all at once, and works it out again
/// for the results of a SQL Server batch that turns out to have one statement per result
/// ([`ResultView::narrow`]).
pub struct ResultOrigin {
    pub key: ResultKey,
    pub sql: String,
    pub rerun: Option<String>,
    pub name: String,
    pub source: Option<(Range<usize>, u64)>,
    pub range: Option<RunRange>,
    pub profile: ProfileMark,
    pub database: Option<String>,
}

/// One result set of a run, with its grid and the statement that produced it. A fully loaded
/// result can be sorted by a column and filtered by what is typed; the grid then shows a view
/// of it, and selection, copy, the cell viewer and export of the loaded rows all go by the view.
pub struct ResultView {
    pub set: ResultSet,
    pub grid: Grid,
    /// The SQL the result came from: its statement, or for SQL Server the batch when it cannot
    /// be told which of the batch's statements made it.
    pub sql: String,
    /// SQL whose first result set is this one, which a pin or a full export can run again;
    /// `None` when there is none (a later result set of a batch or procedure).
    pub rerun: Option<String>,
    /// The sub-tab's name (see the module).
    pub name: String,
    /// Where the statement is in the editor: its bytes, and the editor's text version they
    /// are good for (the version the run was sent from).
    pub source: Option<(Range<usize>, u64)>,
    /// Why the result stopped early, as the engine says (the memory budget).
    pub note: Option<String>,
    /// The filter as typed (rows where any cell contains it, ignoring case).
    pub filter: TextField,
    /// Ctrl+F opened the filter: it shows and has the keyboard though it is empty, until it is
    /// closed, left, or typed into.
    pub filter_asked: bool,
    /// The sort and filter as asked for, and the view the grid shows for them ([`view`]).
    view: ViewState,
    /// Whether the tab's profile changed where or how it connects after this result came
    /// (another database file, host, user, …), for now or for good. The rows stay to be read,
    /// but a pin or a full export does not run the SQL again then: that would read from the new
    /// place, not the one they came from ([`crate::tab::QueryTab::rerun_of`]).
    pub profile: ProfileMark,
    /// The database the session was in as the result came, where it said: what a name without
    /// a database in the statement meant.
    pub database: Option<String>,
    /// The time range its run was sent with, made absolute (Azure Monitor Logs): a pin or a
    /// full export of the result sends the same one.
    pub range: Option<RunRange>,
    /// What the server says the query cost (Azure Monitor Logs), for the status line.
    pub stats: Option<Arc<kvero_core::driver::QueryStats>>,
    /// The result as a chart (F4), and whether it shows in the place of the grid.
    pub chart: chart::ChartView,
    /// How the grid shows times with an offset: their fractions lined up, in local time or as
    /// sent.
    times: times::Times,
    key: ResultKey,
}

impl ResultView {
    /// Result set `set`, which came as `origin` says.
    pub fn new(set: ResultSet, origin: ResultOrigin) -> ResultView {
        let ResultOrigin { key, sql, rerun, name, source, range, profile, database } = origin;
        let mut grid = Grid::new();
        // The grid has its own size (`grid_size` in the settings), in the UI's family.
        grid.set_face(Face::Grid);
        let mut filter = TextField::single_line();
        filter.set_placeholder("Type to filter");
        let times = times::Times::of(set.columns());
        ResultView {
            set,
            grid,
            sql,
            rerun,
            name,
            source,
            note: None,
            filter,
            filter_asked: false,
            view: ViewState::default(),
            profile,
            database,
            range,
            stats: None,
            chart: chart::ChartView::default(),
            times,
            key,
        }
    }

    /// The batch the result came from turned out to have one statement per result: it takes
    /// `origin`, of its own statement, in place of the batch's. It is the same result of the
    /// same run, under the same key.
    pub fn narrow(&mut self, origin: ResultOrigin) {
        let ResultOrigin { key, sql, rerun, name, source, range, profile, database } = origin;
        debug_assert_eq!(key, self.key, "the same result, narrowed");
        self.sql = sql;
        self.rerun = rerun;
        self.name = name;
        self.source = source;
        self.range = range;
        self.profile = profile;
        self.database = database;
    }

    /// What names this result and no other ([`ResultKey`]).
    pub fn key(&self) -> ResultKey {
        self.key
    }

    /// The SQL that gives the result's rows: what runs it again ([`ResultView::rerun`]), else
    /// the statement it came from (a later result set of a batch: the batch whole).
    pub fn rerun_sql(&self) -> &str {
        self.rerun.as_deref().unwrap_or(&self.sql)
    }

    /// The row count as the sub-tab shows it: "4 rows", "1 row", "1,000+ rows" while more
    /// can come.
    pub fn rows_label(&self) -> String {
        let rows = self.set.rows();
        let more = matches!(self.set.state(), ResultState::Paused | ResultState::Loading) && rows > 0;
        format!("{}{} row{}", thousands(rows), if more { "+" } else { "" }, if rows == 1 && !more { "" } else { "s" })
    }

    /// The grid's source: the set through the view.
    pub fn source(&self) -> SetSource<'_> {
        SetSource { set: &self.set, order: self.view.order(), sort: self.view.sort(), times: Some(&self.times) }
    }

    /// The name and type of the column whose header is at (x, y), where the grid shows and has
    /// no room for them.
    pub fn header_tip(&self, x: f64, y: f64) -> Option<String> {
        if self.over_chart(x, y) { None } else { self.grid.header_tip(&self.source(), x, y) }
    }

    /// The grid, and its source beside it (they are borrowed apart).
    pub fn grid_and_source(&mut self) -> (&mut Grid, SetSource<'_>) {
        (&mut self.grid, SetSource { set: &self.set, order: self.view.order(), sort: self.view.sort(), times: Some(&self.times) })
    }

    /// Whether the result has a column of times with an offset, which can show in local time.
    pub fn has_times(&self) -> bool {
        self.times.any()
    }

    /// Whether its times show in local time, in its grid and its chart alike.
    pub fn local_time(&self) -> bool {
        self.times.local()
    }

    /// Shows the result's times in local time, or as sent (the chart's in UTC): one choice for
    /// its grid and its chart ([`times`]).
    pub fn set_local_time(&mut self, on: bool) {
        self.times.set_local(on, self.set.columns());
        self.chart.widget_mut().set_local_time(on);
    }

    /// Before the grid is drawn: takes in the digits of the rows that came, and where the times
    /// came to read longer (more digits, local time), widens their columns to fit the rows on
    /// screen.
    fn sync_times(&mut self, text: &mut kvero_ui::text::Text) {
        self.times.scan(&self.set);
        if !self.times.take_refit() {
            return;
        }
        let columns: Vec<usize> = self.times.columns().collect();
        let (grid, src) = self.grid_and_source();
        for col in columns {
            grid.widen_to_fit(col, &src, text);
        }
    }

    /// The rows the grid shows: all, or the view's.
    pub fn shown_rows(&self) -> u64 {
        self.view.shown_rows(self.set.rows())
    }

    /// The result row shown at display row `display`.
    pub fn row_at(&self, display: u64) -> Option<u64> {
        self.view.row_at(display, self.set.rows())
    }

    /// The display row that shows result row `row`; `None` when the filter leaves it out.
    pub fn display_of(&self, row: u64) -> Option<u64> {
        self.view.display_of(row)
    }

    /// Whether a sort or a filter is in force.
    pub fn is_viewed(&self) -> bool {
        self.view.order().is_some()
    }

    /// The column sorted by, and whether descending, as last asked for.
    pub fn sort(&self) -> Option<(usize, bool)> {
        self.view.sort()
    }

    /// The filter as typed.
    pub fn filter_text(&self) -> String {
        self.filter.text()
    }

    /// Takes `step` on the sort and filter, with the result's rows and the filter as typed now.
    /// When it made a new view, the grid formats its cells again.
    fn in_view<R>(&mut self, step: impl FnOnce(&mut ViewState, &ResultSet, &str) -> R) -> R {
        let made = self.view.made();
        let out = step(&mut self.view, &self.set, &self.filter.text());
        if self.view.made() != made {
            self.grid.forget_cells();
        }
        out
    }

    /// A header click: sorted ascending, then descending, then back to the result's order. A
    /// paused result keeps the click until every row is here.
    pub fn cycle_sort(&mut self, col: usize) -> Asked {
        self.in_view(|v, set, filter| v.cycle_sort(set, filter, col))
    }

    /// The filter changed (typing): the view follows, if the result is loaded in full; a paused
    /// one keeps it until then. A large one waits for a pause in the typing first.
    pub fn filter_changed(&mut self, now: Instant) -> Asked {
        self.in_view(|v, set, filter| v.filter_changed(set, filter, now))
    }

    /// Once every row is here, does what waited for them: the last header click, then the view
    /// for it and the filter as typed. Whether something waited and was done.
    pub fn settle(&mut self) -> bool {
        self.in_view(ViewState::settle)
    }

    /// "Load the rest" was declined: the sort or filter that waited for it is given up.
    pub fn give_up_waiting(&mut self) {
        self.view.give_up_waiting();
    }

    /// Takes what the schema says of the result's columns (an enum's order, an alias type's
    /// name), which comes after its columns ([`kvero_engine::TabEvent::FromSchema`]). A view
    /// sorted by a column whose order changed is made again by it: the rows the grid shows were
    /// sorted as text. Whether the grid shows anything differently: a new type name shows in
    /// the column's header.
    pub fn use_from_schema(&mut self, found: &[kvero_core::driver::FromSchema]) -> bool {
        let sorted_by = self.view.sort().map(|(col, _)| (col, self.set.columns()[col].order.clone()));
        let changed = self.set.use_from_schema(found);
        let resort = sorted_by.is_some_and(|(col, order)| self.set.columns()[col].order != order);
        let renamed = changed.iter().any(|&i| found[i].type_name.is_some());
        if resort {
            self.in_view(ViewState::order_changed);
        }
        if renamed {
            self.times.retype(self.set.columns());
        }
        resort || renamed
    }

    /// The result's chart hint is `render` from now on (a result of a SQL Server batch, once the
    /// app knows which of the batch's statements made it, reads that one's): its chart draws by
    /// it, and takes it as a hint that came with the result, unless the user chose already.
    pub fn set_render(&mut self, render: Option<Arc<kvero_core::result::chart::Render>>) {
        if self.set.render() != render.as_ref() {
            self.set.set_render(render);
            self.chart.hint_changed();
        }
    }

    /// Makes the view again after the sort or the filter changed: at once for a small result,
    /// on a thread for a large one (the grid shows the old view until it is done).
    pub fn rebuild(&mut self) {
        self.in_view(ViewState::rebuild);
    }

    /// Takes in a view made on a thread, or a chart grouped on one, and starts what waited for
    /// the view: another job, or the filter once typing paused. Whether the grid or the chart
    /// shows differently.
    pub fn poll_view(&mut self, now: Instant) -> bool {
        let chart = self.poll_chart();
        let view = self.view.busy() && self.in_view(|v, set, filter| v.poll(set, filter, now));
        chart | view
    }

    /// What is being done to the view or the chart on its thread, for the status bar.
    pub fn view_work(&self) -> Option<&'static str> {
        self.view.work().or_else(|| self.chart.working().then_some("charting…"))
    }

    /// Esc or the ✕: the filter is cleared.
    pub fn clear_filter(&mut self) {
        self.filter.set_text("");
        self.filter_asked = false;
        self.rebuild();
    }

    /// The result rows the grid's selection covers, in display order.
    pub fn selected_rows(&self) -> Option<(Vec<u64>, std::ops::Range<usize>)> {
        let sel = self.grid.selection()?;
        let rows: Vec<u64> = (*sel.rows.start()..=*sel.rows.end()).filter_map(|d| self.row_at(d)).collect();
        Some((rows, *sel.cols.start()..*sel.cols.end() + 1))
    }

    /// The grid's selection in `format`, or `None` without one. A SQL or KQL list `('a','b',…)` is
    /// of the selection's rows in the cursor's column.
    pub fn copy_as(&self, format: &RowFormat) -> Option<String> {
        let (rows, cols) = self.selected_rows()?;
        let col = self.grid.cursor().col;
        let cols = if matches!(format, RowFormat::SqlList(_) | RowFormat::KqlList) { col..col + 1 } else { cols };
        Some(copy_selection(&self.set, rows, cols, format))
    }

    /// [`ResultView::copy_as`] for a format that can refuse the rows (a VALUES table), with the
    /// rows it holds, or why it refuses them. A VALUES table of a single cell is of every loaded
    /// row and column, in the view's order: a table of one value is seldom what was meant.
    pub fn try_copy_as(&self, format: &RowFormat) -> Option<Result<(String, u64), String>> {
        let (rows, cols) = self.selected_rows()?;
        let RowFormat::ValuesTable(_) = format else { return self.copy_as(format).map(|t| Ok((t, rows.len() as u64))) };
        let (rows, cols): (Vec<u64>, _) = if rows.len() == 1 && cols.len() == 1 {
            ((0..self.shown_rows()).filter_map(|d| self.row_at(d)).collect(), 0..self.set.columns().len())
        } else {
            (rows, cols)
        };
        let n = rows.len() as u64;
        Some(try_copy_selection(&self.set, rows, cols, format).map(|t| (t, n)))
    }

    /// The names of the selected columns, joined by `, `.
    pub fn column_names(&self) -> Option<String> {
        let sel = self.grid.selection()?;
        let names: Vec<&str> = (*sel.cols.start()..=*sel.cols.end()).filter_map(|c| self.set.columns().get(c)).map(|c| c.name.as_str()).collect();
        Some(names.join(", "))
    }

    /// The grid's selection as TSV (with the column names when `headers`), or `None` without one.
    pub fn copy(&self, headers: bool) -> Option<String> {
        self.copy_as(&RowFormat::SpreadsheetTsv { header: headers })
    }

    /// The display order for an export of the loaded rows: the view, or `None` for all rows.
    pub fn order(&self) -> Option<&[u32]> {
        self.view.order()
    }

    /// The rows the grid shows, as of its last draw: first (the open rows' lines above it
    /// counted) and one past the last, a screen of rows on; with an open row's lines in view
    /// fewer show, which only fetches a page a little early.
    pub fn visible_rows(&self) -> (u64, u64) {
        let rh = self.grid.row_height().max(1) as i64;
        let first = self.grid.first_row();
        let shown = (self.grid.body().h as i64 / rh + 1) as u64;
        (first, first + shown)
    }

    /// A paused result wants its next page once the view comes within two screens of the end.
    /// A chart does not scroll: it loads the rest only when asked to.
    pub fn wants_more(&self) -> bool {
        if self.set.state() != ResultState::Paused || self.chart.shown() {
            return false;
        }
        let (first, last) = self.visible_rows();
        let screen = last - first;
        last + 2 * screen >= self.set.rows()
    }

    /// The strip over the grid while a filter is typed: its height.
    pub fn filter_bar_height(ui: &Ui) -> i32 {
        FILTER_BAR.height(ui)
    }

    /// Whether the filter strip shows: it is open, or the field has the keyboard.
    pub fn filter_shown(&self) -> bool {
        self.filter_open() || self.filter.focused()
    }

    /// Whether the filter has the keyboard with the results: something is typed in it, or Ctrl+F
    /// opened it.
    pub fn filter_open(&self) -> bool {
        !self.filter.is_empty() || self.filter_asked
    }

    /// Draws the filter strip into `r`: the field, how many rows match, and a ✕ that clears it
    /// ([`ResultView::filter_close`]).
    pub fn draw_filter_bar(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        // A band over the grid, as the running and paused ones: the field, how many rows match,
        // and the button that ends the filter.
        c.fill(r, t.alt);
        c.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
        let pad = ui.px(PANE_PAD);
        let label = "Filter";
        let lw = ui.text.measure(label, Face::Small).ceil() as i32;
        ui.text.draw(c, (r.x + pad, ui.text_y(r, Face::Small)), label, Face::Small, t.fg_muted, lw + 1);
        let shown = self.shown_rows();
        let total = self.set.rows();
        let count = if self.filter.is_empty() {
            String::new()
        } else if shown == 0 {
            "no rows match".to_string()
        } else {
            format!("{} of {} rows", thousands(shown), thousands(total))
        };
        let cw = ui.text.measure(&count, Face::MonoTiny).ceil() as i32;
        let close = ResultView::filter_close(ui, r);
        icons::draw(c, ui, Icon::Close, close, t.fg_faint);
        let count_x = close.x - ui.px(FILTER_GAP) - cw;
        ui.text.draw(c, (count_x, ui.text_y(r, Face::MonoTiny)), &count, Face::MonoTiny, if shown == 0 { t.error } else { t.fg_faint }, cw + 1);
        let fx = r.x + pad + lw + ui.px(FILTER_LABEL_GAP);
        let field = Rect::new(
            fx,
            r.y + ui.px(BAR_FIELD_INSET),
            (count_x - ui.px(FILTER_GAP) - fx).max(ui.px(BAR_FIELD_MIN_WIDTH)),
            r.h - ui.px(2.0 * BAR_FIELD_INSET) - 1,
        );
        self.filter.set_surface(t.alt);
        self.filter.draw(c, ui, field);
        c.set_clip(was);
    }

    /// The button at the right end of the filter strip `r` that ends the filter.
    pub fn filter_close(ui: &Ui, r: Rect) -> Rect {
        let xs = ui.px(CLOSE_SIZE);
        Rect::new(r.right() - ui.px(PANE_PAD) - xs, r.y + (r.h - xs) / 2, xs, xs)
    }
}

/// Which pane of the results shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    Result(usize),
    /// The result of the run before, kept dimmed while the run under way has none of its own
    /// yet ([`StaleResult`]). It is none of the tab's results, so nothing that asks for the
    /// result that shows gets it.
    Stale,
    #[default]
    Messages,
}

/// The result that showed when the tab's next run started. It stays on screen, dimmed under
/// the running band, until that run's first result set arrives or the run ends without one,
/// so the grid does not blank on every run.
///
/// Nothing may act on it: its rows are what the run before gave, not what the tab runs now.
/// So it is kept apart from the tab's results, and it holds its result privately and can only
/// be drawn: copy, export, pins, the cell viewer, sorting and filtering all reach a result
/// through the tab's results, and cannot reach this one.
pub struct StaleResult(ResultView);

impl StaleResult {
    /// Keeps `r` to be drawn. What it had under way stops: a sort or filter on its thread, a
    /// filter waiting for the typing to pause, and one waiting for the rest of a paused result
    /// would never be taken in.
    pub fn new(mut r: ResultView) -> StaleResult {
        r.view.stop();
        r.chart.stop();
        r.grid.focused = false;
        StaleResult(r)
    }

    /// Its name on its sub-tab, as it had it.
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// The key it had while it was live, which it keeps ([`ResultKey`]).
    pub fn key(&self) -> ResultKey {
        self.0.key
    }

    /// Its row count, as its sub-tab showed it.
    pub fn rows_label(&self) -> String {
        self.0.rows_label()
    }

    /// Whether its filter strip shows: something was typed in it.
    pub fn filter_shown(&self) -> bool {
        !self.0.filter.is_empty()
    }

    /// Its filter field gives up the keyboard it had when the run started: nothing can be
    /// typed into it any more.
    pub fn release_keyboard(&mut self, host: &mut dyn Host) {
        if self.0.filter.focused() {
            self.0.filter.set_focused(host, false);
        }
    }

    /// How it showed: its grid, its chart, or both.
    pub fn chart_pane(&self) -> crate::layout::ChartPane {
        self.0.chart.pane()
    }

    /// Draws its filter strip into `filter` (when that is not empty), its chart into `chart`
    /// and its grid into `grid` as they showed, then washes them with the background
    /// ([`Theme::stale_alpha`]): the old result shows at 45%.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, filter: Rect, chart: Rect, grid: Rect) {
        if !filter.is_empty() {
            self.0.draw_filter_bar(c, ui, filter);
        }
        self.0.draw_body(c, ui, chart, grid, false);
        let t = ui.theme;
        for r in [filter, chart, grid] {
            c.fill_a(r, t.bg, t.stale_alpha);
        }
    }
}

/// Why `what` (export, pin, copy) is not done while the result that shows is stale
/// ([`StaleResult`]).
pub fn stale_note(what: &str) -> String {
    format!("A run is under way and replaces this result: {what} it once the new result is here")
}

/// The name of the result `index` (from 0) of a run, after the ones before it: the first table
/// its statement `sql` reads, as written, with a number in brackets (apart from the row count
/// that follows it on the tab) from the second time the same name
/// comes up in the run; "Result N" when it reads no table.
pub fn result_name(dialect: Engine, sql: &str, index: usize, earlier: &[ResultView]) -> String {
    let Some(table) = first_table(dialect, sql) else { return format!("Result {}", index + 1) };
    let same = earlier.iter().filter(|r| first_table(dialect, &r.sql).as_deref() == Some(table.as_str())).count();
    if same == 0 { table } else { format!("{table} ({})", same + 1) }
}

/// The filter strip, and the room in it between the label and the field, and around the count.
const FILTER_BAR: Bar = Bar { least: 32.0, face: Face::Sans, pad: BAR_PAD };
const FILTER_LABEL_GAP: f32 = 10.0;
const FILTER_GAP: f32 = 12.0;

#[cfg(test)]
impl ResultOrigin {
    /// A result of `sql` as a test makes one: the only one of a run of its own, nowhere in an
    /// editor, named nothing, which `sql` gives again. Each has its own key, as the
    /// application's results do; the runs are numbered far above those a test plays itself.
    pub(crate) fn of_sql(sql: &str) -> ResultOrigin {
        use std::sync::atomic::{AtomicU64, Ordering};
        static RUNS: AtomicU64 = AtomicU64::new(1 << 32);
        ResultOrigin {
            key: ResultKey { run: RUNS.fetch_add(1, Ordering::Relaxed), set: 0 },
            sql: sql.to_string(),
            rerun: Some(sql.to_string()),
            name: String::new(),
            source: None,
            range: None,
            profile: ProfileMark::Current,
            database: None,
        }
    }
}

#[cfg(test)]
mod tests;
