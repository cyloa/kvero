//! The sidebar's list in parts under each other, each scrolling on its own: the Azure view's
//! header and filter stay where they are while its tree scrolls, and a long tree leaves the
//! tab's zone in sight. The rows are numbered through, with one cursor, and the keys go over
//! from a part to the next at its end; the Connections view is one part.

use std::ops::Range;
use std::time::Instant;

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::widgets::list::{ListAction, Look, RowLit, Rows, next_selectable};
use kvero_ui::widgets::{Input, Reply, Ui};
use kvero_ui::window::{Key, NamedKey};

/// Rows `at` of the list, and how they scroll.
#[derive(Debug, Default)]
struct Part {
    at: Range<usize>,
    rows: Rows,
}

impl Part {
    /// Row `i` of the list as this part counts it, if it is in it.
    fn local(&self, i: Option<usize>) -> Option<usize> {
        i.filter(|i| self.at.contains(i)).map(|i| i - self.at.start)
    }
}

#[derive(Debug, Default)]
pub(super) struct Stack {
    pub cursor: Option<usize>,
    pub hover: Option<usize>,
    parts: Vec<Part>,
    /// The cursor was put on a row that may be out of sight: shown at the next layout.
    reveal: bool,
}

impl Stack {
    /// The rows came, went or changed height: `parts` are the parts' rows, under each other from
    /// the first to the last, `heights` the height of each row, and a line of the wheel scrolls
    /// `line` pixels. Another number of parts is another list, which starts at its top.
    pub fn set_rows(&mut self, line: i32, heights: &[i32], parts: &[Range<usize>]) {
        if parts.len() != self.parts.len() {
            self.parts = parts.iter().map(|_| Part::default()).collect();
            self.hover = None;
            self.reveal = true;
        }
        for (p, at) in self.parts.iter_mut().zip(parts) {
            p.at = at.clone();
            p.rows.set_heights(line, heights[at.clone()].iter().copied());
        }
        let n = heights.len();
        self.cursor = self.cursor.map(|c| c.min(n.saturating_sub(1))).filter(|_| n > 0);
        self.hover = self.hover.filter(|&h| h < n);
        self.sync();
    }

    /// Lays the parts out in `rects`, with the rows as last set.
    pub fn layout(&mut self, ui: &Ui, line: i32, heights: &[i32], rects: &[Rect]) {
        for (p, r) in self.parts.iter_mut().zip(rects) {
            p.rows.layout_sized(ui, *r, line, heights[p.at.clone()].iter().copied());
        }
        self.sync();
        if std::mem::take(&mut self.reveal)
            && let Some(c) = self.cursor
        {
            self.move_to(c, ui.now);
        }
    }

    /// Puts the cursor on row `i`, in sight from the next layout on.
    pub fn put(&mut self, i: usize) {
        self.cursor = Some(i);
        self.reveal = true;
    }

    /// The cursor's row is in sight from the next layout on.
    pub fn show_cursor(&mut self) {
        self.reveal = true;
    }

    /// Each part's own cursor and hover follow the list's.
    fn sync(&mut self) {
        for p in &mut self.parts {
            (p.rows.cursor, p.rows.hover) = (p.local(self.cursor), p.local(self.hover));
        }
    }

    fn part_of(&self, i: usize) -> Option<usize> {
        self.parts.iter().position(|p| p.at.contains(&i))
    }

    fn part_at(&self, x: f64, y: f64) -> Option<usize> {
        self.parts.iter().position(|p| p.rows.rect().contains(x, y))
    }

