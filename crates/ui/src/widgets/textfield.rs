//! The one text field every text input uses: connection form fields, the switcher, the grid
//! filter, dialogs, and (multi-line) the SQL editor, which adds its gutter, highlighting and
//! popups on top (see `editor`).
//!
//! It owns, once:
//!
//! - the caret and the selection, word motion (words are runs of letters, digits and `_`, or of
//!   other punctuation; whitespace between them is skipped), grapheme-wise motion and deleting,
//!   and the clipboard (through the [`Host`]);
//! - mouse selection: a click places the caret, a double click selects a word, a triple click a
//!   line, and dragging after any of them extends by that unit; Shift+click extends;
//! - undo and redo on cosmic-text's `start_change`/`finish_change`/`apply_change`: typing is
//!   gathered into word-sized steps (a new step starts with whatever follows whitespace, and with
//!   a word that follows punctuation, so typed "select a.id from" undoes as "from", "id ", "a.",
//!   "select ", in that order), runs of Backspace or of Delete into one step each, and
//!   everything else (paste, cut, an input method's commit, Enter) is a step of its own. Moving
//!   the caret ends a step;
//! - the input method: allowed only while the field has the focus; the preedit is drawn
//!   underlined at the caret and is never in the buffer or the undo history; a commit is
//!   inserted through the same path as typing, as one undo step; keys are not acted on while a
//!   preedit shows (they belong to the input method, and typing under a preedit would put text
//!   where it is about to land); and the caret's area goes to the window after every caret move;
//! - a single-line mode (Enter, Up, Down and Tab are left to the caller) and a multi-line mode
//!   with glide scrolling and a scrollbar;
//! - a placeholder shown while empty, and a password mode that shows `•` for every character,
//!   refuses to copy or cut, and tells the input method it holds a password.
//!
//! The caret does not blink: a window at rest draws nothing.
//!
//! The text lives in a cosmic-text `Buffer` behind an `Editor`, used for its line storage and
//! its change tracking only. Lines are shaped for drawing by [`Text::shape_line`] and kept by
//! their text, so a line that moves (an Enter above it) is not shaped again; only lines on
//! screen are ever shaped. A long line that is edited is shaped again from its run as it was,
//! only where it changed (see [`Text::reshape_line`]).
//!
//! The parts: `buffer` (the text and its edits), `undo`, `words`, `shown` (a line as it shows,
//! and the shaped lines kept) and `view` (layout, scrolling on a
//! [`ScrollView`](super::scroll::ScrollView), and drawing); input is here.
//!
//! [`Text::shape_line`]: crate::text::Text::shape_line
//! [`Text::reshape_line`]: crate::text::Text::reshape_line

mod buffer;
mod shown;
mod undo;
mod view;
mod words;

pub use shown::MASK;
pub use words::{word_at, word_left, word_right};

use super::scroll::ScrollView;
use super::{Host, Input, KeyInput, Reply, Ui};
use crate::canvas::Rect;
use crate::text::{Face, Text};
use crate::window::{Ime, ImePurpose, Key, MouseButton, NamedKey};
use buffer::buffer;
use cosmic_text::{Attrs, AttrsList, Buffer, BufferLine, Edit, Editor, LineEnding, Metrics, Shaping};
use shown::RunCache;
use undo::{Open, Step};

/// A place in the text: a line and a byte index into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub line: usize,
    pub index: usize,
}

impl Pos {
    pub const fn new(line: usize, index: usize) -> Pos {
        Pos { line, index }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    SingleLine,
    MultiLine,
}

/// What a text field tells its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldAction {
    /// The text changed (typing, deleting, pasting, undo, a commit from the input method).
    Changed,
}

/// Lines an edit replaced: `removed` lines from `start` became `inserted` lines. Kept for the
/// editor, which holds something per line (highlight spans) and shifts it along.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineEdit {
    pub start: usize,
    pub removed: usize,
    pub inserted: usize,
}

/// Text the input method is composing: shown at the caret, not part of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Preedit {
    text: String,
    /// The input method's caret (or selection) within it, in bytes.
    cursor: Option<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Char,
    Word,
    Line,
}

