//! What the containers (the form, the form dialog and the request card) are built from besides
//! their fields: a button and the row of them in a footer, which also decides the default one;
//! the order Tab goes round in; the run key; a checkbox; the close button of a header; and the
//! box and focus ring every control is drawn with. Each container used to draw and walk these
//! itself, and they had begun to differ.

use super::{ButtonKind, KeyInput, Ui};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Icon};
use crate::metrics::{ACCENT_LINE, BUTTON_PAD_X, CHIP_RADIUS, CONTROL, CONTROL_RADIUS, GAP, TEXT_INSET};
use crate::text::Face;
use crate::window::{Key, NamedKey};

/// The least width of a button, logical pixels; its height is a [`CONTROL`]'s, and the
/// buttons of a row are [`GAP`] apart.
const MIN_WIDTH: f32 = 72.0;

/// Whether `k` is the run key, Ctrl+Enter, pressed (not repeating as it is held) and without
/// Shift or Alt: what presses a container's default button from anywhere, as it runs in the
/// editor.
pub fn is_run_key(k: &KeyInput) -> bool {
    k.mods.control_key() && !k.mods.shift_key() && !k.mods.alt_key() && !k.repeat && k.key == Key::Named(NamedKey::Enter)
}

/// A button of a row: what it says, how it looks, what it stands for and where it sits.
#[derive(Clone, Debug)]
struct Button<B> {
    label: String,
    kind: ButtonKind,
    value: B,
    /// At the footer's left end, apart from the answers at its right (the connection form's
    /// Test, the host key's "Trust").
    left: bool,
    /// A fill and text colour of the caller's instead of the kind's: the button that runs on
    /// production is filled with the environment's colour.
    fill: Option<(u32, u32)>,
}

/// Buttons in a row: most at the right end, a few set apart at the left, in the order they were
/// added (the left ones first). Each stands for a value of `B`, which the container hands back
/// when it is pressed, so a caller never reads a button by its position. The row remembers
/// where each button was drawn and which one the pointer is over.
#[derive(Clone, Debug)]
pub struct ButtonRow<B> {
    buttons: Vec<Button<B>>,
    /// The button the caller named the default one.
    default: Option<usize>,
    /// Each button as of the last draw.
    rects: Vec<Rect>,
    hover: Option<usize>,
}

impl<B> Default for ButtonRow<B> {
    fn default() -> Self {
        ButtonRow { buttons: Vec::new(), default: None, rects: Vec::new(), hover: None }
    }
}

impl<B: Copy> ButtonRow<B> {
    pub fn new() -> ButtonRow<B> {
        ButtonRow::default()
    }

    /// Adds a button at the right end; its position.
    pub fn push(&mut self, label: &str, kind: ButtonKind, value: B) -> usize {
        self.buttons.push(Button { label: label.to_string(), kind, value, left: false, fill: None });
        self.buttons.len() - 1
    }

    /// Adds a button at the left end of the footer, after the left ones added before; its
    /// position. Tab reaches the buttons in the order they were added, so the left ones are
    /// added first.
    pub fn push_left(&mut self, label: &str, kind: ButtonKind, value: B) -> usize {
        self.buttons.push(Button { label: label.to_string(), kind, value, left: true, fill: None });
        self.buttons.len() - 1
    }

    /// Fills button `i` with `fill` and writes its label in `text`, whatever its kind.
    pub fn set_fill(&mut self, i: usize, fill: u32, text: u32) {
        if let Some(b) = self.buttons.get_mut(i) {
            b.fill = Some((fill, text));
        }
    }

    pub fn len(&self) -> usize {
        self.buttons.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buttons.is_empty()
    }

    /// What button `i` stands for.
    pub fn value(&self, i: usize) -> Option<B> {
        self.buttons.get(i).map(|b| b.value)
    }

    pub fn label(&self, i: usize) -> Option<&str> {
        self.buttons.get(i).map(|b| b.label.as_str())
    }

    pub fn kind(&self, i: usize) -> Option<ButtonKind> {
        self.buttons.get(i).map(|b| b.kind)
    }