    /// The row at (x, y), if any.
    pub fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        let p = &self.parts[self.part_at(x, y)?];
        p.rows.row_at(x, y).map(|i| p.at.start + i)
    }

    /// Row `i`'s rect on screen.
    pub fn row_rect(&self, i: usize) -> Rect {
        self.part_of(i).map(|k| &self.parts[k]).map_or_else(Rect::default, |p| p.rows.row_rect(i - p.at.start))
    }

    /// The part of the list row `i` is drawn in: out of it, the row is out of sight.
    pub fn view_of(&self, i: usize) -> Rect {
        self.part_of(i).map_or_else(Rect::default, |k| self.parts[k].rows.rect())
    }

    /// Moves the cursor to row `i` and scrolls it into view. Whether it moved.
    pub fn move_to(&mut self, i: usize, now: Instant) -> bool {
        let Some(k) = self.part_of(i) else { return false };
        let moved = self.cursor != Some(i);
        self.cursor = Some(i);
        self.sync();
        let p = &mut self.parts[k];
        p.rows.move_to((i - p.at.start) as isize, now);
        moved
    }

    /// The cursor keys, over the rows `selectable` takes: within the part that holds the cursor
    /// as [`Rows::key_in`], and at its end into the next one; Home and End go to the list's.
    /// Whether the cursor moved; `None` for other keys.
    pub fn key_in(&mut self, ui: &Ui, key: &Key, selectable: &dyn Fn(usize) -> bool) -> Option<bool> {
        let (step, to_end): (isize, bool) = match key {
            Key::Named(NamedKey::ArrowDown | NamedKey::PageDown) => (1, false),
            Key::Named(NamedKey::ArrowUp | NamedKey::PageUp) => (-1, false),
            Key::Named(NamedKey::Home) => (1, true),
            Key::Named(NamedKey::End) => (-1, true),
            _ => return None,
        };
        let n = self.parts.last().map_or(0, |p| p.at.end);
        if n == 0 {
            return Some(false);
        }
        self.sync();
        let held = self.cursor.and_then(|c| self.part_of(c));
        let from = match held {
            _ if to_end => {
                if step > 0 {
                    0
                } else {
                    n as isize - 1
                }
            }
            Some(k) => {
                let p = &mut self.parts[k];
                let start = p.at.start;
                if p.rows.key_in(ui, key, &|i| selectable(start + i)) == Some(true) {
                    self.cursor = p.rows.cursor.map(|c| start + c);
                    return Some(true);
                }
                if step > 0 { p.at.end as isize } else { start as isize - 1 }
            }
            None => 0,
        };
        Some(match next_selectable(n, from, step, false, selectable) {
            Some(i) if self.cursor != Some(i) => self.move_to(i, ui.now),
            _ => false,
        })
    }

    /// The pointer and the wheel, as [`Rows::handle`] takes them, for the part they are over;
    /// a move and a release reach every part, for what was lit or dragged there. `None` for input
    /// no part takes, the keys among it.
    pub fn handle(&mut self, ui: &Ui, input: &Input) -> Option<Reply<ListAction>> {
        self.sync();
        match input {
            Input::Press { x, y, .. } => {
                let k = self.part_at(*x, *y)?;
                let p = &mut self.parts[k];
                let start = p.at.start;
                let reply = p.rows.handle(ui, input)?;
                Some(match reply {
                    Reply::Action(a) => {
                        self.cursor = p.rows.cursor.map(|c| start + c);
                        Reply::Action(match a {
                            ListAction::Select(i) => ListAction::Select(start + i),
                            ListAction::Activate(i) => ListAction::Activate(start + i),
                        })
                    }
                    r => r,
                })
            }
            Input::PointerMove { .. } | Input::PointerLeft | Input::Release { .. } | Input::WheelLines { .. } | Input::WheelPixels { .. } => {
                let mut taken = None;
                for p in &mut self.parts {
                    match p.rows.handle(ui, input) {
                        Some(Reply::Redraw) => taken = Some(Reply::Redraw),
                        Some(r) => taken = taken.or(Some(r)),
                        None => {}
                    }
                }
                self.hover = self.parts.iter().find_map(|p| p.rows.hover.map(|h| p.at.start + h));
                taken
            }
            _ => None,
        }
    }

    pub fn animating(&self) -> bool {
        self.parts.iter().any(|p| p.rows.animating())
    }

    pub fn animate(&mut self, now: Instant) -> bool {
        let mut more = false;
        for p in &mut self.parts {
            if p.rows.animating() {
                more |= p.rows.animate(now);
            }
        }
        self.hover = self.parts.iter().find_map(|p| p.rows.hover.map(|h| p.at.start + h));
        more
    }

    /// Draws every part as [`Rows::draw_with`] does, `look.marked` and the row given to `row`
    /// counted through the list.
    pub fn draw_with(&mut self, c: &mut Canvas, ui: &mut Ui, look: Look, mut row: impl FnMut(&mut Canvas, &mut Ui, usize, Rect, RowLit)) {
        self.sync();
        for p in &self.parts {
            let start = p.at.start;
            p.rows.draw_with(c, ui, Look { marked: p.local(look.marked), ..look }, |c, ui, i, rr, lit| row(c, ui, start + i, rr, lit));
        }
    }

    /// How far the part that holds row `i` is scrolled.
    #[cfg(test)]
    pub fn offset_of(&self, i: usize) -> i64 {
        self.part_of(i).map_or(0, |k| self.parts[k].rows.offset())
    }
}
