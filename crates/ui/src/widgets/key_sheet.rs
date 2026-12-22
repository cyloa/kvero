//! The key sheet: every key there is at a glance, in a panel over the dimmed window. Its groups
//! stand in columns, as many as the window has room for, each key as a keycap at the right of
//! what it does. It is there to be read: choosing a line does nothing, so there is no cursor.
//!
//! Typing leaves the lines that match, by the starts of their words, by other words for the
//! same ([`SheetRow::also`]), or by a key ("ctrl+e", or only "f4"). The panel keeps the size it
//! has with every line, so nothing jumps while a word is typed.
//!
//! Groups keep their order and stay whole: a column ends between two of them, where the columns
//! come out as even as they can. What is taller than the window scrolls, with the wheel, the
//! bar, Up and Down, and Page Up and Page Down. Esc, the close button and a click outside close.

use std::ops::Range;

use super::dialog::Header;
use super::palette::word_marks;
use super::scroll::ScrollView;
use super::textfield::{FieldAction, TextField};
use super::{Host, Input, Marked, Overlay, Reply, Ui, draw_marked, frame, key_footer, keycap, keycap_width, panel};
use crate::canvas::{Canvas, Rect};
use crate::fuzzy::Matcher;
use crate::metrics::{CHIP_PAD_Y, CONTROL, FOOTER_HEIGHT, GROUP_GAP, LABEL_GAP, MARK_GAP, PANE_PAD, PANEL_MARGIN, PANEL_PAD, PANEL_RADIUS, TITLE_GAP};
use crate::text::{Face, wrap};
use crate::window::{Key, NamedKey};

/// A column's least and greatest width, how many there are at most, and the room between two,
/// logical pixels.
const COLUMN_LEAST: f32 = 300.0;
const COLUMN_MOST: f32 = 340.0;
const COLUMNS: i32 = 4;
const COLUMN_GAP: f32 = 32.0;
/// The room between what a key does and its keycap, between two keycaps, and what a line has
/// over and under its text together.
const KEY_GAP: f32 = 12.0;
const CAP_GAP: f32 = 4.0;
const ROW_PAD: f32 = 6.0;
/// The field in the header: its width, and the least a narrow panel leaves it.
const FIELD_WIDTH: f32 = 260.0;
const FIELD_LEAST: f32 = 80.0;
/// How many lines Up and Down scroll.
const STEP_LINES: i64 = 3;

/// A line of the sheet: what a key does, and the key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SheetRow {
    pub text: String,
    /// The keys that do it, each on a keycap of its own ("Ctrl+P", "Ctrl+K").
    pub keys: Vec<String>,
    /// Other words people use for it, which find it and do not show.
    pub also: String,
}

/// Lines under one title.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SheetGroup {
    pub title: String,
    pub rows: Vec<SheetRow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetAction {
    Closed,
}

/// A row that shows: its place in its group, and the characters of its text that were found.
type Found = (usize, Vec<usize>);

/// Where something of the content stands, from the content's top left.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    /// The title of a group.
    Title(usize),
    /// A row (its group, and its place in what shows of it) with its text in lines.
    Row(usize, usize, Vec<Range<usize>>),
}

/// A group laid out by itself, before it has its place: which it is, its rows (the height of
/// each, and its text in lines), and its height.
struct Block {
    group: usize,
    rows: Vec<(i32, Vec<Range<usize>>)>,
    height: i32,
}

/// The content laid out in columns.
#[derive(Clone, Debug, Default)]
struct Laid {
    items: Vec<(Rect, Item)>,
    height: i32,
}

/// What a layout was made for: the content's width, the scale, and the text's generation.
type LaidFor = (i32, u32, u64);

