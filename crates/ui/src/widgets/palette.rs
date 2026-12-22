//! The palette: an overlay with a text field over a list ranked by `ui::fuzzy` as the query is
//! typed, matched characters in the accent colour. Items come from the
//! caller in its order (recent first), which is the order while the query is empty and the last
//! tie-break once it is not.
//!
//! Enter chooses the highlighted item, Ctrl+Enter chooses it the other way (a new tab), a click
//! chooses, Esc or a click outside closes. Up, Down, Page Up and Page Down move; every other key
//! goes to the text field.
//!
//! Items with a kind (the switcher's connections) are laid out in columns, each starting at the
//! same place on every row so the eye runs down them: the dot, the text, the tag, the kind and
//! the secondary text, which is cut in the middle so both of its ends show. Their widths come
//! from all the items, so they stay put while the query narrows the list. A palette whose
//! secondary texts are sentences (the questions of the Query Store's list) is laid out the same
//! way without a kind, each sentence cut at its end ([`Palette::set_sentences`]). Other items
//! show their secondary text at the right.
//!
//! A heading can stand over the query and stays while it is typed ([`Palette::set_heading`]):
//! what the items are about, and what there is to know of it.
//!
//! A palette of things to do ([`Palette::set_commands`]) shows each with its key at the right,
//! under the titles of its groups while nothing is typed, which makes it the list of the keys.
//! Its texts are sentences, so typing finds them by the starts of their words, the words other
//! people use for them ([`PaletteItem::extra`]) or their key. Items that are no such thing but
//! can be gone to from there (tables) come after them, once something is typed
//! ([`PaletteItem::tail`]).

use super::list::{ListAction, Look, RowLit, Rows};
use super::textfield::{FieldAction, TextField};
use super::{Host, Input, Marked, Reply, Ui, chip, chip_width, dot, draw_marked, key_footer, marked_width, panel};
use crate::canvas::{Canvas, Rect};
use crate::fuzzy::Matcher;
use crate::icons::{self, Icon};
use crate::metrics::{
    DOT_SIZE, FOOTER_HEIGHT, GAP, ITEM_INSET, LINE_GAP, PALETTE_ROW_HEIGHT, PANE_PAD, PANEL_RADIUS, POPUP_PAD, QUERY_ROW, ROW_PAD, SWITCHER_TOP,
    SWITCHER_WIDTH, TEXT_INSET,
};
use crate::text::{Face, Span, wrap};
use crate::theme::Swatch;
use crate::window::{Key, NamedKey};

/// Results kept at most.
const MAX_RESULTS: usize = 200;

/// The least room between the palette and the window's sides, and between the panel's sides
/// and the query, logical pixels.
const MARGIN: f32 = 16.0;
const QUERY_INSET: f32 = 14.0;
/// Rows shown at most.
const MAX_ROWS: usize = 10;
/// Rows shown at most by a list to read through, where the window has the height for them.
const MAX_ROWS_TALL: usize = 16;
/// Lines a heading takes at most: the last one is cut.
const HEADING_LINES: usize = 2;
/// The room under a group's title in its row, logical pixels.
const TITLE_PAD: f32 = 5.0;
/// What finding all of an item's key counts for, over any match of its words.
const KEY_FOUND: i32 = 10_000;
/// What a word found in an item's text counts for over one of its extra words.
const IN_TEXT: i32 = 12;
/// What a word typed whole counts for over the start of one, wherever it is: "connect" means the
/// line it is written for, not every "connection".
const WHOLE_WORD: i32 = 24;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteItem {
    /// What is shown, and matched. A line cut from a longer text can be found by the rest too
    /// ([`Palette::set_found_past`]).
    pub text: String,
    /// Shown quieter than the text, at the right or in a column of its own (a connection's host
    /// and database, the question a ready query answers).
    pub secondary: String,
    /// A dot before the text, in this colour (a connection's environment).
    pub color: Option<u32>,
    /// The dot is a ring: a connection no tab has a session on, as in the sidebar.
    pub hollow: bool,
    /// Matched too but not shown (a connection's group, host and database), so a query can
    /// find an item by more than its text.
    pub extra: String,
    /// A chip after the text: its word and its colours (a connection's environment, as a word
    /// and not only as the dot's colour).
    pub tag: Option<(String, Swatch)>,
    /// A short word in a column of its own before the secondary text (a connection's engine).
    /// Items that have one are laid out in columns.
    pub kind: String,
    /// An icon at the row's right end, in a palette laid out in columns (a ready query that
    /// opens as a chart): it takes room from its own row only.
    pub mark: Option<Icon>,
    /// It cannot be used now, and its secondary text says why: drawn faint. It can be chosen
    /// all the same, for the caller to say so.
    pub dim: bool,
    /// It stands after all the others whatever is typed, also when nothing matches: something
    /// to do that is none of the things listed (the switcher's new connection). It is the
    /// highlighted one only where it is the only one.
    pub last: bool,
    /// The key that does the same, at the right end ("Ctrl+E"), in a palette of things to do.
    pub key: String,
    /// The title it stands under: while nothing is typed, and for a `tail` item always. Items
    /// of one group are given one after another.
    pub group: &'static str,
    /// It only tells what a key does, as choosing it can do nothing: drawn quieter.
    pub tells: bool,
    /// Listed only once something is typed, after all the others that match: one of many
    /// things that could be meant (a table of the schema).
    pub tail: bool,
}

