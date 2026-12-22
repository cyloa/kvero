//! The text field driven by synthetic keys, input method events and clicks.

use super::shown::shown;
use super::*;
use crate::canvas::Canvas;
use crate::text::{Run, Text};
use crate::theme::Theme;
use crate::widgets::MemoryHost;
use crate::window::ModifiersState;
use std::time::Instant;

const CTRL: ModifiersState = ModifiersState::CONTROL;
const SHIFT: ModifiersState = ModifiersState::SHIFT;
const NONE: ModifiersState = ModifiersState::empty();

/// A field laid out in a window of its own, with a host that records what it is asked.
struct Rig {
    field: TextField,
    text: Text,
    theme: Theme,
    host: MemoryHost,
    rect: Rect,
    buf: Vec<u32>,
}

impl Rig {
    /// The field in `mode`, drawn once; `None` (the test skips) without fonts.
    fn new(mode: Mode) -> Option<Rig> {
        let text = Text::for_test(14.0)?;
        let field = TextField::new(mode);
        let rect = if mode == Mode::SingleLine { Rect::new(10, 10, 380, 32) } else { Rect::new(10, 10, 380, 200) };
        let mut rig = Rig { field, text, theme: Theme::default(), host: MemoryHost::default(), rect, buf: vec![0; 400 * 240] };
        rig.draw();
        Some(rig)
    }

    fn focused(mode: Mode) -> Option<Rig> {
        let mut rig = Rig::new(mode)?;
        rig.field.set_focused(&mut rig.host, true);
        Some(rig)
    }

    fn draw(&mut self) {
        let mut c = Canvas::new(&mut self.buf, 400, 240);
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: 1.0, now: Instant::now(), glide: false };
        self.field.draw(&mut c, &mut ui, self.rect);
    }

    fn send(&mut self, input: Input) -> Reply<FieldAction> {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: 1.0, now: Instant::now(), glide: false };
        let r = self.field.handle(&mut ui, &mut self.host, &input);
        self.draw();
        r
    }

    /// Types `s` a character at a time, as keys.
    fn type_str(&mut self, s: &str) {
        for ch in s.chars() {
            let mut b = [0u8; 4];
            let r = self.send(Input::typed(ch.encode_utf8(&mut b)));
            assert_eq!(r, Reply::Action(FieldAction::Changed), "typing {ch:?}");
        }
    }

    fn key(&mut self, k: NamedKey, mods: ModifiersState) -> Reply<FieldAction> {
        self.send(Input::named(k, mods))
    }

    fn chord(&mut self, s: &str, mods: ModifiersState) -> Reply<FieldAction> {
        self.send(Input::chord(s, mods))
    }

    fn ime(&mut self, ime: Ime) -> Reply<FieldAction> {
        self.send(Input::Ime(ime))
    }

    fn preedit(&mut self, s: &str) -> Reply<FieldAction> {
        let n = s.len();
        self.ime(Ime::Preedit(s.into(), Some((n, n))))
    }

    /// Window point of the caret place `p`, in the middle of its line.
    fn point(&mut self, p: Pos) -> (f64, f64) {
        let x = self.field.x_of(&mut self.text, p);
        let f = &self.field;
        (f.screen_x(x) as f64, (f.line_top(p.line) + f.line_h / 2) as f64)
    }

    fn press(&mut self, (x, y): (f64, f64), clicks: u8, mods: ModifiersState) -> Reply<FieldAction> {
        self.send(Input::PointerMove { x, y });
        self.send(Input::Press { x, y, button: MouseButton::Left, clicks, mods })
    }

    fn release(&mut self) {
        let (x, y) = self.field.pointer_pos();
        self.send(Input::Release { x, y, button: MouseButton::Left });
    }

    fn undo(&mut self) {
        self.chord("z", CTRL);
    }
}

// ----- input method --------------------------------------------------------------------------

/// The input method is on only while the field has the focus, and is told where the caret is
/// when it gets it.
#[test]
fn ime_is_allowed_only_while_focused() {
    let Some(mut r) = Rig::new(Mode::SingleLine) else { return };
    assert!(!r.host.ime_allowed);
    r.field.set_focused(&mut r.host, true);
    assert!(r.host.ime_allowed);
    assert!(r.host.ime_area.is_some());
    r.field.set_focused(&mut r.host, false);
    assert!(!r.host.ime_allowed);
    assert_eq!(r.host.ime_area, None);
}

