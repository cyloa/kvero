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

use super::list::{ListAction, Look, Rows};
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
/// Lines a heading takes at most: the last one is cut.
const HEADING_LINES: usize = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteItem {
    /// What is shown, and matched. A line cut from a longer text can be found by the rest too
    /// ([`Palette::set_found_past`]).
    pub text: String,
    /// Shown quieter than the text, at the right or in a column of its own (a connection's host
    /// and database, the question a ready query answers).
    pub secondary: String,
    pub color: Option<u32>,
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
}

impl PaletteItem {
    pub fn new(text: &str, secondary: &str) -> PaletteItem {
        PaletteItem {
            text: text.into(),
            secondary: secondary.into(),
            color: None,
            extra: String::new(),
            tag: None,
            kind: String::new(),
            mark: None,
            dim: false,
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
/// kind, the secondary text and the mark, the kind and the mark brighter in the cursor's row
/// (`lit`).
fn draw_columns(c: &mut Canvas, ui: &mut Ui, r: Rect, it: &PaletteItem, marks: &[usize], lit: bool, cols: Columns) {
    let t = ui.theme;
    let pad = ui.px(ITEM_INSET);
    let (x0, mut right) = (r.x + pad, r.right() - pad);
    if let Some(color) = it.color {
        dot(c, ui, r, x0, DOT_SIZE, color, true);
    }
    // The matched characters are bolder, so wider than the column was measured: the text may
    // take half the gap after it.
    let marked = Marked { text: &it.text, face: Face::Sans, marks, color: if it.dim { t.fg_faint } else { t.fg }, mark: t.accent_text };
    draw_marked(c, ui, (x0 + cols.text, ui.text_y(r, Face::Sans)), marked, cols.tag - cols.text - ui.px(DETAIL_GAP / 2.0));
    if let Some((word, swatch)) = &it.tag {
        chip(c, ui, r, x0 + cols.tag, word, Face::Tiny, *swatch);
    }
    let (kind_color, detail_color) = if lit { (t.fg_muted, t.fg_muted) } else { (t.fg_faint, t.fg_muted) };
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
/// secondary text at the right, brighter in the cursor's row (`lit`).
fn draw_item(c: &mut Canvas, ui: &mut Ui, r: Rect, it: &PaletteItem, marks: &[usize], lit: bool) {
    let t = ui.theme;
    let face = Face::Sans;
    let pad = ui.px(ITEM_INSET);
    let mut x = r.x + pad;
    let right = r.right() - pad;
    if let Some(color) = it.color {
        x = dot(c, ui, r, x, DOT_SIZE, color, true) + ui.px(GAP);
    }
    let ty = ui.text_y(r, face);
    let marked = Marked { text: &it.text, face, marks, color: if it.dim { t.fg_faint } else { t.fg }, mark: t.accent_text };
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
        ui.text.draw(c, (right - w, sy), &it.secondary, sec_face, if lit { t.fg_muted } else { t.fg_faint }, sec_room);
    }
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

pub struct Palette {
    /// What stands over the query, if anything.
    heading: Option<Heading>,
    /// The secondary texts are sentences in a column of their own.
    sentences: bool,
    field: TextField,
    items: Vec<PaletteItem>,
    ranked: Vec<(usize, Vec<usize>)>,
    /// The results, as a popup's rows: the cursor's row is lit while the field has the keys.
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
                self.rows.cursor = Some(k);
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
            self.rows.cursor = Some(k);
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
        self.rows.cursor.and_then(|c| self.ranked.get(c)).map(|(i, _)| *i)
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
        self.ranked = if q.trim().is_empty() {
            (0..self.items.len().min(MAX_RESULTS)).map(|i| (i, Vec::new())).collect()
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
            for (i, it) in self.items.iter().enumerate() {
                haystack(&mut hay, it);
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
        if q.trim().is_empty() {
            self.by_line = self.ranked.len();
        }
        let n = self.ranked.len();
        let rows = &mut self.rows;
        rows.set_count(n);
        rows.cursor = (n > 0).then_some(0);
        rows.scroll_top();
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
        let mut shown = self.ranked.len().clamp(1, MAX_ROWS) as i32;
        // The heading, over the text of the query.
        let head_x = ui.px(QUERY_INSET + TEXT_INSET);
        let head = self.heading.as_ref().map_or(Vec::new(), |h| h.lines(ui, w - 2 * head_x));
        let (head_line, head_pad) = (ui.line_h(Face::Small) + ui.px(LINE_GAP), ui.px(PANE_PAD));
        let head_h = if head.is_empty() { 0 } else { head_pad + head.len() as i32 * head_line };
        let around = head_h + field_h + 1 + 2 * inset + foot_h;
        if head_h > 0 {
            // It takes its room from the rows where the window is short.
            shown = shown.min((window.h - around) / row_h).max(1);
        }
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
        self.rows.layout(ui, r, row_h, self.ranked.len());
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
        let cols = Columns::of(ui, &self.items, r.w - 2 * ui.px(ITEM_INSET), self.sentences);
        let (items, ranked) = (&self.items, &self.ranked);
        self.rows.draw_with(c, ui, look, |c, ui, i, rr, lit| {
            let (k, marks) = &ranked[i];
            match cols {
                Some(cols) => draw_columns(c, ui, rr, &items[*k], marks, lit.focused, cols),
                None => draw_item(c, ui, rr, &items[*k], marks, lit.focused),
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
                    return match self.rows.key(ui, &k.key) {
                        Some(true) => Reply::Redraw,
                        _ => Reply::Handled,
                    };
                }
                _ => {}
            },
            Input::Press { x, y, .. } if !self.panel.contains(*x, *y) => return Reply::Action(PaletteAction::Closed),
            Input::Press { x, y, .. } | Input::PointerMove { x, y } if self.rows.rect().contains(*x, *y) || matches!(input, Input::PointerMove { .. }) => {
                if let Some(r) = self.rows.handle(ui, input) {
                    return match r {
                        Reply::Action(ListAction::Select(i) | ListAction::Activate(i)) if matches!(input, Input::Press { .. }) => match self.ranked.get(i) {
                            Some((index, _)) => Reply::Action(PaletteAction::Chosen { index: *index, alt: false }),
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
            draw_columns(&mut Canvas::new(&mut buf, w as i32, h as i32), &mut ui, Rect::new(0, 0, w as i32, h as i32), it, &[], false, cols);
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