pub struct KeySheet {
    title: String,
    groups: Vec<SheetGroup>,
    /// What shows of the groups, by the group's place: all, or what the query finds.
    shown: Vec<(usize, Vec<Found>)>,
    field: TextField,
    header: Header,
    footer: Vec<(String, String)>,
    scroll: ScrollView,
    panel: Rect,
    /// What shows as last laid out, and the height the content has with every line.
    laid: Option<(LaidFor, Laid)>,
    full: Option<(LaidFor, i32)>,
}

impl KeySheet {
    /// A sheet of `groups` under `title`, `placeholder` in its empty field.
    pub fn new(title: &str, groups: Vec<SheetGroup>, placeholder: &str) -> KeySheet {
        let mut field = TextField::single_line();
        field.set_placeholder(placeholder);
        let mut s = KeySheet {
            title: title.into(),
            groups,
            shown: Vec::new(),
            field,
            header: Header::default(),
            footer: vec![("Esc".into(), "close".into())],
            scroll: ScrollView::default(),
            panel: Rect::default(),
            laid: None,
            full: None,
        };
        s.find();
        s
    }

    /// The keys under the sheet, each with what it does.
    pub fn set_footer(&mut self, keys: &[(&str, &str)]) {
        self.footer = keys.iter().map(|(k, w)| (k.to_string(), w.to_string())).collect();
    }

    pub fn query(&self) -> String {
        self.field.text()
    }

    /// The groups given, whatever is typed.
    pub fn groups(&self) -> &[SheetGroup] {
        &self.groups
    }

    /// The rows that show, each with the title of its group, in their order.
    pub fn rows(&self) -> impl Iterator<Item = (&str, &SheetRow)> {
        self.shown.iter().flat_map(|(g, rows)| {
            let group = &self.groups[*g];
            rows.iter().map(|(i, _)| (group.title.as_str(), &group.rows[*i]))
        })
    }

    /// The panel as of the last draw.
    pub fn rect(&self) -> Rect {
        self.panel
    }

    /// The close button as of the last draw, for tests.
    pub fn close_rect(&self) -> Rect {
        self.header.close_rect()
    }

    /// How far the lines are scrolled down, and how far they can be, in pixels.
    pub fn scrolled(&self) -> (i64, i64) {
        (self.scroll.offset().1, self.scroll.max().1)
    }

    /// Leaves what the query finds: the rows of which every word typed starts words of the text,
    /// of the other words for it or of the group's title, or names a key or a part of one.
    fn find(&mut self) {
        let q = self.field.text().to_lowercase();
        let mut words: Vec<(&str, Matcher)> = q.split_whitespace().map(|w| (w, Matcher::new(w))).collect();
        self.shown.clear();
        for (g, group) in self.groups.iter().enumerate() {
            let mut rows = Vec::new();
            for (i, row) in group.rows.iter().enumerate() {
                let found = words
                    .iter()
                    .all(|(w, m)| m.by_starts(&row.text) || m.by_starts(&row.also) || m.by_starts(&group.title) || row.keys.iter().any(|k| names_key(w, k)));
                if found {
                    rows.push((i, word_marks(&mut words, &row.text)));
                }
            }
            if !rows.is_empty() {
                self.shown.push((g, rows));
            }
        }
        self.laid = None;
        self.scroll.reset();
    }

    /// The columns in a content `w` wide: how many, and how wide each.
    fn columns(ui: &Ui, w: i32) -> (i32, i32) {
        let gap = ui.px(COLUMN_GAP);
        let n = ((w + gap) / (ui.px(COLUMN_LEAST) + gap)).clamp(1, COLUMNS);
        (n, (w - (n - 1) * gap) / n)
    }

    fn title_h(ui: &Ui) -> i32 {
        ui.line_h(Face::Caps) + ui.px(LABEL_GAP) + ui.px(ROW_PAD) / 2
    }