impl PaletteItem {
    pub fn new(text: &str, secondary: &str) -> PaletteItem {
        PaletteItem {
            text: text.into(),
            secondary: secondary.into(),
            color: None,
            hollow: false,
            extra: String::new(),
            tag: None,
            kind: String::new(),
            mark: None,
            dim: false,
            last: false,
            key: String::new(),
            group: "",
            tells: false,
            tail: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    /// Item `index` (into the items given) was chosen; `alt` with Ctrl held.
    Chosen {
        index: usize,
        alt: bool,
    },
    Closed,
}

/// The room between an item's text and its secondary text at the right, logical pixels: wider
/// than a tree's, as the switcher's details are a column of their own. Columns are as far
/// apart.
const DETAIL_GAP: f32 = 16.0;
/// The most of a row the text's column takes; a longer text is cut.
const TEXT_COLUMN: f32 = 0.4;
/// The least room the secondary text keeps in columns: below it the kind's column goes first.
const DETAIL_LEAST: f32 = 120.0;

/// Where the columns of a row start, as offsets from the row's inner left edge, from the widths
/// of all the items. The kind's is -1 where no item has one, or the palette has no room for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Columns {
    text: i32,
    tag: i32,
    kind: i32,
    detail: i32,
    /// The secondary texts are sentences, read from their start and cut at their end; else both
    /// ends of one say something, and it is cut in the middle.
    sentences: bool,
}

impl Columns {
    /// The columns for `items` in rows `w` wide (inside their padding), or `None` when no item
    /// has a kind and their secondary texts are no `sentences`. A dot's place is kept on every
    /// row once one has a dot, so the texts line up.
    fn of(ui: &mut Ui, items: &[PaletteItem], w: i32, sentences: bool) -> Option<Columns> {
        if !sentences && items.iter().all(|it| it.kind.is_empty()) {
            return None;
        }
        let gap = ui.px(DETAIL_GAP);
        let text = if items.iter().any(|it| it.color.is_some()) { ui.px(DOT_SIZE + GAP) } else { 0 };
        let widest = |ui: &mut Ui, f: &dyn Fn(&mut Ui, &PaletteItem) -> i32| items.iter().map(|it| f(ui, it)).max().unwrap_or(0);
        let text_w = widest(ui, &|ui, it| ui.text.measure(&it.text, Face::Sans).ceil() as i32).min((w as f32 * TEXT_COLUMN) as i32);
        let tag_w = widest(ui, &|ui, it| it.tag.as_ref().map_or(0, |(word, _)| chip_width(ui, word, Face::Tiny)));
        let kind_w = widest(ui, &|ui, it| ui.text.measure(&it.kind, Face::MonoTiny).ceil() as i32);
        let tag = text + text_w + gap;
        let kind = if tag_w > 0 { tag + tag_w + gap } else { tag };
        // A narrow palette gives up the kind's column before the secondary text's room.
        let detail = if kind_w > 0 && w - (kind + kind_w + gap) >= ui.px(DETAIL_LEAST) { kind + kind_w + gap } else { kind };
        Some(Columns { text, tag, kind: if detail > kind { kind } else { -1 }, detail, sentences })
    }
}

/// Draws one result in its row `r` in `cols`: the dot, the text with its `marks`, the tag, the
/// kind, the secondary text and the mark, the kind and the mark brighter in the cursor's row, as
/// `lit` says.
fn draw_columns(c: &mut Canvas, ui: &mut Ui, r: Rect, it: &PaletteItem, marks: &[usize], lit: RowLit, cols: Columns) {
    let ink = lit.ink(ui.theme);
    let pad = ui.px(ITEM_INSET);
    let (x0, mut right) = (r.x + pad, r.right() - pad);
    if let Some(color) = it.color {
        dot(c, ui, r, x0, DOT_SIZE, color, !it.hollow);
    }
    // The matched characters are bolder, so wider than the column was measured: the text may
    // take half the gap after it.
    let marked = Marked { text: &it.text, face: Face::Sans, marks, color: if it.dim { ink.faint } else { ink.fg }, mark: ink.accent };
    draw_marked(c, ui, (x0 + cols.text, ui.text_y(r, Face::Sans)), marked, cols.tag - cols.text - ui.px(DETAIL_GAP / 2.0));
    if let Some((word, swatch)) = &it.tag {
        chip(c, ui, r, x0 + cols.tag, word, Face::Tiny, *swatch);
    }
    let (kind_color, detail_color) = (if lit.focused { ink.muted } else { ink.faint }, ink.muted);
    if cols.kind >= 0 && !it.kind.is_empty() {
        let w = cols.detail - cols.kind - ui.px(DETAIL_GAP);
        ui.text.draw(c, (x0 + cols.kind, ui.text_y(r, Face::MonoTiny)), &it.kind, Face::MonoTiny, kind_color, w);
    }
    if let Some(icon) = it.mark {
        right -= icons::side(ui);
        icons::draw_in(c, ui, icon, r, right, kind_color);
        right -= ui.px(GAP);
    }
    let room = right - (x0 + cols.detail);
    if room > 0 && !it.secondary.is_empty() {
        let shown = if cols.sentences { it.secondary.as_str().into() } else { ui.text.fit_middle(&it.secondary, Face::Small, room) };
        ui.text.draw(c, (x0 + cols.detail, ui.text_y(r, Face::Small)), &shown, Face::Small, detail_color, room);
    }
}

/// Draws one result in its row `r`: the dot, the text with its `marks`, the tag, and the
/// secondary text at the right, brighter in the cursor's row, as `lit` says.
fn draw_item(c: &mut Canvas, ui: &mut Ui, r: Rect, it: &PaletteItem, marks: &[usize], lit: RowLit) {
    let ink = lit.ink(ui.theme);
    let face = Face::Sans;
    let pad = ui.px(ITEM_INSET);
    let mut x = r.x + pad;
    let right = r.right() - pad;
    if let Some(color) = it.color {
        x = dot(c, ui, r, x, DOT_SIZE, color, !it.hollow) + ui.px(GAP);
    }
    let ty = ui.text_y(r, face);
    let marked = Marked { text: &it.text, face, marks, color: if it.dim { ink.faint } else { ink.fg }, mark: ink.accent };
    let text_w = marked_width(ui, &marked).ceil() as i32;
    let tag_w = it.tag.as_ref().map_or(0, |(w, _)| chip_width(ui, w, Face::Tiny) + ui.px(GAP));
    let sec_face = Face::MonoTiny;
    let sec_w = if it.secondary.is_empty() { 0 } else { ui.text.measure(&it.secondary, sec_face).ceil() as i32 };
    let gap = ui.px(DETAIL_GAP);
    // The details get what the text leaves, but at most half.
    let room = (right - x).max(0);
    let sec_room = if sec_w == 0 { 0 } else { sec_w.min((room - text_w - tag_w - gap).max(room / 2)).max(0) };
    let text_room = (if sec_room > 0 { room - sec_room - gap } else { room }) - tag_w;
    let drawn = draw_marked(c, ui, (x, ty), marked, text_room);
    if let Some((word, swatch)) = &it.tag {
        chip(c, ui, r, x + drawn + ui.px(GAP), word, Face::Tiny, *swatch);
    }
    if sec_room > 0 {
        let sy = ui.text_y(r, sec_face);
        let w = sec_w.min(sec_room);
        ui.text.draw(c, (right - w, sy), &it.secondary, sec_face, if lit.focused { ink.muted } else { ink.faint }, sec_room);
    }
}

/// Draws one thing to do in its row `r`: the text with its `marks`, why it cannot be done now
/// (or where the thing to go to is) after it, and its key at the right, both brighter in the
/// cursor's row (`lit`). The text comes first where the row is narrow.
fn draw_command(c: &mut Canvas, ui: &mut Ui, r: Rect, it: &PaletteItem, marks: &[usize], lit: RowLit) {
    let ink = lit.ink(ui.theme);
    let pad = ui.px(ITEM_INSET);
    let (x, mut right) = (r.x + pad, r.right() - pad);
    let quiet = if lit.focused { ink.muted } else { ink.faint };
    if !it.key.is_empty() {
        let w = ui.text.measure(&it.key, Face::MonoTiny).ceil() as i32;
        ui.text.draw(c, (right - w, ui.text_y(r, Face::MonoTiny)), &it.key, Face::MonoTiny, quiet, w + 1);
        right -= w + ui.px(DETAIL_GAP);
    }
    let color = match (it.dim, it.tells) {
        (true, _) => ink.faint,
        (false, true) => ink.muted,
        (false, false) => ink.fg,
    };
    let marked = Marked { text: &it.text, face: Face::Sans, marks, color, mark: ink.accent };
    let drawn = draw_marked(c, ui, (x, ui.text_y(r, Face::Sans)), marked, right - x);
    let after = x + drawn + ui.px(DETAIL_GAP);
    if !it.secondary.is_empty() && right - after >= ui.px(DETAIL_LEAST).min(ui.text.measure(&it.secondary, Face::Small).ceil() as i32) {
        ui.text.draw(c, (after, ui.text_y(r, Face::Small)), &it.secondary, Face::Small, quiet, right - after);
    }
}

/// Draws the title of a group in its row `r`, close over the group's first item.
fn draw_title(c: &mut Canvas, ui: &mut Ui, r: Rect, title: &str) {
    let (x, h) = (r.x + ui.px(ITEM_INSET), ui.line_h(Face::Caps));
    let line = Rect::new(r.x, r.bottom() - h - ui.px(TITLE_PAD), r.w, h);
    ui.text.draw(c, (x, ui.text_y(line, Face::Caps)), title, Face::Caps, ui.theme.fg_faint, r.right() - x);
}

/// The characters of `text` that `words` found by the starts of its words, in their order.
pub(super) fn word_marks(words: &mut [(&str, Matcher)], text: &str) -> Vec<usize> {
    let mut marks: Vec<usize> = words.iter_mut().filter(|(_, m)| m.by_starts(text)).filter_map(|(_, m)| m.indices(text)).flat_map(|(_, at)| at).collect();
    marks.sort_unstable();
    marks.dedup();
    marks
}

/// The heading over the query ([`Palette::set_heading`]).
struct Heading {
    title: String,
    note: String,
    warns: bool,
}

impl Heading {
    /// The heading as it stands in lines `w` wide, `HEADING_LINES` at most, each with where its
    /// note starts. The title takes a line at most, cut in the middle, so that a long name
    /// leaves the note its line; what is too long for the last line is still in it, to be cut as
    /// it is drawn.
    fn lines(&self, ui: &mut Ui, w: i32) -> Vec<(String, usize)> {
        // The dot stays with the title: no line starts with it.
        let dot = "\u{a0}·";
        let room = w - ui.text.measure(dot, Face::Small).ceil() as i32;
        let title = ui.text.fit_middle(&self.title, Face::Small, room).into_owned();
        let whole = if self.note.is_empty() { title.clone() } else { format!("{title}{dot} {}", self.note) };
        let mut lines = wrap(ui.text, &whole, Face::Small, w);
        if lines.len() > HEADING_LINES {
            lines.truncate(HEADING_LINES);
            lines[HEADING_LINES - 1].end = whole.len();
        }
        lines.into_iter().map(|l| (whole[l.clone()].to_string(), title.len().clamp(l.start, l.end) - l.start)).collect()
    }
}

/// A row of the list: the title of a group, by the first of its items, or a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    /// The group of this item (an index into the items).
    Title(usize),
    /// A result (an index into the ranked ones).
    Result(usize),
}