    /// The first button drawn as the default answer, if one is.
    pub fn primary(&self) -> Option<usize> {
        self.buttons.iter().position(|b| b.kind == ButtonKind::Primary)
    }

    /// Button `i` is the default one, whatever its kind.
    pub fn set_default(&mut self, i: usize) {
        self.default = Some(i);
    }

    /// The default button, the one rule of every container: the button named the default,
    /// else the first primary one, else the first. It is what Enter in a field and the run key
    /// press, and where a form of buttons only starts. A destructive button is the default only
    /// where it is named: a row of Cancel and Delete falls back to Cancel.
    pub fn default_button(&self) -> Option<usize> {
        self.default.filter(|&d| d < self.len()).or(self.primary()).or((!self.is_empty()).then_some(0))
    }

    /// The button Left (or Right, `right`) moves the focus to from button `i`: the next one
    /// that way, staying at the ends.
    pub fn step(&self, i: usize, right: bool) -> usize {
        if right { (i + 1).min(self.len().saturating_sub(1)) } else { i.saturating_sub(1) }
    }

    /// The button at (x, y) as of the last draw.
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        self.rects.iter().position(|r| r.contains(x, y))
    }

    /// Button `i`'s place as of the last draw.
    pub fn rect(&self, i: usize) -> Option<Rect> {
        self.rects.get(i).copied()
    }

    /// The button the pointer is over.
    pub fn hovered(&self) -> Option<usize> {
        self.hover
    }

    /// The pointer is over button `h` (or none); whether that changed.
    pub fn set_hover(&mut self, h: Option<usize>) -> bool {
        std::mem::replace(&mut self.hover, h) != h
    }

    /// The pointer moved to (x, y); whether the button it is over changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        self.set_hover(h)
    }

    /// The height a row takes at `ui`'s size.
    pub fn height(ui: &Ui) -> i32 {
        ui.px(CONTROL.least)
    }

    fn widths(&self, ui: &mut Ui) -> Vec<i32> {
        self.buttons.iter().map(|b| button_width(ui, &b.label, b.kind, b.fill, MIN_WIDTH)).collect()
    }

    /// The width the left buttons take, with the gap after them: where a footer's key hints
    /// may start.
    pub fn left_width(&self, ui: &mut Ui) -> i32 {
        let gap = ui.px(GAP);
        self.widths(ui).iter().zip(&self.buttons).filter(|(_, b)| b.left).map(|(w, _)| w + gap).sum()
    }

    /// The width the right buttons take.
    pub fn right_width(&self, ui: &mut Ui) -> i32 {
        let gap = ui.px(GAP);
        let ws: Vec<i32> = self.widths(ui).into_iter().zip(&self.buttons).filter(|(_, b)| !b.left).map(|(w, _)| w).collect();
        ws.iter().sum::<i32>() + gap * (ws.len() as i32 - 1).max(0)
    }

    /// Draws the row in a footer from `left` to `right` with its top at `y`: the left buttons
    /// from `left`, the others ending at `right`, in the order they were added. `focus` has the
    /// ring. A button that `live` says no to, by its position and value, is drawn inactive:
    /// plain, dimmed, and not lit under the pointer.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, (left, right, y): (i32, i32, i32), focus: Option<usize>, live: impl Fn(usize, &B) -> bool) {
        let t = ui.theme;
        let h = Self::height(ui);
        let gap = ui.px(GAP);
        let widths = self.widths(ui);
        let start = right - self.right_width(ui);
        self.rects.clear();
        let mut x = left;
        let mut right_started = false;
        for (k, b) in self.buttons.iter().enumerate() {
            if !b.left && !right_started {
                right_started = true;
                x = start;
            }
            let r = Rect::new(x, y, widths[k], h);
            let focused = focus == Some(k);
            if live(k, &b.value) {
                draw_button(c, ui, r, &b.label, ButtonLook { kind: b.kind, fill: b.fill, hovered: self.hover == Some(k), focused, surface: t.raised });
            } else {
                draw_button(c, ui, r, &b.label, ButtonLook { focused, ..ButtonLook::plain(t.raised) });
                c.fill_a(r, t.raised, 110);
            }
            self.rects.push(r);
            x += widths[k] + gap;
        }
    }
}

