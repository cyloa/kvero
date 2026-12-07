//! The scrolled view every scrolling widget is built on: the two offsets and their glides, the
//! limits they keep to, the wheel, the scrollbars with their thumbs and pages, and showing a
//! part of the content (reveal). A widget lays its content out in it and asks it where the
//! content shows; the view never draws the content itself, only its bars.
//!
//! The wheel and the keys glide (see [`crate::glide`]); touchpads and thumb drags move at once.
//! A bar shows only while its axis scrolls, drawn by [`Scrollbar`], brighter while the pointer
//! is over it or drags its thumb. A press on a bar off its thumb goes a page that way.

use super::scrollbar::{GUTTER, Scrollbar};
use crate::canvas::{Canvas, Rect};
use crate::glide::Axis;
use crate::theme::Theme;
use std::time::Instant;

/// Lines a notch of the wheel scrolls.
pub const WHEEL_LINES: f32 = 3.0;

/// One of the two bars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    Vertical,
    Horizontal,
}

/// A view onto content larger than it, scrolled both ways.
#[derive(Clone, Debug)]
pub struct ScrollView {
    x: Axis,
    y: Axis,
    /// Steps glide (the default); off, they jump. The widget it belongs to sets it from each
    /// [`Ui`](super::Ui) it is given ([`Ui::glide`](super::Ui::glide)), off in tests; a pane
    /// nobody animates keeps it off.
    glide: bool,
    /// Which bars show while their axis scrolls: vertical, horizontal.
    bars: (bool, bool),
    /// What shows of the content, in window pixels: offset 0 puts the content's start at its
    /// top-left.
    view: Rect,
    /// The box the bars lie along, at its right and bottom edges.
    frame: Rect,
    /// The content's size, room past its end included.
    content: (i64, i64),
    scale: f32,
    /// A thumb being dragged, and how far along it the pointer grabbed it.
    thumb: Option<(Bar, f64)>,
    /// The bar under the pointer.
    hover: Option<Bar>,
    pointer: (f64, f64),
}

impl Default for ScrollView {
    fn default() -> Self {
        ScrollView::new(true, false)
    }
}

/// The offset along one axis that shows `lo..hi` in a view `len` long now at `at`: unchanged
/// when it shows, else moved as little as will do; a span longer than the view shows its start.
fn shown_at(at: i64, lo: i64, hi: i64, len: i64) -> i64 {
    let mut at = at;
    if hi > at + len {
        at = hi - len;
    }
    if lo < at {
        at = lo;
    }
    at
}

impl ScrollView {
    /// A view with a vertical bar, a horizontal one, both or none. An axis without a bar still
    /// scrolls (a text field's lines sideways).
    pub fn new(vertical: bool, horizontal: bool) -> ScrollView {
        ScrollView {
            x: Axis::default(),
            y: Axis::default(),
            glide: true,
            bars: (vertical, horizontal),
            view: Rect::default(),
            frame: Rect::default(),
            content: (0, 0),
            scale: 1.0,
            thumb: None,
            hover: None,
            pointer: (-1.0, -1.0),
        }
    }

    /// Glides on (the default) or off: off, a glide under way ends where it was going.
    pub fn set_glide(&mut self, on: bool) {
        self.glide = on;
        if !on {
            let (mx, my) = self.max();
            self.x.finish(mx);
            self.y.finish(my);
        }
    }

    pub fn glides(&self) -> bool {
        self.glide
    }

    /// Lays the view out: `view` is where the content shows, `frame` the box whose edges the
    /// bars lie along (often the view itself), `content` the content's size with any room the
    /// widget leaves past its end. Offsets past the new limits come back within them, unless a
    /// glide is under way, which keeps to them as it steps.
    pub fn layout(&mut self, view: Rect, frame: Rect, content: (i64, i64), scale: f32) {
        self.set_geometry(view, frame, content, scale);
        let (mx, my) = self.max();
        if self.x.pos > mx && self.x.glide.is_none() {
            self.x.jump(mx, mx);
        }
        if self.y.pos > my && self.y.glide.is_none() {
            self.y.jump(my, my);
        }
    }

