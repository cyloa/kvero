//! The page's tables: the list of queries, the plans of one, and what Who's questions answer.
//! Each is made from its result as it shows ([`Rows`]), in columns the page chooses, a row a
//! query or a plan. The head of the column the rows are sorted by has an arrow, the server's own
//! order too; a click on a head sorts by it, a second one the other way; a click on a row chooses
//! it. A cell can carry a bar for its share and a colour of its own (a mark that warns), which the
//! grid has no place for. Rows that do not all fit have a scrollbar at their right.

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Face;
use kvero_ui::widgets::Ui;
use kvero_ui::widgets::scrollbar::{GUTTER, Scrollbar};

/// How a cell's text is coloured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Plain,
    Muted,
    Warn,
}

/// What a cell is sorted by.
#[derive(Clone, Debug, PartialEq)]
pub enum SortKey {
    Num(f64),
    Text(String),
}

/// One cell: its text, colour, its share as a bar (0 to 1), and what it sorts by.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub text: String,
    pub tone: Tone,
    pub bar: Option<f64>,
    pub sort: SortKey,
}

impl Cell {
    pub fn text(s: impl Into<String>) -> Cell {
        let text = s.into();
        Cell { sort: SortKey::Text(text.to_lowercase()), text, tone: Tone::Plain, bar: None }
    }

    pub fn num(s: impl Into<String>, v: f64) -> Cell {
        Cell { text: s.into(), tone: Tone::Plain, bar: None, sort: SortKey::Num(v) }
    }

    pub fn tone(self, tone: Tone) -> Cell {
        Cell { tone, ..self }
    }

    pub fn bar(self, share: Option<f64>) -> Cell {
        Cell { bar: share.map(|s| s.clamp(0.0, 1.0)), ..self }
    }
}

/// A column: its head, what a sort by it is kept as (its head unless it says otherwise, so
/// that the sort stays on the column where a narrow table leaves others out), whether it is right
/// aligned (numbers), whether it takes the room the others leave (the text), and what the
/// tooltip over its head says (empty for none).
#[derive(Clone, Debug, PartialEq)]
pub struct Col {
    pub title: String,
    pub key: String,
    pub right: bool,
    pub fill: bool,
    pub tip: &'static str,
}

impl Col {
    pub fn left(title: &str) -> Col {
        Col { title: title.to_string(), key: title.to_string(), right: false, fill: false, tip: "" }
    }

    pub fn right(title: &str) -> Col {
        Col { right: true, ..Col::left(title) }
    }

    pub fn fill(title: &str) -> Col {
        Col { fill: true, ..Col::left(title) }
    }

    /// The column kept by `key` for its sort: one whose head changes.
    pub fn key(self, key: &str) -> Col {
        Col { key: key.to_string(), ..self }
    }

    /// What its head means, for the tooltip over it.
    pub fn tip(self, tip: &'static str) -> Col {
        Col { tip, ..self }
    }
}

/// A row: what it stands for (a query's or a plan's number), and its cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: i64,
    pub cells: Vec<Cell>,
}

/// A table's columns and rows as its result gives them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rows {
    pub cols: Vec<Col>,
    pub rows: Vec<Row>,
    /// The order the rows come in: the column, by its key, and whether descending. The rows are
    /// in it until another sort is asked for, and the column's head says so.
    pub order: Option<(&'static str, bool)>,
}

/// What a table keeps between frames: the sort asked for, how far it is scrolled, and the row
/// under the pointer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableState {
    /// The column sorted by, by its key ([`Col::key`]), and whether descending; `None` for the
    /// order the rows come in ([`Rows::order`]).
    pub sort: Option<(String, bool)>,
    /// The first row shown.
    pub scroll: usize,
    pub hover: Option<usize>,
    /// What the wheel moved short of a whole row, kept for its next turn: a touchpad sends
    /// many small ones.
    pub wheel_rest: f64,
    /// It scrolls sideways where its columns take more than its room: a server's own columns,
    /// which nobody chose to fit. The page's own tables cut their text column instead.
    pub sideways: bool,
    /// How far it is scrolled sideways, in pixels.
    pub left: i32,
    /// The thumb of the bar under it is dragged, held this far along it.
    pub grab: Option<f64>,
    /// The thumb of the bar at its right is dragged, held this far along it.
    pub grab_rows: Option<f64>,
}

impl TableState {
    /// The state of a table that scrolls sideways.
    pub fn sideways() -> TableState {
        TableState { sideways: true, ..TableState::default() }
    }