    /// Lays `shown` out in a content `w` wide.
    fn lay_out(&self, ui: &mut Ui, w: i32, shown: &[(usize, Vec<Found>)]) -> Laid {
        let (n, cw) = Self::columns(ui, w);
        let (title_h, gap) = (Self::title_h(ui), ui.px(GROUP_GAP));
        let cap_h = ui.line_h(Face::MonoTiny) + ui.px(2.0 * CHIP_PAD_Y);
        let line_h = ui.line_h(Face::Small);
        // Each group on its own first.
        let mut blocks: Vec<Block> = Vec::with_capacity(shown.len());
        for (g, found) in shown {
            let mut height = title_h;
            let mut rows = Vec::with_capacity(found.len());
            for (i, _) in found {
                let row = &self.groups[*g].rows[*i];
                let room = cw - keys_width(ui, &row.keys) - ui.px(KEY_GAP);
                let lines = wrap(ui.text, &row.text, Face::Small, room.max(ui.px(FIELD_LEAST)));
                let row_h = (lines.len() as i32 * line_h).max(cap_h) + ui.px(ROW_PAD);
                height += row_h;
                rows.push((row_h, lines));
            }
            blocks.push(Block { group: *g, rows, height });
        }
        let heights: Vec<i32> = blocks.iter().map(|b| b.height).collect();
        let starts = even_columns(&heights, gap, n as usize);
        let mut out = Laid::default();
        let (mut col, mut y) = (0, 0);
        for (b, Block { group, rows, .. }) in blocks.into_iter().enumerate() {
            if starts.contains(&b) {
                (col, y) = (col + 1, 0);
            }
            let x = col * (cw + ui.px(COLUMN_GAP));
            y += if y > 0 { gap } else { 0 };
            out.items.push((Rect::new(x, y, cw, title_h), Item::Title(group)));
            y += title_h;
            for (k, (row_h, lines)) in rows.into_iter().enumerate() {
                out.items.push((Rect::new(x, y, cw, row_h), Item::Row(b, k, lines)));
                y += row_h;
            }
            out.height = out.height.max(y);
        }
        out
    }

    /// Lays out what shows, unless it stands from the last frame, and the height every line
    /// together takes, which the panel has whatever is typed.
    fn prepare(&mut self, ui: &mut Ui, w: i32) -> i32 {
        let key: LaidFor = (w, ui.scale.to_bits(), ui.text.generation());
        let full = match self.full {
            Some((k, h)) if k == key => h,
            _ => {
                let all: Vec<(usize, Vec<Found>)> =
                    self.groups.iter().enumerate().map(|(g, group)| (g, (0..group.rows.len()).map(|i| (i, Vec::new())).collect())).collect();
                self.lay_out(ui, w, &all).height
            }
        };
        self.full = Some((key, full));
        if self.laid.as_ref().is_none_or(|(k, _)| *k != key) {
            self.laid = Some((key, self.lay_out(ui, w, &self.shown)));
        }
        full
    }

    /// Draws the sheet in the middle of `window`, dimmed behind it: the title and the field over
    /// a rule, the groups in columns, and the keys that close it.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        self.scroll.set_glide(ui.glide);
        let t = ui.theme;
        let was = c.narrow_clip(window);
        let pad = ui.px(PANEL_PAD);
        let most = ui.px(COLUMNS as f32 * COLUMN_MOST + (COLUMNS - 1) as f32 * COLUMN_GAP) + 2 * pad;
        // As wide as the columns that fit are at their widest.
        let room = frame::fit_width(ui, window, most) - 2 * pad;
        let (n, _) = Self::columns(ui, room);
        let content_w = room.min(ui.px(n as f32 * COLUMN_MOST + (n - 1) as f32 * COLUMN_GAP)).max(1);
        let full = self.prepare(ui, content_w);
        let w = content_w + 2 * pad;
        let (head_h, foot_h, body_pad) = (Header::height(ui, &self.title, w, false), ui.px(FOOTER_HEIGHT), ui.px(PANE_PAD));
        let around = head_h + foot_h + 2 * body_pad;
        let h = (around + full).min(window.h - ui.px(2.0 * PANEL_MARGIN)).max(around);
        let p = Rect::new(window.x + (window.w - w) / 2, window.y + (window.h - h) / 2, w, h);
        self.panel = p;
        frame::scrim(c, ui, window);
        panel(c, ui, p, PANEL_RADIUS * ui.scale);
        self.header.draw(c, ui, p, &self.title, "", false);
        // The field at the right of the title, before the close button.
        let title_right = p.x + pad + ui.text.measure(&self.title, Face::Title).ceil() as i32 + ui.px(TITLE_GAP);
        let field_right = self.header.close_rect().x - ui.px(TITLE_GAP);
        let field_w = ui.px(FIELD_WIDTH).min(field_right - title_right).max(ui.px(FIELD_LEAST));
        let field_h = CONTROL.height(ui);
        self.field.set_surface(t.raised);
        self.field.draw(c, ui, Rect::new(field_right - field_w, p.y + (head_h - field_h) / 2, field_w, field_h));

