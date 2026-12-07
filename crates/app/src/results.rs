//! The results pane of a query tab: one grid per result set over core's [`ResultSet`], the
//! messages of the run, and the strip of sub-tabs that switches between them. A result's tab is
//! named after the table its statement reads first ("orders", "orders (2)" for a second one in
//! the same run, "Result 3" when there is none), its row count after it, dimmed. F4 shows a
//! result as a chart in the place of its grid ([`chart`]).

pub mod chart;
pub mod strip;
mod view;

use std::fmt::Write as _;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use kvero_core::driver::{Engine, MessageLevel};
use kvero_core::export::{RowFormat, copy_selection, try_copy_selection};
use kvero_core::query::first_table;
use kvero_core::result::{ResultSet, ResultState};
use kvero_core::value::number;
use kvero_core::value::{Cell, write_display};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{ACCENT_LINE, BAR_FIELD_INSET, BAR_FIELD_MIN_WIDTH, BAR_PAD, Bar, CLOSE_SIZE, EDITOR_LINE_HEIGHT, PANE_PAD};
use kvero_ui::text::Face;
use kvero_ui::theme::Swatch;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::editor::{Class, Span};
use kvero_ui::widgets::grid::{Align, CELL_BYTES, CellKind, Grid, GridSource};
use kvero_ui::widgets::textfield::TextField;
use kvero_ui::widgets::textview::{TextAction, TextLook, TextSource, TextView};
use kvero_ui::widgets::{Host, Input, Reply, Ui, chip, chip_width};

use crate::fmt::thousands;
pub use view::Asked;
use view::ViewState;

/// A result set as the grid reads it: in its own order, or through a view (`order`, display row
/// to result row) when it is sorted or filtered.
pub struct SetSource<'a> {
    pub set: &'a ResultSet,
    pub order: Option<&'a [u32]>,
    pub sort: Option<(usize, bool)>,
}

impl<'a> SetSource<'a> {
    /// The set in its own order.
    pub fn plain(set: &'a ResultSet) -> SetSource<'a> {
        SetSource { set, order: None, sort: None }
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

    fn column_type(&self, col: usize) -> &str {
        &self.set.columns()[col].type_name
    }

    fn column_sort(&self, col: usize) -> Option<bool> {
        self.sort.filter(|(c, _)| *c == col).map(|(_, desc)| desc)
    }

    /// A cell's text and kind: a number is what core's [`number`] says is one, which sorts and
    /// exports as a number too. A column of numbers aligns right as a whole
    /// ([`Self::column_align`]), also where a cell of it is no number (`$5.00`).
    fn cell(&self, row: u64, col: usize, out: &mut String) -> CellKind {
        let Some(cell) = self.row(row).and_then(|row| self.set.cell(row, col)) else { return CellKind::Null };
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
                if number(self.set.columns()[col].kind, cell).is_some() { CellKind::Number } else { CellKind::Text }
            }
        }
    }
}

/// Results of at least this many rows are sorted, filtered and charted on a thread of their own,
/// and a filter being typed waits for a pause in the typing: on the window's thread a sort or a
/// scan of every cell would freeze it. Smaller ones are done at once.
pub const BACKGROUND_ROWS: u64 = 50_000;

/// Names one [`ResultView`] for as long as it lives, also once it is stale: what a menu was
/// opened on, which a result put in its place does not answer to. Its index among the tab's
/// results does not do: a run clears them, and an MCP tab drops its oldest, which moves the
/// others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResultKey(u64);

impl ResultKey {
    /// A key no result had before: they rise, one counter for the whole process.
    fn next() -> ResultKey {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        ResultKey(NEXT.fetch_add(1, Ordering::Relaxed))
    }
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
    /// The sort and filter as asked for, and the view the grid shows for them ([`view`]).
    view: ViewState,
    /// The run and result set it came from, for the events of a run that is no longer the
    /// tab's current one (an MCP tab keeps earlier results).
    pub origin: Option<(kvero_engine::RunId, u32)>,
    /// Whether the tab's profile changed where or how it connects after this result came
    /// (another database file, host, user, …), for now or for good. The rows stay to be read,
    /// but a pin or a full export does not run the SQL again then: that would read from the new
    /// place, not the one they came from ([`crate::tab::QueryTab::rerun_of`]).
    pub profile: crate::tab::ProfileMark,
    /// The time range its run was sent with, made absolute (Azure Monitor Logs): a pin or a
    /// full export of the result sends the same one.
    pub range: Option<kvero_core::driver::RunRange>,
    /// What the server says the query cost (Azure Monitor Logs), for the status line.
    pub stats: Option<Arc<kvero_core::driver::QueryStats>>,
    /// The result as a chart (F4), and whether it shows in the place of the grid.
    pub chart: chart::ChartView,
    key: ResultKey,
}