/// How a button is drawn besides its label: its kind, or a fill and text colour of the
/// caller's (the run on production, in the environment's colour); lit under the pointer; with
/// the focus ring; on `surface`, what it sits on, which the ring's gap shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonLook {
    pub kind: ButtonKind,
    pub fill: Option<(u32, u32)>,
    pub hovered: bool,
    pub focused: bool,
    pub surface: u32,
}

impl ButtonLook {
    /// A secondary button on `surface`, neither lit nor focused.
    pub fn plain(surface: u32) -> ButtonLook {
        ButtonLook { kind: ButtonKind::Normal, fill: None, hovered: false, focused: false, surface }
    }
}

/// The face a button's label is in: bold on a filled button (`Primary`, `Destructive`, or one
/// with a `fill` of the caller's), as the design sets the answer a dialog leads to, and the body
/// face on a secondary one. Measuring a button ([`button_width`]) and drawing it
/// ([`draw_button`]) both ask this, so a button is given the width of its label in the face it
/// is drawn in.
pub fn label_face(kind: ButtonKind, fill: Option<(u32, u32)>) -> Face {
    if fill.is_some() || kind != ButtonKind::Normal { Face::Bold } else { Face::Sans }
}

/// The width of `label` on a button of `kind` (with a `fill` of the caller's or none), in the
/// face it is drawn in. [`draw_button`] leaves it [`TEXT_INSET`] at each end, so a button at
/// least this much wider holds its whole label.
pub fn label_width(ui: &mut Ui, label: &str, kind: ButtonKind, fill: Option<(u32, u32)>) -> i32 {
    ui.text.measure(label, label_face(kind, fill)).ceil() as i32
}

/// The width a button of `kind` (with a `fill` of the caller's or none) needs for `label`: the
/// label in its face with a button's padding at each end, and at least `min` logical pixels.
pub fn button_width(ui: &mut Ui, label: &str, kind: ButtonKind, fill: Option<(u32, u32)>, min: f32) -> i32 {
    (label_width(ui, label, kind, fill) + ui.px(2.0 * BUTTON_PAD_X)).max(ui.px(min))
}

/// A push button with a centred label, as every button is drawn: a secondary one (`Normal`) in
/// a control box, a filled one (`Primary`, `Destructive`, or a fill of the caller's) in its
/// colour, each with its label in [`label_face`]. Under the pointer the box takes the hover
/// colour, and a fill is lifted towards the text.
pub fn draw_button(c: &mut Canvas, ui: &mut Ui, r: Rect, label: &str, look: ButtonLook) {
    let t = ui.theme;
    if look.focused {
        focus_ring(c, ui, r, CONTROL_RADIUS * ui.scale, look.surface);
    }
    let filled = look.fill.or(match look.kind {
        ButtonKind::Primary => Some((t.accent, t.on_accent)),
        ButtonKind::Destructive => Some((t.error, t.on_error)),
        ButtonKind::Normal => None,
    });
    let fg = match filled {
        Some((fill, fg)) => {
            let fill = if look.hovered { t.hover_of(fill) } else { fill };
            c.round_rect(r, CONTROL_RADIUS * ui.scale, fill);
            fg
        }
        None => {
            control_box(c, ui, r, t.line_strong, if look.hovered { t.hover } else { t.field });
            t.fg
        }
    };
    let face = label_face(look.kind, look.fill);
    let room = r.w - ui.px(2.0 * TEXT_INSET);
    let lw = label_width(ui, label, look.kind, look.fill).min(room);
    ui.text.draw(c, (r.x + (r.w - lw) / 2, ui.text_y(r, face)), label, face, fg, room);
}

