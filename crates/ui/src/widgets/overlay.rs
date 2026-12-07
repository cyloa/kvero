//! What a panel over the whole window (a palette, a form dialog, the request card) offers the
//! application besides its input, so the application keeps a stack of them and focuses, draws
//! and animates each the same way. Input stays with each panel's own `handle`: what comes of it
//! differs from one to the next.

use std::time::Instant;

use super::card::Card;
use super::palette::Palette;
use super::{Host, Ui};
use crate::canvas::{Canvas, Rect};

/// A panel drawn over the window, which places itself in it.
pub trait Overlay {
    /// Whether it has the keyboard: a text field in it turns the input method on with it.
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool);
    /// Draws it over `window`, the whole window.
    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect);
    /// Moves what glides on to `now`; whether it moved. Most panels do not glide.
    fn animate(&mut self, _now: Instant) -> bool {
        false
    }
    /// Whether another frame is wanted for a glide.
    fn animating(&self) -> bool {
        false
    }
}

impl Overlay for Palette {
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        Palette::set_focused(self, host, focused);
    }

    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        Palette::draw(self, c, ui, window);
    }

    fn animate(&mut self, now: Instant) -> bool {
        Palette::animate(self, now)
    }

    fn animating(&self) -> bool {
        Palette::animating(self)
    }
}

impl<B: Copy> Overlay for Card<B> {
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        Card::set_focused(self, host, focused);
    }

    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        Card::draw(self, c, ui, window);
    }
}
