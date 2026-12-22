//! Expanded rows: under a row the user opened, its columns as lines of a name and a value,
//! for reading a row of many columns at once; and inside a value the source sees into (JSON),
//! its members as lines of their own, indented. The source says what the lines are
//! ([`GridSource::details`]); the grid keeps them while the row is open, shapes the lines that
//! show, and lays the rows out around them.
//!
//! The lines span the width that shows, whatever the columns' scroll: they are read as a list,
//! not as part of the columns. Each is a row tall, so the rows below an open one move down by
//! its lines; the rows are then found by walking the open ones (few: the user opened each),
//! where without any a row's place is its index times the row height.
//!
//! A line that holds others (deeper lines follow it: a JSON object's members) starts folded,
//! a chevron before its name; a click on the chevron shows them, each holder of its own folded
//! in turn, as the portal shows a dynamic. The lines a line is known by stay those the source
//! gave (a menu's, a pick's), whatever shows.

use super::{CELL_BYTES, CellKind, Grid, GridSource, Hit, one_line};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Dir, Icon};
use crate::text::{Face, Run, Text};
use crate::theme::Theme;

/// Logical pixels above and below an open row's lines.
pub(super) const PAD_Y: f32 = 4.0;
/// Logical pixels each level inside a value is indented by.
const INDENT: f32 = 14.0;
/// Logical pixels between the names and the values.
const GAP: f32 = 16.0;
/// Logical pixels before a name where the chevron of a line that holds others is.
const FOLD: f32 = 16.0;
/// The names take at most this share of the width.
const NAMES_MAX: f32 = 0.4;
/// Logical pixels at the row numbers' left where a row's chevron opens and closes it.
pub(super) const EXPANDER: f32 = 16.0;
/// An open row shows at most this many lines; a source gives fewer.
pub(super) const MAX_LINES: usize = 5000;

/// One line of an open row: a column's name and value, or a value inside one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailLine {
    /// How far inside its column's value: 0 for the column itself.
    pub depth: u16,
    pub name: String,
    /// The value as its cell shows it; a value that holds others shows a summary of them.
    pub value: String,
    pub kind: CellKind,
    /// The column it is of: a click on the line puts the cursor on that column's cell.
    pub col: usize,
}

/// A row that is open, and its lines.
pub(super) struct Open {
    pub(super) row: u64,
    pub(super) lines: Vec<DetailLine>,
    /// Whether each line shows the lines it holds: none does at first.
    unfolded: Vec<bool>,
    /// The lines that show, by their index in `lines`: those no folded line holds.
    pub(super) shown: Vec<usize>,
    /// The name's and the value's runs of each line, shaped when it first shows: kept for the
    /// text generation `runs_for`.
    runs: Vec<Option<(Run, Run)>>,
    runs_for: Option<u64>,
    /// The widest name of the lines that show, for the same text generation; None once other
    /// lines show.
    names_w: Option<f32>,
}

impl Open {
    fn new(row: u64, lines: Vec<DetailLine>) -> Open {
        let unfolded = vec![false; lines.len()];
        let mut o = Open { row, lines, unfolded, shown: Vec::new(), runs: Vec::new(), runs_for: None, names_w: None };
        o.reshow();
        o
    }

    /// Whether line `i` holds others: the line after it is deeper.
    pub(super) fn holds(&self, i: usize) -> bool {
        matches!((self.lines.get(i), self.lines.get(i + 1)), (Some(l), Some(next)) if next.depth > l.depth)
    }

    /// Finds the lines that show anew, as a line is folded or unfolded.
    fn reshow(&mut self) {
        let mut shown = Vec::with_capacity(self.lines.len());
        let mut folded_at: Option<u16> = None;
        for (i, l) in self.lines.iter().enumerate() {
            if let Some(depth) = folded_at {
                if l.depth > depth {
                    continue;
                }
                folded_at = None;
            }
            shown.push(i);
            if !self.unfolded[i] && self.holds(i) {
                folded_at = Some(l.depth);
            }
        }
        self.shown = shown;
        self.names_w = None;
    }

    /// Where line `line` shows among the lines that do.
    fn place(&self, line: usize) -> Option<usize> {
        self.shown.binary_search(&line).ok()
    }
}

/// What lies at a height of the rows: a row, or a line of an open row's (None in the padding
/// around the lines).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Row(u64),
    Detail(u64, Option<usize>),
}

