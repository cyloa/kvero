//! What the widgets paint alike: the floating panel, dots,
//! keycaps and the keys of a footer, chips, and text with marked characters. The widgets name
//! these through `widgets` ([`super`]); a button and the controls' box are in
//! [`buttons`](super::buttons), the marks (×, +, checks, chevrons) are [`icons`](crate::icons).

use super::Ui;
use crate::canvas::{Canvas, Rect};
use crate::metrics::{CHIP_PAD_X, CHIP_PAD_Y, CHIP_RADIUS, MARK_GAP, PANE_PAD};
use crate::text::{Face, Span, Text};
use crate::theme::Swatch;

/// The drop shadow under a floating panel (`r`, corners of `radius`): the theme's layers.
pub fn shadow(c: &mut Canvas, ui: &Ui, r: Rect, radius: f32) {
    for l in &ui.theme.shadow {
        let (g, d) = (ui.px(l.grow as f32), ui.px(l.down as f32));
        let s = Rect::new(r.x - g, r.y - g + d, r.w + 2 * g, r.h + 2 * g);
        c.round_rect_a(s, radius + g as f32, 0x000000, l.alpha);
    }
}

/// A floating panel: the one recipe of the switcher, menus, completion and dialogs. The
/// shadow, a one-pixel border in `line_strong`, the raised surface inside; corners of
/// `radius` (`PANEL_RADIUS` for the palette and dialogs, `MENU_RADIUS` for menus and
/// completion).
pub fn panel(c: &mut Canvas, ui: &Ui, r: Rect, radius: f32) {
    shadow(c, ui, r, radius);
    c.round_rect(r, radius, ui.theme.line_strong);
    c.round_rect(r.inset(1, 1), radius - 1.0, ui.theme.raised);
}

/// A dot of `side` logical pixels centred vertically in `r` at `x`: filled, or a ring of 1.5
/// pixels when `filled` is false (a connection without a session). Returns the x past it.
pub fn dot(c: &mut Canvas, ui: &Ui, r: Rect, x: i32, side: f32, color: u32, filled: bool) -> i32 {
    let d = ui.px(side);
    let box_ = Rect::new(x, r.y + (r.h - d) / 2, d, d);
    if filled {
        c.round_rect(box_, d as f32 / 2.0, color);
    } else {
        // A ring 1.5 pixels wide: coverage from the distance to the centre, nothing drawn
        // inside, so it shows on whatever the row is lit with.
        let w = 1.5 * ui.scale;
        let (cx, cy) = (box_.x as f32 + d as f32 / 2.0, box_.y as f32 + d as f32 / 2.0);
        let (outer, inner) = (d as f32 / 2.0, d as f32 / 2.0 - w);
        let cov: Vec<u8> = (0..d * d)
            .map(|i| {
                let (px, py) = ((box_.x + i % d) as f32 + 0.5, (box_.y + i / d) as f32 + 0.5);
                let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                let a = (outer + 0.5 - dist).clamp(0.0, 1.0) - (inner + 0.5 - dist).clamp(0.0, 1.0);
                (a.max(0.0) * 255.0) as u8
            })
            .collect();
        c.mask(box_.x, box_.y, d, d, &cov, color);
    }
    x + d
}

/// How a button looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonKind {
    /// A secondary button: the field colour with a `line_strong` border.
    #[default]
    Normal,
    /// The default answer: filled with the accent, its text in `on_accent`.
    Primary,
    /// One that destroys something: filled with the error colour.
    Destructive,
}

/// A keycap: a key's name in small monospace on the field colour, with a `line_strong` border
/// and a chip's corners and room. Drawn with its left at `x`, centred in `r`; returns the x
/// past it.
pub fn keycap(c: &mut Canvas, ui: &mut Ui, r: Rect, x: i32, key: &str) -> i32 {
    let t = ui.theme;
    let face = Face::MonoTiny;
    let w = keycap_width(ui, key);
    let h = ui.line_h(face) + ui.px(2.0 * CHIP_PAD_Y);
    let k = Rect::new(x, r.y + (r.h - h) / 2, w, h);
    c.round_rect(k, CHIP_RADIUS * ui.scale, t.line_strong);
    c.round_rect(k.inset(1, 1), CHIP_RADIUS * ui.scale - 1.0, t.field);
    ui.text.draw(c, (x + ui.px(CHIP_PAD_X), ui.text_y(k, face)), key, face, t.fg_muted, w);
    x + w
}

