//! The multi-line code editor: a [`TextField`] in multi-line mode with a line-number gutter, a
//! tint on the caret's line, glide scrolling, highlighting the caller supplies, auto-indent,
//! Tab and Shift+Tab over selected lines, a line comment toggle, an error marker, a quiet mark
//! in the gutter beside the lines of a statement the caller names (where a result came from),
//! and a completion popup whose items the caller supplies. Lines are not wrapped: one that goes
//! on past an edge fades out there.
//!
//! It knows no language. Highlighting comes from a [`Highlighter`] made of the caller's
//! [`LineLexer`], which reads a line at a time with a state carried from line to line: after
//! every edit the highlighter relexes the lines the edit changed, and as many after them as the
//! change carries on to (an opened string or comment), and stops where a line ends in the state
//! it ended in before. It writes spans of a few classes ([`Class`]) into [`Highlights`], which
//! the editor keeps per line and shifts along as lines come and go.
//!
//! Completion is asked for with [`EditorAction::Complete`] and answered with
//! [`Editor::open_completion`]; the popup's keys and its life are described in `completion`.
//!
//! Only lines on screen are shaped and drawn, and an edit relexes from its line to the next
//! stable one, so the editor stays fast with large scripts (see `docs/dev/measurements.md`).
//!
//! The editor follows the field's version: at the top of every draw and input it catches up
//! with the edits made since, its own and those made through [`Editor::field_mut`] alike. So
//! there is no edit path that leaves the highlighting behind, and an error or source mark lasts
//! exactly until the text changes.
//!
//! The highlighting types are in `highlight`, the completion popup in `completion`.

mod completion;
mod highlight;

pub use completion::{CompletionHeader, CompletionItem, Offer};
pub use highlight::{Class, Highlighter, Highlights, LineLexer, Span};

use super::textfield::{Deco, FieldAction, Mode, Pos, TextField};
use super::{Host, Input, KeyInput, Reply, Ui, chip, cut_to, visible_rows};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{ACCENT_LINE, CHIP_PAD_X, EDITOR_LINE};
use crate::text::{Face, Run, TAB_COLS};
use crate::theme::Swatch;
use crate::window::{CursorIcon, Key, NamedKey};
use completion::{Pointer, Popup};
use std::borrow::Cow;
use std::ops::Range;
use std::time::Instant;

/// Logical sizes: the gutter's least width, the room it keeps besides the digits of the line
/// numbers (`NUMBER_END` of it right of them), the room over the first line, and between the
/// gutter and the text.
const GUTTER_MIN: f32 = 48.0;
const GUTTER_ROOM: f32 = 24.0;
const NUMBER_END: f32 = 14.0;
const TEXT_TOP: f32 = 6.0;
const TEXT_GAP: f32 = 10.0;

/// The error's chip after its line, in logical pixels: how far after the line's end it starts,
/// the room it keeps from the text's right edge, and the least room it shows in; and the face
/// of its message. It is a [`chip`] in the error's colours.
const ERROR_GAP: f32 = 16.0;
const ERROR_MARGIN: f32 = 4.0;
const ERROR_MIN_WIDTH: f32 = 24.0;
const ERROR_FACE: Face = Face::Small;

/// What the editor tells its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorAction {
    /// The text changed.
    Changed,
    /// Items are wanted for completing `word`, which starts at byte `start` of the text and ends
    /// at the caret. `explicit` when asked for with Ctrl+Space, not while typing in an open popup.
    Complete { word: String, start: usize, explicit: bool },
    /// The item at this index was put in place of the word.
    Completed(usize),
}

/// An error shown in the text: a wavy underline and the message after the line.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ErrorMark {
    start: Pos,
    end: Pos,
    message: String,
}

pub struct Editor {
    field: TextField,
    /// The field's version the highlights and marks were last brought up to.
    seen_version: u64,
    highlighter: Option<Highlighter>,
    highlights: Highlights,
    comment: String,
    error: Option<ErrorMark>,
    /// The bytes marked in the gutter, and the lines they cover.
    source: Option<(Range<usize>, Range<usize>)>,
    popup: Option<Popup>,
    rect: Rect,
    gutter_w: i32,
    digits: Run,
}

impl Default for Editor {
    fn default() -> Self {
        Editor::new()
    }
}

