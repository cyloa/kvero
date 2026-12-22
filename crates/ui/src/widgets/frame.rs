//! The frame every modal panel is drawn in: the dialogs, the forms in a panel and the request
//! card. The window is dimmed, the panel sits in its middle at the width it asks for, and a
//! footer of a fixed height closes it, with a rule over it, the keys it names at its left and
//! the buttons at its right. What the panel holds goes between its top and the footer; when the
//! window is too short for all of it, the container scrolls it there (the form dialog and the
//! request card do) or it is cut off at the footer.
//!
//! One rule sizes every panel: it keeps [`PANEL_MARGIN`] from each side of the window, and its
//! content [`PANEL_PAD`] from the panel's sides. The containers lay their content out and say
//! how tall it is ([`Frame::place`]); the frame does the rest.

use super::{Ui, key_hints, panel};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{DIALOG_FOOTER, PANEL_MARGIN, PANEL_PAD, PANEL_RADIUS};

/// The room the footer's keys leave before its buttons, logical pixels.
const KEYS_GAP: f32 = 12.0;

/// Where a panel and its parts are, physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub panel: Rect,
    /// The left of the content, inside the side padding, and its width.
    pub x: i32,
    pub w: i32,
    /// The footer, inside the side padding.
    pub footer: Rect,
}

/// The dim over the window behind a modal panel, and only behind one: black at the theme's
/// alpha.
pub fn scrim(c: &mut Canvas, ui: &Ui, r: Rect) {
    c.fill_a(r, 0x000000, ui.theme.scrim_alpha);
}

/// The side padding of a panel's content, physical pixels.
pub fn pad(ui: &Ui) -> i32 {
    ui.px(PANEL_PAD)
}

/// `w` physical pixels, or less in a window too narrow for that.
pub fn fit_width(ui: &Ui, window: Rect, w: i32) -> i32 {
    w.min(window.w - ui.px(2.0 * PANEL_MARGIN))
}

impl Frame {
    /// The height `window` leaves for the content above the footer.
    pub fn content_room(ui: &Ui, window: Rect) -> i32 {
        window.h - ui.px(2.0 * PANEL_MARGIN) - ui.px(DIALOG_FOOTER)
    }

    /// A panel `w` wide (see [`fit_width`]) whose content takes `content_h` above the footer,
    /// in the middle of `window`; no taller than the window leaves room for.
    pub fn place(ui: &Ui, window: Rect, w: i32, content_h: i32) -> Frame {
        let footer_h = ui.px(DIALOG_FOOTER);
        let h = content_h.min(Self::content_room(ui, window)) + footer_h;
        let panel = Rect::new(window.x + (window.w - w) / 2, window.y + (window.h - h) / 2, w, h);
        let pad = pad(ui);
        let (x, w) = (panel.x + pad, w - 2 * pad);
        Frame { panel, x, w, footer: Rect::new(x, panel.bottom() - footer_h, w, footer_h) }
    }

    /// Draws `window` dimmed, the panel over it (its border in the error colour when it is a
    /// `danger` panel) and the rule over the footer.
    pub fn draw(&self, c: &mut Canvas, ui: &Ui, window: Rect, danger: bool) {
        let p = self.panel;
        let t = ui.theme;
        scrim(c, ui, window);
        let rad = PANEL_RADIUS * ui.scale;
        panel(c, ui, p, rad);
        if danger {
            c.round_rect(p, rad, t.error_border);
            c.round_rect(p.inset(1, 1), rad - 1.0, t.raised);
        }
        c.fill(Rect::new(p.x + 1, self.footer.y, p.w - 2, 1), t.line);
    }

    /// Where the content may draw from `top` on: inside the panel's border, above the footer.
    pub fn content(&self, top: i32) -> Rect {
        Rect::new(self.panel.x + 1, top, self.panel.w - 2, self.footer.y - top)
    }

    /// Draws the keys the footer names, from `from` until the buttons that start at `buttons`.
    pub fn draw_keys(&self, c: &mut Canvas, ui: &mut Ui, from: i32, buttons: i32, keys: &[(String, String)]) {
        let until = buttons - ui.px(KEYS_GAP);
        if keys.is_empty() || until <= from {
            return;
        }
        let keys: Vec<(&str, &str)> = keys.iter().map(|(k, w)| (k.as_str(), w.as_str())).collect();
        key_hints(c, ui, Rect::new(from, self.footer.y, until - from, self.footer.h), from, &keys);
    }
}