pub struct Palette {
    /// What stands over the query, if anything.
    heading: Option<Heading>,
    /// The secondary texts are sentences in a column of their own.
    sentences: bool,
    field: TextField,
    items: Vec<PaletteItem>,
    ranked: Vec<(usize, Vec<usize>)>,
    /// The items are things to do, with keys ([`Palette::set_commands`]).
    commands: bool,
    /// The results with the titles of their groups between them, a row each.
    lines: Vec<Line>,
    /// `lines`, as a popup's rows: the cursor's row is lit while the field has the keys.
    rows: Rows,
    /// Shown, dim, when nothing matches.
    empty_text: String,
    /// The keys under the list, each with what it does.
    footer: Vec<(String, String)>,
    panel: Rect,
    /// The items found past their line, and the query they were found for
    /// ([`Palette::set_found_past`]).
    past: Option<(String, Vec<usize>)>,
    /// How many of the results, the first ones, are there by their line.
    by_line: usize,
}

impl Palette {
    /// A palette over `items`, with `placeholder` in its empty field.
    pub fn new(items: Vec<PaletteItem>, placeholder: &str) -> Palette {
        let mut field = TextField::single_line();
        field.set_placeholder(placeholder);
        field.set_face(Face::Large);
        let mut p = Palette {
            heading: None,
            sentences: false,
            field,
            items,
            ranked: Vec::new(),
            commands: false,
            lines: Vec::new(),
            rows: Rows::default(),
            empty_text: "Nothing matches".into(),
            footer: [("Enter", "open"), ("Ctrl+Enter", "in a new tab"), ("Esc", "close")].iter().map(|(k, w)| (k.to_string(), w.to_string())).collect(),
            panel: Rect::default(),
            past: None,
            by_line: 0,
        };
        p.rank();
        p
    }

    /// The keys under the list, each with what it does.
    pub fn set_footer(&mut self, keys: &[(&str, &str)]) {
        self.footer = keys.iter().map(|(k, w)| (k.to_string(), w.to_string())).collect();
    }

    /// A heading over the query, which stays while it is typed: `title` says what the items are
    /// about, and `note`, if it is not empty, what there is to know of it, in the theme's
    /// warning colour if it `warns`. It wraps to a second line, which is cut with an ellipsis.
    pub fn set_heading(&mut self, title: &str, note: &str, warns: bool) {
        self.heading = Some(Heading { title: title.into(), note: note.into(), warns });
    }

    /// The heading's title, its note, and whether that warns.
    pub fn heading(&self) -> Option<(&str, &str, bool)> {
        self.heading.as_ref().map(|h| (h.title.as_str(), h.note.as_str(), h.warns))
    }

    /// The items' secondary texts are sentences: they stand in a column of their own after the
    /// texts, whether or not an item has a kind, and one that is too long is cut at its end.
    pub fn set_sentences(&mut self) {
        self.sentences = true;
    }

    /// The items are things to do (see the module): each with its key, found by the starts of
    /// its words. The list is one to read through as well, so it is taller where there is room.
    pub fn set_commands(&mut self) {
        self.commands = true;
        self.rank();
    }

    /// The items, for the caller to change how they look while the palette is open (greyed or
    /// not, and why). They keep their order until the query changes: nothing moves under the
    /// highlight.
    pub fn items_mut(&mut self) -> &mut [PaletteItem] {
        &mut self.items
    }

    /// The titles shown, each with the text of the first item under it, top to bottom.
    pub fn titles(&self) -> Vec<(&'static str, &str)> {
        let of = |l: &Line| match *l {
            Line::Title(i) => Some((self.items[i].group, self.items[i].text.as_str())),
            Line::Result(_) => None,
        };
        self.lines.iter().filter_map(of).collect()
    }

    /// The items whose whole text, with their extra words, holds the characters of `query` in
    /// order where their line shows only its start (a long statement in the history): the
    /// caller looks through the whole texts, which the palette does not hold, on a thread of its
    /// own, and gives what it found for the query it looked for. Those whose line does not match
    /// come after the ones whose line does, in the caller's order, without marks. They count
    /// while the query is `query`; the highlight stays on its item.
    pub fn set_found_past(&mut self, query: &str, found: Vec<usize>) {
        self.past = Some((query.to_string(), found));
        if self.field.text() == query {
            let keep = self.current();
            self.rank();
            if let Some(k) = keep.and_then(|i| self.ranked.iter().position(|(j, _)| *j == i)) {
                self.rows.cursor = self.row_of(k);
            }
        }
    }

    /// What the empty field says (items that arrived late, and how many).
    pub fn set_placeholder(&mut self, s: &str) {
        self.field.set_placeholder(s);
    }

    /// What shows when nothing matches.
    pub fn set_empty_text(&mut self, s: &str) {
        self.empty_text = s.to_string();
    }

    /// Replaces the items (they arrived late, as a recent list read on a worker); the query
    /// stays and the highlight stays on its item if it is still there, or one with its text (its
    /// detail changed). Items found past their line before are dropped: they were the old items'.
    pub fn set_items(&mut self, items: Vec<PaletteItem>) {
        let keep = self.current().map(|i| self.items[i].clone());
        self.items = items;
        self.past = None;
        self.rank();
        let at = |same: &dyn Fn(&PaletteItem) -> bool| self.ranked.iter().position(|(i, _)| same(&self.items[*i]));
        if let Some(k) = keep.and_then(|it| at(&|i| *i == it).or_else(|| at(&|i| i.text == it.text))) {
            self.rows.cursor = self.row_of(k);
        }
    }

    /// The row of result `k`.
    fn row_of(&self, k: usize) -> Option<usize> {
        self.lines.iter().position(|l| *l == Line::Result(k))
    }

    /// The result on row `row`; none on a title.
    fn result_at(&self, row: usize) -> Option<usize> {
        match self.lines.get(row)? {
            Line::Result(k) => self.ranked.get(*k).map(|(i, _)| *i),
            Line::Title(_) => None,
        }
    }

    pub fn query(&self) -> String {
        self.field.text()
    }

    pub fn set_query(&mut self, q: &str) {
        self.field.set_text(q);
        self.rank();
    }

    /// The highlighted item's index into the items.
    pub fn current(&self) -> Option<usize> {
        self.rows.cursor.and_then(|c| self.result_at(c))
    }

    /// The items shown, best first, with their matched characters.
    pub fn results(&self) -> impl Iterator<Item = (&PaletteItem, &[usize])> {
        self.ranked.iter().map(|(i, m)| (&self.items[*i], m.as_slice()))
    }

