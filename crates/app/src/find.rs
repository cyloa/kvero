//! Find in the editor (Ctrl+F): a small bar over the editor's top right corner with a field,
//! the match count and buttons for the previous and next match. Matching ignores case. The
//! current match is selected in the editor, so it shows and Ctrl+C copies it; Enter (and the
//! down button) goes to the next match, Shift+Enter (and up) to the previous, Esc closes the bar
//! and leaves the match selected.

use std::ops::Range;

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Dir, Icon};
use kvero_ui::metrics::{BAR_FIELD_INSET, BAR_FIELD_MIN_WIDTH, BAR_PAD, MENU_RADIUS, ROW_RADIUS, TEXT_INSET};
use kvero_ui::text::Face;
use kvero_ui::widgets::textfield::TextField;
use kvero_ui::widgets::{Ui, shadow};

/// Matches counted at most: more says "10,000+".
pub const MAX_MATCHES: usize = 10_000;

/// The bar's sizes, logical: its width at most and at least, the room it leaves in a narrow
/// editor, where it sits from the editor's right and top, the room between its buttons, around
/// the count, and inside the field.
const WIDTH: f32 = 400.0;
const MIN_WIDTH: f32 = 160.0;
const EDGE_ROOM: f32 = 24.0;
const RIGHT: f32 = 18.0;
const TOP: f32 = 6.0;
const CLOSE_GAP: f32 = 4.0;
const STEP_GAP: f32 = 2.0;
const COUNT_GAP: f32 = 10.0;
const FIELD_INSET_X: f32 = 6.0;