impl Grid {
    /// The pixels an open row's `lines` take under it.
    pub(super) fn lines_h(&self, lines: usize) -> i64 {
        lines as i64 * self.row_h as i64 + 2 * self.px(PAD_Y) as i64
    }

    /// The pixels every open row's lines take.
    pub(super) fn details_h(&self) -> i64 {
        self.open.iter().map(|o| self.lines_h(o.shown.len())).sum()
    }

    /// Where row `row` starts, down from the first, the lines of the open rows above it
    /// counted.
    pub(super) fn row_top(&self, row: u64) -> i64 {
        let above: i64 = self.open.iter().take_while(|o| o.row < row).map(|o| self.lines_h(o.shown.len())).sum();
        row as i64 * self.row_h.max(1) as i64 + above
    }

    /// What is at `y` down from the first row's top; None past the last row.
    pub(super) fn part_at(&self, y: i64) -> Option<Part> {
        let rh = self.row_h.max(1) as i64;
        let mut above = 0i64;
        for o in &self.open {
            let top = o.row as i64 * rh + above;
            if y < top + rh {
                break;
            }
            let lines = top + rh;
            let h = self.lines_h(o.shown.len());
            if y < lines + h {
                let at = y - lines - self.px(PAD_Y) as i64;
                let line = (at >= 0).then(|| (at / rh) as usize).and_then(|k| o.shown.get(k).copied());
                return Some(Part::Detail(o.row, line));
            }
            above += h;
        }
        let row = (y - above).div_euclid(rh);
        (row >= 0 && (row as u64) < self.rows).then_some(Part::Row(row as u64))
    }

    /// The row whose own line or lines are at `y`, clamped to the rows.
    pub(super) fn row_near(&self, y: i64) -> u64 {
        match self.part_at(y.max(0)) {
            Some(Part::Row(r) | Part::Detail(r, _)) => r,
            None => self.rows.saturating_sub(1),
        }
    }

    /// The row at the top of the view, as of the last draw: the lines of the open rows above it
    /// counted.
    pub fn first_row(&self) -> u64 {
        self.row_near(self.scroll.offset().1)
    }

    /// Whether row `row` is open.
    pub fn is_open(&self, row: u64) -> bool {
        self.open.binary_search_by_key(&row, |o| o.row).is_ok()
    }

    /// The open rows, in order.
    pub fn open_rows(&self) -> Vec<u64> {
        self.open.iter().map(|o| o.row).collect()
    }

    /// The lines of open row `row`, those folded away among them.
    pub fn details(&self, row: u64) -> Option<&[DetailLine]> {
        let i = self.open.binary_search_by_key(&row, |o| o.row).ok()?;
        Some(&self.open[i].lines)
    }

    /// Opens row `row` (its lines asked of `src` now) or closes it; whether it is open now.
    /// Opening shows as much of its lines as fits, gliding there.
    pub fn toggle_row(&mut self, src: &dyn GridSource, row: u64, now: std::time::Instant) -> bool {
        match self.open.binary_search_by_key(&row, |o| o.row) {
            Ok(i) => {
                self.open.remove(i);
                if self.picked.is_some_and(|(r, _)| r == row) {
                    self.picked = None;
                }
                self.layout_scroll(false);
                false
            }
            Err(i) if row < self.rows || row < src.row_count() => {
                let mut lines = Vec::new();
                src.details(row, &mut lines);
                lines.truncate(MAX_LINES);
                self.open.insert(i, Open::new(row, lines));
                self.layout_scroll(false);
                self.reveal_lines(row, now);
                true
            }
            Err(_) => false,
        }
    }

    /// Scrolls so open row `row` shows with as many of its lines as fit, gliding there.
    pub(super) fn reveal_lines(&mut self, row: u64, now: std::time::Instant) {
        let Ok(i) = self.open.binary_search_by_key(&row, |o| o.row) else { return };
        let (top, g) = (self.row_top(row), self.gutter() as i64);
        let h = self.lines_h(self.open[i].shown.len()).min((self.body().h as i64 - self.row_h as i64 - g).max(0));
        self.scroll.reveal(None, Some((top, top + self.row_h as i64 + h + g)), true, now);
    }

    /// Closes every open row.
    pub fn close_rows(&mut self) {
        self.open.clear();
        self.picked = None;
    }

