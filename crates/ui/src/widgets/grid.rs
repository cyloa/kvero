//! The results grid: rows of a result set under a sticky header, with a frozen row-number
//! column, glide scrolling both ways, a keyboard cell cursor, range selection and resizable
//! columns. It reads cells through [`GridSource`] and knows nothing of databases.
//!
//! Only the cells on screen are drawn. Rows are found by index (fixed row height, one line per
//! row), columns by a prefix sum of their widths and a binary search. A cell is shaped once and
//! its run kept in a cache that holds about two screens, so scrolling shapes only what comes
//! into view. Cell text is cut to [`CELL_BYTES`] before shaping, and line breaks show as `⏎`.
//!
//! A column's width is measured once per result, from its first rows (up to `SAMPLE_ROWS`): at
//! the first draw, or, when no row had come by then (a frame can fall between a result's
//! columns and its first rows), again at the first draw that has one. Rows after those, paging,
//! scrolling, sorting and filtering keep the widths, so the columns never jump while the user
//! reads them; from then on only the user changes them.
//!
//! A header shows the column's name and, quieter after it, its type as the source names it.
//! The type counts for a column's first width only while it does not make the column much
//! wider than its name and values need (see [`TYPE_GROWTH`]); in a column too narrow for it,
//! the type is left out until the column is widened.
//!
//! The rows and columns lie on a [`ScrollView`] below the header and right of the row numbers:
//! its bars lie over the edges of the rows, and the content leaves a bar's room past its ends.
//! Drawing is in `draw`.
//!
//! The grid takes its input as every widget does ([`Grid::handle`]). The keys move the cursor
//! and select; a press selects cells, rows or columns and drags on, grabs a column's edge (a
//! double click sizes the column to its content) or a scrollbar. A plain click on a header asks
//! the caller to sort by that column ([`GridAction::Sort`]); a right click selects what it is on,
//! unless that is in the selection already, and asks for the context menu ([`GridAction::Menu`]).
//!
//! A row opens under itself to show its columns as lines of a name and a value, the members of
//! a value the source sees into (JSON) indented under it ([`details`]): by the chevron at its
//! row number's left, or Space for the selected rows. A click on a line picks it and puts the
//! cursor on its column's cell; a right click picks it and asks for the line's own menu
//! ([`GridAction::DetailMenu`]). The open rows close when the rows change their order or
//! number (a sort, a filter) or another result comes.

mod details;
mod draw;

pub use details::DetailLine;
pub use draw::one_line;

use crate::canvas::Rect;
use crate::metrics::{GRID_HEADER_HEIGHT, GRID_ROW_HEIGHT, TEXT_INSET, TYPE_GAP};
use crate::text::{Face, Run, Span, Text};
use crate::widgets::scroll::{Bar, ScrollView};
use crate::widgets::scrollbar::Scrollbar;
use crate::widgets::{Host, Input, Reply, Ui};
use crate::window::{CursorIcon, Key, ModifiersState, MouseButton, NamedKey};
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::time::Instant;

/// Cell text is cut to about this many bytes before it is shaped: nobody reads a megabyte in a
/// cell, and shaping it would stall a frame.
pub const CELL_BYTES: usize = 512;

/// The room a sorted column's header keeps for its arrow, logical pixels.
const SORT_ROOM: f32 = 14.0;

/// How a column's values sit in their cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// What a cell holds, which decides how it is drawn: `Null` dimmed as `NULL`, `Number` right
/// aligned, `Binary` in its own colour and a small monospace (the source writes it as `0x…`,
/// then a space and its size, "3 bytes", which is drawn in small sans and faint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    Null,
    Number,
    Text,
    Binary,
}

/// The rows and columns a grid shows. Rows may grow while a result streams in; anything else
/// changing (another result, a sort) changes [`GridSource::generation`].
pub trait GridSource {
    fn row_count(&self) -> u64;
    fn column_count(&self) -> usize;
    fn column_name(&self, col: usize) -> &str;
    fn column_align(&self, col: usize) -> Align;
    /// The side the column's head is at: its values', also where the cells take their side one
    /// by one, each for being a number, as in a column without a type.
    fn head_align(&self, col: usize) -> Align {
        self.column_align(col)
    }
    /// The column's type as the database names it ("numeric(10,2)"), shown after its name;
    /// empty for none.
    fn column_type(&self, _col: usize) -> &str {
        ""
    }
    /// Writes the text of cell (`row`, `col`) into `out`, which comes empty, and says what it
    /// is. A `Null` cell writes nothing.
    fn cell(&self, row: u64, col: usize, out: &mut String) -> CellKind;
    /// Changes whenever cells already shown may read differently, so kept runs are dropped.
    fn generation(&self) -> u64 {
        0
    }
    /// Changes whenever cells or headers read differently while the columns stay what they
    /// were (times shown in another zone): their runs are shaped again, and the widths, the
    /// cursor and the scroll stay.
    fn look(&self) -> u64 {
        0
    }
    /// The column the rows are sorted by shows an arrow in its header: `Some(false)` ascending,
    /// `Some(true)` descending.
    fn column_sort(&self, _col: usize) -> Option<bool> {
        None
    }
    /// The lines row `row` shows open, into `out`, which comes empty: by default a line per
    /// column, its name and its value as its cell shows it. A source that sees into a value
    /// (JSON) adds its members after its line, deeper.
    fn details(&self, row: u64, out: &mut Vec<DetailLine>) {
        for col in 0..self.column_count() {
            let mut value = String::new();
            let kind = self.cell(row, col, &mut value);
            out.push(DetailLine { depth: 0, name: self.column_name(col).to_string(), value, kind, col });
        }
    }
}

/// A cell position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cell {
    pub row: u64,
    pub col: usize,
}