    /// As [`ScrollView::layout`], but leaves the offsets as they are until the next layout:
    /// for a view or content that changes between frames (a column resized), where what else
    /// the limits depend on may not be up to date yet.
    pub fn set_geometry(&mut self, view: Rect, frame: Rect, content: (i64, i64), scale: f32) {
        self.view = view;
        self.frame = frame;
        self.content = content;
        self.scale = scale;
    }

    /// The content's size changed between layouts (rows came, a line was found wider). The
    /// offsets are left as they are until the next layout.
    pub fn set_content(&mut self, content: (i64, i64)) {
        self.content = content;
    }

    pub fn content(&self) -> (i64, i64) {
        self.content
    }

    /// Where the content shows, as of the last layout.
    pub fn view(&self) -> Rect {
        self.view
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// The offsets shown, in pixels.
    pub fn offset(&self) -> (i64, i64) {
        (self.x.pos, self.y.pos)
    }

    /// Where the offsets are going: a glide's end, else where they are.
    pub fn goal(&self) -> (i64, i64) {
        (self.x.goal(), self.y.goal())
    }

    /// The largest offsets.
    pub fn max(&self) -> (i64, i64) {
        ((self.content.0 - self.view.w as i64).max(0), (self.content.1 - self.view.h as i64).max(0))
    }

    /// Back to the start at once, glides and all (new content).
    pub fn reset(&mut self) {
        self.x = Axis::default();
        self.y = Axis::default();
    }

    /// Moves sideways to `to`, gliding when `glide` and gliding is on. Whether the goal moved.
    pub fn go_x(&mut self, to: i64, glide: bool, now: Instant) -> bool {
        let mx = self.max().0;
        self.x.go(to, mx, glide && self.glide, now)
    }

    /// Moves down or up to `to`, as [`ScrollView::go_x`].
    pub fn go_y(&mut self, to: i64, glide: bool, now: Instant) -> bool {
        let my = self.max().1;
        self.y.go(to, my, glide && self.glide, now)
    }

    /// Moves sideways at once, ending a glide. Whether the offset moved.
    pub fn jump_x(&mut self, to: i64) -> bool {
        let mx = self.max().0;
        self.x.jump(to, mx)
    }

    /// Moves down or up at once, ending a glide. Whether the offset moved.
    pub fn jump_y(&mut self, to: i64) -> bool {
        let my = self.max().1;
        self.y.jump(to, my)
    }

    /// Scrolls to pixel offsets at once.
    pub fn scroll_to(&mut self, x: i64, y: i64) {
        self.jump_x(x);
        self.jump_y(y);
    }

    /// Scrolls so that the content's spans `xs` and `ys` (pixels from its start, either left
    /// out) show as far as they fit, moving as little as will do; gliding there when `glide`.
    pub fn reveal(&mut self, xs: Option<(i64, i64)>, ys: Option<(i64, i64)>, glide: bool, now: Instant) {
        if let Some((lo, hi)) = ys {
            let to = shown_at(self.y.goal(), lo, hi, self.view.h as i64);
            self.go_y(to, glide, now);
        }
        if let Some((lo, hi)) = xs {
            let to = shown_at(self.x.goal(), lo, hi, self.view.w as i64);
            self.go_x(to, glide, now);
        }
    }

    fn gutter(&self) -> i32 {
        (GUTTER * self.scale).round() as i32
    }

    /// The vertical bar as laid out, when the content scrolls that way and it shows.
    pub fn vbar(&self) -> Option<Scrollbar> {
        if !self.bars.0 {
            return None;
        }
        let (f, g) = (self.frame, self.gutter());
        Scrollbar::new(true, Rect::new(f.right() - g, f.y, g, f.h), self.view.h, self.content.1, self.y.pos, self.max().1, self.scale)
    }

    /// The horizontal bar, leaving the corner to a vertical one.
    pub fn hbar(&self) -> Option<Scrollbar> {
        if !self.bars.1 {
            return None;
        }
        let (f, g) = (self.frame, self.gutter());
        Scrollbar::new(false, Rect::new(f.x, f.bottom() - g, f.w - g, g), self.view.w, self.content.0, self.x.pos, self.max().0, self.scale)
    }

    fn bar(&self, bar: Bar) -> Option<Scrollbar> {
        match bar {
            Bar::Vertical => self.vbar(),
            Bar::Horizontal => self.hbar(),
        }
    }

    /// The bar at (x, y), if any.
    pub fn bar_at(&self, x: f64, y: f64) -> Option<Bar> {
        if self.vbar().is_some_and(|b| b.contains(x, y)) {
            Some(Bar::Vertical)
        } else if self.hbar().is_some_and(|b| b.contains(x, y)) {
            Some(Bar::Horizontal)
        } else {
            None
        }
    }

    /// Whether `bar` shows brighter: under the pointer, or its thumb dragged.
    pub fn active(&self, bar: Bar) -> bool {
        self.hover == Some(bar) || self.thumb.is_some_and(|(b, _)| b == bar)
    }

    /// Whether the pointer is over a bar.
    pub fn over_bar(&self) -> bool {
        self.hover.is_some()
    }

    /// Whether a thumb is being dragged.
    pub fn dragging(&self) -> bool {
        self.thumb.is_some()
    }

    /// Where the pointer was last seen.
    pub fn pointer(&self) -> (f64, f64) {
        self.pointer
    }

    /// Notes where the pointer is, for input that comes without a place (the wheel).
    pub fn set_pointer(&mut self, x: f64, y: f64) {
        self.pointer = (x, y);
    }

    /// A wheel, in lines (positive is up or left, as winit has it), `line_h` pixels each; Shift
    /// turns a vertical wheel sideways. Glides. Whether the goal moved.
    pub fn wheel(&mut self, dx: f32, dy: f32, shift: bool, line_h: i32, now: Instant) -> bool {
        let (dx, dy) = if shift && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
        let step = line_h as f32 * WHEEL_LINES;
        let (gx, gy) = self.goal();
        let mut moved = false;
        if dy != 0.0 {
            moved |= self.go_y(gy - (dy * step).round() as i64, true, now);
        }
        if dx != 0.0 {
            moved |= self.go_x(gx - (dx * step * 2.0).round() as i64, true, now);
        }
        moved
    }

    /// A touchpad, in pixels: moves at once. Whether an offset moved.
    pub fn wheel_pixels(&mut self, dx: f64, dy: f64) -> bool {
        let (x, y) = self.offset();
        self.jump_x(x - dx.round() as i64) | self.jump_y(y - dy.round() as i64)
    }

    /// A press at (x, y): on a thumb it grabs it, elsewhere on a bar it goes a page that way,
    /// `page` pixels (sideways, down), gliding. Whether a bar took it.
    pub fn press(&mut self, x: f64, y: f64, page: (i64, i64), now: Instant) -> bool {
        self.pointer = (x, y);
        let Some(which) = self.bar_at(x, y) else { return false };
        let bar = self.bar(which).expect("hit");
        if bar.on_thumb(x, y) {
            self.thumb = Some((which, bar.grab(x, y)));
        } else {
            let (gx, gy) = self.goal();
            match which {
                Bar::Vertical => self.go_y(gy + bar.page_dir(x, y) * page.1, true, now),
                Bar::Horizontal => self.go_x(gx + bar.page_dir(x, y) * page.0, true, now),
            };
        }
        true
    }

    /// The pointer moved: the bar under it, and a thumb being dragged follows it. Whether
    /// anything shows differently.
    pub fn drag(&mut self, x: f64, y: f64) -> bool {
        self.pointer = (x, y);
        let over = self.bar_at(x, y);
        let mut changed = std::mem::replace(&mut self.hover, over) != over;
        if let Some((which, grab)) = self.thumb
            && let Some(bar) = self.bar(which)
        {
            let to = bar.drag_to(x, y, grab);
            changed |= match which {
                Bar::Vertical => self.jump_y(to),
                Bar::Horizontal => self.jump_x(to),
            };
        }
        changed
    }

    /// A release: ends a thumb's drag. Whether one was under way.
    pub fn release(&mut self) -> bool {
        self.thumb.take().is_some()
    }

    /// The pointer left: no bar is under it. Whether one was.
    pub fn leave(&mut self) -> bool {
        self.pointer = (-1.0, -1.0);
        self.hover.take().is_some()
    }

    pub fn animating(&self) -> bool {
        self.x.glide.is_some() || self.y.glide.is_some()
    }

    /// Moves the glides on to `now`. Whether an offset moved, so a widget that lights what is
    /// under the pointer looks again; another frame is wanted while [`ScrollView::animating`].
    pub fn animate(&mut self, now: Instant) -> bool {
        let (mx, my) = self.max();
        self.x.step(now, mx) | self.y.step(now, my)
    }

    /// Draws the bars that show, over the edges of the content.
    pub fn draw_bars(&self, c: &mut Canvas, theme: &Theme) {
        if let Some(bar) = self.vbar() {
            bar.draw(c, theme, self.scale, self.active(Bar::Vertical));
        }
        if let Some(bar) = self.hbar() {
            bar.draw(c, theme, self.scale, self.active(Bar::Horizontal));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glide::GLIDE;

    fn view() -> ScrollView {
        let mut s = ScrollView::new(true, true);
        let r = Rect::new(0, 0, 200, 100);
        s.layout(r, r, (1000, 2000), 1.0);
        s
    }

    /// The wheel glides by three lines a notch, Shift turns it sideways, a touchpad jumps, and
    /// the offsets keep within their limits.
    #[test]
    fn wheel_and_limits() {
        let t0 = Instant::now();
        let mut s = view();
        assert_eq!(s.max(), (800, 1900));
        assert!(s.wheel(0.0, -1.0, false, 20, t0));
        assert_eq!((s.offset(), s.goal()), ((0, 0), (0, 60)), "glides there");
        assert!(s.animating());
        s.animate(t0 + GLIDE);
        assert_eq!(s.offset(), (0, 60));
        s.wheel(0.0, -1.0, true, 20, t0);
        assert_eq!(s.goal(), (120, 60), "sideways twice as far");
        s.set_glide(false);
        assert_eq!(s.offset(), (120, 60), "turning glides off ends them where they went");
        assert!(s.wheel_pixels(0.0, -5000.0));
        assert_eq!(s.offset(), (120, 1900));
        // A smaller content: the offsets come back within it.
        let r = s.view();
        s.layout(r, r, (100, 150), 1.0);
        assert_eq!(s.offset(), (0, 50));
    }

    /// Revealing moves as little as will do, and a span longer than the view shows its start.
    #[test]
    fn reveal_moves_the_least() {
        let t0 = Instant::now();
        let mut s = view();
        s.set_glide(false);
        s.reveal(None, Some((150, 170)), true, t0);
        assert_eq!(s.offset().1, 70);
        s.reveal(None, Some((100, 120)), true, t0);
        assert_eq!(s.offset().1, 70, "shows already");
        s.reveal(Some((500, 900)), Some((10, 20)), true, t0);
        assert_eq!(s.offset(), (500, 10));
    }

    /// The thumb is grabbed and dragged, a press beside it pages, and the bars light up under
    /// the pointer.
    #[test]
    fn bars_take_presses_and_drags() {
        let t0 = Instant::now();
        let mut s = view();
        s.set_glide(false);
        let bar = s.vbar().unwrap();
        assert_eq!(s.hbar().unwrap().track, Rect::new(0, 90, 190, 10), "the corner is left");
        let (tx, ty) = ((bar.thumb.x + 2) as f64, (bar.thumb.y + 2) as f64);
        assert!(s.drag(tx, ty) && s.active(Bar::Vertical));
        assert!(s.press(tx, ty, (0, 50), t0));
        assert!(s.dragging());
        s.drag(tx, 1000.0);
        assert_eq!(s.offset().1, 1900);
        assert!(s.release() && !s.release());
        assert!(s.press(tx, 1.0, (0, 50), t0), "above the thumb: a page up");
        assert_eq!(s.offset().1, 1850);
        assert!(!s.press(50.0, 50.0, (0, 50), t0), "not on a bar");
        s.drag(tx, 50.0);
        assert!(s.active(Bar::Vertical));
        assert!(s.leave() && !s.active(Bar::Vertical));
    }
}