/// A preedit shows but is not text: not in the buffer, not undoable, gone when the focus goes.
#[test]
fn preedit_is_never_in_the_buffer_or_the_history() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.type_str("ab");
    assert_eq!(r.preedit("にほ"), Reply::Redraw, "a preedit is drawn, not an edit");
    assert_eq!(r.field.text(), "ab");
    assert_eq!(r.field.preedit(), Some("にほ"));
    r.preedit("にほん");
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("ab", Pos::new(0, 2)));
    // Undo keys are the input method's while it composes.
    assert_eq!(r.chord("z", CTRL), Reply::Handled);
    assert_eq!(r.field.text(), "ab");
    // Taking back what was typed takes back "ab", not the preedit, and drops the preedit.
    r.field.undo();
    assert_eq!(r.field.text(), "");
    assert_eq!(r.field.preedit(), None);
    assert!(!r.field.can_undo());
    // A preedit cleared by the input method leaves nothing behind.
    r.preedit("か");
    r.ime(Ime::Preedit(String::new(), None));
    assert_eq!((r.field.text().as_str(), r.field.preedit(), r.field.can_undo()), ("", None, false));
    // Focus lost while composing: the preedit goes.
    r.preedit("か");
    r.field.set_focused(&mut r.host, false);
    assert_eq!((r.field.text().as_str(), r.field.preedit()), ("", None));
}

/// A commit goes in through the insert path, replacing the selection, as one undo step of its
/// own: not joined to the typing before or after it.
#[test]
fn commit_is_one_undo_step() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.type_str("sel");
    r.preedit("かん");
    assert_eq!(r.ime(Ime::Commit("漢字".into())), Reply::Action(FieldAction::Changed));
    assert_eq!((r.field.text().as_str(), r.field.preedit()), ("sel漢字", None));
    assert_eq!(r.field.cursor(), Pos::new(0, "sel漢字".len()));
    r.type_str("x");
    r.undo();
    assert_eq!(r.field.text(), "sel漢字");
    r.undo();
    assert_eq!(r.field.text(), "sel", "the commit is one step");
    r.undo();
    assert_eq!(r.field.text(), "");
    // Over a selection, a commit replaces it.
    r.field.set_text("abc def");
    r.field.select(Pos::new(0, 4), Pos::new(0, 7));
    r.ime(Ime::Commit("字".into()));
    assert_eq!(r.field.text(), "abc 字");
    r.undo();
    assert_eq!(r.field.text(), "abc def");
}

/// While a preedit shows, keys do nothing: typed text, Backspace and Enter belong to the input
/// method.
#[test]
fn key_text_is_ignored_while_composing() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.type_str("ab");
    r.preedit("に");
    assert_eq!(r.send(Input::typed("x")), Reply::Handled);
    assert_eq!(r.key(NamedKey::Backspace, NONE), Reply::Handled);
    assert_eq!(r.key(NamedKey::Enter, NONE), Reply::Handled);
    assert_eq!(r.key(NamedKey::ArrowLeft, NONE), Reply::Handled);
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("ab", Pos::new(0, 2)));
    r.ime(Ime::Commit("に".into()));
    assert_eq!(r.send(Input::typed("x")), Reply::Action(FieldAction::Changed));
    assert_eq!(r.field.text(), "abにx");
}

/// Every caret move, by key, typing, preedit or click, tells the window where the caret is,
/// and the place follows the caret.
#[test]
fn caret_area_follows_every_move() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    let mut updates = r.host.ime_area_updates;
    let mut last = r.host.ime_area.unwrap();
    let mut step = |r: &mut Rig, what: &str, right: Option<bool>| {
        assert!(r.host.ime_area_updates > updates, "{what}: not told");
        updates = r.host.ime_area_updates;
        let now = r.host.ime_area.unwrap();
        match right {
            Some(true) => assert!(now.x > last.x, "{what}: {now:?} after {last:?}"),
            Some(false) => assert!(now.x < last.x, "{what}: {now:?} after {last:?}"),
            None => {}
        }
        assert_eq!(now.h, r.field.line_h);
        last = now;
    };
    r.type_str("hello");
    step(&mut r, "typing", Some(true));
    r.key(NamedKey::ArrowLeft, NONE);
    step(&mut r, "left", Some(false));
    r.key(NamedKey::End, NONE);
    step(&mut r, "end", Some(true));
    r.preedit("にほん");
    step(&mut r, "preedit", Some(true));
    r.ime(Ime::Preedit("にほん".into(), Some((3, 3))));
    step(&mut r, "caret within the preedit", Some(false));
    r.ime(Ime::Commit("日本".into()));
    step(&mut r, "commit", None);
    let at = r.point(Pos::new(0, 1));
    r.press(at, 1, NONE);
    r.release();
    step(&mut r, "click", Some(false));
    // The area is where the caret is drawn: inside the field.
    assert!(r.rect.contains(last.x as f64, last.y as f64 + 1.0), "{last:?}");
}

// ----- undo ----------------------------------------------------------------------------------

