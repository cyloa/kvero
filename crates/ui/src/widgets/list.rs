//! The scrolled column of rows under the lists: a cursor row, the row under the pointer, glide
//! scrolling and a scrollbar, shared by the tree, the palette, the editor's completion popup and
//! the app's sidebar. [`Rows`] lays the rows out on a [`ScrollView`], all of one height or each
//! of its own (the sidebar's headers, pins and rows), and [`Rows::draw_with`] draws the cursor's
//! and the hovered row's highlight and the scrollbar around what the caller draws in each row.
//!
//! Up, Down, Page Up, Page Down, Home and End move the cursor ([`ListAction::Select`]); Enter
//! or a double click activates the row ([`ListAction::Activate`]). Over rows the cursor may not
//! rest on, the keys step over them ([`Rows::key_in`]).

use super::scroll::ScrollView;
use super::scrollbar::{GUTTER, Scrollbar};
use super::{Input, Reply, Ui, visible_rows};
use crate::canvas::{Canvas, Rect};
use crate::metrics::ROW_RADIUS;
use crate::theme::{Ink, Theme};
use crate::window::{Key, MouseButton, NamedKey};
use std::time::Instant;

/// What a list tells its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListAction {
    /// The cursor moved to this row.
    Select(usize),
    /// Enter or a double click on this row.
    Activate(usize),
}

/// The first of `count` items from `from` on, a step of `step` at a time, that `ok` takes:
/// with `wrap` going round past either end (a menu), else stopping there (a list).
pub fn next_selectable(count: usize, from: isize, step: isize, wrap: bool, ok: &dyn Fn(usize) -> bool) -> Option<usize> {
    let n = count as isize;
    let mut i = from;
    for _ in 0..count {
        if wrap {
            i = i.rem_euclid(n);
        } else if i < 0 || i >= n {
            return None;
        }
        if ok(i as usize) {
            return Some(i as usize);
        }
        i += step;
    }
    None
}

/// How rows show their cursor and the row under the pointer (see [`Rows::draw_with`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The cursor's row in the selection colour, and lit; else only tinted, as under the pointer.
    pub focused: bool,
    /// Logical pixels the highlight keeps from the row's sides: some in a pane, none in a popup.
    pub inset: f32,
    /// The highlight keeps a pixel from the row's top and bottom too; the sidebar's rows, whose
    /// heights the design sets, are lit to their edges.
    pub gap: bool,
    /// A row with a neutral band of its own while neither the cursor nor the pointer is on it:
    /// the sidebar's connection of the active tab.
    pub marked: Option<usize>,
}

/// How [`Rows::draw_with`] lit a row, for what is drawn in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowLit {
    /// The cursor's row in a focused look: its text is drawn brighter.
    pub focused: bool,
    /// The colour of the highlight under the row, if it has one: what a mark cut out of the
    /// row shows.
    pub under: Option<u32>,
}

impl RowLit {
    /// The text colours that read on the row as it is lit.
    pub fn ink(&self, t: &Theme) -> Ink {
        t.ink(self.under)
    }
}

/// A scrolled column of rows with a cursor: the layout, scrolling and pointer handling lists and
/// trees share. The rows are all of one height ([`Rows::layout`]) or each of its own
/// ([`Rows::layout_sized`]).
#[derive(Debug)]
pub struct Rows {
    pub cursor: Option<usize>,
    pub hover: Option<usize>,
    scroll: ScrollView,
    /// The rows' height; for rows of different heights, how far a line of the wheel scrolls.
    row_h: i32,
    count: usize,
    /// For rows of different heights, where each starts and then where the last ends, in
    /// pixels from the first's top; empty while all are `row_h` tall.
    tops: Vec<i64>,
    /// The cursor was put somewhere before the rows were laid out: shown once they are, with this
    /// many rows after it as far as they fit.
    reveal_pending: Option<usize>,
}

impl Default for Rows {
    fn default() -> Self {
        Rows { cursor: None, hover: None, scroll: ScrollView::new(true, false), row_h: 24, count: 0, tops: Vec::new(), reveal_pending: None }
    }
}