impl ResultView {
    pub fn new(set: ResultSet, sql: String) -> ResultView {
        let mut grid = Grid::new();
        // The grid has its own size (`grid_size` in the settings), in the UI's family.
        grid.set_face(Face::Grid);
        let mut filter = TextField::single_line();
        filter.set_placeholder("Type to filter");
        ResultView {
            set,
            grid,
            rerun: Some(sql.clone()),
            sql,
            name: String::new(),
            source: None,
            note: None,
            filter,
            view: ViewState::default(),
            origin: None,
            profile: crate::tab::ProfileMark::Current,
            range: None,
            stats: None,
            chart: chart::ChartView::default(),
            key: ResultKey::next(),
        }
    }

    /// What names this result and no other ([`ResultKey`]).
    pub fn key(&self) -> ResultKey {
        self.key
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
        SetSource { set: &self.set, order: self.view.order(), sort: self.view.sort() }
    }

    /// The grid, and its source beside it (they are borrowed apart).
    pub fn grid_and_source(&mut self) -> (&mut Grid, SetSource<'_>) {
        (&mut self.grid, SetSource { set: &self.set, order: self.view.order(), sort: self.view.sort() })
    }

    /// The rows the grid shows: all, or the view's.
    pub fn shown_rows(&self) -> u64 {
        self.view.shown_rows(self.set.rows())
    }

    /// The result row shown at display row `display`.
    pub fn row_at(&self, display: u64) -> Option<u64> {
        self.view.row_at(display, self.set.rows())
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

    /// The rows the grid shows, as of its last draw: first and one past the last.
    pub fn visible_rows(&self) -> (u64, u64) {
        let rh = self.grid.row_height().max(1) as i64;
        let first = (self.grid.scroll().1 / rh).max(0) as u64;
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

    /// Whether the filter strip shows: something is typed, or the field has the keyboard.
    pub fn filter_shown(&self) -> bool {
        !self.filter.is_empty() || self.filter.focused()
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

/// A message in the messages pane: what was said, and how the pane shows it, in the layout a
/// compiler uses: "error: what", and for an error with a place in the SQL the line and column
/// after an arrow, then the line itself with marks under the column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageLine {
    pub level: MessageLevel,
    /// The message as it was said ("Error at line 4, column 8: …"): what copying all the
    /// messages and the tests go by.
    pub text: String,
    /// What the pane shows.
    shown: String,
    /// How stretches of `shown` are painted where not in the text colour.
    paints: Vec<(Range<usize>, Paint)>,
    /// The stretches of `shown` set in bold: an error's or a warning's first line, and the
    /// marks under the place it was.
    bold: Vec<Range<usize>>,
}

/// How a stretch of a message is painted; the theme gives the colour when it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paint {
    /// The level's colour: "error" and the marks in red, "warning" in yellow, "info" muted.
    Level,
    Faint,
    Muted,
    /// SQL, as the editor colours it.
    Code(Class),
}

/// Where in the SQL an error was: its line (from 1), its column (from 1) when the server says,
/// the line's text with the editor's highlighting, and how many characters the marks go under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Excerpt {
    pub line: usize,
    pub column: Option<usize>,
    pub source: String,
    pub spans: Vec<Span>,
    pub width: usize,
}

impl MessageLine {
    /// A message as the server or the app said it.
    pub fn new(level: MessageLevel, text: impl Into<String>) -> MessageLine {
        let text = text.into();
        let what = text.clone();
        MessageLine::compose(level, text, &what, None)
    }

    /// An error: its whole `text`, `what` it says, and where it was when the SQL says.
    pub fn error(text: String, what: &str, excerpt: Option<&Excerpt>) -> MessageLine {
        MessageLine::compose(MessageLevel::Error, text, what, excerpt)
    }