/// What a selection spans: a block of cells, whole rows, or whole columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionMode {
    #[default]
    Cells,
    Rows,
    Columns,
}

/// The selected block, inclusive at both ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub rows: RangeInclusive<u64>,
    pub cols: RangeInclusive<usize>,
    pub mode: SelectionMode,
}

/// What is under a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    None,
    Cell(Cell),
    Header(usize),
    /// Near the right edge of a column's header: resizes it.
    ColumnEdge(usize),
    RowNumber(u64),
    /// The chevron at a row number's left, which opens and closes the row.
    Expander(u64),
    /// Line `line` of open row `row`.
    Detail {
        row: u64,
        line: usize,
    },
    /// The chevron of line `line` of open row `row`, which shows the lines it holds or hides
    /// them.
    Fold {
        row: u64,
        line: usize,
    },
    Corner,
    VScrollbar,
    HScrollbar,
}

/// What the grid tells its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridAction {
    /// A plain click (pressed and released, without Shift or Ctrl) on this column's header:
    /// the caller sorts by it.
    Sort(usize),
    /// A right click at this point: the caller shows the context menu, which acts on the
    /// selection.
    Menu((i32, i32)),
    /// A right click on line `line` of open row `row`, at this point: the caller shows the
    /// line's menu. The line is picked ([`Grid::picked`]).
    DetailMenu { row: u64, line: usize, at: (i32, i32) },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// Selecting from the anchor to the cell under the pointer.
    Select(SelectionMode),
    Resize {
        col: usize,
        x0: f64,
        w0: i32,
    },
}

/// Logical-pixel sizes, multiplied by the scale. A cell's padding is the room every row and
/// control keeps for its text.
const PAD: f32 = TEXT_INSET;
const GUTTER: f32 = crate::widgets::scrollbar::GUTTER;
const EDGE: f32 = 4.0;
const MIN_COL: f32 = 40.0;
const START_COL_MAX: f32 = 320.0;
const AUTOSIZE_MAX: f32 = 900.0;
/// Rows sampled for a column's first width.
const SAMPLE_ROWS: u64 = 50;
/// Space opens or closes at most this many selected rows; a larger selection, only the
/// cursor's.
pub const TOGGLE_ROWS: u64 = 100;

/// Space opens rows until they hold this many lines, more at the next press: each row's lines
/// are read when it opens, a large JSON value's members all, which for many rows would hold
/// the window up.
pub const TOGGLE_LINES: usize = 20_000;
/// A column's first width takes its type in only while that makes it at most this many times
/// as wide as its name and values alone. The type is small and faint, and every column shows
/// one, so this is generous.
pub const TYPE_GROWTH: f32 = 3.0;

/// The kept runs: one per cell seen lately, keyed by (row, column). Row numbers use the column
/// `u32::MAX`.
#[derive(Default)]
struct RunCache {
    map: HashMap<(u64, u32), (Run, CellKind)>,
    /// Shaped since created, for tests and measurements.
    shaped: u64,
}

const ROW_NUMBER: u32 = u32::MAX;

pub struct Grid {
    rect: Rect,
    scale: f32,
    face: Face,
    /// Column widths in physical pixels, and their prefix sums (one more).
    widths: Vec<i32>,
    offsets: Vec<i64>,
    /// Per column, whether its width came from its name alone, the result having no rows when
    /// it was measured: the first draw with rows measures it again. A width the user sets is
    /// no longer waiting.
    from_name: Vec<bool>,
    /// Per column, whether the user dragged its width: values that come to read longer
    /// ([`Grid::widen_to_fit`]) leave it as the user made it. Fitting it to its values
    /// ([`Grid::autosize`]) gives it back to them.
    dragged: Vec<bool>,
    /// The rows and columns, scrolled both ways (see the module).
    scroll: ScrollView,
    cursor: Cell,
    anchor: Cell,
    mode: SelectionMode,
    drag: Option<Drag>,
    hover: Hit,
    /// The modifiers of the last key, press or wheel: a release with Shift or Ctrl held is no
    /// plain click.
    mods: ModifiersState,
    /// What the last press with the left button was on: a header click sorts when it is
    /// released there, and a double click is two presses on the same column edge.
    pressed: Option<Hit>,
    cache: RunCache,
    /// Plain ASCII cells skip shaping (see `Text::shape_cell`).
    ascii_fast_path: bool,
    headers: Vec<Run>,
    /// The columns' types, shaped with the headers.
    types: Vec<Run>,
    null_run: Option<Run>,
    /// (source generation, text generation, columns, source look) the runs and widths were
    /// made for.
    made_for: Option<(u64, u64, usize, u64)>,
    /// Scratch for cell text.
    raw: String,
    line: String,
    /// Scratch for the spans of a cell's line: a binary value's size, line break marks.
    spans: Vec<Span>,
    /// Row count at the last draw, for hit-testing and scrolling between frames.
    rows: u64,
    /// Line metrics of the face at the last draw.
    row_h: i32,
    text_h: i32,
    rownum_w: i32,
    /// The header's height at the last draw.
    head_h: i32,
    /// The open rows, in order ([`details`]).
    open: Vec<details::Open>,
    /// The line of an open row picked last: its row and index.
    picked: Option<(u64, usize)>,
    /// The grid has the keyboard: its selection and cursor are in the accent's colours, else
    /// neutral.
    pub focused: bool,
}

impl Default for Grid {
    fn default() -> Self {
        Grid::new()
    }
}