/// Typing is undone a token at a time; deleting runs are one step; a caret move ends a step;
/// redo goes forward again until something new is typed.
#[test]
fn undo_coalesces_typing_into_words() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.type_str("select a.id from");
    let mut seen = vec![r.field.text()];
    while r.field.can_undo() {
        r.undo();
        seen.push(r.field.text());
    }
    assert_eq!(seen, ["select a.id from", "select a.id ", "select a.", "select ", ""]);
    for _ in 0..2 {
        r.chord("z", CTRL | SHIFT);
    }
    assert_eq!(r.field.text(), "select a.");
    r.chord("y", CTRL);
    assert_eq!(r.field.text(), "select a.id ");
    // Typing something new forgets what could be redone.
    r.type_str("x");
    assert!(!r.field.can_redo());

    // A caret move in the middle of a word ends the step.
    r.field.set_text("");
    r.type_str("ab");
    r.key(NamedKey::ArrowLeft, NONE);
    r.type_str("c");
    assert_eq!(r.field.text(), "acb");
    r.undo();
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("ab", Pos::new(0, 1)));

    // Backspaces in a row are one step; Delete another.
    r.field.set_text("hello world");
    for _ in 0..3 {
        r.key(NamedKey::Backspace, NONE);
    }
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::Delete, NONE);
    r.key(NamedKey::Delete, NONE);
    assert_eq!(r.field.text(), "llo wo");
    r.undo();
    assert_eq!(r.field.text(), "hello wo");
    r.undo();
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("hello world", Pos::new(0, 11)));

    // Enter is a step of its own, as is a paste.
    r.field.set_text("");
    r.type_str("ab");
    r.key(NamedKey::Enter, NONE);
    r.type_str("cd");
    r.host.clipboard = Some("XY".into());
    r.chord("v", CTRL);
    assert_eq!(r.field.text(), "ab\ncdXY");
    let mut seen = vec![];
    while r.field.can_undo() {
        r.undo();
        seen.push(r.field.text());
    }
    assert_eq!(seen, ["ab\ncd", "ab\n", "ab", ""]);
}

/// Backspace at a line's start takes the line break before it, and Delete at a line's end the
/// one after it; with Ctrl, a word. At the start of the text Backspace, and at its end Delete,
/// change nothing and leave nothing to undo.
#[test]
fn deleting_at_the_ends_of_lines_and_of_the_text() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.field.set_text("ab cd\nef");
    r.field.set_cursor(Pos::new(1, 0));
    r.key(NamedKey::Backspace, NONE);
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("ab cdef", Pos::new(0, 5)));
    r.key(NamedKey::Backspace, CTRL);
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("ab ef", Pos::new(0, 3)));
    r.field.set_text("ab\ncd ef");
    r.field.set_cursor(Pos::new(0, 2));
    r.key(NamedKey::Delete, NONE);
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("abcd ef", Pos::new(0, 2)));
    r.key(NamedKey::Delete, CTRL);
    assert_eq!((r.field.text().as_str(), r.field.cursor()), ("ab ef", Pos::new(0, 2)));
    r.field.set_text("x");
    r.field.set_cursor(Pos::new(0, 0));
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::Backspace, CTRL);
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::Delete, NONE);
    r.key(NamedKey::Delete, CTRL);
    assert_eq!(r.field.text(), "x");
    assert!(!r.field.can_undo(), "nothing to undo");
}

/// Undo restores the selection the step started from, and redo the caret after it.
#[test]
fn undo_restores_the_selection() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.field.set_text("one two three");
    r.field.select(Pos::new(0, 4), Pos::new(0, 7));
    r.type_str("2");
    assert_eq!(r.field.text(), "one 2 three");
    r.undo();
    assert_eq!(r.field.text(), "one two three");
    assert_eq!(r.field.selection(), Some((Pos::new(0, 4), Pos::new(0, 7))));
    r.chord("z", CTRL | SHIFT);
    assert_eq!((r.field.text().as_str(), r.field.cursor(), r.field.selection()), ("one 2 three", Pos::new(0, 5), None));
}

// ----- caret, selection, words ---------------------------------------------------------------