    fn compose(level: MessageLevel, text: String, what: &str, excerpt: Option<&Excerpt>) -> MessageLine {
        let word = match level {
            MessageLevel::Error => "error",
            MessageLevel::Warning => "warning",
            MessageLevel::Info => "info",
        };
        let mut shown = format!("{word}: {what}");
        let mut paints = vec![(0..word.len(), Paint::Level)];
        let mut bold = Vec::new();
        if level != MessageLevel::Info {
            bold.push(0..shown.len());
        }
        let mut put = |shown: &mut String, s: &str, paint: Paint| {
            paints.push((shown.len()..shown.len() + s.len(), paint));
            shown.push_str(s);
        };
        if let Some(x) = excerpt {
            // The line numbers' column: two wide at least, as rustc lays it out.
            let w = x.line.to_string().len().max(2);
            let pad = " ".repeat(w);
            shown.push('\n');
            put(&mut shown, &format!("{pad}--> "), Paint::Faint);
            let at = match x.column {
                Some(c) => format!("line {}, column {c}", x.line),
                None => format!("line {}", x.line),
            };
            put(&mut shown, &at, Paint::Muted);
            shown.push('\n');
            put(&mut shown, &format!("{pad} |"), Paint::Faint);
            shown.push('\n');
            put(&mut shown, &format!("{:>w$} | ", x.line), Paint::Faint);
            let base = shown.len();
            shown.push_str(&x.source);
            let spans: Vec<(Range<usize>, Paint)> = x.spans.iter().map(|sp| (base + sp.start..base + sp.end, Paint::Code(sp.class))).collect();
            if let Some(col) = x.column {
                shown.push('\n');
                put(&mut shown, &format!("{pad} | "), Paint::Faint);
                // Under the column: a tab where the line has one, so the marks line up.
                let lead: String = x.source.chars().take(col.saturating_sub(1)).map(|ch| if ch == '\t' { '\t' } else { ' ' }).collect();
                shown.push_str(&lead);
                let marks = shown.len()..shown.len() + x.width.max(1);
                put(&mut shown, &"^".repeat(x.width.max(1)), Paint::Level);
                bold.push(marks);
            }
            paints.extend(spans);
        }
        MessageLine { level, text, shown, paints, bold }
    }

    /// What the pane shows for the message.
    pub fn shown(&self) -> &str {
        &self.shown
    }
}

/// The run's messages: notices, warnings, "n rows affected", errors with their position. The
/// pane is the messages and a [`TextView`] that shows them a message a block: wrapped to the
/// pane's width, a dot before a warning or an error in its colour, scrolled with the wheel and
/// the keys. A message is wrapped when it first comes into view, so a run with thousands of
/// messages costs the few on screen.
///
/// The text can be selected with the mouse, across messages; Ctrl+A selects all of it and
/// Ctrl+C copies the selection, else all the messages, as in the cell viewer
/// ([`Messages::handle`]).
pub struct Messages {
    pub lines: Vec<MessageLine>,
    view: TextView,
}

/// How the messages are set: in the editor's face on lines as tall as the editor's, a blank
/// line between two messages, a pane's padding above and under them and 16 at their sides.
const MESSAGES_LOOK: TextLook =
    TextLook { face: Face::Mono, margins: [MESSAGES_SIDE, PANE_PAD, MESSAGES_SIDE, PANE_PAD], gap: EDITOR_LINE_HEIGHT, line_h: EDITOR_LINE_HEIGHT };
const MESSAGES_SIDE: f32 = 16.0;

impl Default for Messages {
    fn default() -> Self {
        let view = TextView::new(MESSAGES_LOOK);
        Messages { lines: Vec::new(), view }
    }
}

/// The messages as the view reads them.
struct Shown<'a>(&'a [MessageLine]);

impl TextSource for Shown<'_> {
    fn blocks(&self) -> usize {
        self.0.len()
    }

    fn block(&self, i: usize) -> &str {
        &self.0[i].shown
    }

    fn color_at(&self, i: usize, byte: usize, t: &Theme) -> Option<u32> {
        let m = &self.0[i];
        let (_, paint) = m.paints.iter().find(|(r, _)| r.contains(&byte))?;
        Some(match paint {
            Paint::Level => match m.level {
                MessageLevel::Error => t.error,
                MessageLevel::Warning => t.warn,
                MessageLevel::Info => t.fg_muted,
            },
            Paint::Faint => t.fg_faint,
            Paint::Muted => t.fg_muted,
            Paint::Code(class) => class.color(t).unwrap_or(t.fg),
        })
    }

    fn bold(&self, i: usize) -> &[Range<usize>] {
        &self.0[i].bold
    }

    /// All the messages as they were said, one a line: an error's place is in its text.
    fn all_text(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n"))
    }
}

