//! Undo and redo on cosmic-text's `start_change`/`finish_change`/`apply_change`, and the edits
//! that gather into steps: typing is gathered into word-sized steps (a new step starts with
//! whatever follows whitespace, and with a word that follows punctuation), runs of Backspace or
//! of Delete into one step each, and everything else is a step of its own. Moving the caret
//! ends a step.

use super::words::{Class, class};
use super::{LineEdit, Pos, TextField};
use cosmic_text::{Change, Edit};

/// Undo steps kept at most.
const MAX_UNDO: usize = 1000;

/// One undo step: the change and the caret and anchor before and after it.
#[derive(Clone, Debug)]
pub(super) struct Step {
    change: Change,
    before: (Pos, Pos),
    after: (Pos, Pos),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Typing, and the class of the last character typed.
    Type(Class),
    Backspace,
    Delete,
}

/// The step that typing or deleting keeps adding to: its change stays open in the editor
/// until something else happens.
#[derive(Clone, Copy, Debug)]
pub(super) struct Open {
    kind: Kind,
    /// Where the caret is after the last edit: typing on from there adds to the step.
    at: Pos,
    before: (Pos, Pos),
}

impl TextField {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() || self.open.is_some()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn push_step(&mut self, step: Step) {
        if step.change.items.is_empty() {
            return;
        }
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(step);
        self.redo.clear();
    }

    /// Ends the step typing or deleting keeps open.
    pub(super) fn close_step(&mut self) {
        if let Some(o) = self.open.take()
            && let Some(change) = self.ed.finish_change()
        {
            self.push_step(Step { change, before: o.before, after: (o.at, o.at) });
        }
    }

    fn open_step(&mut self, kind: Kind) {
        self.close_step();
        // Something new is done: what was undone cannot come back.
        self.redo.clear();
        self.ed.start_change();
        self.open = Some(Open { kind, at: self.cursor, before: (self.cursor, self.anchor) });
    }

    /// Runs `f` as one undo step of its own.
    pub(super) fn step(&mut self, f: impl FnOnce(&mut TextField)) {
        self.close_step();
        let before = (self.cursor, self.anchor);
        self.ed.start_change();
        f(self);
        if let Some(change) = self.ed.finish_change() {
            let after = (self.cursor, self.anchor);
            self.push_step(Step { change, before, after });
        }
    }

    /// Records the lines `change` replaces when applied, and lets go of their runs.
    fn note_change(&mut self, change: &Change) {
        for item in &change.items {
            let e = if item.insert {
                LineEdit { start: item.start.line, removed: 1, inserted: 1 + item.text.matches('\n').count() }
            } else {
                LineEdit { start: item.start.line, removed: item.end.line - item.start.line + 1, inserted: 1 }
            };
            for line in e.start..e.start + e.removed {
                self.forget_run(line);
            }
            self.line_edits.push(e);
        }
    }

    /// Takes back the last step. Whether there was one.
    pub fn undo(&mut self) -> bool {
        self.close_step();
        self.preedit = None;
        let Some(step) = self.undo.pop() else { return false };
        let mut back = step.change.clone();
        back.reverse();
        self.note_change(&back);
        self.ed.apply_change(&back);
        (self.cursor, self.anchor) = (self.clamp(step.before.0), self.clamp(step.before.1));
        self.redo.push(step);
        self.version += 1;
        self.goal_x = None;
        true
    }

    /// Does again the last step undone. Whether there was one.
    pub fn redo(&mut self) -> bool {
        self.close_step();
        self.preedit = None;
        let Some(step) = self.redo.pop() else { return false };
        self.note_change(&step.change);
        self.ed.apply_change(&step.change);
        (self.cursor, self.anchor) = (self.clamp(step.after.0), self.clamp(step.after.1));
        self.undo.push(step);
        self.version += 1;
        self.goal_x = None;
        true
    }

    /// Typed text: added to the open typing step unless it starts a new token (anything after
    /// whitespace, a word after punctuation), or the caret moved, or text is selected.
    pub(super) fn type_text(&mut self, s: &str) {
        let Some(first) = s.chars().next() else { return };
        let k = class(first);
        let starts_token = |prev: Class| (prev == Class::Space && k != Class::Space) || (prev == Class::Other && k == Class::Word);
        let joins = self.selection().is_none()
            && !s.contains('\n')
            && self.open.is_some_and(|o| o.at == self.cursor && matches!(o.kind, Kind::Type(prev) if !starts_token(prev)));
        if !joins {
            self.open_step(Kind::Type(k));
        }
        self.replace_selection(s);
        if let Some(o) = &mut self.open {
            o.at = self.cursor;
            o.kind = Kind::Type(s.chars().next_back().map_or(k, class));
        }
    }

    pub(super) fn delete_selection_step(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        self.step(|f| {
            f.raw_delete(a, b);
            f.cursor = a;
            f.anchor = a;
        });
        true
    }

    /// Backspace: the selection, else the grapheme (with `word`, the word) before the caret, or
    /// the line break.
    pub(super) fn backspace(&mut self, word: bool) {
        if self.delete_selection_step() {
            return;
        }
        let c = self.cursor;
        let from = self.left_of(c, word);
        if from == c {
            return;
        }
        if !self.open.is_some_and(|o| o.kind == Kind::Backspace && o.at == c) {
            self.open_step(Kind::Backspace);
        }
        self.raw_delete(from, c);
        self.cursor = from;
        self.anchor = from;
        if let Some(o) = &mut self.open {
            o.at = from;
        }
    }

    /// Delete: the selection, else the grapheme (word) after the caret, or the line break.
    pub(super) fn delete_forward(&mut self, word: bool) {
        if self.delete_selection_step() {
            return;
        }
        let c = self.cursor;
        let to = self.right_of(c, word);
        if to == c {
            return;
        }
        if !self.open.is_some_and(|o| o.kind == Kind::Delete && o.at == c) {
            self.open_step(Kind::Delete);
        }
        self.raw_delete(c, to);
        self.anchor = c;
    }
}