    /// Scrolled sideways by `d` pixels, right where positive; a frame keeps it within the
    /// columns.
    pub fn slide(&mut self, d: i32) {
        self.left = self.left.saturating_add(d).max(0);
    }

    /// A press at (x, y) on the bar `bar` under it: the thumb is held until it is let go, and
    /// beside it a page that way.
    pub fn press_bar(&mut self, bar: &Scrollbar, x: f64, y: f64) {
        if bar.on_thumb(x, y) {
            self.grab = Some(bar.grab(x, y));
        } else {
            self.slide(bar.page_dir(x, y) as i32 * bar.track.w * 9 / 10);
        }
    }

    /// The pointer at (x, y) while the thumb is held. Whether it scrolled.
    pub fn drag_bar(&mut self, bar: Option<&Scrollbar>, x: f64, y: f64) -> bool {
        let (Some(grab), Some(bar)) = (self.grab, bar) else { return false };
        let left = bar.drag_to(x, y, grab) as i32;
        std::mem::replace(&mut self.left, left) != left
    }

    /// A press at (x, y) on the bar `bar` at its right, where `fit` rows show: the thumb is held
    /// until it is let go, and beside it a page that way.
    pub fn press_rows_bar(&mut self, bar: &Scrollbar, x: f64, y: f64, fit: usize) {
        if bar.on_thumb(x, y) {
            self.grab_rows = Some(bar.grab(x, y));
        } else {
            let page = fit.saturating_sub(1).max(1) as isize;
            self.scroll = self.scroll.saturating_add_signed(bar.page_dir(x, y) as isize * page);
        }
    }

    /// The pointer at (x, y) while that thumb is held. Whether it scrolled.
    pub fn drag_rows_bar(&mut self, bar: Option<&Scrollbar>, x: f64, y: f64, row_h: i32) -> bool {
        let (Some(grab), Some(bar)) = (self.grab_rows, bar) else { return false };
        let at = (bar.drag_to(x, y, grab) as f64 / f64::from(row_h.max(1))).round() as usize;
        std::mem::replace(&mut self.scroll, at) != at
    }

    /// A click on the head of column `col` of `rows`: sorted by it, the larger number first, a
    /// text from A on; again, the other way.
    pub fn sort_by(&mut self, rows: &Rows, col: usize) {
        let Some(c) = rows.cols.get(col) else { return };
        self.sort = Some(match self.sorted(rows) {
            Some((i, desc)) if i == col => (c.key.clone(), !desc),
            _ => (c.key.clone(), c.right),
        });
        self.scroll = 0;
    }

    /// The wheel turned by `rows` rows (down is more): whole rows scroll, the rest is kept.
    pub fn wheel(&mut self, rows: f64) {
        let total = self.wheel_rest + rows;
        let whole = total.trunc();
        self.wheel_rest = total - whole;
        self.scroll = (self.scroll as i64 + whole as i64).max(0) as usize;
    }

    /// The column of `rows` it is sorted by, and whether descending: the one asked for, else the
    /// one the rows come sorted by.
    pub fn sorted(&self, rows: &Rows) -> Option<(usize, bool)> {
        let at = |key: &str| rows.cols.iter().position(|c| c.key == key);
        let asked = self.sort.as_ref().and_then(|(key, desc)| Some((at(key)?, *desc)));
        asked.or_else(|| rows.order.and_then(|(key, desc)| Some((at(key)?, desc))))
    }

    /// Whether another order than the rows' own was asked for.
    pub fn resorted(&self, rows: &Rows) -> bool {
        self.sorted(rows).is_some_and(|(i, desc)| rows.order != Some((rows.cols[i].key.as_str(), desc)))
    }
}

/// Where the last frame drew a table: its heads and its rows, by their keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableHits {
    pub heads: Vec<Rect>,
    pub rows: Vec<(Rect, i64)>,
    /// The whole table, for the wheel.
    pub rect: Rect,
    /// How many rows fit.
    pub fit: usize,
    /// The bar under a table wider than its room, and the one at the right of one with more rows
    /// than fit.
    pub bar: Option<Scrollbar>,
    pub rows_bar: Option<Scrollbar>,
    /// The cells whose text is cut, with all of it: for the tooltip.
    pub cut: Vec<(Rect, String)>,
}

impl TableHits {
    pub fn head_at(&self, x: f64, y: f64) -> Option<usize> {
        self.heads.iter().position(|r| r.contains(x, y))
    }

    pub fn row_at(&self, x: f64, y: f64) -> Option<i64> {
        self.rows.iter().find(|(r, _)| r.contains(x, y)).map(|(_, k)| *k)
    }

