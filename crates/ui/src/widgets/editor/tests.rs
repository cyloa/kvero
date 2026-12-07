//! The editor driven by synthetic keys: highlighting that follows edits, indenting, comments,
//! the error marker and completion.

use super::*;
use crate::icons::Icon;
use crate::text::Text;
use crate::theme::Theme;
use crate::widgets::MemoryHost;
use crate::window::{Ime, ModifiersState, MouseButton};
use std::cell::Cell;
use std::rc::Rc;

const CTRL: ModifiersState = ModifiersState::CONTROL;
const SHIFT: ModifiersState = ModifiersState::SHIFT;
const NONE: ModifiersState = ModifiersState::empty();

/// A lexer for something SQL-like, for tests and snapshots: upper-case words are keywords,
/// `'…'` strings, digits numbers, `--` comments to the line's end, `/* … */` comments over lines
/// (state 1 inside one). Counts the lines it lexes.
pub(crate) struct Toy {
    pub lexed: Rc<Cell<usize>>,
}

impl LineLexer for Toy {
    fn lex(&mut self, line: &str, mut state: u32, out: &mut Vec<Span>) -> u32 {
        self.lexed.set(self.lexed.get() + 1);
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let start = i;
            let class = if state == 1 {
                match line[i..].find("*/") {
                    Some(e) => {
                        i += e + 2;
                        state = 0;
                    }
                    None => i = b.len(),
                }
                Class::Comment
            } else if line[i..].starts_with("/*") {
                state = 1;
                i += 2;
                continue_comment(line, &mut i, &mut state);
                Class::Comment
            } else if line[i..].starts_with("--") {
                i = b.len();
                Class::Comment
            } else if b[i] == b'\'' {
                i += 1;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                i = (i + 1).min(b.len());
                Class::String
            } else if b[i].is_ascii_digit() {
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                    i += 1;
                }
                Class::Number
            } else if b[i].is_ascii_alphabetic() || b[i] == b'_' {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let w = &line[start..i];
                if w.len() > 1 && w.bytes().all(|c| c.is_ascii_uppercase()) {
                    Class::Keyword
                } else if ["int", "text", "count", "sum"].contains(&w) {
                    Class::Type
                } else {
                    Class::Identifier
                }
            } else if b"=<>+-*/".contains(&b[i]) {
                i += 1;
                Class::Operator
            } else if b"(),.;".contains(&b[i]) {
                i += 1;
                Class::Punctuation
            } else {
                // Whatever else, a character at a time (not split inside one).
                i += line[i..].chars().next().map_or(1, char::len_utf8);
                continue;
            };
            out.push(Span { start, end: i, class });
        }
        state
    }
}

fn continue_comment(line: &str, i: &mut usize, state: &mut u32) {
    match line[*i..].find("*/") {
        Some(e) => {
            *i += e + 2;
            *state = 0;
        }
        None => *i = line.len(),
    }
}

struct Rig {
    ed: Editor,
    text: Text,
    theme: Theme,
    host: MemoryHost,
    buf: Vec<u32>,
    lexed: Rc<Cell<usize>>,
}

impl Rig {
    /// The editor on `src`, focused and drawn once; `None` (the test skips) without fonts.
    fn new(src: &str) -> Option<Rig> {
        let text = Text::for_test(14.0)?;
        let lexed = Rc::new(Cell::new(0));
        let mut ed = Editor::new();
        ed.set_highlighter(Some(Highlighter::new(Toy { lexed: lexed.clone() })));
        ed.set_text(src);
        let mut r = Rig { ed, text, theme: Theme::default(), host: MemoryHost::default(), buf: vec![0; 800 * 500], lexed };
        r.ed.set_focused(&mut r.host, true);
        r.draw();
        Some(r)
    }

    fn draw(&mut self) {
        let mut c = Canvas::new(&mut self.buf, 800, 500);
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: 1.0, now: Instant::now(), glide: false };
        self.ed.draw(&mut c, &mut ui, Rect::new(0, 0, 800, 500));
    }

    fn send(&mut self, input: Input) -> Reply<EditorAction> {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: 1.0, now: Instant::now(), glide: false };
        let r = self.ed.handle(&mut ui, &mut self.host, &input);
        self.draw();
        r
    }

    fn type_str(&mut self, s: &str) -> Reply<EditorAction> {
        let mut last = Reply::Ignored;
        for ch in s.chars() {
            let mut b = [0u8; 4];
            last = self.send(Input::typed(ch.encode_utf8(&mut b)));
        }
        last
    }

    fn key(&mut self, k: NamedKey, mods: ModifiersState) -> Reply<EditorAction> {
        self.send(Input::named(k, mods))
    }

    fn classes(&self, line: usize) -> Vec<(String, Class)> {
        let t = self.ed.field().line(line);
        self.ed.highlights().spans(line).iter().map(|s| (t[s.start..s.end].to_string(), s.class)).collect()
    }
}

