//! The scrollbar every scrolled widget draws: a thin rounded thumb over the edge of the content,
//! no arrows, no track drawn. It is laid out from the view and the content, hit and dragged by
//! the widget that owns the scroll offset.

use crate::canvas::{Canvas, Rect};
use crate::theme::Theme;

/// Logical pixels: the thumb's shortest length, its thickness and its inset in the track.
const MIN_THUMB: f32 = 24.0;
const THICKNESS: f32 = 6.0;
const INSET: f32 = 2.0;
/// The width of the track (the gutter it lies in), logical pixels.
pub const GUTTER: f32 = 10.0;

/// A scrollbar laid out for one frame: its track and its thumb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    pub vertical: bool,
    pub track: Rect,
    pub thumb: Rect,
    /// The largest offset, for turning a thumb position back into one.
    max: i64,
}

fn px(v: f32, scale: f32) -> i32 {
    (v * scale).round() as i32
}

impl Scrollbar {
    /// The scrollbar in `track` for a view `view` pixels long over content `content` long
    /// (whatever room the widget leaves past its end included), scrolled to `pos` of at most
    /// `max`. None when nothing scrolls.
    pub fn new(vertical: bool, track: Rect, view: i32, content: i64, pos: i64, max: i64, scale: f32) -> Option<Scrollbar> {
        if max <= 0 || view <= 0 {
            return None;
        }
        let len = if vertical { track.h } else { track.w };
        let thumb_len = ((len as i64 * view as i64 / content.max(1)) as i32).max(px(MIN_THUMB, scale)).min(len);
        let at = ((len - thumb_len) as i64 * pos.clamp(0, max) / max) as i32;
        let (inset, thick) = (px(INSET, scale), px(THICKNESS, scale));
        let thumb =
            if vertical { Rect::new(track.x + inset, track.y + at, thick, thumb_len) } else { Rect::new(track.x + at, track.y + inset, thumb_len, thick) };
        Some(Scrollbar { vertical, track, thumb, max })
    }

    /// Whether (x, y) is on the track (thumb included).
    pub fn contains(&self, x: f64, y: f64) -> bool {
        self.track.contains(x, y)
    }

    /// Whether a press at (x, y) on the track is on the thumb, counted across the whole width
    /// of the track.
    pub fn on_thumb(&self, x: f64, y: f64) -> bool {
        if self.vertical { self.thumb.contains(self.thumb.x as f64 + 1.0, y) } else { self.thumb.contains(x, self.thumb.y as f64 + 1.0) }
    }

    /// How far along the thumb the pointer at (x, y) is: kept while dragging.
    pub fn grab(&self, x: f64, y: f64) -> f64 {
        if self.vertical { y - self.thumb.y as f64 } else { x - self.thumb.x as f64 }
    }

    /// The offset for the pointer at (x, y) while dragging a thumb grabbed `grab` along.
    pub fn drag_to(&self, x: f64, y: f64, grab: f64) -> i64 {
        let (p, start, free) = if self.vertical { (y, self.track.y, self.track.h - self.thumb.h) } else { (x, self.track.x, self.track.w - self.thumb.w) };
        let at = ((p - grab - start as f64) / free.max(1) as f64).clamp(0.0, 1.0);
        (at * self.max as f64).round() as i64
    }

    /// For a press on the track off the thumb: -1 before it, 1 after it (a page that way).
    pub fn page_dir(&self, x: f64, y: f64) -> i64 {
        let before = if self.vertical { y < self.thumb.y as f64 } else { x < self.thumb.x as f64 };
        if before { -1 } else { 1 }
    }

    /// Draws the thumb, brighter while hovered or dragged.
    pub fn draw(&self, c: &mut Canvas, theme: &Theme, scale: f32, active: bool) {
        // A pill: its ends are round.
        c.round_rect(self.thumb, THICKNESS / 2.0 * scale, if active { theme.scroll_hover } else { theme.scroll });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The thumb runs from the track's start to its end, keeps a minimum length, and dragging
    /// it gives back the offsets it shows.
    #[test]
    fn thumb_follows_the_offset_and_back() {
        // A view of 200 x 300 with its gutter of 10 at the right, over content with a gutter's
        // room at its end, as a scrolled view lays its bar out.
        let right_of = |content: i64, pos, max| Scrollbar::new(true, Rect::new(190, 0, 10, 300), 300, content + 10, pos, max, 1.0);
        assert_eq!(right_of(300, 0, 0), None, "nothing to scroll");
        let max = 3000 + 10 - 300;
        let top = right_of(3000, 0, max).unwrap();
        assert_eq!(top.track, Rect::new(190, 0, 10, 300));
        assert_eq!((top.thumb.x, top.thumb.y, top.thumb.w), (192, 0, 6));
        assert_eq!(top.thumb.h, 300 * 300 / 3010);
        let end = right_of(3000, max, max).unwrap();
        assert_eq!(end.thumb.bottom(), 300);
        // Long content: the thumb keeps its minimum length.
        let long = right_of(1_000_000, 0, 1_000_000).unwrap();
        assert_eq!(long.thumb.h, 24);
        // Dragged by its middle to the middle of the free track: half way.
        let grab = top.grab(195.0, 10.0);
        let free = (300 - top.thumb.h) as f64;
        assert_eq!(top.drag_to(195.0, grab + free / 2.0, grab), (max as f64 / 2.0).round() as i64);
        assert_eq!(top.drag_to(195.0, -50.0, grab), 0);
        assert_eq!(top.drag_to(195.0, 900.0, grab), max);
        assert!(top.on_thumb(190.5, 5.0) && !top.on_thumb(195.0, 200.0));
        assert_eq!((top.page_dir(195.0, 200.0), end.page_dir(195.0, 5.0)), (1, -1));
        // Sideways, at twice the scale (a gutter of 20), leaving the corner.
        let h = Scrollbar::new(false, Rect::new(0, 280, 180, 20), 200, 900 + 20, 100, 710, 2.0).unwrap();
        assert_eq!(h.track, Rect::new(0, 280, 180, 20));
        assert_eq!((h.thumb.y, h.thumb.h), (284, 12));
    }
}