/// Word motion and selection over text with multi-byte characters: umlauts, CJK, combining
/// marks and an emoji with a skin tone.
#[test]
fn word_motion_and_selection_with_multibyte_text() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    let s = "Grüße, 世界 straße_1";
    r.field.set_text(s);
    r.key(NamedKey::Home, NONE);
    let mut stops = vec![];
    for _ in 0..5 {
        r.key(NamedKey::ArrowRight, CTRL);
        stops.push(&s[..r.field.cursor().index]);
    }
    assert_eq!(stops, ["Grüße", "Grüße,", "Grüße, 世界", s, s]);
    // Back a word with Shift: the word is selected.
    r.key(NamedKey::ArrowLeft, CTRL | SHIFT);
    assert_eq!(r.field.selected_text().as_deref(), Some("straße_1"));
    r.key(NamedKey::ArrowLeft, CTRL | SHIFT);
    assert_eq!(r.field.selected_text().as_deref(), Some("世界 straße_1"));
    // Left without Shift goes to the selection's start.
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(r.field.cursor(), Pos::new(0, s.find('世').unwrap()));
    // One character at a time over multi-byte ones.
    r.key(NamedKey::ArrowLeft, NONE);
    r.key(NamedKey::ArrowLeft, SHIFT);
    assert_eq!(r.field.selected_text().as_deref(), Some(","));
    r.key(NamedKey::ArrowLeft, SHIFT);
    assert_eq!(r.field.selected_text().as_deref(), Some("e,"));
    r.key(NamedKey::ArrowLeft, SHIFT);
    assert_eq!(r.field.selected_text().as_deref(), Some("ße,"));

    // Graphemes: an e with a combining accent and a thumbs up with a skin tone go whole.
    r.field.set_text("cafe\u{301} 👍🏽!");
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::ArrowLeft, NONE);
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(r.field.text(), "cafe\u{301} !");
    r.key(NamedKey::Home, NONE);
    for _ in 0..3 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    r.key(NamedKey::ArrowRight, SHIFT);
    assert_eq!(r.field.selected_text().as_deref(), Some("e\u{301}"));
    // Ctrl+Backspace takes a word with its combining mark.
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::Backspace, CTRL);
    assert_eq!(r.field.text(), " !");
    // Ctrl+Delete the word after.
    r.field.set_text("foo  bär baz");
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowRight, CTRL);
    r.key(NamedKey::Delete, CTRL);
    assert_eq!(r.field.text(), "foo baz");
}

/// Clicks: one places the caret, two select a word, three the line; dragging after a double
/// click extends by words; Shift+click extends the selection.
#[test]
fn mouse_selects_by_char_word_and_line() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.field.set_text("SELECT 名前, total_amount\nFROM orders");
    let at = r.point(Pos::new(0, 3));
    r.press(at, 1, NONE);
    r.release();
    assert_eq!((r.field.cursor(), r.field.selection()), (Pos::new(0, 3), None));
    // A double click in the middle of "名前".
    let name = "SELECT ".len();
    let mid = r.point(Pos::new(0, name + 3));
    r.press((mid.0 - 2.0, mid.1), 2, NONE);
    r.release();
    assert_eq!(r.field.selected_text().as_deref(), Some("名前"));
    let at = r.point(Pos::new(0, 25));
    r.press(at, 3, NONE);
    r.release();
    assert_eq!(r.field.selected_text().as_deref(), Some("SELECT 名前, total_amount"));
    // Double click on "total", then drag onto "FROM": whole words from one to the other.
    let total = r.point(Pos::new(0, "SELECT 名前, to".len()));
    r.press(total, 2, NONE);
    let from = r.point(Pos::new(1, 2));
    r.send(Input::PointerMove { x: from.0, y: from.1 });
    r.release();
    assert_eq!(r.field.selected_text().as_deref(), Some("total_amount\nFROM"));
    // A plain drag, then Shift+click further on.
    let a = r.point(Pos::new(1, 0));
    r.press(a, 1, NONE);
    let b = r.point(Pos::new(1, 4));
    r.send(Input::PointerMove { x: b.0, y: b.1 });
    r.release();
    assert_eq!(r.field.selected_text().as_deref(), Some("FROM"));
    let c = r.point(Pos::new(1, 11));
    r.press(c, 1, SHIFT);
    r.release();
    assert_eq!(r.field.selected_text().as_deref(), Some("FROM orders"));
}

/// Typing while the button is held (touchpad drag-lock) ends the drag: moving on does not
/// select from places the edit took away, and copying after it stays within the text.
#[test]
fn an_edit_ends_a_mouse_drag() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.field.set_text("hello world");
    let at = r.point(Pos::new(0, 8));
    r.press(at, 2, NONE);
    assert_eq!(r.field.selected_text().as_deref(), Some("world"));
    // The word goes with the button still held, then the pointer moves left over "hello".
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(r.field.text(), "hello ");
    let to = r.point(Pos::new(0, 1));
    r.send(Input::PointerMove { x: to.0, y: to.1 });
    assert_eq!((r.field.cursor(), r.field.anchor()), (Pos::new(0, 6), Pos::new(0, 6)), "the drag ended with the edit");
    r.chord("c", CTRL);
    assert_eq!(r.host.clipboard, None, "nothing selected");
    r.release();
    // A drag after the edit selects as usual.
    let a = r.point(Pos::new(0, 0));
    r.press(a, 1, NONE);
    let b = r.point(Pos::new(0, 5));
    r.send(Input::PointerMove { x: b.0, y: b.1 });
    r.release();
    assert_eq!(r.field.selected_text().as_deref(), Some("hello"));
}