/// Text inserted through the field underneath, past the editor, is highlighted by the next
/// draw rather than drawn with the spans of the text that was there.
#[test]
fn highlighting_catches_up_with_edits_to_the_field() {
    let Some(mut r) = Rig::new("x") else { return };
    let end = r.ed.field().end();
    r.ed.field_mut().set_cursor(end);
    r.ed.field_mut().insert("\nSELECT 1");
    r.draw();
    assert_eq!(r.classes(1), [("SELECT".to_string(), Class::Keyword), ("1".to_string(), Class::Number)]);
}

/// Spans follow edits: a new line is lexed, an opened block comment carries on to the lines
/// after it until it is closed, and closing it relexes them back.
#[test]
fn highlighting_follows_edits() {
    let Some(mut r) = Rig::new("SELECT id, 'x' FROM t\nWHERE a = 1\n-- note\nORDER BY id") else { return };
    assert_eq!(r.classes(0)[..2], [("SELECT".to_string(), Class::Keyword), ("id".to_string(), Class::Identifier)]);
    assert_eq!(r.classes(1)[3], ("1".to_string(), Class::Number));
    assert_eq!(r.classes(2), [("-- note".to_string(), Class::Comment)]);
    // "/*" at the start of line 1: everything after it is a comment.
    r.ed.field_mut().set_cursor(Pos::new(1, 0));
    r.type_str("/");
    r.lexed.set(0);
    r.type_str("*");
    assert!(r.classes(1).iter().all(|(_, c)| *c == Class::Comment));
    assert!(r.classes(3).iter().all(|(_, c)| *c == Class::Comment), "{:?}", r.classes(3));
    assert_eq!(r.lexed.get(), 3, "lines 1 to 3, to the end");
    // Closed again at the end of line 1: the rest is code again, and lexing stops at line 2,
    // which ends as it ended before the comment was opened.
    r.key(NamedKey::End, NONE);
    r.type_str("*");
    r.lexed.set(0);
    r.type_str("/");
    assert_eq!(r.classes(3)[0], ("ORDER".to_string(), Class::Keyword));
    assert_eq!(r.lexed.get(), 3);
    // Typing in the middle of a line relexes that line alone.
    r.ed.field_mut().set_cursor(Pos::new(3, 5));
    r.lexed.set(0);
    r.type_str("X");
    assert_eq!(r.lexed.get(), 1);
    // Enter splits a line: both halves are lexed, the lines after keep their spans.
    r.ed.field_mut().set_cursor(Pos::new(0, 7));
    r.lexed.set(0);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.lexed.get(), 2);
    assert_eq!(r.classes(1)[0], ("id".to_string(), Class::Identifier));
    assert_eq!(r.classes(3), [("-- note".to_string(), Class::Comment)]);
    // Undo puts the lines and their spans back.
    r.send(Input::chord("z", CTRL));
    assert_eq!(r.classes(2), [("-- note".to_string(), Class::Comment)]);
}

/// Enter keeps the indent; Tab indents and Shift+Tab unindents selected lines as one step each,
/// keeping the selection on its text; Tab alone goes to the next stop.
#[test]
fn indenting() {
    let Some(mut r) = Rig::new("  SELECT a") else { return };
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.ed.text(), "  SELECT a\n  ");
    r.type_str("FROM b");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.ed.text(), "  SELECT a\n  FROM b    ", "to the next stop of four");
    r.ed.set_text("a\nb\n\nc");
    r.ed.field_mut().select(Pos::new(0, 1), Pos::new(3, 1));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.ed.text(), "    a\n    b\n\n    c", "blank lines stay blank");
    assert_eq!(r.ed.field().selected_text().as_deref(), Some("\n    b\n\n    c"));
    r.key(NamedKey::Tab, SHIFT);
    r.key(NamedKey::Tab, SHIFT);
    assert_eq!(r.ed.text(), "a\nb\n\nc");
    r.send(Input::chord("z", CTRL));
    assert_eq!(r.ed.text(), "    a\n    b\n\n    c", "one undo step per Shift+Tab");
    // A selection that ends at the start of a line leaves that line alone.
    r.ed.set_text("x\ny\nz");
    r.ed.field_mut().select(Pos::new(0, 0), Pos::new(2, 0));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.ed.text(), "    x\n    y\nz");
}