/// Selecting with the button held: by `unit` from the unit first pressed on, in the text as of
/// `version`: places in another text may lie past its lines' ends (keys typed with the button
/// held). A drag of the scrollbar's thumb is the scrolled view's.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Drag {
    unit: Unit,
    origin: (Pos, Pos),
    version: u64,
}

/// Extra drawing the editor asks for when it draws the lines.
pub(crate) struct Deco<'a> {
    /// The colour under the text (selection is mixed from it).
    pub bg: u32,
    /// A tint for the caret's line, while nothing is selected.
    pub current_line: Option<u32>,
    /// The colour of byte `index` of line `line`, if not the text colour.
    pub color: Option<&'a mut dyn FnMut(usize, usize) -> Option<u32>>,
    /// A wavy underline from one place to another, in a colour.
    pub underline: Option<(Pos, Pos, u32)>,
    /// A line on a background of its own (the line with an error), over the caret's tint.
    pub line_bg: Option<(usize, u32)>,
}

pub struct TextField {
    ed: Editor<'static>,
    mode: Mode,
    password: bool,
    placeholder: String,
    face: Face,
    cursor: Pos,
    anchor: Pos,
    /// The x a run of Up and Down keeps to.
    goal_x: Option<f32>,
    preedit: Option<Preedit>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    open: Option<Open>,
    focused: bool,
    /// Lines that edits replaced since the editor last took them.
    line_edits: Vec<LineEdit>,
    /// Bumped by every change of the text.
    version: u64,
    // Layout, as of the last draw.
    /// The field's whole box, and the clip text is drawn within; the text's area is the
    /// scrolled view's: line 0 starts at its top-left when nothing is scrolled.
    frame: Rect,
    clip: Rect,
    line_h: i32,
    scale: f32,
    scroll: ScrollView,
    /// The widest line drawn so far, for the sideways scroll limit.
    widest: f32,
    runs: RunCache,
    drag: Option<Drag>,
    /// The caret was put somewhere by the caller, or moved out of a view it was in by another
    /// font: the next draw scrolls it into view.
    reveal_pending: bool,
    /// What the offsets were laid out with: `Text::generation`, and the width of a space.
    laid_with: Option<(u64, f32)>,
    /// The last draw showed the caret's place, or was gliding there.
    caret_shown: bool,
    ground: Ground,
}

/// What a field sits on, and so how it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ground {
    /// In its box, on this surface or else a dialog's raised one, which shows in the gap of its
    /// focus ring.
    Boxed(Option<u32>),
    /// Without a box, its text on this surface: a field that is a row of its panel (the
    /// switcher's query).
    Plain(u32),
}

impl TextField {
    pub fn new(mode: Mode) -> TextField {
        let mut ed = Editor::new(Buffer::new_empty(Metrics::new(14.0, 18.0)));
        ed.with_buffer_mut(|b| b.lines = vec![BufferLine::new("", LineEnding::None, AttrsList::new(&Attrs::new()), Shaping::Advanced)]);
        TextField {
            ed,
            mode,
            password: false,
            placeholder: String::new(),
            face: if mode == Mode::MultiLine { Face::Mono } else { Face::Sans },
            cursor: Pos::default(),
            anchor: Pos::default(),
            goal_x: None,
            preedit: None,
            undo: Vec::new(),
            redo: Vec::new(),
            open: None,
            focused: false,
            line_edits: Vec::new(),
            version: 0,
            frame: Rect::default(),
            clip: Rect::default(),
            line_h: 18,
            scale: 1.0,
            // A multi-line field shows its vertical bar; neither shows a horizontal one.
            scroll: ScrollView::new(mode == Mode::MultiLine, false),
            widest: 0.0,
            runs: RunCache::default(),
            ground: Ground::Boxed(None),
            drag: None,
            reveal_pending: false,
            laid_with: None,
            caret_shown: false,
        }
    }

    pub fn single_line() -> TextField {
        TextField::new(Mode::SingleLine)
    }

