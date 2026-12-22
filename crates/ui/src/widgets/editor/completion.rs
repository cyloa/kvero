//! The editor's completion popup. Ctrl+Space asks the caller for items for the word before the
//! caret ([`EditorAction::Complete`]); the caller answers with
//! [`Editor::open_completion`](super::Editor::open_completion) (now or when a schema load comes
//! back), and may also open the popup unasked (after `.`). While it is open, typing asks again
//! with the new word, Up, Down, Page Up and Page Down move, Enter or Tab accept (the item
//! replaces the whole word the caret is in, the part after the caret too), Esc, a caret move out
//! of the word and any edit other than typing at the caret (undo, redo, paste, a comment toggle,
//! indenting) close it.
//!
//! [`Popup`] holds what the caller offered, the item highlighted and what accepting it
//! replaces, takes the keys and the pointer, and draws itself under the word. The editor holds
//! it while it shows and hands it the field it completes in.

use super::EditorAction;
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Icon};
use crate::metrics::{Bar, COMPLETION_WIDTH, GAP, ICON_SIZE, MARK_GAP, MENU_RADIUS, PANE_PAD, POPUP_PAD};
use crate::text::Face;
use crate::widgets::list::{Look, RowPress, Rows};
use crate::widgets::textfield::{Pos, TextField};
use crate::widgets::{Input, KeyInput, Marked, Reply, Ui, draw_marked, panel};
use crate::window::{Key, MouseButton, NamedKey};
use std::ops::Range;

/// A completion offered in the popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    /// What it is ("table", a column's type), shown faint on the right.
    pub detail: String,
    /// What accepting it puts in place of the word: the label, or the label quoted.
    pub insert: String,
    /// Its kind's icon (a table, a view, a column), or none (a keyword).
    pub icon: Option<Icon>,
}

/// What the items of a popup share, named once over them: the table whose columns they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionHeader {
    pub icon: Icon,
    /// The table's name.
    pub title: String,
    /// Quieter after it: the alias it goes by in the statement ("as o").
    pub note: String,
    /// At the right: how many ("7 columns").
    pub count: String,
}

impl CompletionItem {
    pub fn new(label: &str, detail: &str) -> CompletionItem {
        CompletionItem { label: label.into(), detail: detail.into(), insert: label.into(), icon: None }
    }

    pub fn with_icon(mut self, icon: Icon) -> CompletionItem {
        self.icon = Some(icon);
        self
    }

    /// Inserts `s` instead of the label (a name in quotes).
    pub fn with_insert(mut self, s: &str) -> CompletionItem {
        self.insert = s.into();
        self
    }
}

/// What the caller offers for the word before the caret (see
/// [`Editor::open_completion`](super::Editor::open_completion)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    pub items: Vec<CompletionItem>,
    /// What the items share, named once over them.
    pub header: Option<CompletionHeader>,
    /// What accepting an item replaces, on the caret's line from before the caret to after it:
    /// a quoted name with its quotes, since the item brings its own. Without it, and for an end
    /// that does not fit there, the whole identifier the caret is in, the part after the caret
    /// too, so that completing inside a name does not leave its end behind.
    pub replace: Option<Range<Pos>>,
}

impl From<Vec<CompletionItem>> for Offer {
    fn from(items: Vec<CompletionItem>) -> Offer {
        Offer { items, ..Offer::default() }
    }
}

/// Rows the popup shows at most.
const ROWS: usize = 8;

/// A row, in the editor's face, and the header over the rows (with a rule under it).
const ROW: Bar = Bar { least: 24.0, face: Face::Mono, pad: 4.0 };
const HEAD: Bar = Bar { least: 26.0, face: Face::Small, pad: 8.0 };
/// Logical sizes: the least width, and the room the width keeps besides the widest label and
/// detail; how far left of the word the popup starts, and the room between the word's line and
/// the popup; the room between the header's table and its alias; and within a row, the room at
/// its ends and between the label and the detail.
const MIN_WIDTH: f32 = 220.0;
const WIDTH_ROOM: f32 = 48.0;
const WORD_SHIFT: f32 = 30.0;
const LINE_ROOM: f32 = 2.0;
const NOTE_GAP: f32 = 6.0;
const ITEM_PAD: f32 = 8.0;
const DETAIL_GAP: f32 = 12.0;