/// The box of a control (a button, a text field, a choice): `fill` inside a one-pixel `edge`,
/// with the controls' corners.
pub fn control_box(c: &mut Canvas, ui: &Ui, r: Rect, edge: u32, fill: u32) {
    let rad = CONTROL_RADIUS * ui.scale;
    c.round_rect(r, rad, edge);
    c.round_rect(r.inset(1, 1), rad - 1.0, fill);
}

/// The parts of a container that Tab goes round, in order: Shift+Tab goes the other way, and
/// past the last part Tab comes back to the first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusRing<F>(pub Vec<F>);

impl<F: Copy + PartialEq> FocusRing<F> {
    /// The part Tab (Shift+Tab when `back`) moves the focus to from `at`. From a part that is
    /// not in the ring it counts from the first. `None` for a ring of no parts.
    pub fn next(&self, at: F, back: bool) -> Option<F> {
        let n = self.0.len() as isize;
        if n == 0 {
            return None;
        }
        let at = self.0.iter().position(|f| *f == at).unwrap_or(0) as isize;
        Some(self.0[(at + if back { -1 } else { 1 }).rem_euclid(n) as usize])
    }
}

/// A ring outside `r` (corners of `radius`) that says a control has the keyboard focus: a
/// one-pixel gap in `surface` (what the control sits on), then two pixels of the accent, as
/// rects at 1 and 3 pixels around the control.
pub fn focus_ring(c: &mut Canvas, ui: &Ui, r: Rect, radius: f32, surface: u32) {
    let (gap, ring) = (ui.px(1.0).max(1), ui.px(1.0).max(1) + ui.px(ACCENT_LINE).max(1));
    c.round_rect(r.inset(-ring, -ring), radius + ring as f32, ui.theme.accent);
    c.round_rect(r.inset(-gap, -gap), radius + gap as f32, surface);
}

/// A checkbox filling `r`: in the accent colour with a check mark when `on`, else an empty
/// box with an edge of `edge`.
pub fn checkbox(c: &mut Canvas, ui: &Ui, r: Rect, on: bool, edge: u32) {
    let t = ui.theme;
    let rad = checkbox_radius(ui);
    if on {
        c.round_rect(r, rad, t.accent);
        icons::draw(c, ui, Icon::Check, r, t.on_accent);
    } else {
        c.round_rect(r, rad, edge);
        c.round_rect(r.inset(1, 1), rad - 1.0, t.field);
    }
}

/// The corner radius of a checkbox, for a focus ring around it.
pub fn checkbox_radius(ui: &Ui) -> f32 {
    CHIP_RADIUS * ui.scale
}