    /// The line picked last (clicked, or right-clicked for its menu): its row and its index
    /// among the row's lines.
    pub fn picked(&self) -> Option<(u64, usize)> {
        self.picked
    }

    /// Whether line `line` of open row `row` shows the lines it holds.
    pub fn is_unfolded(&self, row: u64, line: usize) -> bool {
        self.open.iter().find(|o| o.row == row).is_some_and(|o| o.unfolded.get(line) == Some(&true))
    }

    /// Shows the lines that line `line` of open row `row` holds, or hides them again (those it
    /// holds keep whether they show theirs); whether it holds any.
    pub fn toggle_line(&mut self, row: u64, line: usize) -> bool {
        let Some(o) = self.open.iter_mut().find(|o| o.row == row) else { return false };
        if !o.holds(line) {
            return false;
        }
        o.unfolded[line] = !o.unfolded[line];
        o.reshow();
        // A picked line folded away is picked no more.
        if self.picked.is_some_and(|(r, p)| r == row && o.place(p).is_none()) {
            self.picked = None;
        }
        self.layout_scroll(false);
        true
    }

    /// Where line `line` of open row `row` was drawn last, in physical pixels; None for a row
    /// not open, a line folded away or one scrolled out of the body.
    pub fn line_rect(&self, row: u64, line: usize) -> Option<Rect> {
        let o = self.open.iter().find(|o| o.row == row)?;
        let k = o.place(line)?;
        let body = self.body();
        let y = body.y as i64 + self.row_top(row) + self.row_h as i64 + self.px(PAD_Y) as i64 + k as i64 * self.row_h as i64 - self.scroll.offset().1;
        let r = Rect::new(body.x, i32::try_from(y).ok()?, body.w, self.row_h);
        (r.y >= body.y && r.bottom() <= body.bottom()).then_some(r)
    }

    /// Where the chevron of line `line` of open row `row` is, in physical pixels, as of the last
    /// draw; None for a line that holds no others or does not show.
    pub fn fold_rect(&self, row: u64, line: usize) -> Option<Rect> {
        let r = self.line_rect(row, line)?;
        let x = self.fold_x(row, line)?;
        Some(Rect::new(x, r.y, self.px(FOLD), r.h))
    }

    /// Where the chevron of line `line` of open row `row` starts, if it holds others.
    fn fold_x(&self, row: u64, line: usize) -> Option<i32> {
        let o = self.open.iter().find(|o| o.row == row)?;
        o.holds(line).then(|| self.body().x + self.pad() + o.lines[line].depth as i32 * self.px(INDENT))
    }

    /// Whether `x` on line `line` of open row `row` is its chevron.
    pub(super) fn on_fold(&self, row: u64, line: usize, x: f64) -> bool {
        self.fold_x(row, line).is_some_and(|fx| x >= fx as f64 && x < (fx + self.px(FOLD)) as f64)
    }

    /// Where row `row`'s chevron is, in physical pixels, as of the last draw; None for a row
    /// scrolled out of the body.
    pub fn expander_rect(&self, row: u64) -> Option<Rect> {
        let body = self.body();
        let y = body.y as i64 + self.row_top(row) - self.scroll.offset().1;
        let r = Rect::new(self.rect.x, i32::try_from(y).ok()?, self.px(EXPANDER), self.row_h);
        (row < self.rows && r.y >= body.y && r.bottom() <= body.bottom()).then_some(r)
    }