    pub fn multi_line() -> TextField {
        TextField::new(Mode::MultiLine)
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Shows `•` for every character and refuses to copy and cut.
    pub fn set_password(&mut self, on: bool) {
        self.password = on;
    }

    pub fn is_password(&self) -> bool {
        self.password
    }

    /// What shows, faint, while the field is empty.
    pub fn set_placeholder(&mut self, s: &str) {
        self.placeholder = s.to_string();
    }

    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    pub fn set_face(&mut self, face: Face) {
        self.face = face;
    }

    /// Draws the field without a box, its text on `surface`: a field that is a row of the panel
    /// it is in.
    pub fn set_plain(&mut self, surface: u32) {
        self.ground = Ground::Plain(surface);
    }

    /// The colour of what the field sits on, for the gap in its focus ring; the raised surface
    /// of a dialog when not given.
    pub fn set_surface(&mut self, surface: u32) {
        self.ground = Ground::Boxed(Some(surface));
    }

    pub fn face(&self) -> Face {
        self.face
    }

    // ----- caret and selection -----------------------------------------------------------

    pub fn cursor(&self) -> Pos {
        self.cursor
    }

    pub fn anchor(&self) -> Pos {
        self.anchor
    }

    /// The selection, start first, if any.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        (self.cursor != self.anchor).then(|| (self.cursor.min(self.anchor), self.cursor.max(self.anchor)))
    }