/// The popup while it shows.
#[derive(Debug)]
pub(super) struct Popup {
    items: Vec<CompletionItem>,
    header: Option<CompletionHeader>,
    /// The items as rows: their cursor is the item highlighted.
    pub(super) rows: Rows,
    /// Where the word being completed starts.
    pub(super) start: Pos,
    word: String,
    /// How many bytes of the caret's line follow the text an accepted item replaces. Counted
    /// from the line's end, the end of the word stays in place while typing at the caret.
    tail: usize,
    /// The panel, as laid out at the last draw.
    rect: Rect,
}

/// What came of pointer input while the popup shows (see [`Popup::pointer`]).
pub(super) enum Pointer {
    /// The popup's, with this reply.
    Taken(Reply<EditorAction>),
    /// A press on an item.
    Pressed,
    /// The text's; whether the popup's hover changed on the way.
    Passed(bool),
}

/// The characters of `label` the word being completed has typed: its start, when the word,
/// without what opens a quoted name (SQL's `"`, `` ` `` and `[`, KQL's `['`, `["` and `[@'`),
/// starts it. No SQL word starts with `'` or `@`.
pub(super) fn typed_marks(word: &str, label: &str) -> Vec<usize> {
    let word = word.trim_start_matches(['"', '`', '[', '\'', '@']);
    let typed = word.len().min(label.len());
    let matched = label.is_char_boundary(typed) && label[..typed].eq_ignore_ascii_case(word);
    if matched { (0..label[..typed].chars().count()).collect() } else { Vec::new() }
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// The identifier before the caret (letters, digits, `_`), and where it starts.
pub(super) fn word_at_caret(field: &TextField) -> (Pos, String) {
    let c = field.cursor();
    let t = field.line(c.line);
    let start = t[..c.index].char_indices().rev().take_while(|&(_, ch)| is_word(ch)).last().map_or(c.index, |(i, _)| i);
    (Pos::new(c.line, start), t[start..c.index].to_string())
}

/// Whether `k` types at the caret, as far as the popup is concerned: text, or Backspace or
/// Delete, which change the word at the caret and leave the text before it in place. Undo,
/// redo, cut and paste may change any text, so the popup closes after them.
pub(super) fn types_at_caret(k: &KeyInput) -> bool {
    let (ctrl, alt) = (k.mods.control_key(), k.mods.alt_key());
    match &k.key {
        Key::Named(NamedKey::Backspace | NamedKey::Delete) => !alt,
        _ => !ctrl && !alt && !k.mods.super_key() && k.text.is_some(),
    }
}

impl Popup {
    /// The popup for `offer` at the field's caret; none without items.
    pub(super) fn open(field: &TextField, offer: Offer) -> Option<Popup> {
        if offer.items.is_empty() {
            return None;
        }
        let c = field.cursor();
        let line = field.line(c.line);
        let (mut start, mut word) = word_at_caret(field);
        // Where the identifier at the caret ends: past the letters, digits and `_` after it.
        let mut end = c.index + line[c.index..].char_indices().find(|&(_, ch)| !is_word(ch)).map_or(line.len() - c.index, |(i, _)| i);
        if let Some(r) = offer.replace {
            if r.start.line == c.line
                && let Some(w) = line.get(r.start.index..c.index)
            {
                (start, word) = (r.start, w.to_string());
            }
            if r.end.line == c.line && r.end.index >= c.index && line.is_char_boundary(r.end.index) {
                end = r.end.index;
            }
        }
        let mut rows = Rows::default();
        rows.set_count(offer.items.len());
        rows.cursor = Some(0);
        Some(Popup { items: offer.items, header: offer.header, rows, start, word, tail: line.len() - end, rect: Rect::default() })
    }

    /// The items shown and the one highlighted.
    pub(super) fn items(&self) -> (&[CompletionItem], usize) {
        (&self.items, self.rows.cursor.unwrap_or(0))
    }

    /// Puts the item highlighted in place of the text it replaces, as one undo step; its index.
    pub(super) fn accept(self, field: &mut TextField) -> Option<usize> {
        let (items, i) = self.items();
        let r = self.replaced(field);
        field.replace(r.start, r.end, &items.get(i)?.insert);
        Some(i)
    }

    /// The text an accepted item replaces. It starts at the popup's word, kept to a character
    /// boundary before the caret on its line: the popup closes with every edit but typing at
    /// the caret, so that is its own start, and the clamp is for a caller that edits the field
    /// directly with the popup open. It ends `tail` bytes before the end of the caret's line,
    /// kept to a boundary at or after the caret: Delete at the end of the word takes text after
    /// it, and then the end is the caret, and nothing more is replaced.
    pub(super) fn replaced(&self, field: &TextField) -> Range<Pos> {
        let (caret, start) = (field.cursor(), field.clamp(self.start));
        let start = if start.line == caret.line && start.index <= caret.index { start } else { word_at_caret(field).0 };
        let line = field.line(caret.line);
        let mut end = line.len().saturating_sub(self.tail).max(caret.index);
        while !line.is_char_boundary(end) {
            end += 1;
        }
        start..Pos::new(caret.line, end)
    }

    /// Whether the popup still completes the word at the caret, which must start where the
    /// popup's does, after the field took an input: one that typed there (`typed`) must leave a
    /// word, and one that did not change the text must select nothing and leave a word if the
    /// popup had one.
    pub(super) fn follows(&self, field: &TextField, typed: bool) -> bool {
        let (start, word) = word_at_caret(field);
        let gone = if typed { word.is_empty() } else { (word.is_empty() && !self.word.is_empty()) || field.selection().is_some() };
        !gone && self.same_word(field, start)
    }

    /// Whether a word starting at `start` on the caret's line is the one the popup completes,
    /// which may start at its opening quote (see [`Offer::replace`]): `"`, `` ` ``, `[`, or
    /// KQL's `['` and `[@'`.
    fn same_word(&self, field: &TextField, start: Pos) -> bool {
        let p = self.start;
        p == start
            || (p.line == start.line
                && p.index < start.index
                && field.line(p.line).get(p.index..start.index).is_some_and(|s| s.chars().all(|c| matches!(c, '"' | '`' | '[' | '\'' | '@'))))
    }

    /// Up, Down, Page Up and Page Down move the highlight: whether `k` was one of them.
    pub(super) fn key(&mut self, ui: &Ui, k: &KeyInput) -> bool {
        let moves = match k.key {
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp) => !k.mods.control_key() && !k.mods.shift_key(),
            Key::Named(NamedKey::PageDown | NamedKey::PageUp) => true,
            _ => false,
        };
        if moves {
            self.rows.key(ui, &k.key);
        }
        moves
    }

    /// Whether the pointer is over the popup.
    pub(super) fn hovered(&self) -> bool {
        let (x, y) = self.rows.pointer();
        self.rect.contains(x, y)
    }

    /// Pointer input: over the popup, or dragging its scrollbar's thumb, the popup's; a move
    /// elsewhere is the text's too, after the popup's hover follows it.
    pub(super) fn pointer(&mut self, ui: &Ui, input: &Input) -> Pointer {
        let over = self.hovered();
        match *input {
            Input::Press { x, y, button: MouseButton::Left, clicks, .. } if self.rect.contains(x, y) => {
                match self.rows.press(ui, x, y, MouseButton::Left, clicks) {
                    RowPress::Row(..) => Pointer::Pressed,
                    RowPress::Scrollbar => Pointer::Taken(Reply::Redraw),
                    RowPress::Missed | RowPress::Empty => Pointer::Taken(Reply::Handled),
                }
            }
            Input::PointerMove { x, y } => {
                let lit = self.rows.pointer_move(x, y);
                if self.rect.contains(x, y) || self.rows.dragging() { Pointer::Taken(Reply::changed(lit)) } else { Pointer::Passed(lit) }
            }
            Input::Release { .. } if self.rows.release() => Pointer::Taken(Reply::Redraw),
            Input::WheelLines { y, .. } if over => {
                self.rows.wheel(ui, y);
                Pointer::Taken(Reply::Redraw)
            }
            Input::WheelPixels { y, .. } if over => {
                self.rows.wheel_pixels(y);
                Pointer::Taken(Reply::Redraw)
            }
            Input::PointerLeft => Pointer::Passed(self.rows.pointer_left()),
            _ => Pointer::Passed(false),
        }
    }

    /// Draws the popup under the word (above it when there is no room below), within the
    /// canvas: the menu recipe (raised, a `line_strong` border, corners of 6, the shadow), a
    /// header naming what the items share, then rows (`ROW`) inset 4: the kind's icon, the
    /// label in the editor's face with the typed part in the accent, and the detail faint at the
    /// right.
    pub(super) fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, field: &mut TextField) {
        let t = ui.theme;
        let face = ROW.face;
        let row_h = ROW.height(ui);
        let inset = ui.px(POPUP_PAD);
        let head_h = if self.header.is_some() { HEAD.height(ui) + 1 } else { 0 };
        let shown = self.items.len().min(ROWS);
        let icon_w = if self.items.iter().any(|it| it.icon.is_some()) { ui.px(ICON_SIZE + GAP) } else { 0 };
        let label_w = self.items.iter().map(|it| ui.text.measure(&it.label, face).ceil() as i32).max().unwrap_or(0);
        let detail_w = self.items.iter().map(|it| ui.text.measure(&it.detail, Face::MonoTiny).ceil() as i32).max().unwrap_or(0);
        let canvas = Rect::new(0, 0, c.width(), c.height());
        let w = (icon_w + label_w + detail_w + ui.px(WIDTH_ROOM)).max(ui.px(MIN_WIDTH)).min(ui.px(COMPLETION_WIDTH)).min(canvas.w - 2 * inset);
        let h = head_h + shown as i32 * row_h + 2 * inset;
        let start = self.replaced(field).start;
        let x0 = field.x_of(ui.text, start);
        let x = (field.screen_x(x0) - ui.px(WORD_SHIFT)).min(canvas.right() - w - inset).max(inset);
        let top = field.line_top(start.line);
        let below = top + field.line_height() + ui.px(LINE_ROOM);
        let y = if below + h <= canvas.bottom() - inset { below } else { (top - ui.px(LINE_ROOM) - h).max(inset) };
        let rect = Rect::new(x, y, w, h);
        self.rect = rect;
        self.rows.layout(ui, Rect::new(rect.x + inset, rect.y + head_h + inset, rect.w - 2 * inset, shown as i32 * row_h), row_h, self.items.len());
        c.reset_clip();
        panel(c, ui, rect, MENU_RADIUS * ui.scale);
        if let Some(hd) = &self.header {
            let hr = Rect::new(rect.x + ui.px(PANE_PAD), rect.y + 1, rect.w - ui.px(2.0 * PANE_PAD), head_h - 2);
            let mut hx = icons::draw_in(c, ui, hd.icon, hr, hr.x, t.fg_muted) + ui.px(MARK_GAP);
            let cw = ui.text.measure(&hd.count, Face::MonoTiny).ceil() as i32;
            hx += ui.text.draw(c, (hx, ui.text_y(hr, HEAD.face)), &hd.title, HEAD.face, t.fg, hr.right() - cw - ui.px(GAP) - hx) + ui.px(NOTE_GAP);
            if !hd.note.is_empty() {
                ui.text.draw(c, (hx, ui.text_y(hr, Face::Tiny)), &hd.note, Face::Tiny, t.fg_faint, (hr.right() - cw - ui.px(GAP) - hx).max(0));
            }
            ui.text.draw(c, (hr.right() - cw, ui.text_y(hr, Face::MonoTiny)), &hd.count, Face::MonoTiny, t.fg_faint, cw + 1);
            c.fill(Rect::new(rect.x + 1, rect.y + head_h - 1, rect.w - 2, 1), t.line);
        }
        // The typed part of each label in the accent colour.
        let word = &self.word;
        let items = &self.items;
        self.rows.draw_with(c, ui, Look { focused: true, inset: 0.0, gap: true, marked: None }, |c, ui, i, row, lit| {
            let item = &items[i];
            let ink = lit.ink(t);
            let inner = row.inset(ui.px(ITEM_PAD), 0);
            let mut lx = inner.x;
            if let Some(icon) = item.icon {
                icons::draw_in(c, ui, icon, row, lx, if lit.focused { ink.fg } else { ink.muted });
            }
            lx += icon_w;
            let dw = (ui.text.measure(&item.detail, Face::MonoTiny).ceil() as i32).min(inner.w / 2);
            if dw > 0 {
                ui.text.draw(c, (inner.right() - dw, ui.text_y(row, Face::MonoTiny)), &item.detail, Face::MonoTiny, ink.faint, dw);
            }
            let marks = typed_marks(word, &item.label);
            let room = inner.right() - lx - dw - if dw > 0 { ui.px(DETAIL_GAP) } else { 0 };
            let label = Marked { text: &item.label, face, marks: &marks, color: ink.fg, mark: ink.accent };
            draw_marked(c, ui, (lx, ui.text_y(row, face)), label, room);
        });
    }
}