        let body = Rect::new(p.x + 1, p.y + head_h, p.w - 2, p.h - head_h - foot_h);
        let laid_h = self.laid.as_ref().map_or(0, |(_, l)| l.height);
        self.scroll.layout(body, body, (i64::from(body.w), i64::from(laid_h + 2 * body_pad)), ui.scale);
        let clip = c.narrow_clip(body);
        let (x0, y0) = (p.x + pad, body.y + body_pad - self.scroll.offset().1 as i32);
        if self.shown.is_empty() {
            ui.text.draw(c, (x0, y0), "No key does that", Face::Sans, t.fg_muted, content_w);
        }
        for (at, item) in self.laid.iter().flat_map(|(_, l)| &l.items) {
            let r = Rect::new(x0 + at.x, y0 + at.y, at.w, at.h);
            if r.bottom() <= body.y || r.y >= body.bottom() {
                continue;
            }
            match item {
                Item::Title(g) => {
                    ui.text.draw(c, (r.x, r.y), &self.groups[*g].title, Face::Caps, t.fg_faint, r.w);
                }
                Item::Row(b, k, lines) => {
                    let (g, found) = &self.shown[*b];
                    let (i, marks) = &found[*k];
                    draw_row(c, ui, r, &self.groups[*g].rows[*i], marks, lines);
                }
            }
        }
        self.scroll.draw_bars(c, t);
        c.set_clip(clip);
        let foot = Rect::new(p.x + 1, p.bottom() - foot_h, p.w - 2, foot_h - 1);
        let keys: Vec<(&str, &str)> = self.footer.iter().map(|(k, w)| (k.as_str(), w.as_str())).collect();
        key_footer(c, ui, foot, &keys);
        c.set_clip(was);
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<SheetAction> {
        self.scroll.set_glide(ui.glide);
        let line = Self::line(ui);
        let page = i64::from(self.scroll.view().h - line).max(i64::from(line));
        match input {
            Input::Key(k) if self.field.preedit().is_none() => {
                let by = match &k.key {
                    Key::Named(NamedKey::Escape) => return Reply::Action(SheetAction::Closed),
                    Key::Named(NamedKey::ArrowUp) => -STEP_LINES * i64::from(line),
                    Key::Named(NamedKey::ArrowDown) => STEP_LINES * i64::from(line),
                    Key::Named(NamedKey::PageUp) => -page,
                    Key::Named(NamedKey::PageDown) => page,
                    _ => 0,
                };
                if by != 0 {
                    return Reply::changed(self.scroll.go_y(self.scroll.goal().1 + by, true, ui.now));
                }
            }
            Input::Press { x, y, .. } if !self.panel.contains(*x, *y) || self.header.on_close(*x, *y) => return Reply::Action(SheetAction::Closed),
            Input::Press { x, y, .. } if self.scroll.press(*x, *y, (0, page), ui.now) => return Reply::Redraw,
            Input::Release { .. } if self.scroll.release() => return Reply::Redraw,
            Input::PointerMove { x, y } => {
                let changed = self.header.pointer_move(*x, *y) | self.scroll.drag(*x, *y);
                let field = !self.scroll.dragging() && self.field.handle(ui, host, input).redraw();
                return Reply::changed(changed || field);
            }
            Input::PointerLeft => {
                let changed = self.header.pointer_move(-1.0, -1.0) | self.scroll.leave();
                return Reply::changed(changed | self.field.handle(ui, host, input).redraw());
            }
            Input::WheelLines { y, .. } => return Reply::changed(self.scroll.wheel(0.0, *y, false, line, ui.now)),
            Input::WheelPixels { y, .. } => return Reply::changed(self.scroll.wheel_pixels(0.0, *y)),
            _ => {}
        }
        match self.field.handle(ui, host, input) {
            Reply::Action(FieldAction::Changed) => {
                self.find();
                Reply::Redraw
            }
            Reply::Ignored => Reply::Handled,
            other => other.forget(),
        }
    }