impl Editor {
    pub fn new() -> Editor {
        let mut field = TextField::new(Mode::MultiLine);
        field.set_face(Face::Mono);
        Editor {
            seen_version: field.version(),
            field,
            highlighter: None,
            highlights: Highlights::default(),
            comment: "-- ".into(),
            error: None,
            source: None,
            popup: None,
            rect: Rect::default(),
            gutter_w: 0,
            digits: Run::default(),
        }
    }

    /// The text field underneath: text, caret, selection, undo.
    pub fn field(&self) -> &TextField {
        &self.field
    }

    /// The text field underneath, to change: the editor catches up with what is done to it at
    /// the next draw or input (see the module).
    pub fn field_mut(&mut self) -> &mut TextField {
        &mut self.field
    }

    pub fn text(&self) -> String {
        self.field.text()
    }

    /// Replaces the text (forgetting the undo history) and highlights it all.
    pub fn set_text(&mut self, s: &str) {
        self.field.set_text(s);
        self.highlights.clear();
        self.popup = None;
        self.catch_up();
    }

    /// Inserts `s` at the caret, replacing the selection, as one undo step (a name from the
    /// schema tree, a statement from the history); highlighting follows.
    pub fn insert(&mut self, s: &str) {
        self.popup = None;
        self.field.insert(s);
    }

    /// Highlighting from now on, starting with the whole text.
    pub fn set_highlighter(&mut self, h: Option<Highlighter>) {
        self.catch_up();
        self.highlighter = h;
        self.highlights.clear();
        let n = self.field.line_count();
        if let Some(h) = &mut self.highlighter {
            h.highlight(&self.field, 0..n, &mut self.highlights);
        }
    }

    pub fn highlights(&self) -> &Highlights {
        &self.highlights
    }

    /// What Ctrl+/ puts before a line ("-- " for SQL, the default).
    pub fn set_comment_prefix(&mut self, prefix: &str) {
        self.comment = prefix.to_string();
    }