impl Messages {
    pub fn clear(&mut self) {
        self.lines.clear();
        self.view.reset();
    }

    /// How many messages have been wrapped for the width they were last drawn at, for tests.
    pub fn wrapped_count(&self) -> usize {
        self.view.wrapped_count()
    }

    pub fn push(&mut self, level: MessageLevel, text: impl Into<String>) {
        self.lines.push(MessageLine::new(level, text));
    }

    /// A message made already: an error with its place in the SQL.
    pub fn push_line(&mut self, line: MessageLine) {
        self.lines.push(line);
    }

    /// Adds the message, if there is one.
    pub fn extend(&mut self, line: Option<MessageLine>) {
        self.lines.extend(line);
    }

    pub fn errors(&self) -> usize {
        self.lines.iter().filter(|l| l.level == MessageLevel::Error).count()
    }

    /// The selected text, if any: the parts of the messages it covers, one message a line.
    pub fn selected_text(&self) -> Option<String> {
        self.view.selected_text(&Shown(&self.lines))
    }

    /// What Ctrl+C copies: the selection, else all the messages.
    pub fn copy_text(&self) -> Option<String> {
        self.view.copy_text(&Shown(&self.lines))
    }

    /// All the messages, one a line.
    pub fn copy_all(&self) -> Option<String> {
        Shown(&self.lines).all_text()
    }

    pub fn select_all(&mut self) {
        self.view.select_all(&Shown(&self.lines));
    }

    /// How far the pane scrolls, as of the last draw.
    pub fn max_scroll(&self) -> i64 {
        self.view.max_scroll()
    }

    /// The message drawn at (x, y), if any (not the gap between two).
    pub fn message_at(&self, x: f64, y: f64) -> Option<usize> {
        self.view.block_at(x, y)
    }

    /// Takes one input, as the cell viewer does: the keys (the scrolling keys, Ctrl+A, and
    /// Ctrl+C, which copies and says how that went), and the pointer and the wheel over the
    /// pane. A press in it puts the caret there (Shift extends the selection), and a drag
    /// selects.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<TextAction> {
        self.view.handle(ui, host, input, &Shown(&self.lines))
    }

    /// Whether the pane's scrolling glides.
    pub fn animating(&self) -> bool {
        self.view.animating()
    }

    /// Moves the glide on to `now`; whether another frame is wanted.
    pub fn animate(&mut self, now: Instant) -> bool {
        self.view.animate(now)
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.bg);
        if self.lines.is_empty() {
            let text_w = self.view.text_width(ui, r);
            ui.text.draw(c, (r.x + ui.px(12.0), r.y + ui.px(10.0)), "No messages", Face::Sans, t.fg_faint, text_w);
        }
        self.view.draw(c, ui, r, &Shown(&self.lines));
        c.set_clip(was);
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

/// The sub-tab strip over the results: one per result set, then "Messages"; at its right the
/// controls of the result that shows ([`strip`]).
#[derive(Default)]
pub struct ResultTabs {
    /// Each label's rect and view, as of the last draw.
    hits: Vec<(Rect, View)>,
    /// The controls at the right, as of the last draw.
    pub controls: strip::Controls,
}