    /// The items whose line matches the query as it is, by their index into the items; `None`
    /// when they fill the results, so that no item found past its line could show. The caller
    /// looks past the lines of the other items only ([`Palette::set_found_past`]).
    pub fn line_matches(&self) -> Option<impl Iterator<Item = usize> + '_> {
        (self.by_line < MAX_RESULTS).then(|| self.ranked[..self.by_line].iter().map(|(i, _)| *i))
    }

    /// The palette takes the focus when it opens: its field gets the input method.
    pub fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.field.set_focused(host, focused);
    }

    fn rank(&mut self) {
        let q = self.field.text();
        let listed = (0..self.items.len()).filter(|&i| !self.items[i].last);
        let typed = !q.trim().is_empty();
        self.ranked = if !typed {
            let ranked: Vec<_> = listed.filter(|&i| !self.items[i].tail).take(MAX_RESULTS).map(|i| (i, Vec::new())).collect();
            self.by_line = ranked.len();
            ranked
        } else if self.commands {
            let ranked = self.rank_commands(&q);
            self.by_line = ranked.len();
            ranked
        } else {
            let mut m = Matcher::new(&q);
            // The text and the extra words are scored as one; the marks show in the text. One
            // buffer serves every item in turn.
            let haystack = |hay: &mut String, it: &PaletteItem| {
                hay.clear();
                hay.push_str(&it.text);
                if !it.extra.is_empty() {
                    hay.push(' ');
                    hay.push_str(&it.extra);
                }
            };
            let mut hay = String::new();
            let mut scored: Vec<(usize, i32)> = Vec::new();
            let mut lined = vec![false; self.items.len()];
            for i in listed {
                haystack(&mut hay, &self.items[i]);
                if let Some(s) = m.score(&hay) {
                    scored.push((i, s));
                    lined[i] = true;
                }
            }
            // Only lines are scored. An item found past its line, for this query, comes after
            // the items whose line matches, in the caller's order, without a score or marks.
            let past: Vec<usize> = match &self.past {
                Some((found_for, found)) if *found_for == q => found.iter().copied().filter(|&i| !lined.get(i).copied().unwrap_or(true)).collect(),
                _ => Vec::new(),
            };
            // A greyed item comes after all that can be chosen, however well it matches: Enter
            // takes the first. Ties go to the shorter text, then to the caller's order (recent
            // first): the extra words' length says nothing about the item.
            scored.sort_by(|a, b| {
                (self.items[a.0].dim.cmp(&self.items[b.0].dim))
                    .then(b.1.cmp(&a.1))
                    .then(self.items[a.0].text.len().cmp(&self.items[b.0].text.len()))
                    .then(a.0.cmp(&b.0))
            });
            scored.truncate(MAX_RESULTS);
            let mut ranked: Vec<(usize, Vec<usize>)> = scored
                .into_iter()
                .map(|(i, _)| {
                    let it = &self.items[i];
                    // Matched together with the extra words: the marks that fall in the text.
                    let marks = match m.indices(&it.text) {
                        Some((_, marks)) => marks,
                        None => {
                            let n = it.text.chars().count();
                            haystack(&mut hay, it);
                            m.indices(&hay).map(|(_, marks)| marks.into_iter().filter(|&k| k < n).collect()).unwrap_or_default()
                        }
                    };
                    (i, marks)
                })
                .collect();
            self.by_line = ranked.len();
            let room = MAX_RESULTS - ranked.len();
            ranked.extend(past.into_iter().take(room).map(|i| (i, Vec::new())));
            ranked
        };
        // What stands last is there whatever is typed, its marks where it matches too.
        let mut m = Matcher::new(&q);
        for (i, it) in self.items.iter().enumerate().filter(|(_, it)| it.last) {
            self.ranked.push((i, m.indices(&it.text).map(|(_, marks)| marks).unwrap_or_default()));
        }
        // The titles: of every group while nothing is typed, then of the tail's only.
        self.lines.clear();
        let mut group = "";
        for (k, (i, _)) in self.ranked.iter().enumerate() {
            let it = &self.items[*i];
            if (!typed || it.tail) && it.group != group {
                self.lines.push(Line::Title(*i));
                group = it.group;
            }
            self.lines.push(Line::Result(k));
        }
        self.rows.set_count(self.lines.len());
        self.rows.cursor = self.row_of(0);
        self.rows.scroll_top();
    }

    /// The things to do that `q` finds, best first with the matched characters of their texts:
    /// those of which every word typed is made of the starts of words, in the text or in the
    /// extra ones, or names the key, a word typed whole before the start of one. What can be
    /// done comes before what is greyed, and what matches alike keeps the caller's order. The
    /// tail comes after them all, matched as names are.
    fn rank_commands(&self, q: &str) -> Vec<(usize, Vec<usize>)> {
        // Written with a capital or without: these are words, not names.
        let q = q.to_lowercase();
        let mut words: Vec<(&str, Matcher)> = q.split_whitespace().map(|w| (w, Matcher::new(w))).collect();
        let mut found: Vec<(usize, i32)> = Vec::new();
        for (i, it) in self.items.iter().enumerate().filter(|(_, it)| !it.last && !it.tail) {
            let key = it.key.to_lowercase();
            let score = words.iter_mut().try_fold(0, |sum, (w, m)| {
                let whole = |text: &str| text.split(|c: char| !c.is_alphanumeric()).any(|x| x.to_lowercase() == *w);
                let all = if whole(&it.text) || whole(&it.extra) { WHOLE_WORD } else { 0 };
                // "ctrl+e" and "f4" are looked for whole: every "Ctrl+Shift" has a C and an S.
                let one = if key == *w || (w.contains('+') && key.contains(*w)) {
                    KEY_FOUND
                } else if m.by_starts(&it.text) {
                    m.score(&it.text)? + IN_TEXT + all
                } else if m.by_starts(&it.extra) {
                    m.score(&it.extra)? + all
                } else {
                    return None;
                };
                Some(sum + one)
            });
            found.extend(score.map(|s| (i, s)));
        }
        found.sort_by(|a, b| self.items[a.0].dim.cmp(&self.items[b.0].dim).then(b.1.cmp(&a.1)).then(a.0.cmp(&b.0)));
        let mut ranked: Vec<(usize, Vec<usize>)> = found.into_iter().take(MAX_RESULTS).map(|(i, _)| (i, word_marks(&mut words, &self.items[i].text))).collect();
        // "order lines" is "order_lines" too.
        let mut name = Matcher::new(&q.split_whitespace().collect::<String>());
        let mut names: Vec<(usize, i32)> =
            self.items.iter().enumerate().filter(|(_, it)| it.tail).filter_map(|(i, it)| Some((i, name.score(&it.text)?))).collect();
        names.sort_by(|a, b| b.1.cmp(&a.1).then(self.items[a.0].text.len().cmp(&self.items[b.0].text.len())).then(a.0.cmp(&b.0)));
        let room = MAX_RESULTS - ranked.len();
        ranked.extend(names.into_iter().take(room).map(|(i, _)| (i, name.indices(&self.items[i].text).map(|(_, at)| at).unwrap_or_default())));
        ranked
    }

    /// Draws the palette over `window`, 64 from its top: the overlay recipe (raised, a
    /// `line_strong` border, corners of 8, the shadow), the heading if it has one, the query as
    /// its top row with a rule under it, the list inset 4, and the keys at the bottom.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        let t = ui.theme;
        let was = c.narrow_clip(window);
        let w = ui.px(SWITCHER_WIDTH).min(window.w - ui.px(2.0 * MARGIN));
        let field_h = QUERY_ROW.height(ui);
        let (inset, row_h, foot_h) = (ui.px(POPUP_PAD), Palette::row_h(ui), ui.px(FOOTER_HEIGHT));
        // The heading, over the text of the query.
        let head_x = ui.px(QUERY_INSET + TEXT_INSET);
        let head = self.heading.as_ref().map_or(Vec::new(), |h| h.lines(ui, w - 2 * head_x));
        let (head_line, head_pad) = (ui.line_h(Face::Small) + ui.px(LINE_GAP), ui.px(PANE_PAD));
        let head_h = if head.is_empty() { 0 } else { head_pad + head.len() as i32 * head_line };
        let around = head_h + field_h + 1 + 2 * inset + foot_h;
        // A list to read through is taller, while it stays as far from the window's bottom as
        // from its top. In a short window what is around the rows takes its room from them.
        let tall = if self.commands { (window.h - 2 * ui.px(SWITCHER_TOP) - around) / row_h } else { 0 };
        let most = tall.clamp(MAX_ROWS as i32, MAX_ROWS_TALL as i32).min((window.h - around) / row_h).max(1);
        let shown = (self.lines.len() as i32).clamp(1, most);
        let h = around + shown * row_h;
        let y = window.y + ui.px(SWITCHER_TOP).min((window.h - h).max(0) / 2);
        let p = Rect::new(window.x + (window.w - w) / 2, y, w, h);
        self.panel = p;
        panel(c, ui, p, PANEL_RADIUS * ui.scale);
        let note = if self.heading.as_ref().is_some_and(|h| h.warns) { t.warn } else { t.fg_muted };
        for (i, (line, at)) in (0..).zip(&head) {
            let spans = if *at < line.len() { vec![Span::new(*at..line.len(), Face::Small, 1)] } else { Vec::new() };
            ui.text.draw_spans(c, (p.x + head_x, p.y + head_pad + i * head_line), line, Face::Small, &spans, &[t.fg, note], w - 2 * head_x);
        }
        let top = p.y + head_h;
        let query = Rect::new(p.x + ui.px(QUERY_INSET), top + 1, p.w - ui.px(2.0 * QUERY_INSET), field_h - 1);
        self.field.set_plain(t.raised);
        self.field.draw(c, ui, query);
        c.fill(Rect::new(p.x + 1, top + field_h, p.w - 2, 1), t.line);
        let list = Rect::new(p.x + inset, top + field_h + 1 + inset, p.w - 2 * inset, shown * row_h);
        self.draw_results(c, ui, list, row_h);
        let foot = Rect::new(p.x + 1, p.bottom() - foot_h, p.w - 2, foot_h - 1);
        let keys: Vec<(&str, &str)> = self.footer.iter().map(|(k, w)| (k.as_str(), w.as_str())).collect();
        key_footer(c, ui, foot, &keys);
        c.set_clip(was);
    }

    /// The height of a result's row: a line of the sans face and its padding, at least the
    /// design's height.
    fn row_h(ui: &Ui) -> i32 {
        (ui.line_h(Face::Sans) + ui.px(ROW_PAD)).max(ui.px(PALETTE_ROW_HEIGHT))
    }

    /// Lays the results out in `r` in rows `row_h` tall and draws them, or what shows when there
    /// are none. The cursor's row is lit whole whatever has the focus: the field has the keys.
    fn draw_results(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, row_h: i32) {
        self.rows.layout(ui, r, row_h, self.lines.len());
        // A title is not lit under the pointer: there is nothing to choose.
        self.rows.hover = self.rows.hover.filter(|&i| matches!(self.lines.get(i), Some(Line::Result(_))));
        if self.ranked.is_empty() && !self.empty_text.is_empty() {
            let was = c.narrow_clip(r);
            let row = Rect::new(r.x, r.y, r.w, row_h);
            ui.text.draw(
                c,
                (r.x + ui.px(TEXT_INSET), ui.text_y(row, Face::Sans)),
                &self.empty_text,
                Face::Sans,
                ui.theme.fg_muted,
                r.w - ui.px(2.0 * TEXT_INSET),
            );
            c.set_clip(was);
        }
        let look = Look { focused: true, inset: 0.0, gap: true, marked: None };
        // Things to do have no columns, whose widths would be those of every table.
        let cols = if self.commands { None } else { Columns::of(ui, &self.items, r.w - 2 * ui.px(ITEM_INSET), self.sentences) };
        let (items, ranked, lines, commands) = (&self.items, &self.ranked, &self.lines, self.commands);
        self.rows.draw_with(c, ui, look, |c, ui, i, rr, lit| {
            let (k, marks) = match lines[i] {
                Line::Title(k) => return draw_title(c, ui, rr, items[k].group),
                Line::Result(k) => &ranked[k],
            };
            match cols {
                Some(cols) => draw_columns(c, ui, rr, &items[*k], marks, lit, cols),
                None if commands => draw_command(c, ui, rr, &items[*k], marks, lit),
                None => draw_item(c, ui, rr, &items[*k], marks, lit),
            }
        });
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<PaletteAction> {
        let composing = self.field.preedit().is_some();
        match input {
            Input::Key(k) if !composing => match &k.key {
                Key::Named(NamedKey::Escape) => return Reply::Action(PaletteAction::Closed),
                Key::Named(NamedKey::Enter) => {
                    return match self.current() {
                        Some(index) => Reply::Action(PaletteAction::Chosen { index, alt: k.mods.control_key() }),
                        None => Reply::Handled,
                    };
                }
                Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::PageUp | NamedKey::PageDown) => {
                    let lines = &self.lines;
                    return match self.rows.key_in(ui, &k.key, &|i| matches!(lines[i], Line::Result(_))) {
                        Some(true) => {
                            // The first of a group shows with its title.
                            if let Some(above) = self.rows.cursor.and_then(|c| c.checked_sub(1)).filter(|&i| matches!(self.lines[i], Line::Title(_))) {
                                self.rows.reveal(above, ui.now);
                            }
                            Reply::Redraw
                        }
                        _ => Reply::Handled,
                    };
                }
                _ => {}
            },
            Input::Press { x, y, .. } if !self.panel.contains(*x, *y) => return Reply::Action(PaletteAction::Closed),
            // A title takes no cursor; the scrollbar beside it is the list's.
            Input::Press { x, y, .. }
                if !self.rows.scrollbar().is_some_and(|b| b.contains(*x, *y)) && self.rows.row_at(*x, *y).is_some_and(|i| self.result_at(i).is_none()) =>
            {
                return Reply::Handled;
            }
            Input::Press { x, y, .. } | Input::PointerMove { x, y } if self.rows.rect().contains(*x, *y) || matches!(input, Input::PointerMove { .. }) => {
                if let Some(r) = self.rows.handle(ui, input) {
                    return match r {
                        Reply::Action(ListAction::Select(i) | ListAction::Activate(i)) if matches!(input, Input::Press { .. }) => match self.result_at(i) {
                            Some(index) => Reply::Action(PaletteAction::Chosen { index, alt: false }),
                            None => Reply::Handled,
                        },
                        other => other.forget(),
                    };
                }
            }
            Input::WheelLines { .. } | Input::WheelPixels { .. } | Input::Release { .. } | Input::PointerLeft => {
                // They scroll or light the list; none of them chooses or closes.
                return self.rows.handle(ui, input).map_or(Reply::Handled, Reply::forget);
            }
            _ => {}
        }
        match self.field.handle(ui, host, input) {
            Reply::Action(FieldAction::Changed) => {
                self.rank();
                Reply::Redraw
            }
            Reply::Ignored => Reply::Handled,
            other => other.forget(),
        }
    }

    pub fn animating(&self) -> bool {
        self.rows.animating() || self.field.animating()
    }

    pub fn animate(&mut self, now: std::time::Instant) -> bool {
        self.rows.animate(now) | self.field.animate(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::widgets::MemoryHost;
    use crate::window::{ModifiersState, MouseButton};
    use std::time::Instant;

    /// An item that cannot be chosen comes after those that can, however well it matches: Enter
    /// takes the first.
    #[test]
    fn greyed_items_rank_last() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let greyed = PaletteItem { dim: true, ..PaletteItem::new("Who runs what", "needs a right") };
        let mut p = Palette::new(vec![greyed, PaletteItem::new("Slow queries, and who ran them", "")], "");
        p.set_query("who");
        let names: Vec<String> = p.results().map(|(it, _)| it.text.clone()).collect();
        assert_eq!(names, ["Slow queries, and who ran them", "Who runs what"]);
        let enter = Input::named(NamedKey::Enter, ModifiersState::empty());
        assert_eq!(p.handle(&mut ui, &mut host, &enter), Reply::Action(PaletteAction::Chosen { index: 1, alt: false }));
        p.set_query("");
        assert_eq!(p.results().next().unwrap().0.text, "Who runs what", "without a query the caller's order stays");
    }

    /// Typing ranks; empty keeps the caller's order; keys move; Enter and Ctrl+Enter choose; a
    /// click outside closes.
    #[test]
    fn ranks_as_typed_and_chooses() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let items = ["ACME ERP prod", "ACME ERP test", "shop-pg", "Local", "analytics replica"].iter().map(|s| PaletteItem::new(s, "")).collect();
        let mut p = Palette::new(items, "Connect to…");
        p.set_focused(&mut host, true);
        assert!(host.ime_allowed);
        let mut buf = vec![0u32; 800 * 600];
        let mut c = Canvas::new(&mut buf, 800, 600);
        let win = Rect::new(0, 0, 800, 600);
        p.draw(&mut c, &mut ui, win);
        let names = |p: &Palette| p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>();
        assert_eq!(names(&p)[0], "ACME ERP prod", "the caller's order");
        for ch in ["e", "r", "p", "t"] {
            p.handle(&mut ui, &mut host, &Input::typed(ch));
        }
        assert_eq!(names(&p), ["ACME ERP test"]);
        assert_eq!(p.results().next().unwrap().1, &[5, 6, 7, 9]);
        p.handle(&mut ui, &mut host, &Input::named(NamedKey::Backspace, ModifiersState::empty()));
        assert_eq!(names(&p).len(), 2);
        p.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, ModifiersState::empty()));
        assert_eq!(
            p.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)),
            Reply::Action(PaletteAction::Chosen { index: 1, alt: true })
        );
        p.set_query("zzz");
        assert_eq!(p.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::empty())), Reply::Handled, "nothing to choose");
        p.set_query("");
        p.draw(&mut c, &mut ui, win);
        let row = p.rows.row_rect(2);
        let click = Input::Press { x: (row.x + 30) as f64, y: (row.y + 5) as f64, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        assert_eq!(p.handle(&mut ui, &mut host, &click), Reply::Action(PaletteAction::Chosen { index: 2, alt: false }));
        let outside = Input::Press { x: 5.0, y: 590.0, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        assert_eq!(p.handle(&mut ui, &mut host, &outside), Reply::Action(PaletteAction::Closed));
        assert_eq!(p.handle(&mut ui, &mut host, &Input::named(NamedKey::Escape, ModifiersState::empty())), Reply::Action(PaletteAction::Closed));
    }

    /// The wheel, a release and the pointer leaving scroll or light the list, and never close
    /// the palette or choose, whatever the list makes of them.
    #[test]
    fn the_wheel_and_the_pointer_never_close() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let items = (0..40).map(|i| PaletteItem::new(&format!("connection {i}"), "")).collect();
        let mut p = Palette::new(items, "");
        let mut buf = vec![0u32; 800 * 600];
        let mut c = Canvas::new(&mut buf, 800, 600);
        p.draw(&mut c, &mut ui, Rect::new(0, 0, 800, 600));
        let row = p.rows.row_rect(1);
        let (x, y) = ((row.x + 30) as f64, (row.y + 5) as f64);
        let mods = ModifiersState::empty();
        for input in [
            Input::PointerMove { x, y },
            Input::WheelLines { x: 0.0, y: -3.0, mods },
            Input::WheelPixels { x: 0.0, y: 40.0 },
            Input::Release { x, y, button: MouseButton::Left },
            Input::PointerLeft,
        ] {
            let reply = p.handle(&mut ui, &mut host, &input);
            assert!(!matches!(reply, Reply::Action(_)), "{input:?}: {reply:?}");
        }
    }

    /// An item that stands last comes after every match, however well it matches itself, and is
    /// still there, and what Enter takes, when nothing else matches.
    #[test]
    fn what_stands_last_stays_last() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let last = PaletteItem { last: true, ..PaletteItem::new("New connection…", "") };
        let mut p = Palette::new(vec![last.clone(), PaletteItem::new("the newest connection there is", ""), PaletteItem::new("shop-pg", "")], "");
        let names = |p: &Palette| p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>();
        let enter = Input::named(NamedKey::Enter, ModifiersState::empty());
        assert_eq!(names(&p), ["the newest connection there is", "shop-pg", "New connection…"]);
        p.set_query("new connection");
        assert_eq!(names(&p), ["the newest connection there is", "New connection…"], "the better match stays last");
        assert_eq!(p.handle(&mut ui, &mut host, &enter), Reply::Action(PaletteAction::Chosen { index: 1, alt: false }));
        p.set_query("shop");
        assert_eq!(names(&p), ["shop-pg", "New connection…"], "it need not match");
        p.set_query("zzz");
        assert_eq!(names(&p), ["New connection…"]);
        assert_eq!(p.handle(&mut ui, &mut host, &enter), Reply::Action(PaletteAction::Chosen { index: 0, alt: false }));
        // Past the most results a palette keeps, it is still there.
        let many = (0..MAX_RESULTS + 5).map(|i| PaletteItem::new(&format!("connection {i}"), "")).chain([last]).collect();
        let mut p = Palette::new(many, "");
        for query in ["", "connection"] {
            p.set_query(query);
            assert_eq!(names(&p).len(), MAX_RESULTS + 1, "{query:?}");
            assert_eq!(names(&p).last().map(String::as_str), Some("New connection…"), "{query:?}");
        }
    }

    /// Things to do in two groups, one greyed and one that only tells, and two tables.
    fn commands() -> Palette {
        let item = |group, text: &str, key: &str, extra: &str| PaletteItem { group, key: key.into(), extra: extra.into(), ..PaletteItem::new(text, "") };
        let table = |name: &str| PaletteItem { group: "Tables", tail: true, ..PaletteItem::new(name, "") };
        let mut p = Palette::new(
            vec![
                PaletteItem { dim: true, ..item("Run", "Cancel the query", "Esc", "stop abort") },
                item("Run", "Run the statement", "Ctrl+Enter", "execute"),
                item("Tabs", "New tab", "Ctrl+T", "open"),
                PaletteItem { tells: true, ..item("Tabs", "Go to the tab", "F4", "") },
                table("stock"),
                table("customer_stops"),
            ],
            "",
        );
        p.set_commands();
        p
    }

    /// With nothing typed, things to do stand under their groups' titles, which the keys pass
    /// over and a click does not choose; the tables are not listed.
    #[test]
    fn things_to_do_in_groups() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut p = commands();
        let mut buf = vec![0u32; 800 * 600];
        p.draw(&mut Canvas::new(&mut buf, 800, 600), &mut ui, Rect::new(0, 0, 800, 600));
        let names = p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>();
        assert_eq!(names, ["Cancel the query", "Run the statement", "New tab", "Go to the tab"], "the caller's order, greyed or not");
        assert_eq!(p.titles(), [("Run", "Cancel the query"), ("Tabs", "New tab")]);
        let mut seen = vec![p.current()];
        for _ in 0..3 {
            p.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, ModifiersState::empty()));
            seen.push(p.current());
        }
        assert_eq!(seen, [Some(0), Some(1), Some(2), Some(3)], "past the title between them");
        let click = |r: Rect| Input::Press { x: (r.x + 30) as f64, y: (r.y + 5) as f64, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        let (title, under) = (p.rows.row_rect(3), p.rows.row_rect(4));
        assert_eq!(p.handle(&mut ui, &mut host, &click(title)), Reply::Handled);
        assert_eq!(p.handle(&mut ui, &mut host, &click(under)), Reply::Action(PaletteAction::Chosen { index: 2, alt: false }));
    }

    /// The scrollbar beside a title is the scrollbar still: its thumb drags, and a press on its
    /// track turns a page.
    #[test]
    fn the_scrollbar_beside_a_title() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        // A title before every item.
        const GROUPS: [&str; 2] = ["Run", "Tabs"];
        let items = (0..60).map(|i| PaletteItem { group: GROUPS[i % 2], ..PaletteItem::new(&format!("thing {i}"), "") }).collect();
        let mut p = Palette::new(items, "");
        p.set_commands();
        let mut buf = vec![0u32; 800 * 600];
        p.draw(&mut Canvas::new(&mut buf, 800, 600), &mut ui, Rect::new(0, 0, 800, 600));
        let bar = p.rows.scrollbar().expect("more rows than fit");
        let x = bar.thumb.x as f64 + 1.0;
        let press = |y: f64| Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        let beside_title = |p: &Palette, y: f64| p.rows.row_at(x, y).is_some_and(|i| p.result_at(i).is_none());

        let y = bar.thumb.y as f64 + 3.0;
        assert!(beside_title(&p, y) && bar.on_thumb(x, y));
        p.handle(&mut ui, &mut host, &press(y));
        assert!(p.rows.dragging());
        p.handle(&mut ui, &mut host, &Input::PointerMove { x, y: y + 40.0 });
        let dragged = p.rows.offset();
        assert!(dragged > 0);
        p.handle(&mut ui, &mut host, &Input::Release { x, y: y + 40.0, button: MouseButton::Left });

        let bar = p.rows.scrollbar().expect("still");
        let y = (bar.thumb.bottom() + 2..bar.track.bottom()).map(f64::from).find(|&y| beside_title(&p, y)).expect("a title beside the track");
        p.handle(&mut ui, &mut host, &press(y));
        assert!(p.rows.offset() > dragged, "a page down");
    }

    /// Typing finds what to do by the starts of its words, by the words that do not show and by
    /// its key; what can be done now first; the tables after them all, under their title.
    #[test]
    fn things_to_do_as_typed() {
        let mut p = commands();
        let mut found = |q: &str| {
            p.set_query(q);
            (p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>(), p.titles().iter().map(|(t, _)| *t).collect::<Vec<_>>())
        };
        assert_eq!(found("execute").0, ["Run the statement"]);
        assert_eq!(found("nt").0, ["New tab"]);
        assert_eq!(found("tab NEW").0, ["New tab"], "in any order, written anyhow");
        assert_eq!(found("un").0, Vec::<String>::new(), "a letter in the middle of a word is no word");
        assert_eq!(found("f4").0, ["Go to the tab"]);
        assert_eq!(found("ctrl+").0, ["Run the statement", "New tab"]);
        assert_eq!(found("customer stops").0, ["customer_stops"]);
        assert_eq!(found("the").0, ["Run the statement", "Go to the tab", "Cancel the query"], "the greyed one last");
        assert_eq!(found("sto"), (vec!["Cancel the query".to_string(), "stock".into(), "customer_stops".into()], vec!["Tables"]));
    }

    /// A word typed whole goes before one that it only starts, wherever the two stand.
    #[test]
    fn a_whole_word_goes_first() {
        let item = |text: &str, extra: &str| PaletteItem { extra: extra.into(), ..PaletteItem::new(text, "") };
        let mut p = Palette::new(vec![item("Edit connections.toml", ""), item("Switch to another server", "connect change")], "");
        p.set_commands();
        p.set_query("connect");
        assert_eq!(p.results().map(|(it, _)| it.text.as_str()).collect::<Vec<_>>(), ["Switch to another server", "Edit connections.toml"]);
        p.set_query("connecti");
        assert_eq!(p.results().map(|(it, _)| it.text.as_str()).collect::<Vec<_>>(), ["Edit connections.toml"]);
    }

    /// The caller greys and frees items while the palette is open: the order and the highlight
    /// stay.
    #[test]
    fn greying_moves_nothing() {
        let mut p = commands();
        p.set_query("the");
        let before = p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>();
        let current = p.current();
        for it in p.items_mut() {
            it.dim = !it.dim;
        }
        assert_eq!((p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>(), p.current()), (before, current));
    }

    /// In a window too short for ten rows the palette stays inside it; things to do, a list to
    /// read, take more rows where the window is tall.
    #[test]
    fn the_rows_follow_the_window() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut height = |tall: bool, h: i32| {
            let items = (0..40).map(|i| PaletteItem::new(&format!("item {i}"), "")).collect();
            let mut p = Palette::new(items, "");
            if tall {
                p.set_commands();
            }
            let win = Rect::new(0, 0, 800, h);
            let mut buf = vec![0u32; 800 * h as usize];
            p.draw(&mut Canvas::new(&mut buf, 800, h), &mut ui, win);
            assert!(p.panel.y >= 0 && p.panel.bottom() <= h, "{:?} in {h}", p.panel);
            p.panel.h
        };
        let ten = height(false, 1000);
        assert!(height(false, 300) < ten);
        assert!(height(true, 300) < ten);
        assert!(height(true, 1000) > ten);
        assert_eq!(height(true, 500), height(false, 500));
    }

    /// The dot of an item is filled, or a ring where the caller says so, in both layouts.
    #[test]
    fn a_hollow_dot_is_a_ring() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        for kind in ["", "PostgreSQL"] {
            let item = |hollow| PaletteItem { color: Some(0x12_34_56), hollow, kind: kind.into(), ..PaletteItem::new("shop", "") };
            let mut p = Palette::new(vec![item(false), item(true)], "");
            let (w, h) = (800, 400);
            let mut buf = vec![0u32; w * h];
            p.draw(&mut Canvas::new(&mut buf, w as i32, h as i32), &mut ui, Rect::new(0, 0, w as i32, h as i32));
            let middle = |i: usize| {
                let r = p.rows.row_rect(i);
                let x = r.x + ui.px(ITEM_INSET) + ui.px(DOT_SIZE) / 2;
                buf[(r.y + r.h / 2) as usize * w + x as usize] & 0xff_ff_ff
            };
            assert_eq!(middle(0), 0x12_34_56, "filled, kind {kind:?}");
            assert_ne!(middle(1), 0x12_34_56, "a ring, kind {kind:?}");
        }
    }

    /// Extra words find an item without showing; marks stay inside the shown text.
    #[test]
    fn extra_words_match() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let items = vec![PaletteItem { extra: "ACME 10.0.4.12 erp".into(), ..PaletteItem::new("ERP prod", "") }, PaletteItem::new("shop-pg", "")];
        let mut p = Palette::new(items, "");
        p.set_query("10.0.4");
        let found: Vec<(String, Vec<usize>)> = p.results().map(|(it, m)| (it.text.clone(), m.to_vec())).collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "ERP prod");
        assert!(found[0].1.iter().all(|&k| k < "ERP prod".len()), "{found:?}");
        p.set_query("shop");
        assert_eq!(p.results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>(), ["shop-pg"]);
        let _ = (&mut ui, &mut host);
    }

    /// Items with a kind are laid out in columns from the widths of all the items, a dot's place
    /// kept on every row; a long text is cut at the column's limit, and a narrow palette gives up
    /// the kind's column first. Items without a kind keep the plain layout.
    #[test]
    fn items_with_a_kind_in_columns() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let item = |name: &str, kind: &str, color: Option<u32>| PaletteItem { kind: kind.into(), color, ..PaletteItem::new(name, "10.0.4.12 · erp") };
        let tag = Some(("staging".to_string(), theme.dev.tinted()));
        let items = vec![item("ERP", "mssql", Some(theme.red)), PaletteItem { tag, ..item("Bookings TEST", "postgres", None) }];
        let cols = Columns::of(&mut ui, &items, 560, false).expect("columns");
        let gap = ui.px(DETAIL_GAP);
        assert_eq!(cols.text, ui.px(DOT_SIZE + GAP), "the dot's place, also on the row without one");
        assert_eq!(cols.tag, cols.text + ui.text.measure("Bookings TEST", Face::Sans).ceil() as i32 + gap, "after the widest text");
        assert_eq!(cols.kind, cols.tag + chip_width(&mut ui, "staging", Face::Tiny) + gap);
        assert_eq!(cols.detail, cols.kind + ui.text.measure("postgres", Face::MonoTiny).ceil() as i32 + gap);
        let long = vec![item(&"Monthly reporting warehouse ".repeat(4), "mssql", None)];
        assert_eq!(Columns::of(&mut ui, &long, 560, false).unwrap().tag, (560.0 * TEXT_COLUMN) as i32 + gap, "a long text is cut");
        let narrow = Columns::of(&mut ui, &items, 300, false).unwrap();
        assert_eq!((narrow.kind, narrow.detail), (-1, cols.kind), "no room for the kind's column");
        assert_eq!(Columns::of(&mut ui, &[PaletteItem::new("shop-pg", "postgres")], 560, false), None);
        // Drawn in a window too narrow for the panel's width.
        let mut p = Palette::new(items, "");
        let mut buf = vec![0u32; 320 * 600];
        p.draw(&mut Canvas::new(&mut buf, 320, 600), &mut ui, Rect::new(0, 0, 320, 600));
        assert_eq!(p.results().count(), 2);
    }

    /// Sentences stand in a column after the widest text though no item has a kind, and a mark
    /// takes room from its own row only, not from the column.
    #[test]
    fn sentences_in_a_column() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let load = PaletteItem { mark: Some(Icon::ChartColumn), ..PaletteItem::new("Load over time", "When was the server busy?") };
        let items = vec![load, PaletteItem::new("Slowest queries by average", "What takes the longest each time?")];
        let cols = Columns::of(&mut ui, &items, 560, true).expect("columns");
        let after = ui.text.measure("Slowest queries by average", Face::Sans).ceil() as i32 + ui.px(DETAIL_GAP);
        assert_eq!((cols.text, cols.kind, cols.detail), (0, -1, after));
        assert_eq!(Columns::of(&mut ui, &items, 560, false), None);

        // The marked row is drawn as the same row without its mark, but for its right end.
        let (w, h) = (560usize, 32usize);
        let mut draw = |it: &PaletteItem| {
            let mut buf = vec![0u32; w * h];
            draw_columns(
                &mut Canvas::new(&mut buf, w as i32, h as i32),
                &mut ui,
                Rect::new(0, 0, w as i32, h as i32),
                it,
                &[],
                RowLit { focused: false, under: None },
                cols,
            );
            buf
        };
        let (with, without) = (draw(&items[0]), draw(&PaletteItem { mark: None, ..items[0].clone() }));
        let differ: Vec<usize> = (0..w * h).filter(|&i| with[i] != without[i]).map(|i| i % w).collect();
        assert!(differ.iter().min().is_some_and(|&x| x >= w - 24), "{:?}", differ.iter().min());
    }

    /// A heading stands over the query and stays while it is typed, its note in the warning
    /// colour if it warns. It takes a second line where it needs one, and in a short window its
    /// room comes from the rows. A palette without one is as it was.
    #[test]
    fn a_heading_over_the_query() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let items: Vec<PaletteItem> = (0..20).map(|i| PaletteItem::new(&format!("question {i}"), "")).collect();
        let note = "Not recording: full";
        let palette = |heading: Option<(&str, bool)>| {
            let mut p = Palette::new(items.clone(), "Find a question…");
            if let Some((title, warns)) = heading {
                p.set_heading(title, note, warns);
            }
            p
        };
        let draw = |ui: &mut Ui, p: &mut Palette, (w, h): (i32, i32)| {
            let mut buf = vec![0u32; (w * h) as usize];
            p.draw(&mut Canvas::new(&mut buf, w, h), ui, Rect::new(0, 0, w, h));
            (buf, p.panel, p.rows.rect())
        };
        let (_, plain, list) = draw(&mut ui, &mut palette(None), (800, 600));
        assert_eq!(palette(None).heading(), None);
        let mut p = palette(Some(("Query Store of shop", true)));
        let (warns, one, under) = draw(&mut ui, &mut p, (800, 600));
        let line = ui.line_h(Face::Small) + ui.px(LINE_GAP);
        let head = ui.px(PANE_PAD) + line;
        assert_eq!((one.y, one.h, under.y, under.h), (plain.y, plain.h + head, list.y + head, list.h));

        // Only the heading differs in a note that does not warn.
        let (calm, ..) = draw(&mut ui, &mut palette(Some(("Query Store of shop", false))), (800, 600));
        let rows: Vec<i32> = (0..warns.len()).filter(|&i| warns[i] != calm[i]).map(|i| i as i32 / 800).collect();
        assert!(!rows.is_empty() && rows.iter().all(|y| (one.y..one.y + head).contains(y)), "{rows:?}");
        for ch in ["1", "9"] {
            p.handle(&mut ui, &mut host, &Input::typed(ch));
        }
        assert_eq!(p.heading(), Some(("Query Store of shop", note, true)));
        let (_, typed, _) = draw(&mut ui, &mut p, (800, 600));
        assert_eq!(typed.h, one.h - 9 * Palette::row_h(&ui), "one result, under the heading still");

        let note = "Not recording: full (1,000 of 1,000 MB), since 2026-12-18 14:00 UTC";
        // A long name takes a line at most and leaves the note its own, whole where it fits.
        let long = Heading { title: format!("Query Store of {}", "sales_archive_".repeat(9)), note: note.into(), warns: true };
        let lines = long.lines(&mut ui, 556);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].0.starts_with("Query Store of sales") && lines[0].0.contains('…') && lines[0].0.ends_with('·'), "{lines:?}");
        assert_eq!(lines[1], (note.to_string(), 0));
        // One that needs a third line keeps the rest in its second, which is cut as it is drawn.
        let longer = Heading { note: [note; 3].join("; "), ..long };
        let lines = longer.lines(&mut ui, 556);
        assert_eq!((lines.len(), lines[1].0.as_str()), (2, longer.note.as_str()));

        // The smallest window: the footer is still in it, and the rows gave way.
        let (_, small, few) = draw(&mut ui, &mut palette(Some(("Query Store of shop", true))), (480, 300));
        assert!(small.y >= 0 && small.bottom() <= 300 && few.h >= 3 * Palette::row_h(&ui), "{small:?} {few:?}");
    }

    /// Items the caller found past their line count for the query they were found for: after
    /// the items whose line matches, in the caller's order, without marks, and once only when
    /// their line matches too. The highlight stays on its item as they arrive; new items drop
    /// them.
    #[test]
    fn items_found_past_the_line() {
        let items = vec![PaletteItem::new("SELECT a, b…", ""), PaletteItem::new("SELECT needle", ""), PaletteItem::new("SELECT c, d…", "")];
        let mut p = Palette::new(items, "");
        let found = |p: &Palette| -> Vec<(String, Vec<usize>)> { p.results().map(|(it, m)| (it.text.clone(), m.to_vec())).collect() };
        p.set_query("needle");
        assert_eq!(found(&p).len(), 1, "the lines alone");
        p.set_found_past("needl", vec![0]);
        assert_eq!(found(&p).len(), 1, "found for another query");
        p.set_found_past("needle", vec![2, 0, 1]);
        let texts: Vec<String> = found(&p).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["SELECT needle", "SELECT c, d…", "SELECT a, b…"], "in the order given, the line's match first and once");
        assert!(found(&p)[1..].iter().all(|(_, m)| m.is_empty()));
        assert_eq!(p.current(), Some(1));
        assert_eq!(p.line_matches().map(Iterator::collect::<Vec<_>>), Some(vec![1]), "the ones found past the line aside");

        // Arriving while another item is highlighted.
        p.set_query("needl");
        p.set_query("needle");
        assert_eq!(found(&p).len(), 3, "kept for the query they were found for");
        p.set_query("select");
        assert_eq!(found(&p).len(), 3);
        p.rows.cursor = Some(2);
        p.set_found_past("select", Vec::new());
        assert_eq!(p.current(), Some(2), "the highlight stays on its item");

        p.set_query("needle");
        p.set_items(vec![PaletteItem::new("SELECT a, b…", "")]);
        assert_eq!(p.results().count(), 0, "new items drop them");

        // Lines that fill the results leave no room for more.
        p.set_query("select");
        p.set_items((0..MAX_RESULTS + 1).map(|i| PaletteItem::new(&format!("SELECT {i}…"), "")).collect());
        assert!(p.line_matches().is_none());
        p.set_query("select 1");
        assert!(p.line_matches().is_some_and(|m| m.count() < MAX_RESULTS));
    }
}