/// Ctrl+/ comments lines out at their common indent and back in.
#[test]
fn toggling_line_comments() {
    let Some(mut r) = Rig::new("SELECT a\n  FROM b\n\n  WHERE c") else { return };
    r.ed.field_mut().select(Pos::new(1, 2), Pos::new(3, 3));
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "SELECT a\n  -- FROM b\n\n  -- WHERE c");
    assert_eq!(r.ed.field().selected_text().as_deref(), Some("-- FROM b\n\n  -- W"));
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "SELECT a\n  FROM b\n\n  WHERE c");
    // Mixed: commented out, not in.
    r.ed.set_text("-- a\nb");
    r.ed.field_mut().select(Pos::new(0, 0), Pos::new(1, 1));
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "-- -- a\n-- b");
    // Another prefix, on the caret's line alone.
    r.ed.set_comment_prefix("# ");
    r.ed.set_text("x = 1");
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "# x = 1");
    assert_eq!(r.ed.field().cursor(), Pos::new(0, 7));
}

/// Lines indented with non-breaking spaces (SQL pasted from a mail) take the comment at the
/// common indent counted in characters, never inside a character; Tab and Shift+Tab over them
/// keep to whole characters too.
#[test]
fn comments_and_indents_over_non_breaking_spaces() {
    let Some(mut r) = Rig::new("\u{a0}SELECT 1\n FROM t") else { return };
    r.ed.field_mut().select_all();
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "\u{a0}-- SELECT 1\n -- FROM t");
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "\u{a0}SELECT 1\n FROM t");
    r.ed.set_text("\u{3000}a\n\u{a0}\u{a0}b");
    r.ed.field_mut().select_all();
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "\u{3000}-- a\n\u{a0}-- \u{a0}b");
    r.ed.set_text("\u{a0}\u{a0}a\n    b");
    r.ed.field_mut().select_all();
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.ed.text(), "    \u{a0}\u{a0}a\n        b");
    r.key(NamedKey::Tab, SHIFT);
    r.key(NamedKey::Tab, SHIFT);
    assert_eq!(r.ed.text(), "\u{a0}\u{a0}a\nb", "only spaces are taken out");
    let sel = r.ed.field().selection().unwrap();
    assert!(r.ed.field().line(sel.1.line).is_char_boundary(sel.1.index));
}

/// The error mark sits on the bytes it was given and goes with the next edit.
#[test]
fn error_marker() {
    let Some(mut r) = Rig::new("SELECT *\nFROM nowhere\nWHERE x") else { return };
    let at = r.ed.text().find("nowhere").unwrap();
    r.ed.set_error(at..at + 7, "relation \"nowhere\" does not exist");
    assert_eq!(r.ed.error(), Some((Pos::new(1, 5), Pos::new(1, 12), "relation \"nowhere\" does not exist")));
    r.draw();
    r.key(NamedKey::ArrowDown, NONE);
    assert!(r.ed.error().is_some(), "a caret move keeps it");
    r.type_str("x");
    assert_eq!(r.ed.error(), None);
}