    /// The height of a row of one line: what the wheel and the arrows go by.
    fn line(ui: &Ui) -> i32 {
        ui.line_h(Face::Small) + ui.px(ROW_PAD)
    }
}

impl Overlay for KeySheet {
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.field.set_focused(host, focused);
    }

    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        KeySheet::draw(self, c, ui, window);
    }

    fn animate(&mut self, now: std::time::Instant) -> bool {
        self.scroll.animate(now) | self.field.animate(now)
    }

    fn animating(&self) -> bool {
        self.scroll.animating() || self.field.animating()
    }
}

/// Whether `word`, in lower case, names `key`: all of it ("ctrl+shift+p", the start of it as it
/// is typed too), or one of the keys pressed for it ("f4", "ctrl").
fn names_key(word: &str, key: &str) -> bool {
    let key = key.to_lowercase();
    key == word || (word.contains('+') && key.starts_with(word)) || key.split(['+', ' ']).any(|part| part == word)
}

fn keys_width(ui: &mut Ui, keys: &[String]) -> i32 {
    let caps: i32 = keys.iter().map(|k| keycap_width(ui, k)).sum();
    caps + ui.px(CAP_GAP) * (keys.len() as i32 - 1).max(0)
}

/// Draws a row in `r`: its text in `lines` with what was found in it marked, and its keycaps at
/// the right, level with the first line.
fn draw_row(c: &mut Canvas, ui: &mut Ui, r: Rect, row: &SheetRow, marks: &[usize], lines: &[Range<usize>]) {
    let t = ui.theme;
    let line_h = ui.line_h(Face::Small);
    let top = r.y + ui.px(ROW_PAD) / 2;
    let mut x = r.right() - keys_width(ui, &row.keys);
    let room = x - ui.px(MARK_GAP) - r.x;
    for (n, l) in (0..).zip(lines) {
        let before = row.text[..l.start].chars().count();
        let len = row.text[l.clone()].chars().count();
        let marks: Vec<usize> = marks.iter().filter(|&&m| (before..before + len).contains(&m)).map(|m| m - before).collect();
        let marked = Marked { text: &row.text[l.clone()], face: Face::Small, marks: &marks, color: t.fg, mark: t.accent };
        draw_marked(c, ui, (r.x, top + n * line_h), marked, room);
    }
    for key in &row.keys {
        x = keycap(c, ui, Rect::new(r.x, top, r.w, line_h), x, key) + ui.px(CAP_GAP);
    }
}