    /// Draws open row `i`'s lines that show in `block`, the width of the body under its row:
    /// each line's name in the names' column, indented by its depth after the chevron of a
    /// line that holds others, and its value after them, as a cell of its kind shows it. Only
    /// the lines inside the clip are shaped.
    pub(super) fn draw_details(&mut self, c: &mut Canvas, text: &mut Text, theme: &Theme, i: usize, block: Rect) {
        let (rh, pad) = (self.row_h, self.pad());
        let grid_face = self.face;
        let (indent, gap, pad_y, fold) = (self.px(INDENT), self.px(GAP), self.px(PAD_Y), self.px(FOLD));
        let (picked, hover, focused, scale) = (self.picked, self.hover, self.focused, self.scale);
        let generation = text.generation();
        let o = &mut self.open[i];
        if o.runs_for != Some(generation) {
            o.runs = vec![None; o.lines.len()];
            o.runs_for = Some(generation);
            o.names_w = None;
        }
        let names_w = *o.names_w.get_or_insert_with(|| {
            let widest = o.shown.iter().map(|&k| &o.lines[k]).map(|l| l.depth as f32 * indent as f32 + text.measure(&l.name, Face::Small)).fold(0.0, f32::max);
            fold as f32 + widest
        });
        c.fill(block, theme.bg);
        c.fill(Rect::new(block.x, block.y, block.w, 1), theme.grid_line);
        c.fill(Rect::new(block.x, block.bottom() - 1, block.w, 1), theme.grid_line);
        let names_w = (names_w.ceil() as i32).min((block.w as f32 * NAMES_MAX) as i32).max(0);
        let top = block.y + pad_y;
        let clip = c.clip();
        let first = ((clip.y - top).max(0) / rh.max(1)) as usize;
        let last = (((clip.bottom() - top).max(0) + rh - 1) / rh.max(1)) as usize;
        let mut line = String::new();
        let mut spans = Vec::new();
        for (at, &k) in o.shown.iter().enumerate().take(last).skip(first) {
            let l = &o.lines[k];
            let y = top + at as i32 * rh;
            let row = Rect::new(block.x, y, block.w, rh);
            let on_fold = hover == (Hit::Fold { row: o.row, line: k });
            let under = (picked == Some((o.row, k))).then_some(if focused { theme.sel } else { theme.sel_blur });
            let ink = theme.ink(under);
            if let Some(fill) = under {
                c.fill(row, fill);
            } else if on_fold || hover == (Hit::Detail { row: o.row, line: k }) {
                c.fill_a(row, theme.fg, 10);
            }
            let holds = matches!(o.lines.get(k + 1), Some(next) if next.depth > l.depth);
            if holds {
                let icon = Icon::Chevron(if o.unfolded[k] { Dir::Down } else { Dir::Right });
                let at = Rect::new(block.x + pad + l.depth as i32 * indent, y, fold, rh);
                icons::draw_scaled(c, scale, theme, icon, at, 10.0, if on_fold { ink.fg } else { ink.muted });
            }
            let value_face = Grid::face_of(l.kind, grid_face);
            let (name_run, value_run) = o.runs[k].get_or_insert_with(|| {
                let mut name = Run::default();
                one_line(&l.name, CELL_BYTES, &mut line);
                text.shape_cell(&line, Face::Small, &mut name);
                let mut value = Run::default();
                one_line(value_text(l), CELL_BYTES, &mut line);
                super::draw::cell_spans(&line, l.kind, value_face, &mut spans);
                text.shape_cell_spans(&line, value_face, &spans, &mut value);
                (name, value)
            });
            let nx = block.x + pad + fold + l.depth as i32 * indent;
            let name_room = (block.x + pad + names_w - nx).max(0);
            if name_room > 0 {
                let ny = y + (rh - text.metrics(Face::Small).height) / 2;
                let was = c.narrow_clip(Rect::new(nx, y, name_room, rh));
                text.draw_run(c, name_run, Face::Small, (nx, ny), ink.muted, name_room);
                c.set_clip(was);
            }
            let vx = block.x + pad + names_w + gap;
            let value_room = block.right() - pad - vx;
            if value_room > 0 {
                let color = match l.kind {
                    CellKind::Null => ink.faint,
                    CellKind::Binary => ink.binary,
                    _ => ink.fg,
                };
                let vy = y + (rh - text.metrics(value_face).height) / 2;
                let was = c.narrow_clip(Rect::new(vx, y, value_room, rh));
                text.draw_run_inks(c, value_run, value_face, (vx, vy), &[color, ink.faint], value_room);
                c.set_clip(was);
            }
        }
    }
}

/// What a line shows as its value: its text, NULL for a NULL. A line of the NULL's faint kind
/// with a text of its own (how many members were left out) shows that text.
fn value_text(l: &DetailLine) -> &str {
    if l.kind == CellKind::Null && l.value.is_empty() { "NULL" } else { &l.value }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line of the faint kind NULL is drawn in says what it has to say, a line that counts
    /// the members left out among them; only one without a value is NULL.
    #[test]
    fn a_faint_line_with_a_value_shows_it() {
        let line = |value: &str| DetailLine { depth: 1, name: "…".into(), value: value.into(), kind: CellKind::Null, col: 0 };
        assert_eq!(value_text(&line("5 more")), "5 more");
        assert_eq!(value_text(&line("")), "NULL");
    }
}