/// The width of [`keycap`] for `key`.
pub fn keycap_width(ui: &mut Ui, key: &str) -> i32 {
    ui.text.measure(key, Face::MonoTiny).ceil() as i32 + ui.px(2.0 * CHIP_PAD_X)
}

/// The room between the keycaps of one chord ("Ctrl Enter"), and after a hint, before the
/// next key.
const CHORD_GAP: f32 = 3.0;
const HINT_GAP: f32 = 14.0;

/// The footer every keyboard overlay ends in: keycaps with what they do in `fg_faint`, from
/// the left, with a rule over it. `r` is the footer's rect (`FOOTER_HEIGHT` high).
pub fn key_footer(c: &mut Canvas, ui: &mut Ui, r: Rect, keys: &[(&str, &str)]) {
    c.fill(Rect::new(r.x, r.y, r.w, 1), ui.theme.line);
    key_hints(c, ui, r, r.x + ui.px(PANE_PAD), keys);
}

/// The keys of a footer without its rule, from `x` on and centred in `r`'s height; what does
/// not fit before `r`'s right end is left off. A modal panel's footer has a rule of its own.
pub fn key_hints(c: &mut Canvas, ui: &mut Ui, r: Rect, x: i32, keys: &[(&str, &str)]) {
    let t = ui.theme;
    let mut x = x;
    let face = Face::Small;
    let ty = ui.text_y(r, face);
    for (key, what) in keys {
        let caps: i32 = key.split(' ').map(|k| keycap_width(ui, k)).sum::<i32>() + ui.px(CHORD_GAP) * key.matches(' ').count() as i32;
        if x + caps > r.right() {
            break;
        }
        for (i, k) in key.split(' ').enumerate() {
            if i > 0 {
                x += ui.px(CHORD_GAP);
            }
            x = keycap(c, ui, r, x, k);
        }
        x += ui.px(MARK_GAP);
        x += ui.text.draw(c, (x, ty), what, face, t.fg_faint, (r.right() - x).max(0));
        x += ui.px(HINT_GAP);
    }
}

/// A chip: `label` in `face` on a rounded fill, in the colours of `swatch` (an environment's
/// word, an error count). Drawn with its left at `x`, centred in `r`; returns the x past it.
pub fn chip(c: &mut Canvas, ui: &mut Ui, r: Rect, x: i32, label: &str, face: Face, swatch: Swatch) -> i32 {
    let w = chip_width(ui, label, face);
    let h = (ui.line_h(face) + ui.px(2.0 * CHIP_PAD_Y)).min(r.h);
    let k = Rect::new(x, r.y + (r.h - h) / 2, w, h);
    c.round_rect(k, CHIP_RADIUS * ui.scale, swatch.fill);
    ui.text.draw(c, (x + ui.px(CHIP_PAD_X), ui.text_y(k, face)), label, face, swatch.fg, w);
    x + w
}

/// The width of [`chip`] for `label`.
pub fn chip_width(ui: &mut Ui, label: &str, face: Face) -> i32 {
    ui.text.measure(label, face).ceil() as i32 + 2 * ui.px(CHIP_PAD_X)
}

/// Text with some characters marked (a fuzzy match), for [`draw_marked`].
#[derive(Clone, Copy, Debug)]
pub struct Marked<'a> {
    pub text: &'a str,
    pub face: Face,
    /// Char indices, as `fuzzy` gives them.
    pub marks: &'a [usize],
    pub color: u32,
    /// The marked characters' colour.
    pub mark: u32,
}

/// The marked characters of `m` as spans of its text: each stretch of them in the bold of its
/// face, in the second ink (the mark's colour).
fn marked_spans(m: &Marked) -> Vec<Span> {
    let bold = m.face.bold();
    let mut spans: Vec<Span> = Vec::new();
    for (k, (i, ch)) in m.text.char_indices().enumerate() {
        if !m.marks.contains(&k) {
            continue;
        }
        let end = i + ch.len_utf8();
        match spans.last_mut() {
            Some(last) if last.range.end == i => last.range.end = end,
            _ => spans.push(Span::new(i..end, bold, 1)),
        }
    }
    spans
}