/// A failed copy (no clipboard tool) leaves the text alone: cut takes nothing away.
#[test]
fn a_failed_cut_keeps_the_text() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.field.set_text("keep me");
    r.chord("a", CTRL);
    r.host.copy_error = Some("no Wayland or X11 display".into());
    assert_ne!(r.chord("x", CTRL), Reply::Action(FieldAction::Changed));
    assert_eq!((r.field.text().as_str(), r.host.clipboard.as_deref()), ("keep me", None));
    r.host.copy_error = None;
    assert_eq!(r.chord("x", CTRL), Reply::Action(FieldAction::Changed));
    assert_eq!((r.field.text().as_str(), r.host.clipboard.as_deref()), ("", Some("keep me")));
}

/// A failed copy or cut is handed to the host for the application to show, once each; one that
/// works leaves nothing.
#[test]
fn a_failed_copy_is_reported() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.field.set_text("keep me");
    r.chord("a", CTRL);
    r.host.copy_error = Some("no Wayland or X11 display".into());
    r.chord("c", CTRL);
    assert_eq!(r.host.take_copy_failure().as_deref(), Some("no Wayland or X11 display"));
    assert_eq!(r.host.take_copy_failure(), None, "taken once");
    r.chord("x", CTRL);
    assert_eq!((r.field.text().as_str(), r.host.take_copy_failure().as_deref()), ("keep me", Some("no Wayland or X11 display")));
    r.host.copy_error = None;
    r.chord("c", CTRL);
    assert_eq!(r.host.take_copy_failure(), None);
    assert_eq!(r.host.clipboard.as_deref(), Some("keep me"));
}

/// The input method hears whether the focused field holds a password, each time a field
/// takes the focus.
#[test]
fn password_fields_tell_the_input_method() {
    let mut host = MemoryHost::default();
    let mut secret = TextField::single_line();
    secret.set_password(true);
    let mut name = TextField::single_line();
    secret.set_focused(&mut host, true);
    assert_eq!((host.ime_allowed, host.ime_purpose), (true, ImePurpose::Password));
    secret.set_focused(&mut host, false);
    name.set_focused(&mut host, true);
    assert_eq!((host.ime_allowed, host.ime_purpose), (true, ImePurpose::Normal));
}

/// Typing in a very long line (a pasted list of keys) keeps one shaped copy of it, not one per
/// keystroke; carets still map to its bytes.
#[test]
fn a_long_line_keeps_one_run() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    let keys: Vec<String> = (0..20_000).map(|i| format!("'K{i:05}'")).collect();
    let line = format!("({})", keys.join(","));
    r.field.set_text(&format!("SELECT 1\n{line}\nFROM t"));
    r.field.set_cursor(Pos::new(1, 40));
    r.draw();
    let one = r.field.run_bytes();
    for ch in ["x", "y", "z"] {
        r.type_str(ch);
    }
    assert!(r.field.run_bytes() < one + one / 4, "{} bytes after typing, {one} before", r.field.run_bytes());
    let long = r.field.runs.map.keys().filter(|k| k.len() > 1000).count();
    assert_eq!(long, 1, "one run of the long line");
    let x = r.field.x_of(&mut r.text, Pos::new(1, 43));
    let p = r.field.screen_x(x) as f64;
    let y = (r.field.line_top(1) + r.field.line_h / 2) as f64;
    r.press((p + 0.5, y), 1, NONE);
    r.release();
    assert_eq!(r.field.cursor(), Pos::new(1, 43));
}

/// Up and Down keep to the column a run of them started in, across shorter lines.
#[test]
fn up_and_down_keep_their_column() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.field.set_text("abcdefgh\nab\nabcdefgh");
    r.field.set_cursor(Pos::new(0, 6));
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.field.cursor(), Pos::new(1, 2));
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.field.cursor(), Pos::new(2, 6));
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.field.cursor(), Pos::new(2, 8), "past the last line: its end");
    r.key(NamedKey::Home, CTRL);
    assert_eq!(r.field.cursor(), Pos::new(0, 0));
    r.key(NamedKey::End, CTRL | SHIFT);
    assert_eq!(r.field.selected_text().unwrap(), r.field.text());
}

// ----- modes -----------------------------------------------------------------------------------

/// A password field shows dots, and refuses to give its text to the clipboard.
#[test]
fn password_masks_and_refuses_copy_and_cut() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.field.set_password(true);
    r.type_str("hünter2");
    let sh = shown(&r.field.ed, None, r.field.cursor, true, 0);
    assert_eq!(sh.text, "•••••••");
    assert_eq!(sh.shown_at(3), 2 * MASK.len_utf8(), "after ü");
    assert_eq!(sh.line_at(sh.shown_at(3)), 3);
    r.chord("a", CTRL);
    r.chord("c", CTRL);
    r.chord("x", CTRL);
    assert_eq!(r.host.clipboard, None);
    assert_eq!(r.field.text(), "hünter2");
    // Pasting into it works.
    r.host.clipboard = Some("secret\nsecond line".into());
    r.chord("v", CTRL);
    assert_eq!(r.field.text(), "secret", "one line, replacing the selection");
    // A preedit shows masked too.
    r.preedit("に");
    let sh = shown(&r.field.ed, r.field.preedit.as_ref(), r.field.cursor, true, 0);
    assert_eq!(sh.text, "•••••••");
}