impl Grid {
    pub fn new() -> Grid {
        Grid {
            rect: Rect::default(),
            scale: 1.0,
            face: Face::Sans,
            widths: Vec::new(),
            offsets: vec![0],
            from_name: Vec::new(),
            dragged: Vec::new(),
            scroll: ScrollView::new(true, true),
            cursor: Cell::default(),
            anchor: Cell::default(),
            mode: SelectionMode::Cells,
            drag: None,
            hover: Hit::None,
            mods: ModifiersState::empty(),
            pressed: None,
            cache: RunCache::default(),
            ascii_fast_path: true,
            headers: Vec::new(),
            types: Vec::new(),
            null_run: None,
            made_for: None,
            raw: String::new(),
            line: String::new(),
            spans: Vec::new(),
            rows: 0,
            row_h: 22,
            text_h: 18,
            rownum_w: 40,
            head_h: 24,
            open: Vec::new(),
            picked: None,
            focused: true,
        }
    }

    /// Where the grid was drawn last, in physical pixels.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Takes the scale and the glide of `ui`, the first thing a draw or an input does: column
    /// widths scale with it (runs are shaped again at the text's new size, which the text's
    /// generation says), and steps glide as it says.
    fn take_ui(&mut self, ui: &Ui) {
        let k = ui.scale / self.scale;
        let rescale = ui.scale != self.scale && self.scale > 0.0;
        self.scale = ui.scale;
        if rescale {
            for w in &mut self.widths {
                *w = (*w as f32 * k).round() as i32;
            }
            self.update_offsets();
        }
        self.scroll.set_glide(ui.glide);
    }

    /// Plain ASCII cells through the fast path (the default) or shaped in full like the rest.
    pub fn set_ascii_fast_path(&mut self, on: bool) {
        if on != self.ascii_fast_path {
            self.ascii_fast_path = on;
            self.made_for = None;
        }
    }

    pub fn set_face(&mut self, face: Face) {
        self.face = face;
        self.made_for = None;
    }

    pub fn cursor(&self) -> Cell {
        self.cursor
    }

    /// The scroll offsets shown, in pixels.
    pub fn scroll(&self) -> (i64, i64) {
        self.scroll.offset()
    }

    pub fn column_widths(&self) -> &[i32] {
        &self.widths
    }

    /// Runs shaped since the grid was made.
    pub fn runs_shaped(&self) -> u64 {
        self.cache.shaped
    }

    /// Runs kept now.
    pub fn runs_kept(&self) -> usize {
        self.cache.map.len()
    }

    /// Drops the kept cell runs but nothing else: the rows were put in another order or
    /// filtered, so row indexes show other cells. Widths, the cursor and the scroll stay (the
    /// cursor is clamped to the rows at the next draw).
    pub fn forget_cells(&mut self) {
        self.cache.map.clear();
        self.close_rows();
    }

    /// Puts the cursor (and the anchor) on `cell` and shows it.
    pub fn select_cell(&mut self, cell: Cell, now: Instant) {
        self.move_cursor((cell.row as i64, cell.col as i64), false, now);
    }