/// Ctrl+Space asks for items for the word; the popup moves, accepts and closes; typing in it
/// asks again with the new word.
#[test]
fn completion_popup() {
    let Some(mut r) = Rig::new("SELECT * FROM cu") else { return };
    let asked = r.key(NamedKey::Space, CTRL);
    assert_eq!(asked, Reply::Action(EditorAction::Complete { word: "cu".into(), start: 14, explicit: true }));
    let items = vec![CompletionItem::new("customer", "table"), CompletionItem::new("customers", "table"), CompletionItem::new("cupboard", "view")];
    r.ed.open_completion(items.clone().into());
    r.draw();
    assert!(r.ed.completion_open());
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowUp, NONE);
    assert_eq!(r.ed.completion().unwrap().1, 1);
    // Typing goes into the text and asks again.
    assert_eq!(r.type_str("s"), Reply::Action(EditorAction::Complete { word: "cus".into(), start: 14, explicit: false }));
    r.ed.open_completion(items[..2].to_vec().into());
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.key(NamedKey::Enter, NONE), Reply::Action(EditorAction::Completed(1)));
    assert_eq!(r.ed.text(), "SELECT * FROM customers");
    assert!(!r.ed.completion_open());
    // One undo step takes the completion back.
    r.send(Input::chord("z", CTRL));
    assert_eq!(r.ed.text(), "SELECT * FROM cus");
    // Esc closes; a caret move out of the word closes; deleting the word closes.
    let end = r.ed.field().end();
    r.ed.field_mut().set_cursor(end);
    r.ed.open_completion(items.clone().into());
    r.key(NamedKey::Escape, NONE);
    assert!(!r.ed.completion_open());
    r.ed.open_completion(items.clone().into());
    r.key(NamedKey::Home, NONE);
    assert!(!r.ed.completion_open());
    r.key(NamedKey::End, NONE);
    r.ed.open_completion(items.clone().into());
    for _ in 0..3 {
        r.key(NamedKey::Backspace, NONE);
    }
    assert!(!r.ed.completion_open());
    // A click on an item accepts it.
    r.ed.set_text("SELECT cu");
    r.ed.open_completion(items.into());
    r.draw();
    let row = r.ed.popup.as_ref().unwrap().rows.row_rect(2);
    let (x, y) = ((row.x + 10) as f64, (row.y + row.h / 2) as f64);
    assert_eq!(r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE }), Reply::Action(EditorAction::Completed(2)));
    assert_eq!(r.ed.text(), "SELECT cupboard");
    // An item may insert other text than it shows: a name that needs quotes.
    r.ed.set_text("SELECT * FROM Ord");
    let end = r.ed.field().end();
    r.ed.field_mut().set_cursor(end);
    r.ed.open_completion(vec![CompletionItem::new("Order Lines", "table").with_insert("\"Order Lines\"")].into());
    assert_eq!(r.key(NamedKey::Tab, NONE), Reply::Action(EditorAction::Completed(0)));
    assert_eq!(r.ed.text(), "SELECT * FROM \"Order Lines\"");
}

/// The part of each item the word has typed shows in the accent colour, also when the word
/// opens a quoted name: SQL's `"`, `` ` `` and `[`, KQL's `['`, `["` and `[@'`.
#[test]
fn the_typed_part_of_an_item_is_marked() {
    assert_eq!(completion::typed_marks("ord", "Orders"), [0, 1, 2]);
    assert_eq!(completion::typed_marks("x", "Orders"), [0usize; 0]);
    assert_eq!(completion::typed_marks("\"Ord", "Order Lines"), [0, 1, 2]);
    assert_eq!(completion::typed_marks("[Ord", "Order Lines"), [0, 1, 2]);
    assert_eq!(completion::typed_marks("`Ord", "Order Lines"), [0, 1, 2]);
    assert_eq!(completion::typed_marks("['My", "My col"), [0, 1]);
    assert_eq!(completion::typed_marks("[\"My", "My col"), [0, 1]);
    assert_eq!(completion::typed_marks("[@'My", "My col"), [0, 1]);
}

/// With 10,000 lines, a keystroke shapes and lexes only a line or two, and a frame shapes only
/// what shows.
#[test]
fn large_texts_stay_cheap() {
    let src: String = (0..10_000).map(|i| format!("SELECT col_{i}, 'v{i}' FROM t{} WHERE id = {i};\n", i % 7)).collect();
    let Some(mut r) = Rig::new(&src) else { return };
    assert_eq!(r.ed.field().line_count(), 10_001);
    let shaped = r.ed.field().lines_shaped();
    let visible = 500 / r.ed.field().line_height() as u64 + 2;
    assert!(shaped <= 2 * visible, "{shaped} shaped for a screen");
    r.ed.field_mut().set_cursor(Pos::new(5_000, 6));
    r.draw();
    let (shaped, lexed) = (r.ed.field().lines_shaped(), r.lexed.get());
    r.type_str("x");
    assert_eq!(r.lexed.get() - lexed, 1);
    assert!(r.ed.field().lines_shaped() - shaped <= 1, "only the line typed in");
    // A page down shapes the new page's lines, not the text.
    let shaped = r.ed.field().lines_shaped();
    r.key(NamedKey::PageDown, NONE);
    assert!(r.ed.field().lines_shaped() - shaped <= visible + 2);
}