/// A single line leaves Enter, Up, Down, Tab and Escape to its caller and has no line breaks.
#[test]
fn single_line_leaves_keys_to_the_caller() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    for k in [NamedKey::Enter, NamedKey::ArrowUp, NamedKey::ArrowDown, NamedKey::Tab, NamedKey::Escape, NamedKey::PageDown] {
        assert_eq!(r.key(k, NONE), Reply::Ignored, "{k:?}");
    }
    assert_eq!(r.chord("q", CTRL), Reply::Ignored);
    r.field.set_text("a\nb\r\nc");
    assert_eq!((r.field.text().as_str(), r.field.line_count()), ("a b c", 1));
    // Copy and paste through the host.
    r.chord("a", CTRL);
    r.chord("c", CTRL);
    assert_eq!(r.host.clipboard.as_deref(), Some("a b c"));
    r.key(NamedKey::End, NONE);
    r.chord("v", CTRL);
    assert_eq!(r.field.text(), "a b ca b c");
    // A long text scrolls to keep the caret in view, and back.
    r.field.set_text(&"word ".repeat(40));
    r.draw();
    assert!(r.field.scroll().0 > 0, "the caret, at the end, shows");
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::End, NONE);
    assert!(r.field.scroll().0 > 0);
    let caret = r.host.ime_area.unwrap();
    assert!(caret.right() <= r.rect.right(), "{caret:?}");
    r.key(NamedKey::Home, NONE);
    assert_eq!(r.field.scroll().0, 0);
}

/// A field draws its box, and with the focus a ring whose gap is the colour of what it sits
/// on: a dialog's raised surface, unless told another. A plain field draws neither.
#[test]
fn a_field_is_drawn_on_what_it_sits_on() {
    let Some(mut r) = Rig::focused(Mode::SingleLine) else { return };
    r.draw();
    let at = |r: &Rig, x: i32| r.buf[((r.rect.y + r.rect.h / 2) * 400 + x) as usize];
    assert_eq!((at(&r, r.rect.x - 1), at(&r, r.rect.x)), (r.theme.raised, r.theme.line_strong));
    r.field.set_surface(0x123456);
    r.draw();
    assert_eq!(at(&r, r.rect.x - 1), 0x123456);
    r.field.set_plain(0x654321);
    r.buf.fill(0);
    r.draw();
    assert_eq!((at(&r, r.rect.x - 1), at(&r, r.rect.x)), (0, 0), "no ring, no box");
}

/// Multi-line text: offsets and places convert both ways; set_text keeps line breaks.
#[test]
fn offsets_and_places() {
    let Some(mut r) = Rig::new(Mode::MultiLine) else { return };
    r.field.set_text("ab\r\nçd\n\nxyz");
    assert_eq!(r.field.text(), "ab\nçd\n\nxyz");
    assert_eq!(r.field.line_count(), 4);
    for (o, p) in [(0, Pos::new(0, 0)), (3, Pos::new(1, 0)), (6, Pos::new(1, 3)), (7, Pos::new(2, 0)), (8, Pos::new(3, 0)), (11, Pos::new(3, 3))] {
        assert_eq!(r.field.pos_of(o), p, "{o}");
        assert_eq!(r.field.offset_of(p), o, "{p:?}");
    }
    // Inside "ç": the char's start.
    assert_eq!(r.field.pos_of(4), Pos::new(1, 0));
    assert_eq!(r.field.pos_of(99), Pos::new(3, 3));
}

/// Words: classes, ends of text, double-click ranges.
#[test]
fn word_boundaries() {
    let t = "  a.b_c  (x) ";
    assert_eq!(word_right(t, 0), 3);
    assert_eq!(word_right(t, 3), 4);
    assert_eq!(word_right(t, 4), 7);
    assert_eq!(word_right(t, 7), 10);
    assert_eq!(word_left(t, 7), 4);
    assert_eq!(word_left(t, 4), 3);
    assert_eq!(word_left(t, 2), 0);
    assert_eq!(word_at(t, 5), (4, 7));
    assert_eq!(word_at(t, 0), (0, 2));
    assert_eq!(word_at(t, t.len()), (12, 13));
    assert_eq!(word_at("", 0), (0, 0));
}