/// The close button at the right end of a dialog's header: an × in `fg_muted`, on the hover
/// colour under the pointer. It does what Esc does.
pub fn close_button(c: &mut Canvas, ui: &Ui, r: Rect, hovered: bool) {
    let t = ui.theme;
    if hovered {
        c.round_rect(r, CONTROL_RADIUS * ui.scale, t.hover);
    }
    icons::draw(c, ui, Icon::Close, r, t.fg_muted);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::window::ModifiersState;
    use std::time::Instant;

    /// Tab goes round the ring both ways and from a part that is gone starts over; Left and
    /// Right stop at the ends of the row.
    #[test]
    fn ring_and_row() {
        let ring = FocusRing(vec![1, 2, 3]);
        assert_eq!([ring.next(1, false), ring.next(3, false), ring.next(1, true), ring.next(9, false)], [Some(2), Some(1), Some(3), Some(2)]);
        assert_eq!(FocusRing::<u8>(vec![]).next(0, false), None);
        let mut row = ButtonRow::new();
        row.push("Cancel", ButtonKind::Normal, 'c');
        row.push("Save", ButtonKind::Primary, 's');
        assert_eq!((row.step(0, false), row.step(0, true), row.step(1, true)), (0, 1, 1));
        assert_eq!((row.primary(), row.value(1), row.label(0)), (Some(1), Some('s'), Some("Cancel")));
    }

    /// The one default-button rule: the button named, else the first primary one, else the
    /// first. A destructive answer is the default only where it is named.
    #[test]
    fn the_default_button() {
        let mut row = ButtonRow::new();
        assert_eq!(row.default_button(), None);
        row.push("Cancel", ButtonKind::Normal, 'c');
        row.push("Delete", ButtonKind::Destructive, 'd');
        assert_eq!(row.default_button(), Some(0), "not the destructive one");
        row.push("Save", ButtonKind::Primary, 's');
        assert_eq!(row.default_button(), Some(2));
        row.set_default(1);
        assert_eq!(row.default_button(), Some(1));
        row.set_default(7);
        assert_eq!(row.default_button(), Some(2), "a button that is not there falls back");
    }

    /// The run key is Ctrl+Enter alone, pressed and not repeating.
    #[test]
    fn the_run_key() {
        let key = |mods, repeat| KeyInput { key: Key::Named(NamedKey::Enter), text: None, mods, repeat };
        assert!(is_run_key(&key(ModifiersState::CONTROL, false)));
        assert!(!is_run_key(&key(ModifiersState::CONTROL, true)), "held");
        assert!(!is_run_key(&key(ModifiersState::CONTROL | ModifiersState::SHIFT, false)));
        assert!(!is_run_key(&key(ModifiersState::CONTROL | ModifiersState::ALT, false)));
        assert!(!is_run_key(&key(ModifiersState::empty(), false)));
    }

    /// Spread over a footer, the left buttons start at its left end and the others end at its
    /// right end, in the order they were added.
    #[test]
    fn spread_over_a_footer() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut row = ButtonRow::new();
        row.push_left("Test", ButtonKind::Normal, 't');
        row.push("Cancel", ButtonKind::Normal, 'c');
        row.push("Save", ButtonKind::Primary, 's');
        let mut buf = vec![0u32; 600 * 60];
        let mut c = Canvas::new(&mut buf, 600, 60);
        row.draw(&mut c, &mut ui, (20, 580, 12), Some(0), |_, _| true);
        let (test, cancel, save) = (row.rect(0).unwrap(), row.rect(1).unwrap(), row.rect(2).unwrap());
        assert_eq!((test.x, save.right()), (20, 580));
        assert!(cancel.right() < save.x && test.right() < cancel.x);
        assert_eq!(row.left_width(&mut ui), test.w + 8);
    }

    /// Every button of a row is wide enough for its whole label in the face it is drawn in: a
    /// filled one (primary, destructive, or with a fill of the caller's) in bold, a secondary
    /// one in the body face. "Close without saving" was measured in the body face and drawn in
    /// bold, and showed as "Close without savi…".
    #[test]
    fn buttons_hold_their_labels_in_the_face_they_are_drawn_in() {
        let theme = Theme::default();
        for scale in [1.0, 2.0] {
            let Some(mut text) = Text::for_test(14.0 * scale) else { return };
            let mut ui = Ui { text: &mut text, theme: &theme, scale, now: Instant::now(), glide: false };
            let mut row = ButtonRow::new();
            row.push_left("Trust and save", ButtonKind::Normal, 0);
            row.push("Cancel", ButtonKind::Normal, 1);
            row.push("Close without saving", ButtonKind::Destructive, 2);
            row.push("Commit and close", ButtonKind::Primary, 3);
            let filled = row.push("Run it again on production", ButtonKind::Normal, 4);
            row.set_fill(filled, 0xd20f39, 0xffffff);
            let (w, h) = (1600 * scale as usize, 60 * scale as usize);
            let mut buf = vec![0u32; w * h];
            let mut c = Canvas::new(&mut buf, w as i32, h as i32);
            row.draw(&mut c, &mut ui, (10, w as i32 - 10, 10), None, |_, _| true);
            for i in 0..row.len() {
                let face = if i >= 2 { Face::Bold } else { Face::Sans };
                let label = row.label(i).unwrap();
                let need = ui.text.measure(label, face).ceil() as i32;
                let room = row.rect(i).unwrap().w - ui.px(2.0 * TEXT_INSET);
                assert!(need <= room, "{label:?} at {scale}x: {need} px in {room}");
            }
        }
    }
}