/// The width [`draw_marked`] draws `m` in when it has the room: the marks are bold.
pub fn marked_width(ui: &mut Ui, m: &Marked) -> f32 {
    ui.text.measure_spans(m.text, m.face, &marked_spans(m))
}

/// Draws `m` at `at` (line box top-left), cut with an ellipsis to fit `max_w`: the marked
/// characters (a fuzzy match) in bold and in the mark's colour, shaped with the rest as one
/// line. Returns the drawn width.
pub fn draw_marked(c: &mut Canvas, ui: &mut Ui, at: (i32, i32), m: Marked, max_w: i32) -> i32 {
    // No room at all: nothing, rather than cutting ever shorter for an ellipsis that never fits.
    if max_w <= 0 {
        return 0;
    }
    ui.text.draw_spans(c, at, m.text, m.face, &marked_spans(&m), &[m.color, m.mark], max_w)
}

/// The longest start of `text` (at a char boundary) that fits `max_w`.
pub(crate) fn cut_to(text: &mut Text, s: &str, face: Face, max_w: i32) -> String {
    let bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
    let k = bounds.partition_point(|&i| text.measure_part(&s[..i], face) <= max_w as f32 + 0.01);
    s[..bounds[k.saturating_sub(1)]].to_string()
}

/// The pixel rows `first..last` of `count` fixed-height rows that a view of `h` pixels scrolled
/// to `offset` shows.
pub fn visible_rows(count: usize, row_h: i32, offset: i64, h: i32) -> std::ops::Range<usize> {
    let rh = row_h.max(1) as i64;
    let first = (offset.max(0) / rh) as usize;
    let last = (((offset.max(0) + h.max(0) as i64 + rh - 1) / rh) as usize).min(count);
    first.min(last)..last
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use std::time::Instant;

    /// Marked text with less room than the ellipsis draws nothing and returns, rather than
    /// cutting itself shorter for ever; with some room it fits.
    #[test]
    fn marked_text_in_no_room() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut buf = vec![0u32; 300 * 30];
        let mut c = Canvas::new(&mut buf, 300, 30);
        let m = Marked { text: "customer_orders", face: Face::Sans, marks: &[0, 1, 2], color: 0xffffff, mark: 0xff0000 };
        let ell = ui.text.ellipsis_width(Face::Sans).ceil() as i32;
        for max_w in [-5, 0, 1, ell - 1, ell, ell + 1, 40] {
            let w = draw_marked(&mut c, &mut ui, (0, 0), m, max_w);
            assert!(w <= max_w.max(0), "{max_w}: {w}");
        }
        let full = draw_marked(&mut c, &mut ui, (0, 0), m, 1000);
        assert_eq!(full, marked_width(&mut ui, &m).ceil() as i32);
    }

    /// A key that does not fit whole before the right end is left off, with all after it: a
    /// panel's buttons start there.
    #[test]
    fn keys_end_before_the_right() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        for w in 0..260 {
            let mut buf = vec![0u32; 300 * 30];
            let mut c = Canvas::new(&mut buf, 300, 30);
            key_hints(&mut c, &mut ui, Rect::new(0, 0, w, 30), 0, &[("Tab", "completes"), ("Ctrl O", "browses"), ("Enter", "opens")]);
            let past = buf.chunks(300).any(|row| row[w as usize..].iter().any(|&p| p != 0));
            assert!(!past, "{w} pixels wide");
        }
    }

    /// The marked characters are spans in the face's bold and the mark's ink, each stretch of
    /// them one span, by bytes however wide the characters are.
    #[test]
    fn marks_are_bold_spans() {
        let m = Marked { text: "Zürich_zone", face: Face::Sans, marks: &[0, 1, 2, 7, 8], color: 0xffffff, mark: 0xff0000 };
        assert_eq!(marked_spans(&m), [Span::new(0..4, Face::Bold, 1), Span::new(8..10, Face::Bold, 1)]);
        let small = Marked { face: Face::Small, marks: &[10], ..m };
        assert_eq!(marked_spans(&small), [Span::new(11..12, Face::SmallBold, 1)]);
        assert!(marked_spans(&Marked { marks: &[], ..m }).is_empty());
    }
}
