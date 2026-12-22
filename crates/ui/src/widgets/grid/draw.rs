//! Drawing the grid: the cells on screen with their stripes, selection and cursor, the frozen
//! row numbers, the sticky header with each column's name, type and sort arrow, and the bars;
//! and a cell's text as it is shaped, on one line.

use super::{Align, CELL_BYTES, CellKind, Grid, GridSource, Hit, ROW_NUMBER, SORT_ROOM, SelectionMode};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Dir, Icon};
use crate::metrics::TYPE_GAP;
use crate::text::{Face, Run, Span, Text};
use crate::theme::Ink;
use crate::widgets::Ui;

/// The paragraph and line separators: bidi treats each as a new paragraph, which a single
/// shaped line cannot hold, so they are drawn as `⏎`.
fn breaks_line(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `src` as one line for shaping into `out`: cut to at most `max_bytes` (at a character
/// boundary; nobody reads a megabyte in a cell), line breaks drawn as `⏎` (`\r\n` as one), tabs
/// as a space and other control characters left out. Whether it was cut.
pub fn one_line(src: &str, max_bytes: usize, out: &mut String) -> bool {
    out.clear();
    let mut cut = src.len() > max_bytes;
    let src = if cut {
        let mut end = max_bytes;
        while !src.is_char_boundary(end) {
            end -= 1;
        }
        &src[..end]
    } else {
        src
    };
    let mut chars = src.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if breaks_line(ch) {
            out.push('⏎');
        } else if ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    if out.len() > max_bytes + 8 {
        cut = true;
    }
    cut
}

/// The ink of a cell's line breaks and a binary value's size: the second the cell is drawn
/// with, `fg_faint`; the first is the cell's own colour.
const FAINT: u8 = 1;

/// The spans of `line`, a cell of `kind` in `face` as [`one_line`] gives it, into `out`: a
/// binary value's size (from the space after its hex on) in small sans, and each `⏎` faint. A
/// `⏎` that was in the value itself is drawn faint too; nobody tells the two apart in a cell.
pub(super) fn cell_spans(line: &str, kind: CellKind, face: Face, out: &mut Vec<Span>) {
    out.clear();
    if kind == CellKind::Binary {
        if let Some(space) = line.find(' ') {
            out.push(Span::new(space..line.len(), Face::Small, FAINT));
        }
        return;
    }
    // Most cells are ASCII, which holds no `⏎`.
    if !line.is_ascii() {
        out.extend(line.match_indices('⏎').map(|(i, m)| Span::new(i..i + m.len(), face, FAINT)));
    }
}

impl Grid {
    /// The kept run for a cell, shaped now if it is not kept.
    pub(super) fn run(&mut self, src: &dyn GridSource, text: &mut Text, row: u64, col: usize) -> (&Run, CellKind) {
        let key = (row, col as u32);
        if !self.cache.map.contains_key(&key) {
            self.raw.clear();
            let kind = src.cell(row, col, &mut self.raw);
            let run = if kind == CellKind::Null {
                Run::default()
            } else {
                one_line(&self.raw, CELL_BYTES, &mut self.line);
                self.cache.shaped += 1;
                let mut run = Run::default();
                let face = Grid::face_of(kind, self.face);
                cell_spans(&self.line, kind, face, &mut self.spans);
                if self.ascii_fast_path {
                    text.shape_cell_spans(&self.line, face, &self.spans, &mut run);
                } else {
                    text.shape_spans(&self.line, face, &self.spans, &mut run);
                }
                run
            };
            self.cache.map.insert(key, (run, kind));
        }
        let (run, kind) = &self.cache.map[&key];
        (run, *kind)
    }

    /// The face a cell of `kind` is set in: binary values in a small monospace (their size in
    /// small sans, see [`cell_spans`]), NULL a step down, the rest in the grid's face.
    pub(super) fn face_of(kind: CellKind, face: Face) -> Face {
        match kind {
            CellKind::Binary => Face::MonoSmall,
            CellKind::Null => Face::Small,
            _ => face,
        }
    }

    /// The kept run for a row number.
    fn rownum_run(&mut self, text: &mut Text, row: u64) -> &Run {
        let key = (row, ROW_NUMBER);
        if !self.cache.map.contains_key(&key) {
            self.cache.shaped += 1;
            let mut run = Run::default();
            text.shape_cell(&(row + 1).to_string(), Face::MonoTiny, &mut run);
            self.cache.map.insert(key, (run, CellKind::Number));
        }
        &self.cache.map[&key].0
    }

    /// Draws the grid into `r` (physical pixels), which it keeps for hit testing until the next
    /// draw.
    ///
    /// Zebra stripes the full width do the job of lines between rows; columns are parted by
    /// thin lines. The header runs the full width on the `alt` surface: each name bold, its type
    /// small and faint, after it, or before it over a column of numbers, which is right-aligned.
    /// The focused cell is tinted with a ring inside it, in the accent while the grid has the
    /// keys and neutral otherwise.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, src: &dyn GridSource) {
        self.take_ui(ui);
        self.rect = r;
        let (text, theme) = (&mut *ui.text, ui.theme);
        self.sync(src, text);
        let was = c.narrow_clip(r);
        c.fill(r, theme.bg);
        let body = self.body();
        let (rows, cols) = self.visible();
        let (rh, pad) = (self.row_h, self.pad());
        let col_x = |offsets: &[i64], col: usize, sx: i64| body.x + (offsets[col] - sx) as i32;
        let (sx, sy) = self.scroll.offset();
        let line = theme.grid_line;
        let (sel, ring) = if self.focused { (theme.sel, theme.accent) } else { (theme.sel_blur, theme.fg_faint) };
        let cell_fill = if self.focused { theme.cell_focus } else { theme.sel_blur };
        let (plain, on_sel, on_cell) = (theme.ink(None), theme.ink(Some(sel)), theme.ink(Some(cell_fill)));

        // Rows: stripes, selection, then the cells.
        c.narrow_clip(body);
        for row in rows.clone() {
            let y = body.y + (self.row_top(row) - sy) as i32;
            if row % 2 == 1 {
                c.fill(Rect::new(body.x, y, body.w, rh), theme.zebra);
            }
            for col in cols.clone() {
                let x = col_x(&self.offsets, col, sx);
                let w = self.widths[col];
                let cell = Rect::new(x, y, w, rh);
                let selected = self.is_selected(row, col);
                if selected {
                    c.fill(cell, sel);
                }
                self.draw_cell(c, text, if selected { &on_sel } else { &plain }, src, (row, col), cell);
            }
        }
        // Column lines.
        for col in cols.clone() {
            let x = col_x(&self.offsets, col, sx) + self.widths[col] - 1;
            c.fill(Rect::new(x, body.y, 1, body.h.min((self.content_h() - sy).max(0) as i32)), line);
        }
        // The cursor cell: tinted, with a one-pixel ring inside it.
        if self.rows > 0 && !self.widths.is_empty() {
            let cur = self.cursor;
            let frame = Rect::new(col_x(&self.offsets, cur.col, sx), body.y + (self.row_top(cur.row) - sy) as i32, self.widths[cur.col] - 1, rh);
            let in_selection = self.selection().is_some_and(|s| s.rows.start() != s.rows.end() || s.cols.start() != s.cols.end());
            // Its value again over the tint, while it shows: one scrolled away is not shaped.
            let shows = rows.contains(&cur.row) && cols.contains(&cur.col);
            if !in_selection && shows {
                c.fill(frame.inset(1, 1), cell_fill);
                // The frame leaves the column line out; the value has the cell's whole width.
                self.draw_cell(c, text, &on_cell, src, (cur.row, cur.col), Rect::new(frame.x, frame.y, frame.w + 1, rh));
            }
            let t = 1;
            for e in [
                Rect::new(frame.x, frame.y, frame.w, t),
                Rect::new(frame.x, frame.bottom() - t, frame.w, t),
                Rect::new(frame.x, frame.y, t, frame.h),
                Rect::new(frame.right() - t, frame.y, t, frame.h),
            ] {
                c.fill(e, ring);
            }
        }
        // The open rows' lines, under their rows, the width of the body, over the column lines.
        for i in 0..self.open.len() {
            let row = self.open[i].row;
            if rows.contains(&row) {
                let y = body.y + (self.row_top(row) - sy) as i32 + rh;
                let h = self.lines_h(self.open[i].shown.len()) as i32;
                self.draw_details(c, text, theme, i, Rect::new(body.x, y, body.w, h));
            }
        }
        c.set_clip(was);
        c.narrow_clip(r);

        // Row numbers: frozen at the left, scrolled with the rows.
        let rn = Rect::new(r.x, body.y, self.rownum_w, body.h);
        c.narrow_clip(rn);
        c.fill(rn, theme.alt);
        // Whole columns selected light their headers, not every row number.
        let sel_rows = self.selection().filter(|s| s.mode != SelectionMode::Columns).map(|s| s.rows);
        let cur_row = (self.rows > 0).then_some(self.cursor.row);
        let hover_row = match self.hover {
            Hit::Cell(cell) => Some(cell.row),
            Hit::RowNumber(row) | Hit::Expander(row) => Some(row),
            _ => None,
        };
        let expander = self.px(super::details::EXPANDER);
        for row in rows.clone() {
            let y = body.y + (self.row_top(row) - sy) as i32;
            let lit = sel_rows.as_ref().is_some_and(|s| s.contains(&row)) || cur_row == Some(row);
            if lit {
                c.fill(Rect::new(rn.x, y, rn.w, rh), sel);
            }
            let ink = if lit { &on_sel } else { &plain };
            let run = self.rownum_run(text, row);
            let rw = run.width().ceil() as i32;
            let ty = y + (rh - text.metrics(Face::MonoTiny).height) / 2;
            text.draw_run(c, run, Face::MonoTiny, (rn.right() - pad - rw, ty), if lit { ink.fg } else { ink.faint }, rn.w);
            // The chevron that opens the row: shown while the row is open or the pointer is on
            // it, brighter over the chevron itself.
            let open = self.is_open(row);
            if open || hover_row == Some(row) {
                let color = if open || self.hover == Hit::Expander(row) { ink.muted } else { ink.faint };
                let icon = Icon::Chevron(if open { Dir::Down } else { Dir::Right });
                icons::draw_scaled(c, self.scale, theme, icon, Rect::new(rn.x + self.px(2.0), y, expander, rh), 10.0, color);
            }
        }
        c.fill(Rect::new(rn.right() - 1, rn.y, 1, rn.h), theme.line_strong);
        c.set_clip(was);
        c.narrow_clip(r);

        // The header: sticky at the top, scrolled sideways with the columns, the full width.
        let head = Rect::new(body.x, r.y, r.right() - body.x, self.header_h());
        c.narrow_clip(head);
        c.fill(head, theme.alt);
        // Only whole columns selected light their headers; a cell's column stays as it is.
        let sel_cols = self.selection().filter(|s| s.mode == SelectionMode::Columns).map(|s| s.cols);
        for col in cols.clone() {
            let x = col_x(&self.offsets, col, sx);
            let w = self.widths[col];
            let lit = sel_cols.as_ref().is_some_and(|s| s.contains(&col));
            if lit {
                c.fill(Rect::new(x, head.y, w, head.h), sel);
            }
            let ink = if lit { &on_sel } else { &plain };
            if matches!(self.hover, Hit::Header(h) | Hit::ColumnEdge(h) if h == col) {
                c.fill_a(Rect::new(x, head.y, w, head.h), theme.fg, 10);
            }
            // A sorted column keeps room for its arrow at the header's right end.
            let sort = src.column_sort(col);
            let arrow_w = if sort.is_some() { self.px(SORT_ROOM) } else { 0 };
            let room = self.header_room(src, col);
            if room > 0 {
                let inner = c.narrow_clip(Rect::new(x + pad, head.y, room, head.h));
                let run = &self.headers[col];
                let right = src.head_align(col) == Align::Right;
                let nw = run.width().ceil() as i32;
                // The type, small and faint: after the name, or before it over numbers.
                let shown = self.type_shown(col, room);
                let (ty, tw) = (shown.and_then(|_| self.types.get(col)), shown.unwrap_or(0));
                let block = (nw + tw).min(room);
                let start = if right { x + w - pad - arrow_w - block } else { x + pad };
                let name_y = head.y + (head.h - text.metrics(Face::SmallBold).height) / 2;
                let type_y = head.y + (head.h - text.metrics(Face::MonoTiny).height) / 2;
                let (name_x, type_x) = match (right, ty.is_some()) {
                    (true, true) => (start + tw, start),
                    _ => (start, start + nw + self.px(TYPE_GAP)),
                };
                text.draw_run(c, run, Face::SmallBold, (name_x, name_y), ink.fg, room);
                if let Some(t) = ty {
                    text.draw_run(c, t, Face::MonoTiny, (type_x, type_y), ink.faint, tw);
                }
                c.set_clip(inner);
            }
            if let Some(desc) = sort {
                let at = Rect::new(x + w - pad - arrow_w / 2, head.y, 0, head.h);
                icons::draw_scaled(c, self.scale, theme, Icon::Sort(if desc { Dir::Down } else { Dir::Up }), at, Icon::Sort(Dir::Up).size(), theme.accent);
            }
            c.fill(Rect::new(x + w - 1, head.y, 1, head.h), line);
        }
        c.fill(Rect::new(head.x, head.bottom() - 1, head.w, 1), theme.line_strong);
        c.set_clip(was);
        c.narrow_clip(r);
        // The corner over the row numbers.
        let corner = Rect::new(r.x, r.y, self.rownum_w, self.header_h());
        c.fill(corner, theme.alt);
        c.fill(Rect::new(corner.x, corner.bottom() - 1, corner.w, 1), theme.line_strong);
        c.fill(Rect::new(corner.right() - 1, corner.y, 1, corner.h), theme.line_strong);

        // Scrollbars over the edges of the rows.
        self.scroll.draw_bars(c, theme);
        c.set_clip(was);
        self.trim_cache(rows, cols);
    }

    /// Draws the value of the cell at `at` (row, column) in `cell`, the padding in from its sides:
    /// numbers and right-aligned columns at its right, the rest at its left, cut at the padding.
    /// For every cell on screen, and again for the cursor's over its tint; `ink` is what reads on
    /// the cell's fill.
    fn draw_cell(&mut self, c: &mut Canvas, text: &mut Text, ink: &Ink, src: &dyn GridSource, at: (u64, usize), cell: Rect) {
        let ((row, col), pad) = (at, self.pad());
        let align = src.column_align(col);
        let grid_face = self.face;
        let (run, kind) = self.run(src, text, row, col);
        let face = Grid::face_of(kind, grid_face);
        let (run, color) = match kind {
            CellKind::Null => (self.null_run.as_ref().expect("made in sync"), ink.faint),
            CellKind::Binary => (run, ink.binary),
            _ => (run, ink.fg),
        };
        let room = cell.w - 2 * pad;
        if room > 0 && !run.is_empty() {
            let inner = c.narrow_clip(Rect::new(cell.x + pad, cell.y, room, cell.h));
            let rw = (run.width().ceil() as i32).min(room);
            let right = kind == CellKind::Number || align == Align::Right;
            let tx = if right { cell.right() - pad - rw } else { cell.x + pad };
            let ty = cell.y + (cell.h - text.metrics(face).height) / 2;
            text.draw_run_inks(c, run, face, (tx, ty), &[color, ink.faint], room);
            c.set_clip(inner);
        }
    }

    /// Keeps the runs of about two screens: what is shown and as much again around it.
    fn trim_cache(&mut self, rows: std::ops::Range<u64>, cols: std::ops::Range<usize>) {
        let shown = (rows.end - rows.start) as usize * (cols.end - cols.start + 1);
        let cap = (2 * shown).max(512);
        if self.cache.map.len() <= cap {
            return;
        }
        let (nr, nc) = (rows.end - rows.start, cols.end - cols.start);
        let keep_rows = rows.start.saturating_sub(nr / 2)..rows.end + nr / 2;
        let keep_cols = cols.start.saturating_sub(nc / 2) as u32..(cols.end + nc / 2) as u32;
        self.cache.map.retain(|&(r, c), _| keep_rows.contains(&r) && (c == ROW_NUMBER || keep_cols.contains(&c)));
        // Still too many (a very wide or tall window): start over around the screen.
        if self.cache.map.len() > cap {
            self.cache.map.retain(|&(r, c), _| rows.contains(&r) && (c == ROW_NUMBER || (cols.start as u32..cols.end as u32).contains(&c)));
        }
    }
}