/// The wheel glides to whole lines and the frames stop when it arrives; dragging the
/// scrollbar's thumb to the bottom shows the last line.
#[test]
fn glide_and_scrollbar() {
    let src: String = (0..500).map(|i| format!("line {i}\n")).collect();
    let Some(mut r) = Rig::new(&src) else { return };
    r.ed.field_mut().set_cursor(Pos::new(0, 0));
    r.draw();
    let t0 = Instant::now();
    let mut ui = Ui { text: &mut r.text, theme: &r.theme, scale: 1.0, now: t0, glide: true };
    r.ed.handle(&mut ui, &mut r.host, &Input::PointerMove { x: 300.0, y: 200.0 });
    r.ed.handle(&mut ui, &mut r.host, &Input::WheelLines { x: 0.0, y: -2.0, mods: NONE });
    assert!(r.ed.animating());
    assert_eq!(r.ed.field().scroll().1, 0, "nothing moved yet");
    assert!(r.ed.animate(t0 + crate::glide::GLIDE / 4));
    let mid = r.ed.field().scroll().1;
    assert!(!r.ed.animate(t0 + crate::glide::GLIDE));
    let lh = r.ed.field().line_height() as i64;
    assert!(mid > 0 && mid < 6 * lh, "{mid}");
    assert_eq!(r.ed.field().scroll().1, 6 * lh);
    r.draw();
    let bar = r.ed.field().scrollbar().expect("500 lines scroll");
    let (x, y) = ((bar.thumb.x + 2) as f64, (bar.thumb.y + 2) as f64);
    r.send(Input::PointerMove { x, y });
    assert!(r.ed.field().scrollbar_active());
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x, y: 2000.0 });
    r.send(Input::Release { x, y: 2000.0, button: MouseButton::Left });
    let last = r.ed.field().line_count() - 1;
    assert!(r.ed.field().line_top(last) + lh as i32 <= 500, "the last line shows");
    assert_eq!(r.ed.field().cursor(), Pos::new(0, 0), "the thumb leaves the caret where it was");
}

/// Ctrl+/ with the popup open closes it (bug B19): the popup's word start was taken before the
/// comment moved the text, so Enter wrote over the wrong text, and a start left inside a
/// character took the next draw down.
#[test]
fn comment_toggle_closes_the_popup() {
    let items = vec![CompletionItem::new("customer", "table")];
    let Some(mut r) = Rig::new("SELECT cu") else { return };
    r.ed.open_completion(items.clone().into());
    r.draw();
    r.send(Input::chord("/", CTRL));
    assert!(!r.ed.completion_open());
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.ed.text(), "-- SELECT cu\n", "Enter breaks the line, it accepts nothing");
    // Taking the comment out moves "cuää" three bytes left, so the old start lies inside "ä".
    let Some(mut r) = Rig::new("-- x cuää") else { return };
    r.ed.field_mut().set_cursor(Pos::new(0, 7));
    r.ed.open_completion(items.clone().into());
    r.draw();
    r.send(Input::chord("/", CTRL));
    assert_eq!(r.ed.text(), "x cuää");
    assert!(!r.ed.completion_open());
    // Indenting moves the word too. In the popup Tab accepts, so only a caller indents.
    let Some(mut r) = Rig::new("SELECT cu") else { return };
    r.ed.open_completion(items.into());
    r.ed.indent(false);
    assert_eq!(r.ed.text(), "    SELECT cu");
    assert!(!r.ed.completion_open());
}

/// Undo or redo with the popup open closes it (bug B20): undoing an unindent puts the word two
/// bytes further on, and the popup's old start fell inside "€".
#[test]
fn undo_and_redo_close_the_popup() {
    let items = vec![CompletionItem::new("abc", "column")];
    let Some(mut r) = Rig::new("  €ab") else { return };
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::Tab, SHIFT);
    assert_eq!(r.ed.text(), "€ab");
    assert_eq!(r.key(NamedKey::Space, CTRL), Reply::Action(EditorAction::Complete { word: "ab".into(), start: 3, explicit: true }));
    r.ed.open_completion(items.clone().into());
    r.draw();
    r.send(Input::chord("z", CTRL));
    assert_eq!(r.ed.text(), "  €ab");
    assert!(!r.ed.completion_open());
    r.key(NamedKey::Space, CTRL);
    r.ed.open_completion(items.into());
    r.send(Input::chord("z", CTRL | SHIFT));
    assert_eq!(r.ed.text(), "€ab");
    assert!(!r.ed.completion_open());
}