    /// The whole text of the cell at (x, y) where the table shows its start only.
    pub fn cut_at(&self, x: f64, y: f64) -> Option<&str> {
        self.cut.iter().find(|(r, _)| r.contains(x, y)).map(|(_, s)| s.as_str())
    }
}

impl Rows {
    /// The rows' places in the order `state` sorts them by.
    pub fn order(&self, state: &TableState) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        // The rows' own order is kept as it is: the server sorted what the cells round.
        if let Some((col, desc)) = state.sorted(self).filter(|_| state.resorted(self)) {
            order.sort_by(|&a, &b| {
                let (x, y) = (&self.rows[a].cells[col].sort, &self.rows[b].cells[col].sort);
                let o = match (x, y) {
                    (SortKey::Num(x), SortKey::Num(y)) => x.total_cmp(y),
                    (SortKey::Text(x), SortKey::Text(y)) => x.cmp(y),
                    (SortKey::Num(_), SortKey::Text(_)) => std::cmp::Ordering::Less,
                    (SortKey::Text(_), SortKey::Num(_)) => std::cmp::Ordering::Greater,
                };
                if desc { o.reverse() } else { o }
            });
        }
        order
    }

    /// The keys of the rows in the order shown.
    pub fn keys(&self, state: &TableState) -> Vec<i64> {
        self.order(state).into_iter().map(|i| self.rows[i].key).collect()
    }
}

/// The height of a table's row.
pub fn row_h(ui: &Ui) -> i32 {
    ui.line_h(Face::Grid) + ui.px(8.0)
}

/// Draws `rows` in `r`, sorted and scrolled as `state` says, the row of `chosen` lit (in the
/// selection's colour where the table has the keyboard, `focused`), and says where it drew what.
/// The chosen row is scrolled into view when `follow`. One that scrolls sideways has a bar under
/// its rows where its columns take more than `r`.
#[allow(clippy::too_many_arguments)]
pub fn draw(c: &mut Canvas, ui: &mut Ui, r: Rect, rows: &Rows, state: &mut TableState, chosen: Option<i64>, focused: bool, follow: bool) -> TableHits {
    let t = ui.theme;
    let mut hits = TableHits { rect: r, ..TableHits::default() };
    if r.is_empty() || rows.cols.is_empty() {
        return hits;
    }
    let pad = ui.px(8.0);
    let rh = row_h(ui);
    let head = Rect::new(r.x, r.y, r.w, rh);
    // The rows' bar takes its room from the columns, so that no number is under it.
    let under = if state.sideways { ui.px(GUTTER) } else { 0 };
    let many = rows.rows.len() as i32 > (r.h - rh - under) / rh.max(1);
    let side = if many { ui.px(GUTTER) } else { 0 };
    let whole = r;
    let r = Rect::new(r.x, r.y, r.w - side, r.h);
    let widths = widths(ui, r.w, rows, pad, state.sideways);
    let over = if state.sideways { (widths.iter().sum::<i32>() - r.w).max(0) } else { 0 };
    state.left = state.left.min(over);
    let gutter = if over > 0 { ui.px(GUTTER) } else { 0 };
    c.fill(head, t.chrome);
    c.fill(Rect::new(head.x, head.bottom() - ui.px(1.0).max(1), head.w, ui.px(1.0).max(1)), t.line);
    let clip = c.narrow_clip(r);
    let mut x = r.x - state.left;
    let sorted = state.sorted(rows);
    for (i, (col, w)) in rows.cols.iter().zip(&widths).enumerate() {
        let cell = Rect::new(x, head.y, *w, rh);
        let arrow = match sorted {
            Some((c, true)) if c == i => " ↓",
            Some((c, false)) if c == i => " ↑",
            _ => "",
        };
        let title = format!("{}{arrow}", col.title);
        draw_text(c, ui, cell, &title, Face::SmallBold, t.fg_muted, col.right, pad);
        // What is scrolled out of sight is not to be clicked.
        hits.heads.push(cell.intersect(&r));
        x += w;
    }
    let body = Rect::new(r.x, head.bottom(), r.w, r.bottom() - gutter - head.bottom());
    let fit = (body.h / rh.max(1)).max(0) as usize;
    hits.fit = fit;
    let order = rows.order(state);
    if follow && let Some(at) = chosen.and_then(|k| order.iter().position(|&i| rows.rows[i].key == k)) {
        if at < state.scroll {
            state.scroll = at;
        } else if fit > 0 && at >= state.scroll + fit {
            state.scroll = at + 1 - fit;
        }
    }
    state.scroll = state.scroll.min(order.len().saturating_sub(fit));
    let prev = c.narrow_clip(body);
    for (n, &i) in order.iter().enumerate().skip(state.scroll).take(fit + 1) {
        let row = &rows.rows[i];
        let y = body.y + (n - state.scroll) as i32 * rh;
        let line = Rect::new(r.x, y, r.w, rh);
        let shown = line.intersect(&body);
        let under = if Some(row.key) == chosen { Some(if focused { t.sel } else { t.sel_blur }) } else { (state.hover == Some(i)).then_some(t.hover) };
        if let Some(fill) = under {
            c.fill(line, fill);
        }
        let ink = t.ink(under);
        let mut x = r.x - state.left;
        for ((cell, w), col) in row.cells.iter().zip(&widths).zip(&rows.cols) {
            let at = Rect::new(x, y, *w, rh);
            if let Some(share) = cell.bar {
                let bw = ((f64::from(at.w - 2 * pad)) * share).round() as i32;
                let bar = Rect::new(at.x + pad, at.bottom() - ui.px(5.0), bw.max(1), ui.px(3.0).max(1));
                c.fill_a(bar, t.accent, 150);
            }
            let color = match cell.tone {
                Tone::Plain => ink.fg,
                Tone::Muted => ink.muted,
                Tone::Warn => ink.warn,
            };
            if draw_text(c, ui, at, &cell.text, Face::Grid, color, col.right, pad) {
                hits.cut.push((at.intersect(&shown), cell.text.clone()));
            }
            x += w;
        }
        // Only what shows of a row cut off at the bottom is the row's: a click under the table
        // is not one on a row out of sight.
        if !shown.is_empty() {
            hits.rows.push((shown, row.key));
        }
    }
    c.set_clip(prev);
    if over > 0 {
        let track = Rect::new(r.x, body.bottom(), r.w, gutter);
        let (total, left) = (i64::from(r.w + over), i64::from(state.left));
        hits.bar = Scrollbar::new(false, track, r.w, total, left, i64::from(over), ui.scale);
        if let Some(bar) = &hits.bar {
            bar.draw(c, t, ui.scale, state.grab.is_some());
        }
    }
    c.set_clip(clip);
    if many {
        let track = Rect::new(r.right(), body.y, side, body.h);
        let (rh, most) = (i64::from(rh), order.len().saturating_sub(fit) as i64);
        hits.rows_bar = Scrollbar::new(true, track, body.h, order.len() as i64 * rh, state.scroll as i64 * rh, most * rh, ui.scale);
        if let Some(bar) = &hits.rows_bar {
            bar.draw(c, t, ui.scale, state.grab_rows.is_some());
        }
    }
    hits.rect = whole;
    hits
}