/// Where the columns after the first begin when blocks of these `heights`, `gap` apart, go into
/// at most `n` columns in their order: the places of their first blocks, so that the tallest
/// column is as short as it can be.
fn even_columns(heights: &[i32], gap: i32, n: usize) -> Vec<usize> {
    // Fills columns up to `limit` one after another.
    let fill = |limit: i32| {
        let (mut starts, mut y) = (Vec::new(), 0);
        for (i, h) in heights.iter().enumerate() {
            let next = if y == 0 { *h } else { y + gap + h };
            if y > 0 && next > limit {
                starts.push(i);
                y = *h;
            } else {
                y = next;
            }
        }
        starts
    };
    let mut low = heights.iter().copied().max().unwrap_or(0);
    let mut high = heights.iter().map(|h| h + gap).sum::<i32>().max(low);
    while low < high {
        let mid = low + (high - low) / 2;
        if fill(mid).len() < n { high = mid } else { low = mid + 1 }
    }
    fill(low)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::widgets::MemoryHost;
    use crate::window::{ModifiersState, MouseButton};
    use std::time::Instant;

    fn row(text: &str, keys: &[&str], also: &str) -> SheetRow {
        SheetRow { text: text.into(), keys: keys.iter().map(|k| k.to_string()).collect(), also: also.into() }
    }

    fn sheet() -> KeySheet {
        let run = vec![row("Run the statement", &["Ctrl+Enter"], "execute"), row("Cancel the query", &["Esc"], "stop abort")];
        let tabs = vec![row("New tab", &["Ctrl+T"], "open"), row("Switch the connection", &["Ctrl+P", "Ctrl+K"], ""), row("Chart", &["F4"], "graph")];
        let of = |title: &str, rows| SheetGroup { title: title.into(), rows };
        KeySheet::new("Keys", vec![of("Run", run), of("Tabs", tabs)], "Find a key…")
    }

    fn texts(s: &KeySheet) -> Vec<&str> {
        s.rows().map(|(_, r)| r.text.as_str()).collect()
    }

    fn press(x: i32, y: i32) -> Input {
        Input::Press { x: x.into(), y: y.into(), button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() }
    }

    /// Typing leaves the lines that match, by their words, other words for them, their group or
    /// their key, and the panel keeps its size; with the word gone every line is back.
    #[test]
    fn typing_leaves_what_matches() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut s = sheet();
        Overlay::set_focused(&mut s, &mut host, true);
        let mut buf = vec![0u32; 900 * 600];
        let mut c = Canvas::new(&mut buf, 900, 600);
        let win = Rect::new(0, 0, 900, 600);
        s.draw(&mut c, &mut ui, win);
        assert_eq!(texts(&s).len(), 5);
        let size = s.rect();
        let every = texts(&s).into_iter().map(str::to_string).collect::<Vec<_>>();
        for (q, want) in [
            ("stop", vec!["Cancel the query"]),
            ("NEW", vec!["New tab"]),
            ("ctrl+k", vec!["Switch the connection"]),
            ("ctrl+", vec!["Run the statement", "New tab", "Switch the connection"]),
            ("f4", vec!["Chart"]),
            ("tabs ctrl", vec!["New tab", "Switch the connection"]),
            ("ab", vec!["Cancel the query"]),
            ("zzz", vec![]),
        ] {
            for ch in q.chars() {
                s.handle(&mut ui, &mut host, &Input::typed(&ch.to_string()));
            }
            assert_eq!(texts(&s), want, "{q}");
            s.draw(&mut c, &mut ui, win);
            assert_eq!(s.rect(), size, "{q}");
            for _ in q.chars() {
                s.handle(&mut ui, &mut host, &Input::named(NamedKey::Backspace, ModifiersState::empty()));
            }
        }
        assert_eq!(texts(&s), every);
    }

    /// Esc, the close button and a click outside close it; a click on a line does nothing.
    #[test]
    fn closes() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut s = sheet();
        let mut buf = vec![0u32; 900 * 600];
        let mut c = Canvas::new(&mut buf, 900, 600);
        s.draw(&mut c, &mut ui, Rect::new(0, 0, 900, 600));
        let (p, x) = (s.rect(), s.close_rect());
        let closed = Reply::Action(SheetAction::Closed);
        assert_eq!(s.handle(&mut ui, &mut host, &Input::named(NamedKey::Escape, ModifiersState::empty())), closed);
        assert_eq!(s.handle(&mut ui, &mut host, &press(2, 2)), closed);
        assert_eq!(s.handle(&mut ui, &mut host, &press(x.x + 4, x.y + 4)), closed);
        assert_ne!(s.handle(&mut ui, &mut host, &press(p.x + 40, p.y + p.h / 2)), closed);
    }

    /// In a window too small for every line the panel stays inside it and the lines scroll, by
    /// key and by wheel, to the last one and back.
    #[test]
    fn a_small_window_scrolls() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let rows = (0..60).map(|i| row(&format!("Does the thing number {i}, which takes a while to say in full"), &["Ctrl+Shift+Enter"], "")).collect();
        let mut s = KeySheet::new("Keys", vec![SheetGroup { title: "All".into(), rows }], "");
        for (w, h) in [(480, 300), (120, 90), (1, 1)] {
            let mut buf = vec![0u32; (w * h) as usize];
            let mut c = Canvas::new(&mut buf, w, h);
            s.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));
        }
        let mut buf = vec![0u32; 480 * 300];
        let mut c = Canvas::new(&mut buf, 480, 300);
        let win = Rect::new(0, 0, 480, 300);
        s.draw(&mut c, &mut ui, win);
        let p = s.rect();
        assert!(p.x >= 0 && p.y >= 0 && p.right() <= 480 && p.bottom() <= 300, "{p:?}");
        let most = s.scrolled().1;
        assert!(most > 0);
        for _ in 0..200 {
            s.handle(&mut ui, &mut host, &Input::named(NamedKey::PageDown, ModifiersState::empty()));
        }
        assert_eq!(s.scrolled(), (most, most));
        assert_eq!(s.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, ModifiersState::empty())), Reply::Handled, "at the end");
        s.handle(&mut ui, &mut host, &Input::WheelLines { x: 0.0, y: 1.0, mods: ModifiersState::empty() });
        assert!(s.scrolled().0 < most);
        for _ in 0..200 {
            s.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowUp, ModifiersState::empty()));
        }
        assert_eq!(s.scrolled().0, 0);
        // What is typed starts at the top again.
        s.handle(&mut ui, &mut host, &Input::named(NamedKey::PageDown, ModifiersState::empty()));
        s.handle(&mut ui, &mut host, &Input::typed("5"));
        assert_eq!(s.scrolled().0, 0);
    }

    /// The columns come out as even as whole groups in their order allow, and never more than
    /// asked for.
    #[test]
    fn columns_are_even() {
        assert_eq!(even_columns(&[10, 10, 10, 10], 0, 2), [2]);
        assert_eq!(even_columns(&[30, 10, 10, 10], 0, 2), [1]);
        assert_eq!(even_columns(&[10, 20, 30, 40, 10], 5, 3), [2, 3], "35, 30 and 55 with the gaps");
        assert_eq!(even_columns(&[10, 10], 5, 1), [0usize; 0]);
        assert_eq!(even_columns(&[10, 10], 5, 4), [1]);
        assert_eq!(even_columns(&[], 5, 4), [0usize; 0]);
    }

    /// A key is found whole, by the start of a chord as it is typed, and by one of its keys.
    #[test]
    fn a_key_by_its_parts() {
        for word in ["ctrl+shift+p", "ctrl+sh", "ctrl+", "shift", "p"] {
            assert!(names_key(word, "Ctrl+Shift+P"), "{word}");
        }
        for word in ["shift+p", "sh", "ctrl+p", "f"] {
            assert!(!names_key(word, "Ctrl+Shift+P"), "{word}");
        }
        assert!(names_key("ctrl+1", "Ctrl+1 … 8"));
        assert!(names_key("8", "Ctrl+1 … 8"));
    }
}