/// The byte ranges in `hay` where `needle` occurs, ignoring case (of ASCII letters for a needle
/// of ASCII only, of all letters otherwise), at most [`MAX_MATCHES`].
pub fn find_all(hay: &str, needle: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if needle.is_empty() {
        return out;
    }
    if needle.is_ascii() {
        // Byte-wise, ASCII letters folded: offsets stay offsets into `hay`.
        let n = needle.as_bytes();
        let h = hay.as_bytes();
        let mut i = 0;
        while i + n.len() <= h.len() {
            if h[i..i + n.len()].eq_ignore_ascii_case(n) && hay.is_char_boundary(i) && hay.is_char_boundary(i + n.len()) {
                out.push(i..i + n.len());
                if out.len() >= MAX_MATCHES {
                    break;
                }
                i += n.len();
            } else {
                i += 1;
            }
        }
    } else {
        // Lower-cased, noting the characters whose lower case is longer or shorter than they are
        // (`İ` takes three bytes lower-cased, the Kelvin sign one): after each, offsets in the
        // lower-cased text are shifted from those in `hay`, even where the lengths of the whole
        // texts agree, and one inside its lower case is no offset in `hay` at all.
        let mut h = String::with_capacity(hay.len());
        // Where each such character's lower case is in `h`, and where the character is in `hay`.
        let mut changed: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        for (i, c) in hay.char_indices() {
            let at = h.len();
            h.extend(c.to_lowercase());
            if h.len() - at != c.len_utf8() {
                changed.push((at..h.len(), i..i + c.len_utf8()));
            }
        }
        let in_hay = |o: usize| -> Option<usize> {
            let before = changed.partition_point(|(lower, _)| lower.start <= o);
            let p = match before.checked_sub(1).map(|k| &changed[k]) {
                None => o,
                Some((lower, _)) if o > lower.start && o < lower.end => return None,
                Some((lower, c)) if o == lower.start => c.start,
                Some((lower, c)) => c.end + (o - lower.end),
            };
            hay.is_char_boundary(p).then_some(p)
        };
        let n = needle.to_lowercase();
        let mut from = 0;
        while let Some(at) = h[from..].find(&n) {
            let (start, end) = (from + at, from + at + n.len());
            if let (Some(s), Some(e)) = (in_hay(start), in_hay(end)) {
                out.push(s..e);
                if out.len() >= MAX_MATCHES {
                    break;
                }
                from = end;
            } else {
                // It starts or ends inside a character's lower case (the `i` of `İ`): no match
                // in `hay`. Look on from the next character.
                from = start + h[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    out
}

/// What a click on the bar hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindHit {
    Field,
    Previous,
    Next,
    Close,
}

pub struct FindBar {
    pub field: TextField,
    pub matches: Vec<Range<usize>>,
    /// The match selected in the editor.
    pub current: Option<usize>,
    /// The editor's text version and the needle the matches were found for.
    found_for: Option<(u64, String)>,
    rect: Rect,
    field_rect: Rect,
    buttons: [Rect; 3],
}

impl Default for FindBar {
    fn default() -> Self {
        FindBar::new()
    }
}

impl FindBar {
    pub fn new() -> FindBar {
        let mut field = TextField::single_line();
        field.set_placeholder("Find");
        FindBar {
            field,
            matches: Vec::new(),
            current: None,
            found_for: None,
            rect: Rect::default(),
            field_rect: Rect::default(),
            buttons: [Rect::default(); 3],
        }
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Finds the matches again if the text or the needle changed since. Whether they changed.
    pub fn refresh(&mut self, text: &str, version: u64) -> bool {
        let needle = self.field.text();
        if self.found_for.as_ref().is_some_and(|(v, n)| *v == version && *n == needle) {
            return false;
        }
        self.matches = find_all(text, &needle);
        self.found_for = Some((version, needle));
        self.current = None;
        true
    }

    /// The first match at or after byte `from` (wrapping round), made current.
    pub fn go_from(&mut self, from: usize) -> Option<Range<usize>> {
        if self.matches.is_empty() {
            self.current = None;
            return None;
        }
        let i = self.matches.iter().position(|m| m.start >= from).unwrap_or(0);
        self.current = Some(i);
        Some(self.matches[i].clone())
    }

    /// The next (or with `back` the previous) match, wrapping round.
    pub fn step(&mut self, back: bool) -> Option<Range<usize>> {
        let n = self.matches.len();
        if n == 0 {
            return None;
        }
        let i = match (self.current, back) {
            (None, _) => 0,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        self.current = Some(i);
        Some(self.matches[i].clone())
    }

    /// "3 of 12", "No matches", or nothing while the field is empty.
    pub fn count_text(&self) -> String {
        if self.field.is_empty() {
            return String::new();
        }
        let n = self.matches.len();
        let total = if n >= MAX_MATCHES { format!("{}+", crate::fmt::thousands(n as u64)) } else { crate::fmt::thousands(n as u64) };
        match (n, self.current) {
            (0, _) => "No matches".to_string(),
            (_, Some(i)) => format!("{} of {total}", i + 1),
            (_, None) => format!("{total} found"),
        }
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<FindHit> {
        if !self.rect.contains(x, y) {
            return None;
        }
        let [prev, next, close] = self.buttons;
        Some(if prev.contains(x, y) {
            FindHit::Previous
        } else if next.contains(x, y) {
            FindHit::Next
        } else if close.contains(x, y) {
            FindHit::Close
        } else {
            FindHit::Field
        })
    }

    pub fn field_rect(&self) -> Rect {
        self.field_rect
    }

    /// Draws the bar over the top right of `editor`.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, editor: Rect) {
        let t = ui.theme;
        let lh = ui.line_h(Face::Sans);
        let h = lh + ui.px(BAR_PAD);
        let w = ui.px(WIDTH).min(editor.w - ui.px(EDGE_ROOM)).max(ui.px(MIN_WIDTH));
        let r = Rect::new(editor.right() - w - ui.px(RIGHT), editor.y + ui.px(TOP), w, h);
        self.rect = r;
        let was = c.narrow_clip(editor);
        // A popup with a menu's corners, its border in the quieter line, its inside's corners a
        // logical pixel less round.
        shadow(c, ui, r, MENU_RADIUS * ui.scale);
        c.round_rect(r, MENU_RADIUS * ui.scale, t.line);
        c.round_rect(r.inset(1, 1), (MENU_RADIUS - 1.0) * ui.scale, t.raised);
        let pad = ui.px(TEXT_INSET);
        // The buttons are a line of text square.
        let b = lh;
        let close = Rect::new(r.right() - pad - b, r.y + (h - b) / 2, b, b);
        let next = Rect::new(close.x - ui.px(CLOSE_GAP) - b, close.y, b, b);
        let prev = Rect::new(next.x - ui.px(STEP_GAP) - b, close.y, b, b);
        self.buttons = [prev, next, close];
        let enabled = if self.matches.is_empty() { t.fg_faint } else { t.fg_muted };
        // The chevrons are near half a button across, at any font.
        let step = b as f32 * 0.45 / ui.scale;
        icons::draw_sized(c, ui, Icon::Chevron(Dir::Up), prev, step, enabled);
        icons::draw_sized(c, ui, Icon::Chevron(Dir::Down), next, step, enabled);
        icons::draw(c, ui, Icon::Close, close, t.fg_muted);
        let count = self.count_text();
        let cw = ui.text.measure(&count, Face::Sans).ceil() as i32;
        let count_x = prev.x - ui.px(COUNT_GAP) - cw;
        let color = if self.matches.is_empty() { t.error } else { t.fg_muted };
        ui.text.draw(c, (count_x, ui.text_y(r, Face::Sans)), &count, Face::Sans, color, cw + 1);
        let fx = r.x + pad;
        let field =
            Rect::new(fx, r.y + ui.px(BAR_FIELD_INSET), (count_x - ui.px(COUNT_GAP) - fx).max(ui.px(BAR_FIELD_MIN_WIDTH)), h - ui.px(2.0 * BAR_FIELD_INSET));
        self.field_rect = field;
        c.round_rect(field, ROW_RADIUS * ui.scale, t.field);
        self.field.draw(c, ui, field.inset(ui.px(FIELD_INSET_X), 0));
        c.set_clip(was);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ignoring_case() {
        let text = "SELECT id FROM orders;\nselect Name from Orders o";
        let m = find_all(text, "orders");
        assert_eq!(m, [15..21, 40..46]);
        assert_eq!(find_all(text, "SELECT").len(), 2);
        assert!(find_all(text, "").is_empty());
        assert_eq!(find_all("Straße STRASSE", "straße"), vec![0..7]);
        assert_eq!(find_all("Ärger und ärger", "ärger"), [0..6, 11..17]);
        assert_eq!(find_all("aaaa", "aa"), [0..2, 2..4], "matches do not overlap");
        // Characters whose lower case is longer (İ) or shorter (the Kelvin sign) than they are:
        // the matches are where the text has them, also when the lengths even out overall.
        let kelvin = "İİİİé\u{212A}\u{212A}";
        assert_eq!(find_all(kelvin, "é"), vec![8..10]);
        assert_eq!(find_all(kelvin, "É"), vec![8..10]);
        assert_eq!(find_all(kelvin, "\u{212A}"), [10..13, 13..16]);
        assert_eq!(find_all("İȺ\u{212A}", "ⱥ"), vec![2..4]);
        assert_eq!(find_all("xİy", "i\u{307}y"), vec![1..4], "a match may start at the character's lower case");
        assert!(find_all("xİy", "\u{307}y").is_empty(), "but not inside it");
        assert_eq!(find_all("İé İé", "İé"), [0..4, 5..9]);

        let mut f = FindBar::new();
        f.field.set_text("orders");
        assert!(f.refresh(text, 1));
        assert!(!f.refresh(text, 1), "nothing changed");
        assert_eq!(f.go_from(20), Some(40..46));
        assert_eq!(f.count_text(), "2 of 2");
        assert_eq!(f.step(false), Some(15..21), "wraps round");
        assert_eq!(f.step(true), Some(40..46));
        f.field.set_text("nothing");
        f.refresh(text, 1);
        assert_eq!(f.count_text(), "No matches");
    }
}