/// What a pointer press on the rows came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowPress {
    /// Off the rows (or not the left button).
    Missed,
    /// The scrollbar took it.
    Scrollbar,
    /// Row `i`, with the click count.
    Row(usize, u8),
    /// Inside, below the last row.
    Empty,
}

impl Rows {
    /// Lays out `count` rows `row_h` tall in `rect`. The rows glide as `ui` says until the next
    /// `Ui` they are given.
    pub fn layout(&mut self, ui: &Ui, rect: Rect, row_h: i32, count: usize) {
        self.row_h = row_h.max(1);
        self.tops.clear();
        self.place(ui, rect, count);
    }

    /// Lays out rows of `heights` in `rect`, as [`Rows::layout`]; a line of the wheel scrolls
    /// `line` pixels.
    pub fn layout_sized(&mut self, ui: &Ui, rect: Rect, line: i32, heights: impl IntoIterator<Item = i32>) {
        self.set_heights(line, heights);
        self.place(ui, rect, self.count);
    }

    fn place(&mut self, ui: &Ui, rect: Rect, count: usize) {
        self.set_count(count);
        self.scroll.layout(rect, rect, (0, self.content_h()), ui.scale);
        self.scroll.set_glide(ui.glide);
        if let (Some(after), Some(c)) = (self.reveal_pending.take(), self.cursor) {
            self.show(c, after, false, ui.now);
        }
    }

    /// Where row `i` starts, in pixels from the first's top; at the count, where the last ends.
    fn top(&self, i: usize) -> i64 {
        match self.tops.is_empty() {
            true => i as i64 * self.row_h as i64,
            false => self.tops[i.min(self.count)],
        }
    }

    /// The row at `y` pixels from the first's top; the count past the last.
    fn index_at(&self, y: i64) -> usize {
        match self.tops.is_empty() {
            true => (y / self.row_h as i64) as usize,
            false => self.tops[1..].partition_point(|&t| t <= y),
        }
    }

    fn content_h(&self) -> i64 {
        self.top(self.count)
    }

    /// The number of rows of one height changed between draws (rows came or went).
    pub fn set_count(&mut self, count: usize) {
        self.count = count;
        self.scroll.set_content((0, self.content_h()));
        if self.cursor.is_some_and(|c| c >= count) {
            self.cursor = count.checked_sub(1);
        }
    }

    /// Rows of different heights came, went or changed height between draws, as
    /// [`Rows::set_count`]; a line of the wheel scrolls `line` pixels.
    pub fn set_heights(&mut self, line: i32, heights: impl IntoIterator<Item = i32>) {
        self.row_h = line.max(1);
        self.tops.clear();
        self.tops.push(0);
        for h in heights {
            let end = self.tops[self.tops.len() - 1] + i64::from(h.max(1));
            self.tops.push(end);
        }
        self.set_count(self.tops.len() - 1);
    }

    pub fn count(&self) -> usize {
        self.count
    }

    /// Back to the top at once (new rows).
    pub fn scroll_top(&mut self) {
        self.scroll.reset();
    }

    pub fn rect(&self) -> Rect {
        self.scroll.view()
    }

    /// The rows' height; for rows of different heights, a line of the wheel.
    pub fn row_h(&self) -> i32 {
        self.row_h
    }

    pub fn offset(&self) -> i64 {
        self.scroll.offset().1
    }

    /// The rows on screen.
    pub fn visible(&self) -> std::ops::Range<usize> {
        if self.tops.is_empty() {
            return visible_rows(self.count, self.row_h, self.offset(), self.rect().h);
        }
        let from = self.offset().max(0);
        let last = self.tops[..self.count].partition_point(|&t| t < from + self.rect().h.max(0) as i64);
        self.index_at(from).min(last)..last
    }

    /// Row `i`'s rect on screen.
    pub fn row_rect(&self, i: usize) -> Rect {
        let r = self.rect();
        let y = r.y as i64 + self.top(i) - self.offset();
        Rect::new(r.x, y as i32, r.w, (self.top(i + 1) - self.top(i)) as i32)
    }

    pub fn scrollbar(&self) -> Option<Scrollbar> {
        self.scroll.vbar()
    }

    /// Room the scrollbar takes at the right, when there is one.
    pub fn bar_room(&self) -> i32 {
        if self.scrollbar().is_some() { (GUTTER * self.scroll.scale()).round() as i32 } else { 0 }
    }