    /// The selected text.
    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection()?;
        Some(self.text_between(a, b))
    }

    /// The text from `a` to `b`.
    pub fn text_between(&self, a: Pos, b: Pos) -> String {
        if a.line == b.line {
            return self.line(a.line)[a.index..b.index].to_string();
        }
        let mut out = self.line(a.line)[a.index..].to_string();
        for i in a.line + 1..b.line {
            out.push('\n');
            out.push_str(self.line(i));
        }
        out.push('\n');
        out.push_str(&self.line(b.line)[..b.index]);
        out
    }

    /// Puts the caret at `p`, selecting nothing.
    pub fn set_cursor(&mut self, p: Pos) {
        self.select(p, p);
    }

    /// Selects from `anchor` to `cursor` (the caret's end).
    pub fn select(&mut self, anchor: Pos, cursor: Pos) {
        self.close_step();
        self.anchor = self.clamp(anchor);
        self.cursor = self.clamp(cursor);
        self.goal_x = None;
        self.reveal_pending = true;
    }

    pub fn select_all(&mut self) {
        let end = self.end();
        self.select(Pos::default(), end);
    }

    /// A right click at (x, y), before the menu it opens: the caret goes to the place clicked,
    /// so what the menu puts in goes there. A click inside the selection keeps it, as the menu
    /// is for it; one outside the field changes nothing. Whether the caret moved.
    pub fn caret_to_point(&mut self, text: &mut Text, x: f64, y: f64) -> bool {
        if !self.frame.contains(x, y) {
            return false;
        }
        let p = self.hit(text, x, y);
        if self.selection().is_some_and(|(a, b)| a <= p && p <= b) || (p == self.cursor && p == self.anchor) {
            return false;
        }
        self.preedit = None;
        self.set_cursor(p);
        true
    }

    /// The preedit the input method is composing, if any.
    pub fn preedit(&self) -> Option<&str> {
        self.preedit.as_ref().map(|p| p.text.as_str())
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Gives or takes the focus: the input method is allowed while the field has it, and told
    /// whether the field holds a password. Losing it drops a preedit and ends the open undo
    /// step.
    pub fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.focused = focused;
        if focused {
            // Before the input method is allowed: it takes the purpose as it starts.
            host.set_ime_purpose(if self.password { ImePurpose::Password } else { ImePurpose::Normal });
        }
        host.set_ime_allowed(focused);
        if focused {
            host.set_ime_cursor_area(self.caret_rect_cached());
        } else {
            self.preedit = None;
            self.close_step();
            self.drag = None;
            self.scroll.release();
        }
    }

    // ----- input -------------------------------------------------------------------------

    /// Takes one input (see the module's protocol). Keys are acted on whether or not the field
    /// has the focus: the caller gives them to the focused widget.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<FieldAction> {
        self.scale = ui.scale;
        self.sync_content();
        self.scroll.set_glide(ui.glide);
        let v0 = self.version;
        let before = (self.cursor, self.anchor, self.preedit.clone());
        let scroll0 = (self.scroll.goal(), self.scroll.over_bar());
        let mut glide = false;
        let taken = match input {
            Input::Key(k) => {
                glide = matches!(k.key, Key::Named(NamedKey::PageUp | NamedKey::PageDown));
                self.key(ui, host, k)
            }
            Input::Ime(ime) => self.ime(ime),
            Input::Press { x, y, button, clicks, mods } => self.press(ui, *x, *y, *button, *clicks, mods.shift_key()),
            Input::PointerMove { x, y } => self.pointer_move(ui, *x, *y),
            Input::Release { button, .. } => *button == MouseButton::Left && (self.drag.take().is_some() | self.scroll.release()),
            Input::WheelLines { x, y, mods } => self.wheel(ui, *x, *y, mods.shift_key()),
            Input::WheelPixels { x, y } => self.mode == Mode::MultiLine && self.scroll.wheel_pixels(*x, *y),
            Input::PointerLeft => self.scroll.leave(),
        };
        if !taken {
            return Reply::Ignored;
        }
        let moved = (self.cursor, self.anchor, &self.preedit) != (before.0, before.1, &before.2);
        if moved || self.version != v0 {
            if !self.scroll.dragging() {
                self.reveal(ui.text, glide, ui.now);
            }
            if self.focused {
                let r = self.caret_rect(ui.text);
                host.set_ime_cursor_area(r);
            }
        }
        if self.version != v0 {
            Reply::Action(FieldAction::Changed)
        } else if moved || scroll0 != (self.scroll.goal(), self.scroll.over_bar()) || self.animating() {
            Reply::Redraw
        } else {
            Reply::Handled
        }
    }

    fn key(&mut self, ui: &mut Ui, host: &mut dyn Host, k: &KeyInput) -> bool {
        // While the input method composes, keys are its own.
        if self.preedit.is_some() {
            return true;
        }
        let (ctrl, shift, alt) = (k.mods.control_key(), k.mods.shift_key(), k.mods.alt_key());
        let multi = self.mode == Mode::MultiLine;
        let vertical = matches!(k.key, Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::PageUp | NamedKey::PageDown));
        if !vertical {
            self.goal_x = None;
        }
        let sel = self.selection();
        match &k.key {
            Key::Named(NamedKey::ArrowLeft) if !shift && !ctrl && sel.is_some() => self.go(sel.unwrap().0, false),
            Key::Named(NamedKey::ArrowRight) if !shift && !ctrl && sel.is_some() => self.go(sel.unwrap().1, false),
            Key::Named(NamedKey::ArrowLeft) if !alt => self.go(self.left_of(self.cursor, ctrl), shift),
            Key::Named(NamedKey::ArrowRight) if !alt => self.go(self.right_of(self.cursor, ctrl), shift),
            Key::Named(NamedKey::ArrowUp) if multi && !alt && !ctrl => self.vertical(ui.text, -1, shift),
            Key::Named(NamedKey::ArrowDown) if multi && !alt && !ctrl => self.vertical(ui.text, 1, shift),
            Key::Named(NamedKey::PageUp) if multi => self.vertical(ui.text, -self.page_lines(), shift),
            Key::Named(NamedKey::PageDown) if multi => self.vertical(ui.text, self.page_lines(), shift),
            Key::Named(NamedKey::Home) if ctrl => self.go(Pos::default(), shift),
            Key::Named(NamedKey::End) if ctrl => self.go(self.end(), shift),
            Key::Named(NamedKey::Home) => self.go(self.home_of(self.cursor), shift),
            Key::Named(NamedKey::End) => self.go(Pos::new(self.cursor.line, self.line(self.cursor.line).len()), shift),
            Key::Named(NamedKey::Backspace) if !alt => self.backspace(ctrl),
            Key::Named(NamedKey::Delete) if !alt => self.delete_forward(ctrl),
            Key::Named(NamedKey::Enter) if multi && !ctrl && !alt => self.insert("\n"),
            Key::Named(NamedKey::Enter | NamedKey::Tab | NamedKey::Escape) => return false,
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::PageUp | NamedKey::PageDown) => return false,
            Key::Character(c) if ctrl && !alt => match c.to_lowercase().as_str() {
                "a" => self.select_all(),
                "c" => self.copy(host),
                "x" => self.cut(host),
                "v" => self.paste(host),
                "z" if shift => _ = self.redo(),
                "z" => _ = self.undo(),
                "y" => _ = self.redo(),
                _ => return false,
            },
            _ if ctrl || alt || k.mods.super_key() => return false,
            _ => {
                let Some(t) = &k.text else { return false };
                let t: String = t.chars().filter(|c| !c.is_control()).collect();
                if t.is_empty() {
                    return false;
                }
                self.type_text(&t);
            }
        }
        true
    }

    fn ime(&mut self, ime: &Ime) -> bool {
        // A preedit coming, changing or going changes how the caret's line shows.
        if (self.preedit.is_some() && !matches!(ime, Ime::Enabled)) || matches!(ime, Ime::Preedit(t, _) if !t.is_empty()) {
            self.forget_run(self.cursor.line);
        }
        match ime {
            Ime::Enabled => {}
            Ime::Preedit(text, _) if text.is_empty() => self.preedit = None,
            Ime::Preedit(text, cursor) => {
                // What was typed so far is a step of its own: the preedit is not part of it.
                self.close_step();
                self.preedit = Some(Preedit { text: text.clone(), cursor: *cursor });
            }
            Ime::Commit(text) => {
                self.preedit = None;
                if !text.is_empty() {
                    self.insert(text);
                }
            }
            Ime::Disabled => self.preedit = None,
        }
        true
    }

    /// The range of `unit` around `p`.
    fn unit_range(&self, p: Pos, unit: Unit) -> (Pos, Pos) {
        let t = self.line(p.line);
        match unit {
            Unit::Char => (p, p),
            Unit::Word => {
                let (a, b) = word_at(t, p.index);
                (Pos::new(p.line, a), Pos::new(p.line, b))
            }
            Unit::Line => (Pos::new(p.line, 0), Pos::new(p.line, t.len())),
        }
    }

    fn press(&mut self, ui: &mut Ui, x: f64, y: f64, button: MouseButton, clicks: u8, shift: bool) -> bool {
        self.scroll.set_pointer(x, y);
        if button != MouseButton::Left || !self.frame.contains(x, y) {
            return false;
        }
        if self.scroll.press(x, y, (0, self.page_lines() * self.line_h as i64), ui.now) {
            return true;
        }
        self.preedit = None;
        let p = self.hit(ui.text, x, y);
        self.close_step();
        self.goal_x = None;
        let unit = match clicks {
            1 => Unit::Char,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let version = self.version;
        if shift && unit == Unit::Char {
            self.cursor = p;
            self.drag = Some(Drag { unit, origin: (self.anchor, self.anchor), version });
        } else {
            let r = self.unit_range(p, unit);
            self.anchor = r.0;
            self.cursor = r.1;
            self.drag = Some(Drag { unit, origin: r, version });
        }
        true
    }

    fn pointer_move(&mut self, ui: &mut Ui, x: f64, y: f64) -> bool {
        // The scrollbar: the pointer over it, and its thumb dragged.
        let changed = self.scroll.drag(x, y);
        match self.drag {
            Some(Drag { version, .. }) if version != self.version => {
                // The text changed under the drag: what it started from is gone, so it ends.
                self.drag = None;
                changed
            }
            Some(Drag { unit, origin, .. }) => {
                let p = self.hit(ui.text, x, y);
                let r = self.unit_range(p, unit);
                let (anchor, cursor) = if r.0 < origin.0 {
                    (origin.1, r.0)
                } else if r.1 > origin.1 {
                    (origin.0, r.1)
                } else {
                    (origin.0, origin.1)
                };
                let (anchor, cursor) = if unit == Unit::Char && origin.0 == origin.1 { (origin.0, p) } else { (anchor, cursor) };
                let (anchor, cursor) = (self.clamp(anchor), self.clamp(cursor));
                let moved = (anchor, cursor) != (self.anchor, self.cursor);
                self.anchor = anchor;
                self.cursor = cursor;
                moved || changed
            }
            None => changed,
        }
    }

    fn wheel(&mut self, ui: &mut Ui, dx: f32, dy: f32, shift: bool) -> bool {
        if self.mode == Mode::SingleLine {
            return false;
        }
        let moved = self.scroll.wheel(dx, dy, shift, self.line_h, ui.now);
        let (x, y) = self.scroll.pointer();
        moved || self.frame.contains(x, y)
    }
}

#[cfg(test)]
mod tests;