impl ResultTabs {
    /// Draws the strip: a tab per result set and Messages, on the `alt` surface between two
    /// lines. The active tab's name is bold over an underline, in the accent while the results
    /// have the keyboard and quiet otherwise; counts are small monospace, and Messages with
    /// errors counts them on a red chip.
    /// A result kept from the run before (`stale`) comes first, dimmed: its tab is there to go
    /// back to it from the messages while the run is under way. The `controls` take the right
    /// of the strip, as much of it as the tabs leave them.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        c: &mut Canvas,
        ui: &mut Ui,
        r: Rect,
        stale: Option<&StaleResult>,
        results: &[ResultView],
        messages: &Messages,
        view: View,
        focused: bool,
        controls: &strip::StripControls,
    ) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.alt);
        c.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
        c.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
        self.hits.clear();
        let mut x = r.x + ui.px(STRIP_PAD);
        let pad = ui.px(PANE_PAD);
        let gap = ui.px(COUNT_GAP);
        // Name, the count after it, the view, whether the count is of errors, and whether the
        // tab is of the stale result.
        let shown = stale.map(|s| (s.name(), s.rows_label(), View::Stale, true));
        let live = results.iter().enumerate().map(|(i, rv)| (rv.name.as_str(), rv.rows_label(), View::Result(i), false));
        let mut labels: Vec<(String, String, View, bool, bool)> = Vec::new();
        for (name, count, v, dim) in shown.into_iter().chain(live) {
            labels.push((ui.text.fit_middle(name, Face::Small, ui.px(NAME_MAX)).into_owned(), count, v, false, dim));
        }
        let errors = messages.errors();
        let count = if errors > 0 {
            errors.to_string()
        } else if messages.lines.is_empty() {
            String::new()
        } else {
            messages.lines.len().to_string()
        };
        labels.push(("Messages".to_string(), count, View::Messages, errors > 0, false));
        let inner = Rect::new(r.x, r.y + 1, r.w, r.h - 2);
        // The tabs' widths first: the controls take what they leave.
        let widths: Vec<(i32, i32)> = labels
            .iter()
            .map(|(name, count, v, bad, _)| {
                let face = if *v == view { Face::SmallBold } else { Face::Small };
                let nw = ui.text.measure(name, face).ceil() as i32;
                let cw = match (count.is_empty(), *bad) {
                    (true, _) => 0,
                    (false, false) => gap + ui.text.measure(count, Face::MonoTiny).ceil() as i32,
                    (false, true) => gap + chip_width(ui, count, Face::MonoTiny),
                };
                (nw, cw)
            })
            .collect();
        let tabs_w: i32 = widths.iter().map(|(nw, cw)| nw + cw + 2 * pad).sum();
        let edge = ui.px(STRIP_PAD);
        let controls_r = Rect::new(r.x, inner.y, r.w - edge, inner.h);
        // Many tabs leave the controls two fifths of the strip at least: the tabs scroll out of
        // sight at their end before the switch does.
        let room = (r.w - 2 * edge - tabs_w - ui.px(CONTROLS_GAP)).max(r.w * 2 / 5);
        let used = self.controls.draw(c, ui, controls_r, room, controls, t.alt);
        let tabs_end = if used > 0 { controls_r.right() - used - ui.px(CONTROLS_GAP) } else { r.right() };
        c.narrow_clip(Rect::new(r.x, r.y, tabs_end - r.x, r.h));
        for ((name, count, v, bad, dim), (nw, cw)) in labels.into_iter().zip(widths) {
            let active = v == view;
            let face = if active { Face::SmallBold } else { Face::Small };
            let w = nw + cw + 2 * pad;
            let tr = Rect::new(x, inner.y, w, inner.h);
            if active {
                let line = Rect::new(tr.x, tr.bottom() - ui.px(ACCENT_LINE), tr.w, ui.px(ACCENT_LINE));
                c.fill(
                    line,
                    if dim {
                        t.fg_faint
                    } else if focused {
                        t.accent
                    } else {
                        t.fg_muted
                    },
                );
            }
            let fg = if dim {
                t.fg_faint
            } else if active {
                t.fg
            } else {
                t.fg_muted
            };
            ui.text.draw(c, (x + pad, ui.text_y(tr, face)), &name, face, fg, nw + 1);
            let cx = x + pad + nw + gap;
            if bad {
                chip(c, ui, tr, cx, &count, Face::MonoTiny, Swatch { fill: t.error_chip, fg: t.error });
            } else if !count.is_empty() {
                ui.text.draw(c, (cx, ui.text_y(tr, Face::MonoTiny)), &count, Face::MonoTiny, t.fg_faint, cw);
            }
            self.hits.push((tr, v));
            x += w;
            if x > tabs_end {
                break;
            }
        }
        c.set_clip(was);
    }

    /// The view under (x, y).
    pub fn hit(&self, x: f64, y: f64) -> Option<View> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, v)| *v)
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

/// The longest a result's name gets on its sub-tab, in logical pixels; longer ones are cut in
/// the middle.
const NAME_MAX: f32 = 180.0;

/// Where the strip's first sub-tab starts, and the room between a sub-tab's name and its
/// count, logical.
const STRIP_PAD: f32 = 4.0;
const COUNT_GAP: f32 = 6.0;
/// The least room between the last sub-tab and the controls, logical.
const CONTROLS_GAP: f32 = 12.0;

/// The filter strip, and the room in it between the label and the field, and around the count.
const FILTER_BAR: Bar = Bar { least: 32.0, face: Face::Sans, pad: BAR_PAD };
const FILTER_LABEL_GAP: f32 = 10.0;
const FILTER_GAP: f32 = 12.0;

#[cfg(test)]
mod tests;