    /// Drops every kept run and measures the widths again, as for a new result.
    pub fn forget_runs(&mut self) {
        self.close_rows();
        self.cache.map = HashMap::new();
        self.headers.clear();
        self.types.clear();
        self.null_run = None;
        self.made_for = None;
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn pad(&self) -> i32 {
        self.px(PAD)
    }

    fn gutter(&self) -> i32 {
        self.px(GUTTER)
    }

    fn header_h(&self) -> i32 {
        self.head_h
    }

    /// The scrolled area: below the header, right of the row numbers.
    pub fn body(&self) -> Rect {
        let r = self.rect;
        let (hh, rw) = (self.header_h(), self.rownum_w);
        Rect::new(r.x + rw, r.y + hh, (r.w - rw).max(0), (r.h - hh).max(0))
    }

    fn content_w(&self) -> i64 {
        *self.offsets.last().unwrap_or(&0)
    }

    fn content_h(&self) -> i64 {
        self.rows as i64 * self.row_h as i64 + self.details_h()
    }

    /// Lays the scrolled view out on the body, for the content plus room for the bars that lie
    /// over its edges. Done whenever the body or the content changes, so the limits hold for
    /// what shows; the offsets come back within them only at a draw (with `clamp`), once the
    /// rows, the row height and the row numbers' width are up to date too. Then fewer rows (a
    /// filter) or a larger view bring them back, else rows past the end would show as blank
    /// space and clicks land on nothing. A glide keeps to them as it steps.
    fn layout_scroll(&mut self, clamp: bool) {
        let (body, g) = (self.body(), self.gutter() as i64);
        let content = (self.content_w() + g, self.content_h() + g);
        if clamp {
            self.scroll.layout(body, body, content, self.scale);
        } else {
            self.scroll.set_geometry(body, body, content, self.scale);
        }
    }

    fn update_offsets(&mut self) {
        self.offsets.clear();
        self.offsets.push(0);
        let mut x = 0i64;
        for &w in &self.widths {
            x += w as i64;
            self.offsets.push(x);
        }
        self.layout_scroll(false);
    }

    /// The column at content x `x` (clamped to the columns).
    fn col_at(&self, x: i64) -> usize {
        let n = self.widths.len();
        if n == 0 {
            return 0;
        }
        (self.offsets.partition_point(|&o| o <= x).saturating_sub(1)).min(n - 1)
    }

    /// Makes sure widths, header runs and the kept runs fit the source and the text: a new
    /// result or a new size starts them over.
    fn sync(&mut self, src: &dyn GridSource, text: &mut Text) {
        // Rows 22 and the header 24 at the design's font, taller with a larger one.
        let m = text.metrics(self.face);
        self.text_h = m.height;
        self.row_h = self.px(GRID_ROW_HEIGHT).max(m.height + self.px(4.0));
        self.head_h = self.px(GRID_HEADER_HEIGHT).max(text.metrics(Face::SmallBold).height + self.px(8.0));
        self.rows = src.row_count();
        let ncols = src.column_count();
        let key = (src.generation(), text.generation(), ncols, src.look());
        let mut new_columns = false;
        if self.made_for != Some(key) {
            new_columns = self.made_for.is_none_or(|(g, _, n, _)| g != key.0 || n != ncols) || self.widths.len() != ncols;
            self.cache.map.clear();
            self.headers = (0..ncols).map(|c| text.shape(src.column_name(c), Face::SmallBold)).collect();
            self.types = (0..ncols).map(|c| text.shape(src.column_type(c), Face::MonoTiny)).collect();
            self.null_run = Some(text.shape("NULL", Face::Small));
            if new_columns {
                self.widths = vec![0; ncols];
                self.from_name = vec![true; ncols];
                self.dragged = vec![false; ncols];
                self.cursor = Cell::default();
                self.anchor = Cell::default();
                self.mode = SelectionMode::Cells;
                self.scroll.reset();
                self.close_rows();
            }
            self.made_for = Some(key);
        }
        if new_columns || (self.rows > 0 && self.from_name.contains(&true)) {
            self.measure_columns(src, text);
        }
        // Fewer rows than before (a filter): the cursor and the anchor stay on rows that exist.
        if self.rows > 0 {
            let last = self.rows - 1;
            self.cursor.row = self.cursor.row.min(last);
            self.anchor.row = self.anchor.row.min(last);
        }
        let rows = self.rows;
        self.open.retain(|o| o.row < rows);
        // Digits of the last row number, plus padding and the chevron's room: 40 at least.
        let digits = self.rows.max(1).ilog10() as usize + 1;
        let digit_w = text.measure("0", Face::MonoTiny);
        self.rownum_w = ((digit_w * digits.max(2) as f32).ceil() as i32 + self.px(16.0) + self.px(details::EXPANDER) - self.px(8.0)).max(self.px(40.0));
        self.layout_scroll(true);
    }

    /// Measures the columns still waiting for their first width: all of a new result's, and at
    /// the first draw with rows, those its names alone measured. This is the one time widths
    /// change by themselves (see the module).
    fn measure_columns(&mut self, src: &dyn GridSource, text: &mut Text) {
        for col in 0..self.widths.len() {
            if self.from_name[col] {
                self.widths[col] = self.start_width(src, text, col);
                self.from_name[col] = self.rows == 0;
            }
        }
        self.update_offsets();
    }

    /// A column's first width: its name or its first rows, whichever is wider, within limits;
    /// with its type too, unless that alone would widen it more than [`TYPE_GROWTH`] times.
    fn start_width(&mut self, src: &dyn GridSource, text: &mut Text, col: usize) -> i32 {
        let mut w = 0.0f32;
        for row in 0..src.row_count().min(SAMPLE_ROWS) {
            let (run, _) = self.run(src, text, row, col);
            w = w.max(run.width());
        }
        ((self.with_header(col, w).ceil() as i32) + 2 * self.pad()).clamp(self.px(MIN_COL), self.px(START_COL_MAX))
    }

    /// The width a column's text needs, given its values need `values`: the name's, and the
    /// name's with the type after it when that does not widen it too much.
    fn with_header(&self, col: usize, values: f32) -> f32 {
        let name = self.headers.get(col).map_or(0.0, Run::width);
        let base = values.max(name);
        let ty = self.types.get(col).map_or(0.0, Run::width);
        if ty <= 0.0 {
            return base;
        }
        let full = values.max(name + self.px(TYPE_GAP) as f32 + ty);
        // Compared as the columns would be, padding and all.
        let pad = 2.0 * self.pad() as f32;
        if full + pad <= (base + pad) * TYPE_GROWTH { full } else { base }
    }

    /// The room column `col`'s header has for its name and type: what its padding leaves, and
    /// the arrow of a sorted column.
    fn header_room(&self, src: &dyn GridSource, col: usize) -> i32 {
        let arrow = if src.column_sort(col).is_some() { self.px(SORT_ROOM) } else { 0 };
        self.widths[col] - 2 * self.pad() - arrow
    }

    /// The width of column `col`'s type in its header with the gap before it, where the type
    /// shows there: it has one, and `room` holds it with the whole name.
    fn type_shown(&self, col: usize, room: i32) -> Option<i32> {
        let ty = self.types.get(col).filter(|t| !t.is_empty())?;
        let w = self.px(TYPE_GAP) + ty.width().ceil() as i32;
        (self.headers[col].width().ceil() as i32 + w <= room).then_some(w)
    }

    /// The whole header under (x, y), for its tooltip, where the column has no room for it: the
    /// name, and the full type after it.
    pub fn header_tip(&self, src: &dyn GridSource, x: f64, y: f64) -> Option<String> {
        let Hit::Header(col) = self.hit(x, y) else { return None };
        if col >= src.column_count() || col >= self.headers.len() {
            return None;
        }
        let room = self.header_room(src, col);
        let whole = if src.column_type(col).is_empty() { self.headers[col].width().ceil() as i32 <= room } else { self.type_shown(col, room).is_some() };
        if whole {
            return None;
        }
        let (name, ty) = (src.column_name(col), src.column_type(col));
        Some(if ty.is_empty() { name.to_string() } else { format!("{name}\n{ty}") })
    }

    /// The rows and columns on screen at the offsets shown.
    fn visible(&self) -> (std::ops::Range<u64>, std::ops::Range<usize>) {
        let body = self.body();
        let (sx, sy) = self.scroll.offset();
        let first = self.row_near(sy).min(self.rows);
        let last = if self.rows == 0 { 0 } else { (self.row_near(sy + body.h as i64) + 1).min(self.rows) };
        if self.widths.is_empty() {
            return (first..last.max(first), 0..0);
        }
        let c0 = self.col_at(sx);
        let c1 = self.col_at(sx + body.w as i64) + 1;
        (first..last.max(first), c0..c1.min(self.widths.len()))
    }

    fn selected_rows(&self) -> RangeInclusive<u64> {
        self.anchor.row.min(self.cursor.row)..=self.anchor.row.max(self.cursor.row)
    }

    fn selected_cols(&self) -> RangeInclusive<usize> {
        self.anchor.col.min(self.cursor.col)..=self.anchor.col.max(self.cursor.col)
    }

    /// The selection, if the grid has rows and columns.
    pub fn selection(&self) -> Option<Selection> {
        if self.rows == 0 || self.widths.is_empty() {
            return None;
        }
        let last_row = self.rows - 1;
        let last_col = self.widths.len() - 1;
        let (rows, cols) = match self.mode {
            SelectionMode::Cells => (self.selected_rows(), self.selected_cols()),
            SelectionMode::Rows => (self.selected_rows(), 0..=last_col),
            SelectionMode::Columns => (0..=last_row, self.selected_cols()),
        };
        Some(Selection { rows, cols, mode: self.mode })
    }

    fn is_selected(&self, row: u64, col: usize) -> bool {
        match self.mode {
            SelectionMode::Cells => self.selected_rows().contains(&row) && self.selected_cols().contains(&col),
            SelectionMode::Rows => self.selected_rows().contains(&row),
            SelectionMode::Columns => self.selected_cols().contains(&col),
        }
    }

    /// The largest offset sideways, as of the last layout.
    pub fn max_x(&self) -> i64 {
        self.scroll.max().0
    }

    /// The largest offset down, as of the last layout.
    pub fn max_y(&self) -> i64 {
        self.scroll.max().1
    }

    /// The vertical scrollbar, when the rows do not fit.
    pub fn vbar(&self) -> Option<Scrollbar> {
        self.scroll.vbar()
    }

    /// What is at (`x`, `y`), in physical pixels.
    pub fn hit(&self, x: f64, y: f64) -> Hit {
        let r = self.rect;
        if !r.contains(x, y) {
            return Hit::None;
        }
        match self.scroll.bar_at(x, y) {
            Some(Bar::Vertical) => return Hit::VScrollbar,
            Some(Bar::Horizontal) => return Hit::HScrollbar,
            None => {}
        }
        let body = self.body();
        let (sx, sy) = self.scroll.offset();
        let in_header = y < body.y as f64;
        let in_rownum = x < body.x as f64;
        if in_header && in_rownum {
            return Hit::Corner;
        }
        if in_header {
            let cx = x as i64 - body.x as i64 + sx;
            if self.widths.is_empty() || cx >= self.content_w() + self.px(EDGE) as i64 {
                return Hit::None;
            }
            // The edge between two columns belongs to the one on its left.
            let edge = self.px(EDGE) as i64;
            let col = self.col_at(cx + edge);
            let right = self.offsets[col + 1];
            if (cx - right).abs() <= edge {
                return Hit::ColumnEdge(col);
            }
            if cx < self.offsets[col] + edge && col > 0 && (cx - self.offsets[col]).abs() <= edge {
                return Hit::ColumnEdge(col - 1);
            }
            return Hit::Header(self.col_at(cx));
        }
        let cy = y as i64 - body.y as i64 + sy;
        let row = match self.part_at(cy) {
            None | Some(details::Part::Detail(_, None)) => return Hit::None,
            Some(details::Part::Detail(row, Some(line))) => {
                return if in_rownum {
                    Hit::None
                } else if self.on_fold(row, line, x) {
                    Hit::Fold { row, line }
                } else {
                    Hit::Detail { row, line }
                };
            }
            Some(details::Part::Row(row)) => row,
        };
        if in_rownum {
            return if x < (r.x + self.px(details::EXPANDER)) as f64 { Hit::Expander(row) } else { Hit::RowNumber(row) };
        }
        let cx = x as i64 - body.x as i64 + sx;
        if self.widths.is_empty() || cx >= self.content_w() {
            return Hit::None;
        }
        Hit::Cell(Cell { row, col: self.col_at(cx) })
    }

    /// The pointer shape: a resize arrow over a column edge and while resizing.
    pub fn cursor_icon(&self) -> CursorIcon {
        match (self.drag, self.hover) {
            (Some(Drag::Resize { .. }), _) | (None, Hit::ColumnEdge(_)) => CursorIcon::ColResize,
            _ => CursorIcon::Default,
        }
    }

    /// Scrolls so the cursor cell shows whole (as far as it fits), clear of the bars over the
    /// edges; gliding there with `glide`. In whole rows only the row is shown.
    fn reveal_cursor(&mut self, glide: bool, now: Instant) {
        let g = self.gutter() as i64;
        let (rh, cur) = (self.row_h as i64, self.cursor);
        let top = self.row_top(cur.row);
        self.scroll.reveal(None, Some((top, top + rh + g)), glide, now);
        if !self.widths.is_empty() && self.mode != SelectionMode::Rows {
            let (left, right) = (self.offsets[cur.col], self.offsets[cur.col + 1]);
            self.scroll.reveal(Some((left, right + g)), None, glide, now);
        } else {
            let gx = self.scroll.goal().0;
            self.scroll.go_x(gx, glide, now);
        }
    }

    /// Moves the cursor to `to` (clamped); with `extend` the anchor stays and the block grows.
    fn move_cursor(&mut self, to: (i64, i64), extend: bool, now: Instant) {
        if self.rows == 0 || self.widths.is_empty() {
            return;
        }
        let row = to.0.clamp(0, self.rows as i64 - 1) as u64;
        let col = to.1.clamp(0, self.widths.len() as i64 - 1) as usize;
        self.cursor = Cell { row, col };
        // The line picked is the cursor's no more.
        self.picked = None;
        if !extend {
            self.anchor = self.cursor;
            self.mode = SelectionMode::Cells;
        }
        self.reveal_cursor(true, now);
    }

    /// Rows in a page: the whole rows that fit the body.
    fn page_rows(&self) -> i64 {
        ((self.body().h - self.gutter()) / self.row_h.max(1)).max(1) as i64
    }

    /// A key; whether it changed anything, `None` for a key that is not the grid's. Arrows move
    /// the cell cursor (with Shift they extend the selection), Page Up/Down by a page, Home/End
    /// to the first/last column (with Ctrl to the first/last row), Ctrl+A selects all,
    /// Shift+Space the rows and Ctrl+Space the columns of the selection, and Space alone opens
    /// or closes the selected rows ([`Grid::toggle_selected`]), once per press: held down, it
    /// `repeat`s, which the rows' lines read anew each time would make flicker.
    fn key(&mut self, key: &Key, repeat: bool, src: &dyn GridSource, now: Instant) -> Option<bool> {
        let (shift, ctrl) = (self.mods.shift_key(), self.mods.control_key());
        let cur = (self.cursor.row as i64, self.cursor.col as i64);
        let last_row = self.rows as i64 - 1;
        let last_col = self.widths.len() as i64 - 1;
        let before = (self.cursor, self.anchor, self.mode, self.scroll.goal());
        match key {
            Key::Named(NamedKey::ArrowUp) => self.move_cursor((if ctrl { 0 } else { cur.0 - 1 }, cur.1), shift, now),
            Key::Named(NamedKey::ArrowDown) => self.move_cursor((if ctrl { last_row } else { cur.0 + 1 }, cur.1), shift, now),
            Key::Named(NamedKey::ArrowLeft) => self.move_cursor((cur.0, if ctrl { 0 } else { cur.1 - 1 }), shift, now),
            Key::Named(NamedKey::ArrowRight) => self.move_cursor((cur.0, if ctrl { last_col } else { cur.1 + 1 }), shift, now),
            Key::Named(NamedKey::PageUp) => self.move_cursor((cur.0 - self.page_rows(), cur.1), shift, now),
            Key::Named(NamedKey::PageDown) => self.move_cursor((cur.0 + self.page_rows(), cur.1), shift, now),
            Key::Named(NamedKey::Home) => self.move_cursor(if ctrl { (0, cur.1) } else { (cur.0, 0) }, shift, now),
            Key::Named(NamedKey::End) => self.move_cursor(if ctrl { (last_row, cur.1) } else { (cur.0, last_col) }, shift, now),
            Key::Named(NamedKey::Space) if shift => self.mode = SelectionMode::Rows,
            Key::Named(NamedKey::Space) if ctrl => self.mode = SelectionMode::Columns,
            Key::Named(NamedKey::Space) if !self.mods.alt_key() && !self.mods.super_key() => return Some(!repeat && self.toggle_selected(src, now)),
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("a") => self.select_all(),
            _ => return None,
        }
        Some(before != (self.cursor, self.anchor, self.mode, self.scroll.goal()))
    }

    /// Space: the selected rows open, or close if all of them are open. A selection of more
    /// than [`TOGGLE_ROWS`] rows (all of them, a column) opens or closes the cursor's row only;
    /// rows open until they hold [`TOGGLE_LINES`] lines, and the next press opens more.
    /// Whether anything changed.
    pub fn toggle_selected(&mut self, src: &dyn GridSource, now: Instant) -> bool {
        let Some(rows) = self.toggle_rows() else { return false };
        let all_open = rows.clone().all(|r| self.is_open(r));
        let cursor = self.cursor;
        if all_open {
            for row in rows.rev() {
                self.toggle_row(src, row, now);
            }
            return true;
        }
        // The cursor's row first, then the others from the top, until they hold enough lines.
        let mut lines = 0;
        for row in std::iter::once(cursor.row).chain(rows.filter(|&r| r != cursor.row)) {
            if lines >= TOGGLE_LINES {
                break;
            }
            if !self.is_open(row) && self.toggle_row(src, row, now) {
                lines += self.details(row).map_or(0, <[DetailLine]>::len);
            }
        }
        // The cursor's row shows, its lines below it as far as they fit.
        self.reveal_lines(cursor.row, now);
        true
    }

    /// The rows Space opens or closes ([`Grid::toggle_selected`]): the selected ones, or the
    /// cursor's alone of a selection of more than [`TOGGLE_ROWS`] rows or of whole columns.
    pub fn toggle_rows(&self) -> Option<RangeInclusive<u64>> {
        let sel = self.selection()?;
        let few = sel.mode != SelectionMode::Columns && sel.rows.end() - sel.rows.start() < TOGGLE_ROWS;
        Some(if few { sel.rows } else { self.cursor.row..=self.cursor.row })
    }

    pub fn select_all(&mut self) {
        if self.rows == 0 || self.widths.is_empty() {
            return;
        }
        self.picked = None;
        self.anchor = Cell::default();
        self.cursor = Cell { row: self.rows - 1, col: self.widths.len() - 1 };
        self.mode = SelectionMode::Cells;
    }

    /// Selects whole rows `from..=to`, the cursor on `to`.
    pub fn select_rows(&mut self, from: u64, to: u64) {
        self.picked = None;
        self.anchor = Cell { row: from, col: 0 };
        self.cursor = Cell { row: to, col: self.cursor.col.min(self.widths.len().saturating_sub(1)) };
        self.anchor.col = self.cursor.col;
        self.mode = SelectionMode::Rows;
    }

    /// Selects whole columns `from..=to`, the cursor in `to`.
    pub fn select_columns(&mut self, from: usize, to: usize) {
        self.picked = None;
        self.anchor = Cell { row: self.cursor.row, col: from };
        self.cursor = Cell { row: self.cursor.row, col: to };
        self.mode = SelectionMode::Columns;
    }

    /// A column's width changed (a drag, a double click on its edge): what follows moves along,
    /// and the view stops any sideways glide within the new width.
    fn resized(&mut self, col: usize, w: i32) {
        self.widths[col] = w;
        self.from_name[col] = false;
        self.update_offsets();
        let x = self.scroll.offset().0;
        self.scroll.jump_x(x);
    }

    /// The pointer moved; whether anything shows differently.
    fn pointer_move(&mut self, x: f64, y: f64, now: Instant) -> bool {
        let hover = self.hit(x, y);
        let mut changed = hover != self.hover;
        self.hover = hover;
        // The bars: the one under the pointer, and a thumb being dragged.
        changed |= self.scroll.drag(x, y);
        match self.drag {
            None => {}
            Some(Drag::Resize { col, x0, w0 }) => {
                let w = (w0 + (x - x0).round() as i32).max(self.px(MIN_COL));
                if self.widths.get(col).is_some_and(|&old| old != w) {
                    self.resized(col, w);
                    self.dragged[col] = true;
                    changed = true;
                }
            }
            Some(Drag::Select(mode)) => changed |= self.drag_select(mode, x, y, now),
        }
        changed
    }

    /// Selecting by dragging: the cursor follows the pointer, clamped to the cells, and the
    /// view scrolls when it leaves the rows.
    fn drag_select(&mut self, mode: SelectionMode, x: f64, y: f64, now: Instant) -> bool {
        if self.rows == 0 || self.widths.is_empty() {
            return false;
        }
        let body = self.body();
        let (sx, sy) = self.scroll.offset();
        let cy = (y as i64 - body.y as i64 + sy).clamp(0, self.content_h() - 1);
        let cx = (x as i64 - body.x as i64 + sx).clamp(0, self.content_w() - 1);
        let mut to = self.cursor;
        if mode != SelectionMode::Columns {
            to.row = self.row_near(cy);
        }
        if mode != SelectionMode::Rows {
            to.col = self.col_at(cx);
        }
        let before = (self.cursor, self.scroll.goal());
        self.cursor = to;
        self.mode = mode;
        // Following the pointer jumps rather than glides.
        self.reveal_cursor(false, now);
        before != (self.cursor, self.scroll.goal())
    }

    /// Takes one input (see the module's protocol): the keys, and the pointer and the wheel the
    /// caller gives it, which are those over the grid and, while it holds a press
    /// ([`Grid::held`]), all of them up to the release. `src` is what it shows: a double click
    /// on a column's edge measures the column's values.
    pub fn handle(&mut self, ui: &mut Ui, _host: &mut dyn Host, input: &Input, src: &dyn GridSource) -> Reply<GridAction> {
        self.take_ui(ui);
        let now = ui.now;
        match *input {
            Input::Key(ref k) => {
                self.mods = k.mods;
                self.key(&k.key, k.repeat, src, now).map_or(Reply::Ignored, Reply::changed)
            }
            Input::PointerMove { x, y } => Reply::changed(self.pointer_move(x, y, now)),
            Input::Press { x, y, button, clicks, mods } => {
                self.mods = mods;
                let moved = self.pointer_move(x, y, now);
                match button {
                    MouseButton::Left => Reply::changed(self.press(x, y, clicks, src, ui.text, now) || moved),
                    MouseButton::Right => {
                        let at = (x as i32, y as i32);
                        match self.select_for_menu(x, y, now) {
                            Some((row, line)) => Reply::Action(GridAction::DetailMenu { row, line, at }),
                            None => Reply::Action(GridAction::Menu(at)),
                        }
                    }
                    _ => Reply::changed(moved),
                }
            }
            Input::Release { x, y, button: MouseButton::Left } => self.release(x, y),
            Input::WheelLines { x, y, mods } => {
                self.mods = mods;
                // Shift turns a vertical wheel sideways.
                Reply::changed(self.scroll.wheel(x, y, mods.shift_key(), self.row_h, now))
            }
            // A touchpad moves at once.
            Input::WheelPixels { x, y } => Reply::changed(self.scroll.wheel_pixels(x, y)),
            Input::Release { .. } | Input::Ime(_) | Input::PointerLeft => Reply::Ignored,
        }
    }

    /// Whether the grid holds a press it took (a selection or a column's width being dragged,
    /// or a scrollbar's thumb): the pointer is its until the button is let go.
    pub fn held(&self) -> bool {
        self.drag.is_some() || self.scroll.dragging()
    }

    /// The left button pressed at (x, y), the `clicks`th press in a row there. Whether anything
    /// shows differently.
    fn press(&mut self, x: f64, y: f64, clicks: u8, src: &dyn GridSource, text: &mut Text, now: Instant) -> bool {
        let hit = self.hit(x, y);
        let double = clicks >= 2 && self.pressed == Some(hit);
        self.pressed = Some(hit);
        let shift = self.mods.shift_key();
        match hit {
            Hit::None => return false,
            Hit::Corner => self.select_all(),
            Hit::ColumnEdge(col) if double => {
                self.pressed = None;
                return self.autosize(col, src, text);
            }
            Hit::ColumnEdge(col) => self.drag = Some(Drag::Resize { col, x0: x, w0: self.widths[col] }),
            Hit::Header(col) => {
                let from = if shift && self.mode == SelectionMode::Columns { self.anchor.col } else { col };
                self.select_columns(from, col);
                self.drag = Some(Drag::Select(SelectionMode::Columns));
            }
            Hit::RowNumber(row) => {
                let from = if shift && self.mode == SelectionMode::Rows { self.anchor.row } else { row };
                self.select_rows(from, row);
                self.drag = Some(Drag::Select(SelectionMode::Rows));
            }
            Hit::Expander(row) => {
                self.pressed = None;
                self.toggle_row(src, row, now);
            }
            Hit::Detail { row, line } => self.pick(row, line, now),
            Hit::Fold { row, line } => {
                self.toggle_line(row, line);
                self.pick(row, line, now);
            }
            Hit::Cell(cell) => {
                self.picked = None;
                self.cursor = cell;
                if !shift {
                    self.anchor = cell;
                }
                self.mode = SelectionMode::Cells;
                self.drag = Some(Drag::Select(SelectionMode::Cells));
            }
            Hit::VScrollbar | Hit::HScrollbar => {
                // The thumb is grabbed; beside it, a page towards the click.
                let body = self.body();
                let page = ((body.w - self.gutter()) as i64, (body.h - self.gutter()) as i64);
                self.scroll.press(x, y, page, now);
            }
        }
        true
    }

    /// The left button let go at (x, y): a drag ends, and a header clicked and let go on it,
    /// without Shift or Ctrl, is to be sorted by.
    fn release(&mut self, x: f64, y: f64) -> Reply<GridAction> {
        let sort = match (self.drag, self.pressed) {
            (Some(Drag::Select(SelectionMode::Columns)), Some(Hit::Header(col)))
                if !self.mods.shift_key() && !self.mods.control_key() && self.hit(x, y) == Hit::Header(col) =>
            {
                Some(col)
            }
            _ => None,
        };
        let ended = self.drag.take().is_some() | self.scroll.release();
        match sort {
            Some(col) => Reply::Action(GridAction::Sort(col)),
            None => Reply::changed(ended),
        }
    }

    /// Picks line `line` of open row `row` and puts the cursor on its column's cell, without
    /// scrolling: the line shows, and the cell is the line's.
    fn pick(&mut self, row: u64, line: usize, _now: Instant) {
        let Some(col) = self.details(row).and_then(|l| l.get(line)).map(|l| l.col) else { return };
        self.picked = Some((row, line));
        self.cursor = Cell { row, col: col.min(self.widths.len().saturating_sub(1)) };
        self.anchor = self.cursor;
        self.mode = SelectionMode::Cells;
    }

    /// A right click at (x, y), before the menu: it acts on the selection, so a click on a cell,
    /// a header or a row number outside the selection selects that first. On a line of an open
    /// row it picks the line, which the line's menu acts on: its row and index.
    fn select_for_menu(&mut self, x: f64, y: f64, now: Instant) -> Option<(u64, usize)> {
        let hit = self.hit(x, y);
        if let Hit::Detail { row, line } | Hit::Fold { row, line } = hit {
            self.pick(row, line, now);
            return Some((row, line));
        }
        let inside = self.selection().is_some_and(|sel| match hit {
            Hit::Cell(c) => sel.rows.contains(&c.row) && sel.cols.contains(&c.col),
            Hit::Header(c) => sel.cols.contains(&c) && sel.mode == SelectionMode::Columns,
            Hit::RowNumber(r) | Hit::Expander(r) => sel.rows.contains(&r) && sel.mode == SelectionMode::Rows,
            _ => true,
        });
        if inside {
            return None;
        }
        match hit {
            Hit::Cell(c) => self.select_cell(c, now),
            Hit::Header(c) => self.select_columns(c, c),
            Hit::RowNumber(row) | Hit::Expander(row) => self.select_rows(row, row),
            _ => {}
        }
        None
    }

    /// Sizes column `col` to its widest visible value and its name. Whether it changed.
    pub fn autosize(&mut self, col: usize, src: &dyn GridSource, text: &mut Text) -> bool {
        let Some(w) = self.fitted_width(col, src, text) else { return false };
        self.dragged[col] = false;
        if self.widths[col] == w {
            return false;
        }
        self.resized(col, w);
        true
    }

    /// Widens column `col` to its widest visible value and its name where they no longer fit,
    /// as [`Grid::autosize`] does, but never narrows it: for values that came to read longer
    /// than when the column was sized (times shown in another zone, or with more digits), so
    /// that they are not cut. A column whose width the user dragged keeps it. Whether it
    /// changed.
    pub fn widen_to_fit(&mut self, col: usize, src: &dyn GridSource, text: &mut Text) -> bool {
        if self.dragged.get(col).copied().unwrap_or(false) {
            return false;
        }
        let Some(w) = self.fitted_width(col, src, text) else { return false };
        if self.widths[col] >= w {
            return false;
        }
        self.resized(col, w);
        true
    }

    /// The width that fits column `col`'s widest visible value and its name; None past the
    /// columns, and before the grid has any (it was never drawn).
    fn fitted_width(&mut self, col: usize, src: &dyn GridSource, text: &mut Text) -> Option<i32> {
        if col >= self.widths.len() {
            return None;
        }
        self.sync(src, text);
        if col >= self.widths.len() {
            return None;
        }
        let (rows, _) = self.visible();
        let mut w = 0.0f32;
        for row in rows {
            let (run, kind) = self.run(src, text, row, col);
            let rw = if kind == CellKind::Null { self.null_run.as_ref().map_or(0.0, Run::width) } else { run.width() };
            w = w.max(rw);
        }
        let w = self.with_header(col, w);
        Some(((w.ceil() as i32) + 2 * self.pad() + 1).clamp(self.px(MIN_COL), self.px(AUTOSIZE_MAX)))
    }

    /// Scrolls to pixel offsets at once (tests, session restore).
    pub fn scroll_to(&mut self, x: i64, y: i64) {
        self.scroll.scroll_to(x, y);
    }

    /// Whether a glide is under way.
    pub fn animating(&self) -> bool {
        self.scroll.animating()
    }

    /// Moves glides on to `now`; whether another frame is wanted.
    pub fn animate(&mut self, now: Instant) -> bool {
        if self.scroll.animate(now) {
            let (x, y) = self.scroll.pointer();
            self.hover = self.hit(x, y);
        }
        self.animating()
    }

    /// The row height in physical pixels, as of the last draw.
    pub fn row_height(&self) -> i32 {
        self.row_h
    }
}

#[cfg(test)]
mod tests;