/// A popup whose start no longer fits the text (the caller edited the field directly) is drawn
/// and accepted from the nearest character boundary, never sliced inside a character.
#[test]
fn a_stale_popup_start_is_clamped() {
    let Some(mut r) = Rig::new("SELECT cuä") else { return };
    r.ed.open_completion(vec![CompletionItem::new("customer", "table")].into());
    r.ed.popup.as_mut().unwrap().start = Pos::new(0, 10);
    r.draw();
    r.ed.popup.as_mut().unwrap().start = Pos::new(3, 40);
    r.draw();
    r.ed.popup.as_mut().unwrap().start = Pos::new(0, 10);
    assert_eq!(r.key(NamedKey::Enter, NONE), Reply::Action(EditorAction::Completed(0)));
    assert_eq!(r.ed.text(), "SELECT cucustomer");
}

/// Accepting replaces the whole word the caret is in, the part after the caret too (bug B73),
/// or the range the caller gave: a quoted name with its closing quote. The end stays with the
/// word while typing at the caret, and at the end of a word nothing after it goes.
#[test]
fn accepting_replaces_the_rest_of_the_word() {
    let items = vec![CompletionItem::new("orders", "table")];
    let Some(mut r) = Rig::new("SELECT * FROM orders o") else { return };
    r.ed.field_mut().set_cursor(Pos::new(0, 17));
    r.ed.open_completion(items.clone().into());
    assert_eq!(r.key(NamedKey::Enter, NONE), Reply::Action(EditorAction::Completed(0)));
    assert_eq!(r.ed.text(), "SELECT * FROM orders o");
    assert_eq!(r.ed.field().cursor(), Pos::new(0, 20));
    // Before a dot.
    r.ed.set_text("SELECT ord.id");
    r.ed.field_mut().set_cursor(Pos::new(0, 10));
    r.ed.open_completion(items.clone().into());
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.ed.text(), "SELECT orders.id");
    // Typed into: `or|s` becomes `ord|s`, and all of it is replaced.
    r.ed.set_text("SELECT * FROM ors o");
    r.ed.field_mut().set_cursor(Pos::new(0, 16));
    r.ed.open_completion(items.into());
    assert!(matches!(r.type_str("d"), Reply::Action(EditorAction::Complete { .. })));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.ed.text(), "SELECT * FROM orders o");
    // The caller's range, with the caret before the closing quote.
    r.ed.set_text("SELECT * FROM \"Order Li\" l");
    r.ed.field_mut().set_cursor(Pos::new(0, 23));
    let items = vec![CompletionItem::new("Order Lines", "table").with_insert("\"Order Lines\"")];
    r.ed.open_completion(Offer { items, header: None, replace: Some(Pos::new(0, 14)..Pos::new(0, 24)) });
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.ed.text(), "SELECT * FROM \"Order Lines\" l");
    assert_eq!(r.ed.field().cursor(), Pos::new(0, 27));
}

/// An offer opens the popup in one step, with its header over the items; one without items
/// closes it, header and all. A range that does not fit the caret's line leaves the identifier
/// at the caret to be replaced.
#[test]
fn an_offer_opens_the_popup_in_one_step() {
    let Some(mut r) = Rig::new("SELECT o.") else { return };
    let items = vec![CompletionItem::new("id", "int"), CompletionItem::new("total", "numeric")];
    r.ed.open_completion(items.clone().into());
    r.draw();
    let bare = r.ed.popup.as_ref().unwrap().rows.row_rect(0).y;
    let header = CompletionHeader { icon: Icon::Table, title: "orders".into(), note: "as o".into(), count: "2 columns".into() };
    r.ed.open_completion(Offer { items, header: Some(header.clone()), replace: None });
    r.draw();
    assert!(r.ed.popup.as_ref().unwrap().rows.row_rect(0).y > bare, "the header sits over the rows");
    r.ed.open_completion(Offer { items: Vec::new(), header: Some(header), replace: None });
    assert!(!r.ed.completion_open());
    // From another line, to before the caret: neither end fits.
    r.ed.set_text("SELECT cu x");
    r.ed.field_mut().set_cursor(Pos::new(0, 9));
    r.ed.open_completion(Offer { items: vec![CompletionItem::new("customer", "table")], header: None, replace: Some(Pos::new(1, 0)..Pos::new(0, 8)) });
    assert_eq!(r.key(NamedKey::Enter, NONE), Reply::Action(EditorAction::Completed(0)));
    assert_eq!(r.ed.text(), "SELECT customer x");
}

