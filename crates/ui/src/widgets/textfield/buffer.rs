//! The text: its lines in a cosmic-text `Buffer` behind an `Editor`, used for its line storage
//! and its change tracking only; places in it; the edits every other part goes through, the
//! clipboard, and caret motion within the text.

use super::words::{next_grapheme, prev_grapheme, word_left, word_right};
use super::{LineEdit, Mode, Pos, TextField};
use crate::widgets::Host;
use cosmic_text::{Attrs, AttrsList, Buffer, BufferLine, BufferRef, Cursor, Edit, Editor, LineEnding, Shaping};
use std::borrow::Cow;

pub(super) fn buffer<'a>(ed: &'a Editor<'static>) -> &'a Buffer {
    match ed.buffer_ref() {
        BufferRef::Owned(b) => b,
        BufferRef::Borrowed(b) => b,
        BufferRef::Arc(b) => b,
    }
}

fn cur(p: Pos) -> Cursor {
    Cursor::new(p.line, p.index)
}

/// Line breaks as `\n` only.
pub(super) fn normalize(s: &str) -> Cow<'_, str> {
    if s.contains('\r') { Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n")) } else { Cow::Borrowed(s) }
}

impl TextField {
    /// `s` as the field takes it: line breaks as `\n`, and as spaces in a single-line field.
    fn fold<'a>(&self, s: &'a str) -> Cow<'a, str> {
        let s = normalize(s);
        if self.mode == Mode::SingleLine && s.contains('\n') { Cow::Owned(s.replace('\n', " ")) } else { s }
    }

    /// Replaces the whole text and forgets the undo history; the caret goes to the end. A
    /// single-line field gets line breaks as spaces.
    pub fn set_text(&mut self, s: &str) {
        self.close_step();
        let s = self.fold(s);
        let parts: Vec<&str> = s.split('\n').collect();
        let n = parts.len();
        let removed = self.line_count();
        let attrs = AttrsList::new(&Attrs::new());
        let lines = parts
            .into_iter()
            .enumerate()
            .map(|(k, p)| BufferLine::new(p, if k + 1 < n { LineEnding::Lf } else { LineEnding::None }, attrs.clone(), Shaping::Advanced))
            .collect();
        self.ed.with_buffer_mut(|b| b.lines = lines);
        self.undo.clear();
        self.redo.clear();
        self.preedit = None;
        self.widest = 0.0;
        self.line_edits.push(LineEdit { start: 0, removed, inserted: n });
        self.version += 1;
        let end = self.end();
        self.cursor = end;
        self.anchor = end;
        self.scroll.reset();
        self.reveal_pending = true;
    }

    /// The whole text, lines joined by `\n`.
    pub fn text(&self) -> String {
        let lines = &buffer(&self.ed).lines;
        let mut out = String::with_capacity(lines.iter().map(|l| l.text().len() + 1).sum());
        for (i, l) in lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(l.text());
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.line_count() == 1 && self.line(0).is_empty()
    }

    pub fn line_count(&self) -> usize {
        buffer(&self.ed).lines.len().max(1)
    }

    /// Line `i`'s text, without its line break; empty past the end.
    pub fn line(&self, i: usize) -> &str {
        buffer(&self.ed).lines.get(i).map_or("", |l| l.text())
    }

    /// Changes with every edit.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The lines edits replaced since the last call, in order.
    pub(crate) fn take_line_edits(&mut self) -> Vec<LineEdit> {
        std::mem::take(&mut self.line_edits)
    }

    /// The end of the text.
    pub fn end(&self) -> Pos {
        let last = self.line_count() - 1;
        Pos::new(last, self.line(last).len())
    }

    /// The byte offset of `p` in [`TextField::text`].
    pub fn offset_of(&self, p: Pos) -> usize {
        let lines = &buffer(&self.ed).lines;
        lines.iter().take(p.line).map(|l| l.text().len() + 1).sum::<usize>() + p.index
    }

    /// The place of byte offset `o` of [`TextField::text`] (clamped to the text).
    pub fn pos_of(&self, o: usize) -> Pos {
        let mut left = o;
        for (i, l) in buffer(&self.ed).lines.iter().enumerate() {
            let len = l.text().len();
            if left <= len {
                let mut idx = left;
                while !l.text().is_char_boundary(idx) {
                    idx -= 1;
                }
                return Pos::new(i, idx);
            }
            left -= len + 1;
        }
        self.end()
    }

    /// `p` moved into the text: onto its last line at most, to the line's end at most, and back
    /// to the start of the character it falls inside.
    pub(crate) fn clamp(&self, p: Pos) -> Pos {
        let line = p.line.min(self.line_count() - 1);
        let t = self.line(line);
        let mut index = p.index.min(t.len());
        while !t.is_char_boundary(index) {
            index -= 1;
        }
        Pos::new(line, index)
    }

    // ----- editing -----------------------------------------------------------------------

    /// Inserts `s` at `at` and returns where it ends, within the undo step under way: every
    /// insert goes through here, the editor's indenting and commenting too (see
    /// [`TextField::edit_lines`]).
    pub(crate) fn raw_insert(&mut self, at: Pos, s: &str) -> Pos {
        if s.is_empty() {
            return at;
        }
        self.forget_run(at.line);
        let end = self.ed.insert_at(cur(at), s, None);
        self.line_edits.push(LineEdit { start: at.line, removed: 1, inserted: end.line - at.line + 1 });
        self.version += 1;
        Pos::new(end.line, end.index)
    }

    /// Deletes the text from `a` to `b`, within the undo step under way, as every delete does.
    pub(crate) fn raw_delete(&mut self, a: Pos, b: Pos) {
        if a >= b {
            return;
        }
        for line in a.line..=b.line {
            self.forget_run(line);
        }
        self.ed.delete_range(cur(a), cur(b));
        self.line_edits.push(LineEdit { start: a.line, removed: b.line - a.line + 1, inserted: 1 });
        self.version += 1;
    }

    /// Puts `s` in place of the selection (or at the caret), the caret after it. Not a step of
    /// its own: callers decide.
    pub(super) fn replace_selection(&mut self, s: &str) {
        let s = self.fold(s);
        if let Some((a, b)) = self.selection() {
            self.raw_delete(a, b);
            self.cursor = a;
        }
        let end = self.raw_insert(self.cursor, &s);
        self.cursor = end;
        self.anchor = end;
        self.goal_x = None;
    }

    /// Inserts `s` at the caret (replacing the selection) as one undo step.
    pub fn insert(&mut self, s: &str) {
        self.preedit = None;
        self.step(|f| f.replace_selection(s));
    }

    /// Replaces the text from `a` to `b` with `s` as one undo step, the caret after it.
    pub fn replace(&mut self, a: Pos, b: Pos, s: &str) {
        let (a, b) = (self.clamp(a), self.clamp(b));
        self.step(|f| {
            f.anchor = a.min(b);
            f.cursor = a.max(b);
            f.replace_selection(s);
        });
    }

    /// Edits lines as one undo step: `f` gets the field and does raw edits through
    /// [`TextField::raw_insert`] and [`TextField::raw_delete`]. The editor's indenting and
    /// commenting go through here.
    pub(crate) fn edit_lines(&mut self, f: impl FnOnce(&mut TextField)) {
        self.preedit = None;
        self.step(f);
    }

    /// Sets caret and anchor without ending the open step (for edits that move them).
    pub(crate) fn place(&mut self, anchor: Pos, cursor: Pos) {
        self.anchor = self.clamp(anchor);
        self.cursor = self.clamp(cursor);
    }

    pub(super) fn copy(&mut self, host: &mut dyn Host) {
        if self.password {
            return;
        }
        if let Some(s) = self.selected_text()
            && let Err(e) = host.copy_text(&s)
        {
            // The field has nowhere to say it: the host passes it on to the application.
            host.copy_failed(&e);
        }
    }

    /// Cut: the selection goes only once it is on the clipboard, so a failed copy loses nothing.
    pub(super) fn cut(&mut self, host: &mut dyn Host) {
        if self.password {
            return;
        }
        if let Some(s) = self.selected_text() {
            match host.copy_text(&s) {
                Ok(()) => _ = self.delete_selection_step(),
                Err(e) => host.copy_failed(&e),
            }
        }
    }

    pub(super) fn paste(&mut self, host: &mut dyn Host) {
        let Some(s) = host.paste_text() else { return };
        // A single line takes the first line: a password or a host name, not a paragraph.
        let s = if self.mode == Mode::SingleLine { normalize(&s).split('\n').next().unwrap_or("").to_string() } else { s };
        if !s.is_empty() || self.selection().is_some() {
            self.insert(&s);
        }
    }

    // ----- motion ------------------------------------------------------------------------

    /// Moves the caret to `to`; with `extend` the anchor stays.
    pub(super) fn go(&mut self, to: Pos, extend: bool) {
        self.close_step();
        self.cursor = self.clamp(to);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub(super) fn left_of(&self, p: Pos, word: bool) -> Pos {
        if p.index == 0 {
            return if p.line > 0 { Pos::new(p.line - 1, self.line(p.line - 1).len()) } else { p };
        }
        let t = self.line(p.line);
        Pos::new(p.line, if word { word_left(t, p.index) } else { prev_grapheme(t, p.index) })
    }

    pub(super) fn right_of(&self, p: Pos, word: bool) -> Pos {
        let t = self.line(p.line);
        if p.index >= t.len() {
            return if p.line + 1 < self.line_count() { Pos::new(p.line + 1, 0) } else { p };
        }
        Pos::new(p.line, if word { word_right(t, p.index) } else { next_grapheme(t, p.index) })
    }

    /// Home: to the first non-blank of the line, or from there to its start.
    pub(super) fn home_of(&self, p: Pos) -> Pos {
        let t = self.line(p.line);
        let first = t.len() - t.trim_start().len();
        Pos::new(p.line, if p.index == first || self.mode == Mode::SingleLine { 0 } else { first })
    }
}