    /// The row at (x, y), if any.
    pub fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        let r = self.rect();
        if !r.contains(x, y) {
            return None;
        }
        let i = self.index_at(y as i64 - r.y as i64 + self.offset());
        (i < self.count).then_some(i)
    }

    /// Puts the cursor on row `i`, in sight from the next layout on: for rows that changed with
    /// it, whose place is only known then.
    pub fn put(&mut self, i: usize) {
        self.put_with(i, 0);
    }

    /// As [`Rows::put`], with the `after` rows that follow row `i` in sight too, as far as they
    /// fit under it.
    pub fn put_with(&mut self, i: usize, after: usize) {
        self.cursor = Some(i);
        self.reveal_pending = Some(after);
    }

    /// Scrolls row `i` into view.
    pub fn reveal(&mut self, i: usize, now: Instant) {
        self.show(i, 0, true, now);
    }

    fn show(&mut self, i: usize, after: usize, glide: bool, now: Instant) {
        let end = if self.count > 0 { (i + 1 + after).min(self.count.max(i + 1)) } else { i + 1 };
        self.scroll.reveal(None, Some((self.top(i), self.top(end))), glide, now);
    }

    /// Moves the cursor to `i` (clamped) and scrolls it into view. Whether it moved.
    pub fn move_to(&mut self, i: isize, now: Instant) -> bool {
        if self.rect().h <= 0 {
            // Not laid out yet: the layout scrolls to it. Clamped already where the count is known.
            let i = Some(if self.count > 0 { i.clamp(0, self.count as isize - 1) } else { i.max(0) } as usize);
            self.reveal_pending = Some(0);
            return std::mem::replace(&mut self.cursor, i) != i;
        }
        if self.count == 0 {
            return false;
        }
        let i = i.clamp(0, self.count as isize - 1) as usize;
        let moved = self.cursor != Some(i);
        self.cursor = Some(i);
        self.reveal(i, now);
        moved
    }

    /// How far a page goes, in pixels: the rows that show whole, or with rows of different
    /// heights the view.
    fn page(&self) -> i64 {
        match self.tops.is_empty() {
            true => (self.rect().h / self.row_h).max(1) as i64 * self.row_h as i64,
            false => self.rect().h.max(1) as i64,
        }
    }

    /// The row a page down or (`up`) up from row `cur` goes to (`cur` -1: no cursor). With rows
    /// of different heights, the first that starts a page further down, or the one a page
    /// further up holds.
    fn paged(&self, cur: isize, up: bool) -> isize {
        if self.tops.is_empty() {
            let n = (self.page() / self.row_h as i64) as isize;
            return if up { (cur - n).max(0) } else { cur + n };
        }
        let top = self.top(cur.max(0) as usize);
        match up {
            true => self.index_at((top - self.page()).max(0)) as isize,
            false => self.tops[..self.count].partition_point(|&t| t < top + self.page()) as isize,
        }
    }

    /// Where `key` sends the cursor, and which way to look from there for a row it may rest
    /// on; `None` for other keys.
    fn target(&self, key: &Key) -> Option<(isize, isize)> {
        let cur = self.cursor.map_or(-1, |c| c as isize);
        Some(match key {
            Key::Named(NamedKey::ArrowDown) => (cur + 1, 1),
            Key::Named(NamedKey::ArrowUp) => ((cur - 1).max(0), -1),
            Key::Named(NamedKey::PageDown) => (self.paged(cur, false), 1),
            Key::Named(NamedKey::PageUp) => (self.paged(cur, true), -1),
            Key::Named(NamedKey::Home) => (0, 1),
            Key::Named(NamedKey::End) => (self.count as isize - 1, -1),
            _ => return None,
        })
    }

    /// The cursor keys: whether `key` moved (or would move) the cursor; `None` for other keys.
    pub fn key(&mut self, ui: &Ui, key: &Key) -> Option<bool> {
        self.scroll.set_glide(ui.glide);
        let (to, _) = self.target(key)?;
        Some(self.move_to(to, ui.now))
    }

    /// The cursor keys over rows of which only those `selectable` takes may hold the cursor:
    /// from where a key sends it on that way to the first it may rest on, else back the other
    /// way. Whether the cursor moved; `None` for other keys.
    pub fn key_in(&mut self, ui: &Ui, key: &Key, selectable: &dyn Fn(usize) -> bool) -> Option<bool> {
        self.scroll.set_glide(ui.glide);
        let (to, step) = self.target(key)?;
        if self.count == 0 {
            return Some(false);
        }
        let to = to.clamp(0, self.count as isize - 1);
        let found = next_selectable(self.count, to, step, false, selectable).or_else(|| next_selectable(self.count, to, -step, false, selectable));
        Some(match found {
            Some(i) if self.cursor != Some(i) => self.move_to(i as isize, ui.now),
            _ => false,
        })
    }

    /// Pointer motion: hover and a thumb drag. Whether anything shows differently.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let changed = self.scroll.drag(x, y);
        let hover = if self.scroll.over_bar() || self.scroll.dragging() { None } else { self.row_at(x, y) };
        changed | (std::mem::replace(&mut self.hover, hover) != hover)
    }

    pub fn pointer_left(&mut self) -> bool {
        (self.hover.take().is_some()) | self.scroll.leave()
    }

    /// Where the pointer was last seen.
    pub fn pointer(&self) -> (f64, f64) {
        self.scroll.pointer()
    }

    /// A press: the scrollbar's, or a row's (which becomes the cursor).
    pub fn press(&mut self, ui: &Ui, x: f64, y: f64, button: MouseButton, clicks: u8) -> RowPress {
        self.scroll.set_glide(ui.glide);
        self.scroll.set_pointer(x, y);
        if button != MouseButton::Left || !self.rect().contains(x, y) {
            return RowPress::Missed;
        }
        if self.scroll.press(x, y, (0, self.page()), ui.now) {
            return RowPress::Scrollbar;
        }
        match self.row_at(x, y) {
            Some(i) => {
                self.cursor = Some(i);
                RowPress::Row(i, clicks)
            }
            None => RowPress::Empty,
        }
    }

    /// A release: ends a thumb drag. Whether one was under way.
    pub fn release(&mut self) -> bool {
        self.scroll.release()
    }

    /// Whether the scrollbar's thumb is being dragged.
    pub fn dragging(&self) -> bool {
        self.scroll.dragging()
    }

    fn pointer_inside(&self) -> bool {
        let (x, y) = self.scroll.pointer();
        self.rect().contains(x, y)
    }

    /// A wheel over the rows, in lines (rows, or the line given rows of different heights);
    /// glides.
    pub fn wheel(&mut self, ui: &Ui, dy: f32) -> bool {
        self.scroll.set_glide(ui.glide);
        self.pointer_inside() && (self.scroll.wheel(0.0, dy, false, self.row_h, ui.now) || true)
    }

    pub fn wheel_pixels(&mut self, dy: f64) -> bool {
        self.pointer_inside() && (self.scroll.wheel_pixels(0.0, dy) || true)
    }

    pub fn animating(&self) -> bool {
        self.scroll.animating()
    }

    pub fn animate(&mut self, now: Instant) -> bool {
        if self.scroll.animate(now) {
            let (x, y) = self.scroll.pointer();
            self.hover = self.row_at(x, y);
        }
        self.animating()
    }

    pub fn draw_scrollbar(&self, c: &mut Canvas, ui: &Ui) {
        self.scroll.draw_bars(c, ui.theme);
    }

    /// Draws the rows on screen, within the rows' rect: for each the cursor's, the hovered or
    /// the marked row's highlight as `look` has it, then what `row` draws in it (given the row,
    /// its rect short of the scrollbar's room, and how it is lit); then the scrollbar.
    pub fn draw_with(&self, c: &mut Canvas, ui: &mut Ui, look: Look, mut row: impl FnMut(&mut Canvas, &mut Ui, usize, Rect, RowLit)) {
        let t = ui.theme;
        let was = c.narrow_clip(self.rect());
        let bar = self.bar_room();
        for i in self.visible() {
            let rr = self.row_rect(i);
            let rr = Rect::new(rr.x, rr.y, rr.w - bar, rr.h);
            let cur = self.cursor == Some(i);
            // The cursor in the pane with the keys is the selection colour; elsewhere neutral.
            let under = if cur {
                Some(if look.focused { t.sel } else { t.sel_blur })
            } else if self.hover == Some(i) {
                Some(t.hover)
            } else if look.marked == Some(i) {
                Some(t.sel_blur)
            } else {
                None
            };
            if let Some(color) = under {
                c.round_rect(rr.inset(ui.px(look.inset), i32::from(look.gap)), ROW_RADIUS * ui.scale, color);
            }
            row(c, ui, i, rr, RowLit { focused: cur && look.focused, under });
        }
        self.draw_scrollbar(c, ui);
        c.set_clip(was);
    }

    /// The rows' common input: pointer, wheel and the cursor keys, with Enter and a double
    /// click activating. `None` for input the rows do not take.
    pub fn handle(&mut self, ui: &Ui, input: &Input) -> Option<Reply<ListAction>> {
        Some(match input {
            Input::Key(k) => match self.key_in(ui, &k.key, &|_| true) {
                Some(true) => Reply::Action(ListAction::Select(self.cursor.expect("moved"))),
                Some(false) => Reply::Handled,
                None if k.key == Key::Named(NamedKey::Enter) => match self.cursor {
                    Some(c) => Reply::Action(ListAction::Activate(c)),
                    None => Reply::Handled,
                },
                None => return None,
            },
            Input::PointerMove { x, y } => Reply::changed(self.pointer_move(*x, *y)),
            Input::PointerLeft => Reply::changed(self.pointer_left()),
            Input::Press { x, y, button, clicks, .. } => match self.press(ui, *x, *y, *button, *clicks) {
                RowPress::Missed => return None,
                RowPress::Scrollbar | RowPress::Empty => Reply::Redraw,
                RowPress::Row(i, n) if n >= 2 => Reply::Action(ListAction::Activate(i)),
                RowPress::Row(i, _) => Reply::Action(ListAction::Select(i)),
            },
            Input::Release { .. } => Reply::changed(self.release()),
            Input::WheelLines { y, .. } => match self.wheel(ui, *y) {
                true => Reply::Redraw,
                false => return None,
            },
            Input::WheelPixels { y, .. } => match self.wheel_pixels(*y) {
                true => Reply::Redraw,
                false => return None,
            },
            Input::Ime(_) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::window::ModifiersState;

    /// Keys move and scroll, Enter and a double click activate, a click selects, the wheel and
    /// the thumb scroll.
    #[test]
    fn keys_clicks_and_scrolling() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let (r, rh) = (Rect::new(0, 0, 300, 300), 24);
        let mut rows = Rows::default();
        rows.layout(&ui, r, rh, 100);
        let k = |n| Input::named(n, ModifiersState::empty());
        assert_eq!(rows.handle(&ui, &k(NamedKey::ArrowDown)), Some(Reply::Action(ListAction::Select(0))));
        assert_eq!(rows.handle(&ui, &k(NamedKey::ArrowUp)), Some(Reply::Handled), "already at the top");
        rows.handle(&ui, &k(NamedKey::End));
        assert_eq!(rows.cursor, Some(99));
        let rh = rh as i64;
        assert_eq!(rows.offset(), 100 * rh - 300, "the last row shows");
        assert_eq!(rows.handle(&ui, &k(NamedKey::Enter)), Some(Reply::Action(ListAction::Activate(99))));
        rows.handle(&ui, &k(NamedKey::Home));
        let row = rows.row_rect(3);
        let (x, y) = ((row.x + 20) as f64, (row.y + 5) as f64);
        rows.handle(&ui, &Input::PointerMove { x, y });
        assert_eq!(rows.hover, Some(3));
        let press = |clicks| Input::Press { x, y, button: MouseButton::Left, clicks, mods: ModifiersState::empty() };
        assert_eq!(rows.handle(&ui, &press(1)), Some(Reply::Action(ListAction::Select(3))));
        assert_eq!(rows.handle(&ui, &press(2)), Some(Reply::Action(ListAction::Activate(3))));
        rows.handle(&ui, &Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::empty() });
        assert_eq!(rows.offset(), 3 * rh);
        let bar = rows.scrollbar().unwrap();
        let (tx, ty) = ((bar.thumb.x + 2) as f64, (bar.thumb.y + 2) as f64);
        rows.handle(&ui, &Input::Press { x: tx, y: ty, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() });
        rows.handle(&ui, &Input::PointerMove { x: tx, y: 1000.0 });
        rows.handle(&ui, &Input::Release { x: tx, y: 1000.0, button: MouseButton::Left });
        assert_eq!(rows.offset(), 100 * rh - 300);
        assert_eq!(rows.cursor, Some(3), "the thumb leaves the cursor");
        // Fewer rows: the cursor stays on one.
        rows.layout(&ui, r, 24, 2);
        assert_eq!((rows.cursor, rows.offset()), (Some(1), 0));
    }

    /// Rows of different heights: each starts where the one above ends, the pointer finds it,
    /// a step of the keys goes from row to row and shows the cursor's whole, a page goes a view
    /// further, and a line of the wheel as far as it was given.
    #[test]
    fn rows_of_different_heights() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut rows = Rows::default();
        // Starting at 0, 32, 56, 94, 118, 178, 202 and 226; 250 in all.
        rows.layout_sized(&ui, Rect::new(0, 10, 200, 100), 24, [32, 24, 38, 24, 60, 24, 24, 24]);
        assert_eq!((rows.count(), rows.row_rect(0), rows.row_rect(2)), (8, Rect::new(0, 10, 200, 32), Rect::new(0, 66, 200, 38)));
        assert_eq!(rows.visible(), 0..4, "the fourth shows in part");
        assert_eq!((rows.row_at(5.0, 65.0), rows.row_at(5.0, 66.0), rows.row_at(5.0, 103.0)), (Some(1), Some(2), Some(2)));
        let key = |rows: &mut Rows, k| rows.key(&ui, &Key::Named(k));
        for _ in 0..4 {
            key(&mut rows, NamedKey::ArrowDown);
        }
        assert_eq!((rows.cursor, rows.offset()), (Some(3), 18), "row 3 shows to its bottom");
        key(&mut rows, NamedKey::ArrowDown);
        assert_eq!((rows.cursor, rows.offset(), rows.visible()), (Some(4), 78, 2..5), "the tall row shows whole");
        key(&mut rows, NamedKey::PageDown);
        assert_eq!(rows.cursor, Some(7), "the first row that starts a view further down");
        key(&mut rows, NamedKey::PageUp);
        assert_eq!(rows.cursor, Some(4), "the row a view further up");
        key(&mut rows, NamedKey::Home);
        rows.pointer_move(5.0, 50.0);
        assert!(rows.wheel(&ui, -1.0));
        assert_eq!(rows.offset(), 72, "three lines of 24");
        // The rows change between draws: the cursor stays on a row there is.
        rows.cursor = Some(7);
        rows.set_heights(24, [24, 24]);
        assert_eq!((rows.count(), rows.cursor, rows.row_rect(1).h), (2, Some(1), 24));
    }

    /// Rows that are headings: the keys step over them either way, and Home and End stop at
    /// the nearest row that may hold the cursor.
    #[test]
    fn the_cursor_skips_what_it_may_not_rest_on() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut rows = Rows::default();
        rows.layout(&ui, Rect::new(0, 0, 300, 300), 24, 7);
        let heading = |i: usize| i.is_multiple_of(3);
        let mut k = |n| (rows.key_in(&ui, &Key::Named(n), &|i| !heading(i)), rows.cursor);
        assert_eq!(k(NamedKey::ArrowDown), (Some(true), Some(1)), "row 0 is a heading");
        assert_eq!(k(NamedKey::ArrowDown), (Some(true), Some(2)));
        assert_eq!(k(NamedKey::ArrowDown), (Some(true), Some(4)), "over row 3");
        assert_eq!(k(NamedKey::ArrowUp), (Some(true), Some(2)));
        assert_eq!(k(NamedKey::End), (Some(true), Some(5)), "row 6 is a heading");
        assert_eq!(k(NamedKey::Home), (Some(true), Some(1)));
        assert_eq!(k(NamedKey::ArrowUp), (Some(false), Some(1)), "nothing above to rest on");
        assert_eq!(next_selectable(4, 3, 1, true, &|i| i == 1), Some(1), "a menu goes round");
    }
}
