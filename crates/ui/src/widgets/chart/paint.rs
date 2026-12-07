//! What drawing a chart's picture asks of what it draws on: a few shapes, text and a clip.
//! The picture is drawn once through it, into pixels on a [`Canvas`] (the window's picture,
//! a PNG) or into an SVG document (see `svg`), so the two show the same chart: the pixels are
//! the reference, and the SVG draws the same shapes at the same places.

use crate::canvas::{Canvas, Rect};
use crate::text::{Face, Text};
use crate::theme::Theme;
use crate::widgets::scrollbar::Scrollbar;

/// Draws the shapes a chart's picture is made of. Opacities go from 0 to 255; points are
/// pixels from the picture's top left.
pub(super) trait Painter {
    /// What drawing is limited to: shapes past it are cut off.
    fn clip(&self) -> Rect;
    /// Limits drawing to the clip within `r` too, until [`Painter::set_clip`] puts back the
    /// clip it returns. Each narrowing is put back before the one around it.
    fn narrow_clip(&mut self, r: Rect) -> Rect;
    fn set_clip(&mut self, was: Rect);
    fn fill_a(&mut self, r: Rect, color: u32, alpha: u32);
    fn fill(&mut self, r: Rect, color: u32) {
        self.fill_a(r, color, 255);
    }
    fn round_rect_a(&mut self, r: Rect, radius: f32, color: u32, alpha: u32);
    fn round_rect(&mut self, r: Rect, radius: f32, color: u32) {
        self.round_rect_a(r, radius, color, 255);
    }
    /// A dashed line one rect thick along `r` (across it when `along_x`), `on` pixels drawn
    /// and `off` left out in turn.
    fn dash(&mut self, r: Rect, along_x: bool, on: i32, off: i32, color: u32, alpha: u32);
    /// The lines through each of `parts` as one stroke of `width`, with round caps and
    /// joints: where they overlap, drawn once. A part of one point is a dot.
    fn lines(&mut self, parts: &[Vec<(f32, f32)>], width: f32, color: u32, alpha: u32);
    /// A round dot `d` across with its middle at `at`.
    fn dot(&mut self, at: (f32, f32), d: f32, color: u32, alpha: u32);
    /// The polygon through `pts`, closed back to the first point.
    fn polygon(&mut self, pts: &[(f32, f32)], color: u32, alpha: u32);
    /// The polygon through `pts`, its opacity going from `top.1` at y `top.0` to `bottom.1`
    /// at `bottom.0`, and held past them.
    fn gradient_polygon(&mut self, pts: &[(f32, f32)], color: u32, top: (f32, u32), bottom: (f32, u32));
    /// `s` with its line's top left at `at`, cut with an ellipsis to fit `max_w`; the width it
    /// took.
    fn text(&mut self, text: &mut Text, at: (i32, i32), s: &str, face: Face, color: u32, max_w: i32) -> i32;
    /// `s` turned a quarter to read upward, on `bg`, in the `h` wide and `len` high rect from
    /// `at`: its line's top at the rect's left, its end (cut with an ellipsis to fit `len`) at
    /// the rect's top.
    #[allow(clippy::too_many_arguments)]
    fn turned_text(&mut self, text: &mut Text, at: (i32, i32), s: &str, face: Face, color: u32, bg: u32, len: i32, h: i32);
    /// A scrollbar's thumb, as at rest.
    fn scrollbar(&mut self, bar: &Scrollbar, theme: &Theme, scale: f32);
}

impl Painter for Canvas<'_> {
    fn clip(&self) -> Rect {
        Canvas::clip(self)
    }

    fn narrow_clip(&mut self, r: Rect) -> Rect {
        Canvas::narrow_clip(self, r)
    }

    fn set_clip(&mut self, was: Rect) {
        Canvas::set_clip(self, was);
    }

    fn fill_a(&mut self, r: Rect, color: u32, alpha: u32) {
        Canvas::fill_a(self, r, color, alpha);
    }

    fn fill(&mut self, r: Rect, color: u32) {
        Canvas::fill(self, r, color);
    }

    fn round_rect_a(&mut self, r: Rect, radius: f32, color: u32, alpha: u32) {
        Canvas::round_rect_a(self, r, radius, color, alpha);
    }

    fn round_rect(&mut self, r: Rect, radius: f32, color: u32) {
        Canvas::round_rect(self, r, radius, color);
    }

    fn dash(&mut self, r: Rect, along_x: bool, on: i32, off: i32, color: u32, alpha: u32) {
        Canvas::dash(self, r, along_x, on, off, color, alpha);
    }

    fn lines(&mut self, parts: &[Vec<(f32, f32)>], width: f32, color: u32, alpha: u32) {
        Canvas::polylines_a(self, parts, width, color, alpha);
    }

    fn dot(&mut self, at: (f32, f32), d: f32, color: u32, alpha: u32) {
        Canvas::line_a(self, at, at, d, color, alpha);
    }

    fn polygon(&mut self, pts: &[(f32, f32)], color: u32, alpha: u32) {
        Canvas::fill_polygon(self, pts, color, alpha);
    }

    fn gradient_polygon(&mut self, pts: &[(f32, f32)], color: u32, top: (f32, u32), bottom: (f32, u32)) {
        Canvas::fill_polygon_gradient(self, pts, color, top, bottom);
    }

    fn text(&mut self, text: &mut Text, at: (i32, i32), s: &str, face: Face, color: u32, max_w: i32) -> i32 {
        text.draw(self, at, s, face, color, max_w)
    }

    fn turned_text(&mut self, text: &mut Text, at: (i32, i32), s: &str, face: Face, color: u32, bg: u32, len: i32, h: i32) {
        // Drawn across on its own, on the background, then turned into place.
        let mut across = vec![bg; (len.max(0) * h.max(0)) as usize];
        text.draw(&mut Canvas::new(&mut across, len, h), (0, 0), s, face, color, len);
        self.blit_turned(at.0, at.1, len, h, &across);
    }

    fn scrollbar(&mut self, bar: &Scrollbar, theme: &Theme, scale: f32) {
        bar.draw(self, theme, scale, false);
    }
}
