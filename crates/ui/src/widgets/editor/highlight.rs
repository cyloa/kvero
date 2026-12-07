//! Highlighting as the editor keeps it: spans of a few classes per line, with a state per line
//! a lexer may carry from line to line, shifted along as lines come and go; and the
//! [`Highlighter`], which relexes what an edit changed with a lexer that reads a line at a time.

use crate::theme::Theme;
use crate::widgets::textfield::{LineEdit, TextField};
use std::ops::Range;

/// What a stretch of code is, for its colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Class {
    #[default]
    Plain,
    Keyword,
    /// Type names and built-in functions.
    Type,
    Identifier,
    String,
    Number,
    Comment,
    Operator,
    Punctuation,
}

impl Class {
    /// The class's colour in `t`; `None` for the text colour. Each is a syntax token of the
    /// theme, which reads on the editor, its current line and the error line.
    pub fn color(self, t: &Theme) -> Option<u32> {
        match self {
            Class::Plain | Class::Identifier => None,
            Class::Keyword => Some(t.kw),
            Class::Type | Class::Operator => Some(t.func),
            Class::String => Some(t.string),
            Class::Number => Some(t.num),
            Class::Comment => Some(t.comment),
            Class::Punctuation => Some(t.punct),
        }
    }
}

/// A highlighted stretch of a line, in bytes of the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub class: Class,
}

/// The spans of every line, and per line a state the lexer may keep (what it needs to know at
/// the start of the next line; `UNKNOWN` until it says).
#[derive(Clone, Debug, Default)]
pub struct Highlights {
    spans: Vec<Vec<Span>>,
    states: Vec<u32>,
}

impl Highlights {
    /// The state of a line not highlighted since it changed.
    pub const UNKNOWN: u32 = u32::MAX;

    /// Sets line `line`'s spans and the state at its end.
    pub fn set(&mut self, line: usize, state: u32, spans: &[Span]) {
        if line >= self.spans.len() {
            self.spans.resize_with(line + 1, Vec::new);
            self.states.resize(line + 1, Self::UNKNOWN);
        }
        self.spans[line].clear();
        self.spans[line].extend_from_slice(spans);
        self.states[line] = state;
    }

    /// The state at the end of line `line` as last set; `UNKNOWN` if it changed since.
    pub fn state(&self, line: usize) -> u32 {
        self.states.get(line).copied().unwrap_or(Self::UNKNOWN)
    }

    pub fn spans(&self, line: usize) -> &[Span] {
        self.spans.get(line).map_or(&[], Vec::as_slice)
    }

    /// Lines `start..start + removed` became `inserted` lines, not highlighted yet. The last of
    /// them keeps the state the last line replaced ended in: where the text after them starts
    /// in the same state as before, relexing can stop.
    pub(super) fn splice(&mut self, e: LineEdit) {
        let end = (e.start + e.removed).min(self.spans.len());
        let start = e.start.min(end);
        let last = if end > start { self.states[end - 1] } else { Self::UNKNOWN };
        self.spans.splice(start..end, std::iter::repeat_with(Vec::new).take(e.inserted));
        self.states.splice(start..end, std::iter::repeat_n(Self::UNKNOWN, e.inserted));
        if e.inserted > 0 && start + e.inserted <= self.states.len() {
            self.states[start + e.inserted - 1] = last;
        }
    }

    pub(super) fn clear(&mut self) {
        self.spans.clear();
        self.states.clear();
    }
}

/// A lexer that reads one line at a time, given the state the line before ended in (0 before
/// the first line), and returns the state its line ends in. This is what a caller supplies to
/// highlight a language.
pub trait LineLexer {
    fn lex(&mut self, line: &str, state: u32, out: &mut Vec<Span>) -> u32;
}

/// The editor's highlighting from a [`LineLexer`]: relexes the edited lines and goes on until
/// a line ends in the same state as before the edit.
pub struct Highlighter {
    lexer: Box<dyn LineLexer>,
    scratch: Vec<Span>,
}

impl Highlighter {
    pub fn new(lexer: impl LineLexer + 'static) -> Highlighter {
        Highlighter { lexer: Box::new(lexer), scratch: Vec::new() }
    }

    /// Lines `edited` of `text` changed (indices in the text as it is now; after a new text,
    /// all of them). Writes the spans of those lines, and of as many following lines as the
    /// change affects, to `out`.
    pub(super) fn highlight(&mut self, text: &TextField, edited: Range<usize>, out: &mut Highlights) {
        let n = text.line_count();
        let mut line = edited.start.min(n);
        let mut state = if line == 0 { 0 } else { out.state(line - 1) };
        if state == Highlights::UNKNOWN {
            // The line before was never lexed (a caller changed the lines another way): from the top.
            line = 0;
            state = 0;
        }
        while line < n {
            let before = out.state(line);
            self.scratch.clear();
            state = self.lexer.lex(text.line(line), state, &mut self.scratch);
            out.set(line, state, &self.scratch);
            line += 1;
            if line >= edited.end && state == before {
                break;
            }
        }
    }
}