/// Tabs advance to the next stop, and carets and clicks still map to the right bytes.
#[test]
fn tabs_keep_carets_on_their_bytes() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    r.field.set_text("a\tb");
    let xa = r.field.x_of(&mut r.text, Pos::new(0, 1));
    let xb = r.field.x_of(&mut r.text, Pos::new(0, 2));
    let space = r.text.space_width(Face::Mono);
    assert!((xb - 4.0 * space).abs() < 0.5, "b at the stop: {xb} vs {}", 4.0 * space);
    assert!(xa < xb);
    let p = r.point(Pos::new(0, 2));
    r.press((p.0 + 1.0, p.1), 1, NONE);
    assert_eq!(r.field.cursor(), Pos::new(0, 2));
}

/// Typing in a very long line that is not plain ASCII (a JSON array of 200 KB with umlauts,
/// CJK, a combining accent and tabs) shapes again only about the piece the caret is in, not
/// the whole line; carets and clicks land where shaping the edited line from scratch puts them.
#[test]
fn a_long_unicode_line_shapes_only_what_changed() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    let items: Vec<String> = (0..4000).map(|i| format!("{{\"id\":{i},\"name\":\"Müller 東京都 Cafe\u{301}\",\"n\":\t{i}}}")).collect();
    let line = format!("[{}]", items.join(", "));
    assert!(line.len() > 200_000, "{}", line.len());
    r.field.set_text(&format!("SELECT 1\n{line}\nFROM t"));
    let mid = (line.len() / 2..).find(|&i| line.is_char_boundary(i)).unwrap();
    r.field.set_cursor(Pos::new(1, mid));
    r.draw();
    let before = r.text.shaped_bytes();
    let typed = "äö東 x\u{301}";
    r.type_str(typed);
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::Delete, NONE);
    // The input method's preedit shows in the line too, and undo changes it back.
    r.preedit("に");
    r.preedit("にほ");
    r.ime(Ime::Commit("日本".into()));
    r.undo();
    let keys = typed.chars().count() as u64 + 6;
    let per_key = (r.text.shaped_bytes() - before) / keys;
    assert!(per_key <= 8 * 1024, "{per_key} bytes shaped per keystroke in a line of {} bytes", line.len());
    // The edited line shaped from scratch puts every caret within a pixel of where the edits
    // left it, before the edit, around it and after it (past tabs too).
    let now = r.field.line(1).to_string();
    let mut fresh = Run::default();
    r.text.shape_line(&now, Face::Mono, &mut fresh);
    let caret = r.field.cursor();
    let probes = (0..now.len()).step_by(997).chain(caret.index.saturating_sub(40)..caret.index + 40).chain([now.len()]);
    for i in probes.filter(|&i| now.is_char_boundary(i)) {
        let x = r.field.x_of(&mut r.text, Pos::new(1, i));
        let want = fresh.x_of(i, now.len());
        assert!((x - want).abs() < 1.0, "byte {i}: {x} after the edits, {want} shaped from scratch");
    }
    // A click just right of a caret after the edit puts the caret there.
    let at = (caret.index + 300..).find(|&i| now.is_char_boundary(i)).unwrap();
    let x = r.field.x_of(&mut r.text, Pos::new(1, at));
    r.field.scroll_to(x as i64 - 100, 0);
    r.draw();
    let p = r.point(Pos::new(1, at));
    r.press((p.0 + 0.5, p.1), 1, NONE);
    r.release();
    assert_eq!(r.field.cursor(), Pos::new(1, at));
}

