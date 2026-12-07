//! Tooltips: once the pointer has rested a moment, a small panel says what
//! the thing under it does not show (a name cut short, what a button does, a full error).
//! Waiting costs nothing: the window wakes once, when the tooltip is due ([`Tooltip::deadline`]
//! for the app's `wake_deadline`), and asks the caller then what is under the pointer.
//!
//! Moving the pointer hides a tooltip and starts the wait over; a key, a click or a scroll
//! ([`Tooltip::hide`]) ends it until the pointer moves again.

use super::{Ui, panel};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{MENU_RADIUS, SMALL_LINE_GAP, TEXT_INSET};
use crate::text::Face;
use std::time::{Duration, Instant};

/// How long the pointer rests before a tooltip shows.
pub const DELAY: Duration = Duration::from_millis(500);

/// Logical sizes: the room above and under the text, the least room to the window's edges,
/// and how far under the pointer the tooltip starts (past the pointer's arrow), or over it.
const PAD_Y: f32 = 5.0;
const MARGIN: f32 = 6.0;
const BELOW: f32 = 22.0;
const ABOVE: f32 = 8.0;

#[derive(Clone, Debug, Default)]
pub struct Tooltip {
    /// Where the pointer rests and since when.
    rest: Option<(Instant, (f64, f64))>,
    /// What shows, once due.
    text: Option<String>,
}

impl Tooltip {
    pub fn new() -> Tooltip {
        Tooltip::default()
    }

    /// The pointer moved to (x, y) at `now`: a tooltip shown goes and the wait starts over.
    /// Whether one was shown (a redraw is wanted).
    pub fn pointer_moved(&mut self, x: f64, y: f64, now: Instant) -> bool {
        if self.rest.is_some_and(|(_, p)| p == (x, y)) {
            return false;
        }
        let shown = self.text.take().is_some();
        self.rest = Some((now, (x, y)));
        shown
    }

    /// A key, a click, a scroll or the pointer leaving: no tooltip until the pointer moves.
    /// Whether one was shown.
    pub fn hide(&mut self) -> bool {
        self.rest = None;
        self.text.take().is_some()
    }

    /// When the tooltip waited for is due, if one is waited for.
    pub fn deadline(&self) -> Option<Instant> {
        match (self.rest, &self.text) {
            (Some((since, _)), None) => Some(since + DELAY),
            _ => None,
        }
    }

    /// At `now`: once due, `text` (what is under the pointer, if anything) shows. Whether it
    /// shows now (a redraw is wanted). Nothing is waited for after this until the pointer moves.
    pub fn show_if_due(&mut self, now: Instant, text: impl FnOnce() -> Option<String>) -> bool {
        if !self.deadline().is_some_and(|due| due <= now) {
            return false;
        }
        match text() {
            Some(t) => {
                self.text = Some(t);
                true
            }
            None => {
                self.rest = None;
                false
            }
        }
    }

    /// What shows, if anything.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Shows `text` at once at (x, y), as if the pointer had rested there.
    pub fn show_at(&mut self, x: f64, y: f64, text: &str) {
        self.rest = Some((Instant::now(), (x, y)));
        self.text = Some(text.to_string());
    }

    /// Draws the tooltip below the pointer (above it near the bottom), inside `window`. Its
    /// first line is what it is about, the rest details in the dim colour.
    pub fn draw(&self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        let (Some(text), Some((_, (mx, my)))) = (&self.text, self.rest) else { return };
        let t = ui.theme;
        let (pad_x, pad_y, margin) = (ui.px(TEXT_INSET), ui.px(PAD_Y), ui.px(MARGIN));
        let line_h = ui.line_h(Face::Sans) + ui.px(SMALL_LINE_GAP);
        let lines: Vec<&str> = text.lines().collect();
        let widest = lines.iter().map(|s| ui.text.measure(s, Face::Sans).ceil() as i32).max().unwrap_or(0);
        let w = (widest + 2 * pad_x).min(window.w - 2 * margin).max(1);
        let h = lines.len() as i32 * line_h - ui.px(SMALL_LINE_GAP) + 2 * pad_y;
        let (mx, my) = (mx as i32, my as i32);
        let below = my + ui.px(BELOW);
        let y = if below + h <= window.bottom() - margin { below } else { my - ui.px(ABOVE) - h };
        let x = mx.min(window.right() - margin - w).max(window.x + margin);
        let r = Rect::new(x, y.max(window.y + margin), w, h);
        let was = c.narrow_clip(window);
        panel(c, ui, r, MENU_RADIUS * ui.scale);
        for (k, line) in lines.iter().enumerate() {
            let color = if k == 0 { t.fg } else { t.fg_muted };
            ui.text.draw(c, (r.x + pad_x, r.y + pad_y + k as i32 * line_h), line, Face::Sans, color, r.w - 2 * pad_x);
        }
        c.set_clip(was);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It waits, shows once due and only with something to say, goes with a move, and nothing
    /// is waited for once it shows or after a key.
    #[test]
    fn waits_shows_and_goes() {
        let t0 = Instant::now();
        let mut tip = Tooltip::new();
        assert_eq!(tip.deadline(), None);
        assert!(!tip.pointer_moved(10.0, 10.0, t0));
        assert_eq!(tip.deadline(), Some(t0 + DELAY));
        assert!(!tip.show_if_due(t0 + DELAY / 2, || Some("x".into())), "not yet");
        assert!(!tip.show_if_due(t0 + DELAY, || None), "nothing to say");
        assert_eq!(tip.deadline(), None);
        tip.pointer_moved(11.0, 10.0, t0);
        assert!(tip.show_if_due(t0 + DELAY, || Some("customer_orders_archive_2024".into())));
        assert_eq!((tip.text(), tip.deadline()), (Some("customer_orders_archive_2024"), None));
        assert!(!tip.pointer_moved(11.0, 10.0, t0 + DELAY), "told again where it is: it stays");
        assert!(tip.pointer_moved(12.0, 10.0, t0 + DELAY), "a move hides it");
        assert!(tip.deadline().is_some());
        assert!(!tip.hide());
        assert_eq!(tip.deadline(), None);
    }
}