/// The width of each column in `w`: each as wide as its widest text, at most a third of the
/// table, and the one that fills takes what is left. In a table that scrolls `sideways`, which has
/// more room than it shows, at most two thirds, and the last no less than its text.
fn widths(ui: &mut Ui, w: i32, rows: &Rows, pad: i32, sideways: bool) -> Vec<i32> {
    let cap = (if sideways { w * 2 / 3 } else { w / 3 }).max(ui.px(60.0));
    let mut widths: Vec<i32> = rows
        .cols
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let head = ui.text.measure(&format!("{} ↓", col.title), Face::SmallBold).ceil() as i32;
            let cells = rows.rows.iter().take(60).map(|r| ui.text.measure(&r.cells[i].text, Face::Grid).ceil() as i32).max().unwrap_or(0);
            (head.max(cells) + 2 * pad).min(cap)
        })
        .collect();
    if let Some(fill) = rows.cols.iter().position(|c| c.fill) {
        let others: i32 = widths.iter().enumerate().filter(|(i, _)| *i != fill).map(|(_, w)| *w).sum();
        let least = if sideways { widths[fill] } else { ui.px(60.0) };
        widths[fill] = (w - others).max(least);
    }
    widths
}

/// `s` in cell `r`, cut to fit, at its left or its right. Whether it was cut.
#[allow(clippy::too_many_arguments)]
fn draw_text(c: &mut Canvas, ui: &mut Ui, r: Rect, s: &str, face: Face, color: u32, right: bool, pad: i32) -> bool {
    let room = r.w - 2 * pad;
    if room <= 0 || s.is_empty() {
        return false;
    }
    let y = ui.text_y(r, face);
    let w = ui.text.measure(s, face).ceil() as i32;
    let x = if right { r.x + pad + (room - w).max(0) } else { r.x + pad };
    ui.text.draw(c, (x, y), s, face, color, room);
    w > room
}