/// M21: typing in a very long line of Hebrew, of Arabic, or of English with Hebrew strings
/// (200 KB each) shapes again only about the piece the caret is in; carets land where shaping
/// the edited line from scratch puts them, measured from the line's start (its right end in a
/// right-to-left paragraph), and a click beside a caret puts the caret there.
#[test]
fn a_long_bidi_line_shapes_only_what_changed() {
    for (unit, typed) in [
        ("שלום עולם, זהו טקסט (מספר 12) בעברית. ", "שלום"),
        ("مرحبا بالعالم، هذا نص عربي (رقم ١٢٣). ", "نص "),
        ("select name, 'שלום עולם' as greeting from users; ", "x אב"),
    ] {
        let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
        let line = unit.repeat(200_000 / unit.len() + 1);
        r.field.set_text(&format!("SELECT 1\n{line}\nFROM t"));
        let mid = (line.len() / 2..).find(|&i| line.is_char_boundary(i)).unwrap();
        r.field.set_cursor(Pos::new(1, mid));
        r.draw();
        let before = r.text.shaped_bytes();
        r.type_str(typed);
        r.key(NamedKey::Backspace, NONE);
        let keys = typed.chars().count() as u64 + 1;
        let per_key = (r.text.shaped_bytes() - before) / keys;
        assert!(per_key <= 8 * 1024, "{unit}: {per_key} bytes shaped per keystroke in a line of {} bytes", line.len());
        let now = r.field.line(1).to_string();
        let mut fresh = Run::default();
        r.text.shape_line(&now, Face::Mono, &mut fresh);
        let from_start = |x: f32, width: f32| if fresh.is_rtl() { width - x } else { x };
        let width = r.field.x_of(&mut r.text, Pos::new(1, 0)).max(r.field.x_of(&mut r.text, Pos::new(1, now.len())));
        let caret = r.field.cursor();
        let probes = (0..now.len()).step_by(997).chain(caret.index.saturating_sub(40)..caret.index + 40);
        for i in probes.filter(|&i| now.is_char_boundary(i)) {
            let x = from_start(r.field.x_of(&mut r.text, Pos::new(1, i)), width);
            let want = from_start(fresh.x_of(i, now.len()), fresh.width());
            assert!((x - want).abs() < 1.0, "{unit}, byte {i}: {x} after the edits, {want} shaped from scratch");
        }
        // A click a little inside the caret's cluster, on the side the text goes on from.
        let at = (caret.index + 300..).find(|&i| now.is_char_boundary(i) && now[i..].starts_with(|c: char| !c.is_whitespace())).unwrap();
        let x = r.field.x_of(&mut r.text, Pos::new(1, at));
        r.field.scroll_to(x as i64 - 100, 0);
        r.draw();
        let p = r.point(Pos::new(1, at));
        let inward = if fresh.is_rtl() || now[at..].starts_with(|c: char| ('\u{590}'..='\u{8ff}').contains(&c)) { -0.5 } else { 0.5 };
        r.press((p.0 + inward, p.1), 1, NONE);
        r.release();
        assert_eq!(r.field.cursor(), Pos::new(1, at), "{unit}");
    }
}

/// At another font size the view stays on the text it showed: a caret in it is in it still, also
/// at the far end of a long line and far down, and one the user scrolled away from is left where
/// it is, with the same line at the top.
#[test]
fn another_font_size_keeps_the_view() {
    let Some(mut r) = Rig::focused(Mode::MultiLine) else { return };
    let long = "SELECT 1, ".repeat(400);
    let lines: Vec<String> = (0..400).map(|i| if i == 300 { long.clone() } else { format!("line {i}") }).collect();
    r.field.set_text(&lines.join("\n"));
    let caret_in_view = |r: &mut Rig, what: &str| {
        let (c, area) = (r.field.caret_rect(&mut r.text), r.field.area());
        assert!(c.x >= area.x && c.right() <= area.right() && c.y >= area.y && c.bottom() <= area.bottom(), "{what}: {c:?} in {area:?}");
    };
    for at in [Pos::new(300, long.len()), Pos::new(300, long.len() / 2), Pos::new(300, 3), Pos::new(399, 2)] {
        r.field.set_cursor(at);
        r.draw();
        for px in [13.0, 9.0, 24.0, 40.0, 14.0] {
            r.text.set_px(px);
            r.draw();
            caret_in_view(&mut r, &format!("{at:?} at {px} px"));
            // The line has text beside the caret, not only the room past its end.
            assert!(r.field.scroll().0 <= r.field.x_of(&mut r.text, at) as i64);
        }
    }
    // Scrolled away from the caret: to line 100, and along the long line.
    r.field.set_cursor(Pos::new(0, 0));
    r.draw();
    r.field.scroll_to_line(100);
    r.draw();
    for px in [9.0, 24.0, 14.0] {
        r.text.set_px(px);
        r.draw();
        assert_eq!(r.field.scroll().1 / r.field.line_height() as i64, 100, "at {px} px");
    }
    let y = 300 * r.field.line_height() as i64;
    let x = r.field.x_of(&mut r.text, Pos::new(300, 2000)) as i64;
    r.field.scroll_to(x, y);
    r.draw();
    for px in [9.0, 24.0, 14.0] {
        r.text.set_px(px);
        r.draw();
        let (sx, sy) = r.field.scroll();
        let byte = r.field.x_of(&mut r.text, Pos::new(300, 2000)) as i64;
        assert_eq!(sy / r.field.line_height() as i64, 300, "at {px} px");
        assert!((sx - byte).abs() < 40, "at {px} px: the view starts at {sx}, byte 2000 is at {byte}");
    }
}

/// A single-line field too keeps its caret in view, whether or not it has the focus.
#[test]
fn another_font_size_keeps_a_single_lines_caret() {
    for focused in [true, false] {
        let Some(mut r) = Rig::new(Mode::SingleLine) else { return };
        r.field.set_focused(&mut r.host, focused);
        r.field.set_text(&"one long value ".repeat(40));
        r.draw();
        for px in [10.0, 20.0, 12.0] {
            r.text.set_px(px);
            r.draw();
            let (c, area) = (r.field.caret_rect(&mut r.text), r.field.area());
            assert!(c.x > area.x + area.w / 2 && c.right() <= area.right(), "focused {focused}, {px} px: {c:?} in {area:?}");
        }
    }
}