    pub fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.field.set_focused(host, focused);
        if !focused {
            self.popup = None;
        }
    }

    /// Marks bytes `range` of the text as an error, with `message` shown after its line, until
    /// the text changes.
    pub fn set_error(&mut self, range: Range<usize>, message: &str) {
        // Edits not caught up with yet are older than the mark: they must not take it away.
        self.catch_up();
        let start = self.field.pos_of(range.start);
        let end = self.field.pos_of(range.end.max(range.start));
        self.error = Some(ErrorMark { start, end, message: message.into() });
    }

    pub fn clear_error(&mut self) {
        self.error = None;
    }

    /// Marks the lines of bytes `range` with a thin bar in the gutter (the statement a result
    /// came from), or nothing. The caller keeps it to the text the range was taken from.
    pub fn set_source_mark(&mut self, range: Option<Range<usize>>) {
        self.catch_up();
        if self.source.as_ref().map(|(r, _)| r) == range.as_ref() {
            return;
        }
        self.source = range.map(|r| {
            let (a, b) = (self.field.pos_of(r.start), self.field.pos_of(r.end.max(r.start)));
            (r, a.line..b.line + 1)
        });
    }

    /// Whether the editor has caught up with the field: marks set before an edit it has not
    /// caught up with yet are gone, though they are only taken away at the next draw or input.
    fn caught_up(&self) -> bool {
        self.field.version() == self.seen_version
    }

    /// The lines marked in the gutter.
    pub fn source_mark(&self) -> Option<Range<usize>> {
        self.source.as_ref().filter(|_| self.caught_up()).map(|(_, l)| l.clone())
    }

    pub fn error(&self) -> Option<(Pos, Pos, &str)> {
        self.error.as_ref().filter(|_| self.caught_up()).map(|e| (e.start, e.end, e.message.as_str()))
    }

    /// The identifier before the caret (letters, digits, `_`), and where it starts.
    pub fn word_at_caret(&self) -> (Pos, String) {
        completion::word_at_caret(&self.field)
    }

    /// Shows the completion popup with what `offer` holds for the word before the caret, or
    /// closes it when it holds no items.
    pub fn open_completion(&mut self, offer: Offer) {
        self.popup = Popup::open(&self.field, offer);
    }

    pub fn completion_open(&self) -> bool {
        self.popup.is_some()
    }

    /// The items shown and the one highlighted.
    pub fn completion(&self) -> Option<(&[CompletionItem], usize)> {
        self.popup.as_ref().map(Popup::items)
    }

    pub fn close_completion(&mut self) {
        self.popup = None;
    }

    /// Catches up with the edits made since the last time, the editor's own and those made
    /// through [`Editor::field_mut`]: an error or source mark belongs to the text it was set on
    /// and goes; the highlights shift along with the lines the edits replaced, and the changed
    /// lines are highlighted again.
    fn catch_up(&mut self) {
        if self.caught_up() {
            return;
        }
        self.seen_version = self.field.version();
        self.error = None;
        self.source = None;
        let edits = self.field.take_line_edits();
        if edits.is_empty() {
            return;
        }
        let mut dirty: Option<Range<usize>> = None;
        for e in edits {
            self.highlights.splice(e);
            let delta = e.inserted as isize - e.removed as isize;
            let shift = |v: usize| if v > e.start + e.removed { (v as isize + delta) as usize } else { v.min(e.start + e.inserted) };
            let here = e.start..e.start + e.inserted;
            dirty = Some(match dirty {
                None => here,
                Some(d) => shift(d.start).min(here.start)..shift(d.end).max(here.end),
            });
        }
        let n = self.field.line_count();
        if let (Some(h), Some(d)) = (&mut self.highlighter, dirty) {
            h.highlight(&self.field, d.start.min(n)..d.end.min(n), &mut self.highlights);
        }
    }

    // ----- editing -----------------------------------------------------------------------

    /// The lines a selection covers, for indenting and commenting: the caret's line without
    /// one; a selection ending at the start of a line leaves that line out.
    fn selected_lines(&self) -> Range<usize> {
        match self.field.selection() {
            Some((a, b)) => a.line..if b.index == 0 && b.line > a.line { b.line } else { b.line + 1 },
            None => {
                let l = self.field.cursor().line;
                l..l + 1
            }
        }
    }

    /// Indents (or with `out`, unindents) the selected lines by a tab stop of spaces, as one
    /// undo step, keeping the selection on the same text.
    pub fn indent(&mut self, out: bool) {
        // The edit moves the word the popup completes: it closes rather than point elsewhere.
        self.popup = None;
        let lines = self.selected_lines();
        let (mut anchor, mut cursor) = (self.field.anchor(), self.field.cursor());
        self.field.edit_lines(|f| {
            for l in lines {
                let t = f.line(l);
                let delta: isize = if out {
                    // Up to a stop's worth of spaces, or one tab.
                    let n = if t.starts_with('\t') { 1 } else { t.bytes().take(TAB_COLS).take_while(|&b| b == b' ').count() };
                    if n == 0 {
                        continue;
                    }
                    f.raw_delete(Pos::new(l, 0), Pos::new(l, n));
                    -(n as isize)
                } else {
                    if t.is_empty() {
                        continue;
                    }
                    f.raw_insert(Pos::new(l, 0), &" ".repeat(TAB_COLS));
                    TAB_COLS as isize
                };
                for p in [&mut anchor, &mut cursor] {
                    if p.line == l && (p.index > 0 || delta < 0) {
                        p.index = (p.index as isize + delta).max(0) as usize;
                    }
                }
            }
            f.place(anchor, cursor);
        });
    }

    /// Comments the selected lines out with the comment prefix, or back in when every one of
    /// them that is not blank starts with it.
    pub fn toggle_comment(&mut self) {
        // As with indenting, the popup's word moves: it closes.
        self.popup = None;
        let lines = self.selected_lines();
        let prefix = self.comment.clone();
        let bare = prefix.trim_end().to_string();
        if bare.is_empty() {
            return;
        }
        let f = &self.field;
        let filled: Vec<usize> = lines.clone().filter(|&l| !f.line(l).trim().is_empty()).collect();
        if filled.is_empty() {
            return;
        }
        let commented = filled.iter().all(|&l| f.line(l).trim_start().starts_with(&bare));
        // The comment goes in at the column of the least indented line, counted in characters:
        // an indent of non-breaking spaces (pasted from a mail or a wiki) is two bytes each.
        let indent = filled.iter().map(|&l| f.line(l).chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
        let (mut anchor, mut cursor) = (self.field.anchor(), self.field.cursor());
        self.field.edit_lines(|f| {
            for &l in &filled {
                let t = f.line(l);
                let (at, delta) = if commented {
                    let at = t.len() - t.trim_start().len();
                    let n = if t[at..].starts_with(&prefix) { prefix.len() } else { bare.len() };
                    f.raw_delete(Pos::new(l, at), Pos::new(l, at + n));
                    (at, -(n as isize))
                } else {
                    let at = t.char_indices().nth(indent).map_or(t.len(), |(i, _)| i);
                    f.raw_insert(Pos::new(l, at), &prefix);
                    (at, prefix.len() as isize)
                };
                // What starts right at the comment's column stays there: a selection from
                // there takes the prefix in.
                for p in [&mut anchor, &mut cursor] {
                    if p.line == l && (p.index > at || (p.index == at && delta < 0)) {
                        p.index = (p.index as isize + delta).max(at as isize) as usize;
                    }
                }
            }
            f.place(anchor, cursor);
        });
    }

    /// Enter: a line break and the indent of the line it breaks.
    fn newline(&mut self) {
        let c = self.field.cursor();
        let t = self.field.line(c.line);
        let indent: String = t[..c.index.min(t.len())].chars().take_while(|ch| *ch == ' ' || *ch == '\t').collect();
        self.field.insert(&format!("\n{indent}"));
    }

    /// Tab without lines selected: spaces to the next stop.
    fn tab(&mut self) {
        let c = self.field.cursor();
        let col = self.field.line(c.line)[..c.index].chars().count();
        self.field.insert(&" ".repeat(TAB_COLS - col % TAB_COLS));
    }

    /// Puts the popup's item in place of its word, closing it; the item's index.
    fn accept(&mut self) -> Option<usize> {
        self.popup.take()?.accept(&mut self.field)
    }

    fn complete_request(&self, explicit: bool) -> EditorAction {
        let (start, word) = self.word_at_caret();
        EditorAction::Complete { word, start: self.field.offset_of(start), explicit }
    }

    // ----- input -------------------------------------------------------------------------

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<EditorAction> {
        self.catch_up();
        if let Input::Key(k) = input {
            return self.key(ui, host, k);
        }
        let lit = match self.popup.as_mut().map_or(Pointer::Passed(false), |p| p.pointer(ui, input)) {
            Pointer::Taken(r) => return r,
            // A click on an item accepts it: the press made it the rows' cursor.
            Pointer::Pressed => return self.accept().map_or(Reply::Handled, |i| Reply::Action(EditorAction::Completed(i))),
            Pointer::Passed(lit) => lit,
        };
        if matches!(input, Input::Press { .. }) {
            self.popup = None;
        }
        let r = self.field.handle(ui, host, input);
        // Keys come through `key`; of the rest only an input method's commit types.
        let r = self.after_field(r, matches!(input, Input::Ime(_)));
        // The popup's hover went with the pointer, though the text took nothing.
        if lit && !r.redraw() { Reply::Redraw } else { r }
    }

    /// After the field took an input: the popup follows the word or closes. `typing` says the
    /// input typed at the caret; any other change (undo, redo, paste) closes the popup, since
    /// the text before the caret may have moved and the popup's start would point into other
    /// text. Highlights and marks follow at the next draw or input (see `catch_up`).
    fn after_field(&mut self, r: Reply<FieldAction>, typing: bool) -> Reply<EditorAction> {
        let changed = matches!(r, Reply::Action(FieldAction::Changed));
        let was_open = self.popup.is_some();
        self.popup = self.popup.take().filter(|p| (typing || !changed) && p.follows(&self.field, changed));
        match r {
            Reply::Action(_) if self.popup.is_some() => Reply::Action(self.complete_request(false)),
            Reply::Action(_) => Reply::Action(EditorAction::Changed),
            // A caret moved off the word closes the popup.
            _ if was_open && self.popup.is_none() => Reply::Redraw,
            other => other.map(|_| EditorAction::Changed),
        }
    }

    fn key(&mut self, ui: &mut Ui, host: &mut dyn Host, k: &KeyInput) -> Reply<EditorAction> {
        let (ctrl, alt) = (k.mods.control_key(), k.mods.alt_key());
        let Some(popup) = self.popup.as_mut().filter(|_| self.field.preedit().is_none()) else { return self.edit_key(ui, host, k) };
        if popup.key(ui, k) {
            return Reply::Redraw;
        }
        match &k.key {
            Key::Named(NamedKey::Escape) => self.popup = None,
            Key::Named(NamedKey::Enter | NamedKey::Tab) if !ctrl && !alt => {
                if let Some(i) = self.accept() {
                    self.reveal_caret(ui, host);
                    return Reply::Action(EditorAction::Completed(i));
                }
            }
            _ => return self.edit_key(ui, host, k),
        }
        Reply::Redraw
    }

    /// Keys the editor adds to the field's.
    fn edit_key(&mut self, ui: &mut Ui, host: &mut dyn Host, k: &KeyInput) -> Reply<EditorAction> {
        let (ctrl, shift, alt) = (k.mods.control_key(), k.mods.shift_key(), k.mods.alt_key());
        if self.field.preedit().is_some() {
            // The input method's key: the field leaves the text alone.
            let r = self.field.handle(ui, host, &Input::Key(k.clone()));
            return self.after_field(r, true);
        }
        let version = self.field.version();
        let multi_line = self.field.selection().is_some_and(|(a, b)| a.line != b.line);
        match &k.key {
            Key::Named(NamedKey::Space) if ctrl && !alt => return Reply::Action(self.complete_request(true)),
            Key::Named(NamedKey::Enter) if !ctrl && !alt && !shift => self.newline(),
            Key::Named(NamedKey::Tab) if ctrl || alt => return Reply::Ignored,
            Key::Named(NamedKey::Tab) if shift || multi_line => self.indent(shift),
            Key::Named(NamedKey::Tab) => self.tab(),
            Key::Character(c) if ctrl && !alt && c.as_str() == "/" => self.toggle_comment(),
            _ => {
                let r = self.field.handle(ui, host, &Input::Key(k.clone()));
                return self.after_field(r, completion::types_at_caret(k));
            }
        }
        // The edits above are the editor's own (a line break, spaces, indenting, a comment);
        // with the popup open Enter and Tab accept, so it is closed by now anyway.
        self.popup = None;
        self.reveal_caret(ui, host);
        if self.field.version() != version { Reply::Action(EditorAction::Changed) } else { Reply::Redraw }
    }

    /// After the editor's own edits: the caret shows and the input method knows where it is.
    fn reveal_caret(&mut self, ui: &mut Ui, host: &mut dyn Host) {
        self.field.reveal_now(ui);
        if self.field.focused() {
            let r = self.field.caret_rect(ui.text);
            host.set_ime_cursor_area(r);
        }
    }

    pub fn animating(&self) -> bool {
        self.field.animating() || self.popup.as_ref().is_some_and(|p| p.rows.animating())
    }

    pub fn animate(&mut self, now: Instant) -> bool {
        let field = self.field.animate(now);
        let popup = self.popup.as_mut().is_some_and(|p| p.rows.animate(now));
        field | popup
    }

    pub fn cursor_icon(&self) -> CursorIcon {
        if self.popup.as_ref().is_some_and(Popup::hovered) {
            return CursorIcon::Default;
        }
        self.field.cursor_icon()
    }

    // ----- drawing -----------------------------------------------------------------------

    /// Draws the editor into `r`: the gutter, the lines (the caret's line tinted, the error's
    /// line red with a wavy underline under the error), the error's message and the scrollbar.
    /// The completion popup may reach outside `r`, within the canvas.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        self.catch_up();
        self.rect = r;
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.bg);
        // The gutter: `GUTTER_MIN` wide, wider for more digits than three.
        let digits = (self.field.line_count().max(1).ilog10() as usize + 1).max(3);
        let digit_w = ui.text.space_width(Face::MonoSmall);
        self.gutter_w = ((digit_w * digits as f32).ceil() as i32 + ui.px(GUTTER_ROOM)).max(ui.px(GUTTER_MIN));
        let line_h = EDITOR_LINE.height(ui);
        let clip = Rect::new(r.x + self.gutter_w, r.y, (r.w - self.gutter_w).max(0), r.h);
        let top = ui.px(TEXT_TOP);
        let area = Rect::new(clip.x + ui.px(TEXT_GAP), r.y + top, (clip.w - ui.px(TEXT_GAP)).max(0), (r.h - top).max(0));
        self.field.layout(ui, r, clip, area, line_h);
        let spans = &self.highlights;
        let mut color = |line: usize, byte: usize| -> Option<u32> {
            let s = spans.spans(line);
            let i = s.partition_point(|sp| sp.end <= byte);
            s.get(i).filter(|sp| sp.start <= byte).and_then(|sp| sp.class.color(t))
        };
        let mut deco = Deco {
            bg: t.bg,
            current_line: Some(t.curline),
            color: Some(&mut color),
            underline: self.error.as_ref().map(|e| (e.start, e.end, t.error)),
            line_bg: self.error.as_ref().map(|e| (e.end.line, t.error_line)),
        };
        self.field.draw_lines(c, ui, &mut deco);
        self.draw_gutter(c, ui, Rect::new(r.x, r.y, self.gutter_w, r.h));
        self.draw_error(c, ui, r, clip);
        self.field.draw_scrollbar(c, t);
        c.set_clip(was);
        if let Some(p) = &mut self.popup {
            p.draw(c, ui, &mut self.field);
        }
    }

    /// The gutter, in `g`: the line numbers right-aligned `NUMBER_END` from its edge in a small
    /// monospace, on the backgrounds of their lines, the caret's line brighter and the error's
    /// in red; and a two-pixel bar at its edge beside the error's line (red) or the lines of the
    /// statement that ran (accent).
    fn draw_gutter(&mut self, c: &mut Canvas, ui: &mut Ui, g: Rect) {
        let t = ui.theme;
        let face = Face::MonoSmall;
        let was = c.narrow_clip(g);
        c.fill(g, t.bg);
        let line_h = self.field.line_height();
        let ty = (line_h - ui.line_h(face)) / 2;
        let (pad, bar) = (ui.px(NUMBER_END), ui.px(ACCENT_LINE).max(1));
        let (caret_line, selecting) = (self.field.cursor().line, self.field.selection().is_some());
        let error_line = self.error.as_ref().map(|e| e.end.line);
        let marked = self.source_mark().unwrap_or(0..0);
        let above = (self.field.area().y - g.y) as i64;
        for line in visible_rows(self.field.line_count(), line_h, self.field.scroll().1 - above, g.h) {
            let y = self.field.line_top(line);
            let error = error_line == Some(line);
            if error {
                c.fill(Rect::new(g.x, y, g.w, line_h), t.error_line);
            } else if line == caret_line && !selecting {
                c.fill(Rect::new(g.x, y, g.w, line_h), t.curline);
            }
            let mut run = std::mem::take(&mut self.digits);
            ui.text.shape_cell(&(line + 1).to_string(), face, &mut run);
            let x = g.right() - pad - run.width().ceil() as i32;
            let color = if error {
                t.error
            } else if line == caret_line {
                t.fg
            } else {
                t.fg_faint
            };
            ui.text.draw_run(c, &run, face, (x, y + ty), color, g.w);
            self.digits = run;
            let edge = if error { Some(t.error) } else { marked.contains(&line).then_some(t.accent) };
            if let Some(edge) = edge {
                c.fill(Rect::new(g.right() - bar, y, bar, line_h), edge);
            }
        }
        c.set_clip(was);
    }

    /// The error's message after its line on a chip in the error's colours, within `clip` (the
    /// text's), while the line shows in `r` and there is room for the chip. A message longer
    /// than the room keeps its start, cut with an ellipsis.
    fn draw_error(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, clip: Rect) {
        let Some(e) = &self.error else { return };
        let (line, line_h) = (e.end.line, self.field.line_height());
        let y = self.field.line_top(line);
        if y + line_h <= r.y || y >= r.bottom() {
            return;
        }
        let x = self.field.x_of(ui.text, Pos::new(line, self.field.line(line).len()));
        let x = self.field.screen_x(x).max(clip.x) + ui.px(ERROR_GAP);
        let room = clip.right() - x - ui.px(ERROR_MARGIN);
        if room <= ui.px(ERROR_MIN_WIDTH) {
            return;
        }
        // The message's room in the chip, between its ends.
        let fits = room - 2 * ui.px(CHIP_PAD_X);
        let label: Cow<str> = if ui.text.measure(&e.message, ERROR_FACE) <= fits as f32 {
            Cow::Borrowed(&e.message)
        } else {
            let ell = ui.text.ellipsis_width(ERROR_FACE).ceil() as i32;
            Cow::Owned(format!("{}…", cut_to(ui.text, &e.message, ERROR_FACE, fits - ell)))
        };
        let was = c.narrow_clip(clip);
        let t = ui.theme;
        chip(c, ui, Rect::new(x, y, room, line_h), x, &label, ERROR_FACE, Swatch { fill: t.error_chip, fg: t.error });
        c.set_clip(was);
    }
}

#[cfg(test)]
pub(crate) mod tests;