/// Random keys, input method events and Ctrl+Space answered with items, over text with
/// multibyte characters and quotes: nothing panics, and an open popup's start is always a
/// character boundary at or before the caret on the caret's line, and its end one at or after
/// it. The review's fuzz run (bugs B19 and B20) hit a panic in 17 of 200 seeds.
#[test]
fn completion_survives_random_input() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let chars = ["a", "b", "_", "ä", "€", "😀", ".", " ", "\"", "x", "1"];
    let items = vec![CompletionItem::new("alpha", "table"), CompletionItem::new("\"Beta\"", "view"), CompletionItem::new("gämma", "column")];
    let texts = ["  €ab\n-- x cuää", "SELECT \"Or", "\u{a0}ä€ b\n\nc"];
    let Some(mut r) = Rig::new(texts[0]) else { return };
    r.host.clipboard = Some("ä\n  €".into());
    let mut open_steps = 0;
    for step in 0..1500 {
        if step % 150 == 0 {
            r.ed.set_text(texts[next(texts.len())]);
        }
        let input = match next(24) {
            0..=7 => Input::typed(chars[next(chars.len())]),
            8 => Input::named(NamedKey::Backspace, if next(4) == 0 { CTRL } else { NONE }),
            9 => Input::named(NamedKey::Delete, NONE),
            10 => {
                let keys = [NamedKey::ArrowLeft, NamedKey::ArrowRight, NamedKey::ArrowUp, NamedKey::ArrowDown, NamedKey::Home, NamedKey::End];
                Input::named(keys[next(keys.len())], if next(4) == 0 { SHIFT } else { NONE })
            }
            11 => Input::named(NamedKey::Enter, NONE),
            12 => Input::named(NamedKey::Tab, if next(2) == 0 { SHIFT } else { NONE }),
            13 => Input::chord("z", CTRL),
            14 => Input::chord(["z", "y"][next(2)], if next(2) == 0 { CTRL | SHIFT } else { CTRL }),
            15 => Input::chord("/", CTRL),
            16 => Input::chord(["a", "x", "v"][next(3)], CTRL),
            17 => Input::named(NamedKey::Escape, NONE),
            18 => Input::Ime(Ime::Preedit(chars[next(chars.len())].into(), None)),
            19 => Input::Ime(Ime::Commit(chars[next(chars.len())].into())),
            _ => {
                if let Reply::Action(EditorAction::Complete { .. }) = r.key(NamedKey::Space, CTRL) {
                    let c = r.ed.field().cursor();
                    if next(3) == 0 {
                        // From an opening quote past the closing one, as a quoted name is completed.
                        let line = r.ed.field().line(c.line);
                        let start = line[..c.index].rfind('"').unwrap_or(c.index);
                        let end = line[c.index..].find('"').map_or(c.index, |i| c.index + i + 1);
                        r.ed.open_completion(Offer { items: items.clone(), header: None, replace: Some(Pos::new(c.line, start)..Pos::new(c.line, end)) });
                    } else {
                        r.ed.open_completion(items.clone().into());
                    }
                    r.draw();
                }
                continue;
            }
        };
        // Drawn only while the popup shows, where the panics were: drawing every step would
        // take most of the time.
        let mut ui = Ui { text: &mut r.text, theme: &r.theme, scale: 1.0, now: Instant::now(), glide: false };
        r.ed.handle(&mut ui, &mut r.host, &input);
        if r.ed.completion_open() {
            r.draw();
        }
        if let Some(comp) = &r.ed.popup {
            let c = r.ed.field().cursor();
            let line = r.ed.field().line(comp.start.line);
            assert!(
                comp.start.line == c.line && comp.start.index <= c.index && line.is_char_boundary(comp.start.index),
                "step {step}: {:?} at {c:?} in {line:?}",
                comp.start
            );
            let end = comp.replaced(&r.ed.field).end;
            assert!(end.line == c.line && end.index >= c.index && line.is_char_boundary(end.index), "step {step}: end {end:?} at {c:?} in {line:?}");
            open_steps += 1;
        }
    }
    assert!(open_steps > 100, "the popup stayed open through only {open_steps} steps: the run tests too little");
}
