//! The cell viewer (F3, PLAN section 5 "Results grid"): a pane beside the results with the whole
//! value of the cell under the grid's cursor, wrapped to the pane's width, in the editor's
//! monospace face. JSON and XML are pretty-printed when they parse, binary shows as a hex dump
//! with offsets, and NULL as such. SQL Server's plan XML shows as its plan, a tree of its steps
//! ([`plan`]), with a switch to its XML. A line over the value says its column, type and size. The
//! text can be selected with the mouse (Ctrl+A selects all) and copied with Ctrl+C; without a
//! selection Ctrl+C copies the exact value. It follows the cursor as it moves.
//!
//! A value is shown whole up to the size `settings.toml` gives (`cell_viewer_mb`, 32 MB unless
//! set); a larger one, and bytes past [`SHOW_BINARY`], show their start and say how much there
//! is. A pretty-printed value can be far longer than the value itself, so its text is cut at
//! twice that size; one nested more than [`MAX_DEPTH`] levels is shown as written, since its
//! indentation alone would grow with the square of the depth. The pretty-printers and the hex
//! dump are in [`pretty`], which has no UI.
//!
//! Only the lines near the pane are wrapped and shaped ([`TextView`]), so a value of millions of
//! lines scrolls as a short one does. Wrapping a line shapes all of it, half a second for a
//! megabyte, so a line longer than [`PIECE`] is shown in pieces, numbered and copied as one line.
//!
//! A value over [`IN_PLACE`] is made ready on the viewer's thread ([`background`]): 32 MB of XML
//! takes 0.3 s to make ready, and the window keeps drawing and taking keys meanwhile. The pane
//! says the value is being prepared until it is ready ([`CellViewer::poll`]); moving on to
//! another cell drops it.

use std::ops::Range;
use std::time::Instant;

use kvero_core::driver::Column;
use kvero_core::result::ResultSet;
use kvero_core::value::{Cell, write_plain};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{ACCENT_LINE, Bar, CLOSE_SIZE, EDITOR_LINE_HEIGHT, GAP, PANE_PAD, SMALL_BUTTON, TYPE_GAP};
use kvero_ui::text::Face;
use kvero_ui::theme::{Swatch, Theme};
use kvero_ui::widgets::textview::{TextAction, TextLook, TextSource, TextView};
use kvero_ui::widgets::{Host, Input, Reply, Ui, chip};

use crate::fmt::{size, thousands};
use crate::latest::Latest;

mod background;
mod plan;
mod pretty;

pub use pretty::{Formatted, MAX_DEPTH, Paint, Paints, Unformatted, hex_dump, hex_dump_by, hex_line_chars, pretty_json, pretty_xml};

/// Bytes shown at most as a hex dump: 64 KiB (some 4,000 lines).
pub const SHOW_BINARY: usize = 64 * 1024;
/// A line longer than this many bytes is shown as pieces of about this length, each a block of
/// the view, so that wrapping one costs a few milliseconds.
pub const PIECE: usize = 4096;
/// A value up to this many bytes is made ready on the window's thread, in under 10 ms; a larger
/// one on the viewer's own.
pub const IN_PLACE: usize = 1024 * 1024;

/// The pane's header (as the grid's) and the row under it with the value's format and size.
const HEAD: Bar = Bar { least: 24.0, face: Face::SmallBold, pad: 8.0 };
const INFO: Bar = Bar { least: 26.0, face: Face::Tiny, pad: 10.0 };
/// Logical sizes: the room on either side of the close button, above and under the hint that
/// stands in for a value, and how much taller than its line the note of a cut value is.
const CLOSE_END: f32 = 6.0;
const HINT_PAD: f32 = 10.0;
const NOTE_PAD: f32 = 8.0;
/// How the value is set: in the editor's face on lines as tall as the editor's, numbered in a
/// column 36 wide at the left; 6 over the first line, 15 at the right and 8 under the last.
const LOOK: TextLook = TextLook { face: Face::Mono, margins: [36.0, 6.0, 15.0, 8.0], gap: 0.0, line_h: EDITOR_LINE_HEIGHT };

/// How the value is shown ([`Shown::format`]): its [`Body`], without the bytes of a hex dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Plain,
    Json,
    Xml,
    Plan,
    Hex,
    Null,
    Pending,
}

/// How the value is shown, with what laying it out again takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// The text as it is.
    Plain,
    /// JSON, pretty-printed.
    Json,
    /// XML, pretty-printed.
    Xml,
    /// SQL Server's plan XML as its plan.
    Plan,
    /// A hex dump of these bytes (the value's first [`SHOW_BINARY`]), laid out again for the
    /// pane's width.
    Hex(Vec<u8>),
    /// NULL, shown as such and copied as nothing.
    Null,
    /// Being made ready on the viewer's thread, or the thread failed to: no text, and nothing
    /// to copy.
    Pending,
}

/// A value as the viewer shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub text: String,
    /// The colours of JSON and XML, as the pretty-printer wrote them.
    pub paints: Paints,
    pub body: Body,
    /// A note over the text when it is not all of the value as the pane would show it:
    /// "Showing the first 32.0 MB of 40.5 MB" when the value or its pretty-printed form was
    /// cut, why a value that parses is not pretty-printed, or that it is being prepared.
    pub cut: Option<String>,
    /// The exact value, for copying without a selection, where the text shown is another: the
    /// value pretty-printed, or bytes as a hex dump (as hex, up to half the size a value is
    /// shown whole). `None` where the text is the value, or the start of a text too long to
    /// show whole: then the text shown is copied.
    pub full: Option<String>,
    /// The header's parts as the pane draws them: the column's name and type, the value's
    /// format as a word ("JSON") with a note ("pretty-printed"), and its size.
    pub name: String,
    pub ty: String,
    pub kind: Option<&'static str>,
    pub note: &'static str,
    pub sizes: String,
    /// A plan's XML can be shown as its plan or as XML: the other way, as the pane's switch
    /// names it.
    pub switch: Option<&'static str>,
}

impl Shown {
    /// How the value is shown.
    pub fn format(&self) -> Format {
        match self.body {
            Body::Plain => Format::Plain,
            Body::Json => Format::Json,
            Body::Xml => Format::Xml,
            Body::Plan => Format::Plan,
            Body::Hex(_) => Format::Hex,
            Body::Null => Format::Null,
            Body::Pending => Format::Pending,
        }
    }
}

/// The type as the header names it: the server's name, else the kind's.
fn type_name(col: &Column) -> String {
    if !col.type_name.is_empty() {
        return col.type_name.clone();
    }
    format!("{:?}", col.kind).to_lowercase()
}

/// The cell `cell` of column `col`, ready to show: whole up to `show` bytes, pretty-printed up
/// to twice that, and a plan's XML as its plan.
pub fn shown(col: &Column, cell: Cell<'_>, show: usize) -> Shown {
    shown_as(col, cell, show, true)
}

/// [`shown`], with a plan's XML as its plan only where `plans` says so, else as XML.
pub fn shown_as(col: &Column, cell: Cell<'_>, show: usize, plans: bool) -> Shown {
    let ty = type_name(col);
    match cell {
        Cell::Null => Shown {
            text: "NULL".into(),
            paints: Vec::new(),
            body: Body::Null,
            cut: None,
            full: None,
            name: col.name.clone(),
            ty,
            kind: None,
            note: "",
            sizes: String::new(),
            switch: None,
        },
        Cell::Bytes(b) => {
            let shown_n = b.len().min(SHOW_BINARY);
            let cut = (shown_n < b.len()).then(|| format!("Showing the first {} of {}", size(shown_n), size(b.len())));
            let full = (b.len() * 2 + 2 <= show).then(|| {
                let mut s = String::new();
                write_plain(cell, &mut s);
                s
            });
            Shown {
                text: hex_dump(&b[..shown_n]),
                paints: Vec::new(),
                body: Body::Hex(b[..shown_n].to_vec()),
                cut,
                full,
                name: col.name.clone(),
                ty,
                kind: Some("HEX"),
                note: "",
                sizes: size(b.len()),
                switch: None,
            }
        }
        Cell::Text(t) => {
            let mut cut_at = t.len().min(show);
            while !t.is_char_boundary(cut_at) {
                cut_at -= 1;
            }
            let whole = cut_at == t.len();
            let cut = (!whole).then(|| format!("Showing the first {} of {}", size(cut_at), size(t.len())));
            let (text, paints, body, why) =
                if whole { pretty::text(col, t, show.saturating_mul(2), plans) } else { (t[..cut_at].to_string(), Vec::new(), Body::Plain, None) };
            let full = (whole && text != t).then(|| t.to_string());
            let kind = match body {
                Body::Json => Some("JSON"),
                Body::Xml => Some("XML"),
                Body::Plan => Some("PLAN"),
                _ => None,
            };
            // Shown as XML on purpose, also where it is too deep to pretty-print.
            let switch = match body {
                Body::Plan => Some("Show XML"),
                _ if whole && !plans && kvero_core::showplan::is_showplan(t.trim()) => Some("Show plan"),
                _ => None,
            };
            let note = match body {
                Body::Plan => "read from its XML",
                _ if kind.is_some() => "pretty-printed",
                _ => "",
            };
            let sizes = if whole { format!("{} chars · {}", thousands(t.chars().count() as u64), size(t.len())) } else { size(t.len()) };
            Shown { text, paints, body, cut: cut.or(why), full, name: col.name.clone(), ty, kind, note, sizes, switch }
        }
        other => {
            let mut s = String::new();
            write_plain(other, &mut s);
            Shown {
                text: s,
                paints: Vec::new(),
                body: Body::Plain,
                cut: None,
                full: None,
                name: col.name.clone(),
                ty,
                kind: None,
                note: "",
                sizes: String::new(),
                switch: None,
            }
        }
    }
}

/// What the pane shows of a value of `len` bytes while it is made ready on the viewer's thread:
/// the header, and a note saying so.
pub fn pending(col: &Column, len: usize) -> Shown {
    Shown {
        text: String::new(),
        paints: Vec::new(),
        body: Body::Pending,
        cut: Some(format!("Preparing {}…", size(len))),
        full: None,
        name: col.name.clone(),
        ty: type_name(col),
        kind: None,
        note: "",
        sizes: size(len),
        switch: None,
    }
}

/// A value ready for the pane: as it is shown, and laid out in the view's blocks. Made on the
/// viewer's thread for a large value.
pub struct Ready {
    shown: Shown,
    blocks: Blocks,
}

impl Ready {
    pub fn new(shown: Shown) -> Ready {
        let blocks = Blocks::of(&shown.text);
        Ready { shown, blocks }
    }
}

/// Which cell the viewer shows: the tab, its run, the result set, the result row and column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerKey {
    pub tab: u64,
    pub run: Option<u64>,
    pub set: usize,
    pub row: u64,
    pub col: usize,
    /// Rows of the set when shown: a cell that was not there yet comes in later.
    pub rows: u64,
}

/// What the pane's input asks of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerAction {
    /// The value's text did something to say (a copy).
    Text(TextAction),
    /// The close button: the pane closes, as with F3.
    Close,
    /// The switch between a plan and its XML: the cell is to be shown again, the other way.
    Switched,
}

/// The pane: the cell shown, and a [`TextView`] that shows its text a line of it a block, so
/// that only the lines near the view are wrapped and shaped.
pub struct CellViewer {
    key: Option<ViewerKey>,
    shown: Option<Shown>,
    /// The shown text as the view's blocks.
    blocks: Blocks,
    /// The close button, as of the last draw.
    close: Rect,
    /// The switch between a plan and its XML, as of the last draw; empty where there is none.
    switch: Rect,
    /// Whether a plan's XML shows as XML: the switch's state, for every cell until it is
    /// switched back.
    plans_as_xml: bool,
    /// The text width and the fonts and sizes a hex dump was last laid out for.
    laid_for: Option<(i32, u64)>,
    view: TextView,
    /// The value being made ready on the viewer's thread, and the thread.
    background: Latest<background::Job, Ready>,
    pub focused: bool,
    /// It is a part of a page, which names what it shows and closes it: it has no header and no
    /// close button, and `caption` stands at the left of the line with the value's size.
    embedded: bool,
    caption: String,
    rect: Rect,
}

impl Default for CellViewer {
    fn default() -> Self {
        CellViewer::new()
    }
}

/// The shown text as the view's blocks: a line a block, and a line longer than [`PIECE`] in
/// pieces, each after the last space in its last quarter when there is one. With each block its
/// characters, counted once here (on the viewer's thread for a large value), so that the view
/// need not count them for every block when the text or the pane's width is new. A text with
/// millions of lines keeps eight bytes a line here.
#[derive(Debug, Default)]
struct Blocks {
    /// Where each block starts in the text. The text fits 32 bits, as a value is shown up to
    /// 1 GB and its pretty-printed form up to twice that.
    starts: Vec<u32>,
    /// The characters of each block.
    chars: Vec<u32>,
    /// The blocks that go on with the line of the one before, in order.
    pieces: Vec<u32>,
}

impl Blocks {
    fn of(text: &str) -> Blocks {
        assert!(text.len() <= u32::MAX as usize, "the cell viewer shows less than 4 GB");
        let mut b = Blocks::default();
        let mut at = 0;
        for line in text.split('\n') {
            let mut from = 0;
            loop {
                let mut end = line.len();
                if end - from > PIECE {
                    end = from + PIECE;
                    while !line.is_char_boundary(end) {
                        end -= 1;
                    }
                    let late = from + PIECE * 3 / 4;
                    if let Some(k) = line.as_bytes()[late..end].iter().rposition(|&c| c == b' ') {
                        end = late + k + 1;
                    }
                }
                if from > 0 {
                    b.pieces.push(b.starts.len() as u32);
                }
                b.starts.push((at + from) as u32);
                b.chars.push(line[from..end].chars().count() as u32);
                if end == line.len() {
                    break;
                }
                from = end;
            }
            at += line.len() + 1;
        }
        b
    }

    fn len(&self) -> usize {
        self.starts.len()
    }

    /// Block `i`'s bytes in `text`, without the line break after it.
    fn range(&self, text: &str, i: usize) -> Range<usize> {
        let start = self.starts[i] as usize;
        let end = match self.starts.get(i + 1) {
            Some(&next) if self.continues(i + 1) => next as usize,
            Some(&next) => next as usize - 1,
            None => text.len(),
        };
        start..end
    }

    fn continues(&self, i: usize) -> bool {
        self.pieces.binary_search(&(i as u32)).is_ok()
    }

    /// The line block `i` starts, from 1; `None` for a piece that goes on with one.
    fn number(&self, i: usize) -> Option<usize> {
        (!self.continues(i)).then(|| i + 1 - self.pieces.partition_point(|&p| (p as usize) < i))
    }
}

/// The value as the view reads it: its [`Blocks`], coloured as the pretty-printer wrote it.
struct Lines<'a> {
    shown: Option<&'a Shown>,
    blocks: &'a Blocks,
}

impl TextSource for Lines<'_> {
    /// None while the value is being prepared: no line, not even an empty one, shows.
    fn blocks(&self) -> usize {
        match self.shown {
            Some(s) if s.body != Body::Pending => self.blocks.len(),
            _ => 0,
        }
    }

    fn block(&self, i: usize) -> &str {
        self.shown.map_or("", |s| &s.text[self.blocks.range(&s.text, i)])
    }

    fn number(&self, i: usize) -> Option<usize> {
        self.blocks.number(i)
    }

    fn continues(&self, i: usize) -> bool {
        self.blocks.continues(i)
    }

    fn chars(&self, i: usize) -> Option<usize> {
        self.blocks.chars.get(i).map(|&n| n as usize)
    }

    fn color(&self, _i: usize, t: &Theme) -> u32 {
        if self.shown.is_some_and(|s| s.body == Body::Null) { t.fg_faint } else { t.fg }
    }

    fn color_at(&self, i: usize, byte: usize, t: &Theme) -> Option<u32> {
        let at = (*self.blocks.starts.get(i)? as usize + byte) as u32;
        let paints = &self.shown?.paints;
        let k = paints.partition_point(|(r, _)| r.end <= at);
        let (r, class) = paints.get(k)?;
        r.contains(&at).then(|| class.color(t)).flatten()
    }

    /// The exact value (or the shown part of a huge one); nothing for NULL.
    fn all_text(&self) -> Option<String> {
        let s = self.shown?;
        match s.body {
            Body::Null | Body::Pending => None,
            _ => Some(s.full.clone().unwrap_or_else(|| s.text.clone())),
        }
    }
}

impl CellViewer {
    pub fn new() -> CellViewer {
        let view = TextView::new(LOOK);
        CellViewer {
            key: None,
            shown: None,
            blocks: Blocks::default(),
            close: Rect::default(),
            switch: Rect::default(),
            plans_as_xml: false,
            laid_for: None,
            view,
            background: background::thread(),
            focused: false,
            embedded: false,
            caption: String::new(),
            rect: Rect::default(),
        }
    }

    /// A viewer that is a part of a page: without the header, whose name, row and close button
    /// are of a cell of a grid.
    pub fn embedded() -> CellViewer {
        CellViewer { embedded: true, ..CellViewer::new() }
    }

    /// What the line with the value's size says at its left, in an embedded viewer.
    pub fn set_caption(&mut self, caption: impl Into<String>) {
        self.caption = caption.into();
    }

    pub fn caption(&self) -> &str {
        &self.caption
    }

    fn lines(&self) -> Lines<'_> {
        Lines { shown: self.shown.as_ref(), blocks: &self.blocks }
    }

    /// The close button, as of the last draw.
    pub fn close_button(&self) -> Rect {
        self.close
    }

    /// The switch between a plan and its XML, as of the last draw; empty where there is none.
    pub fn switch_button(&self) -> Rect {
        self.switch
    }

    /// The cell shown.
    pub fn cell_key(&self) -> Option<ViewerKey> {
        self.key
    }

    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Shows a cell (or nothing) made ready here; one being made ready on the viewer's thread
    /// is dropped. The scroll and the selection start over.
    pub fn show(&mut self, key: Option<ViewerKey>, shown: Option<Shown>) {
        self.background.forget();
        self.put(key, shown.map(Ready::new));
    }

    /// Shows cell (`row`, `col`) of `set` as `key`, whole up to `show` bytes: at once when it
    /// is small, else from the viewer's thread, with a note meanwhile ([`CellViewer::poll`]).
    pub fn show_cell(&mut self, key: ViewerKey, set: &ResultSet, row: u64, col: usize, show: usize) {
        let (Some(column), Some(cell)) = (set.columns().get(col), set.cell(row, col)) else {
            return self.show(Some(key), None);
        };
        let len = match cell {
            Cell::Text(t) => t.len(),
            Cell::Bytes(b) => b.len(),
            _ => 0,
        };
        let plans = !self.plans_as_xml;
        // Without a thread the value is made ready here, as a small one is.
        if len <= IN_PLACE || !self.background.ask(background::Job { set: set.clone(), row, col, show, plans }) {
            return self.show(Some(key), Some(shown_as(column, cell, show, plans)));
        }
        self.put(Some(key), Some(Ready::new(pending(column, len))));
    }

    /// Takes the value the viewer's thread made ready, if it is: whether the pane changed. When
    /// the thread ended without it (the work failed), the note says so in place of waiting.
    pub fn poll(&mut self) -> bool {
        let was_waiting = self.background.waiting();
        if let Some(ready) = self.background.take() {
            self.put(self.key, Some(ready));
            return true;
        }
        let failed = was_waiting && !self.background.waiting();
        match self.shown.as_mut() {
            Some(s) if failed && s.body == Body::Pending => {
                s.cut = Some(format!("Could not prepare {}", s.sizes));
                true
            }
            _ => false,
        }
    }

    /// Whether a value is being made ready on the viewer's thread, for [`CellViewer::poll`].
    pub fn waiting(&self) -> bool {
        self.background.waiting()
    }

    /// Shows `ready` as `key`; the scroll and the selection start over.
    fn put(&mut self, key: Option<ViewerKey>, ready: Option<Ready>) {
        self.key = key;
        (self.shown, self.blocks) = match ready {
            Some(r) => (Some(r.shown), r.blocks),
            None => (None, Blocks::default()),
        };
        self.laid_for = None;
        self.view.reset();
    }

    /// The selected text, if any.
    pub fn selected_text(&self) -> Option<String> {
        self.view.selected_text(&self.lines())
    }

    /// What Ctrl+C copies: the selection, else the exact value (or the shown part of a huge one).
    pub fn copy_text(&self) -> Option<String> {
        self.view.copy_text(&self.lines())
    }

    pub fn select_all(&mut self) {
        let lines = Lines { shown: self.shown.as_ref(), blocks: &self.blocks };
        self.view.select_all(&lines);
    }

    /// A hex dump takes as many bytes a line as fit the text's width `w`, so its lines do not
    /// wrap: laid out again when the width, the font or its size changes.
    fn lay_out_hex(&mut self, ui: &mut Ui, w: i32) {
        let key = (w, ui.text.generation());
        if self.laid_for == Some(key) {
            return;
        }
        self.laid_for = Some(key);
        let ascii = ui.text.measure("0", Face::Mono).max(1.0);
        let Some(s) = &mut self.shown else { return };
        let Body::Hex(b) = &s.body else { return };
        let per_row = [16, 8, 4].into_iter().find(|&n| hex_line_chars(n) as f32 * ascii <= w as f32).unwrap_or(4);
        let text = hex_dump_by(b, per_row);
        if text != s.text {
            // The same bytes sit elsewhere in the new text: a selection would cover others.
            s.text = text;
            self.blocks = Blocks::of(&s.text);
            self.view.relaid();
        }
    }

    /// Takes one input, as the messages pane does: the keys (the scrolling keys, Ctrl+A, and
    /// Ctrl+C, which copies and says whether the clipboard took the text: the pane has no notice
    /// of its own, so the caller says so in the status bar), and the pointer and the wheel over
    /// the value. A press in it puts the caret there (Shift extends the selection), and a drag
    /// selects. A press on the close button closes the pane; one on the switch between a plan
    /// and its XML shows the other, for this cell and the next.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<ViewerAction> {
        if let Input::Press { x, y, .. } = input {
            if self.close.contains(*x, *y) {
                return Reply::Action(ViewerAction::Close);
            }
            if self.switch.contains(*x, *y) && self.shown.as_ref().is_some_and(|s| s.switch.is_some()) {
                self.plans_as_xml = !self.plans_as_xml;
                return Reply::Action(ViewerAction::Switched);
            }
        }
        let lines = Lines { shown: self.shown.as_ref(), blocks: &self.blocks };
        self.view.handle(ui, host, input, &lines).map(ViewerAction::Text)
    }

    /// Whether the pane's scrolling glides.
    pub fn animating(&self) -> bool {
        self.view.animating()
    }

    /// Moves the glide on to `now`; whether another frame is wanted.
    pub fn animate(&mut self, now: Instant) -> bool {
        self.view.animate(now)
    }

    /// Draws the pane into `r`: a header like the grid's (the column bold, its type and the
    /// row faint, a close button), a row with the value's format and size, then the value with
    /// its lines numbered and, for JSON and XML, the editor's colours.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let t = ui.theme;
        self.rect = r;
        let was = c.narrow_clip(r);
        c.fill(r, t.bg);
        c.fill(Rect::new(r.x, r.y, 1, r.h), t.line_strong);
        // An embedded one starts with the line of the value's size.
        let head = Rect::new(r.x + 1, r.y, r.w - 1, if self.embedded { 0 } else { HEAD.height(ui) });
        self.close = Rect::default();
        if !self.embedded {
            c.fill(head, t.alt);
            c.fill(Rect::new(head.x, head.bottom() - 1, head.w, 1), t.line_strong);
            // The close button at the header's right end.
            let b = ui.px(SMALL_BUTTON);
            self.close = Rect::new(head.right() - ui.px(CLOSE_END) - b, head.y + (head.h - b) / 2, b, b);
            let cb = ui.px(CLOSE_SIZE);
            icons::draw(c, ui, Icon::Close, Rect::new(self.close.x + (b - cb) / 2, self.close.y + (b - cb) / 2, cb, cb), t.fg_faint);
        }
        let right = self.close.x - ui.px(CLOSE_END);
        let mut x = head.x + ui.px(PANE_PAD);
        let mut y = head.bottom();
        match &self.shown {
            None if self.embedded => {}
            None => {
                ui.text.draw(c, (x, ui.text_y(head, Face::SmallBold)), "Cell viewer", Face::SmallBold, t.fg_muted, right - x);
                let hint = Rect::new(r.x + 1, y, r.w - 1, ui.line_h(Face::Small) + ui.px(2.0 * HINT_PAD));
                ui.text.draw(
                    c,
                    (hint.x + ui.px(PANE_PAD), hint.y + ui.px(HINT_PAD)),
                    "No cell: run a query that returns rows",
                    Face::Small,
                    t.fg_faint,
                    r.w - ui.px(2.0 * PANE_PAD),
                );
            }
            Some(s) => {
                if !self.embedded {
                    x += ui.text.draw(c, (x, ui.text_y(head, Face::SmallBold)), &s.name, Face::SmallBold, t.fg, right - x) + ui.px(TYPE_GAP);
                    let row = self.key.map(|k| format!("· row {}", k.row + 1)).unwrap_or_default();
                    let detail = if row.is_empty() { s.ty.clone() } else { format!("{} {row}", s.ty) };
                    if x < right {
                        ui.text.draw(c, (x, ui.text_y(head, Face::MonoTiny)), &detail, Face::MonoTiny, t.fg_faint, right - x);
                    }
                }
                // The format, the switch between a plan and its XML, and the size.
                self.switch = Rect::default();
                if s.kind.is_some() || !s.sizes.is_empty() {
                    let info = Rect::new(r.x + 1, y, r.w - 1, INFO.height(ui));
                    c.fill(Rect::new(info.x, info.bottom() - 1, info.w, 1), t.line);
                    let mut ix = info.x + ui.px(PANE_PAD);
                    if !self.caption.is_empty() {
                        ix += ui.text.draw(c, (ix, ui.text_y(info, Face::SmallBold)), &self.caption, Face::SmallBold, t.fg, info.w / 2) + ui.px(GAP);
                    }
                    let sw = ui.text.measure(&s.sizes, Face::MonoTiny).ceil() as i32;
                    let mut iright = info.right() - ui.px(PANE_PAD);
                    ui.text.draw(c, (iright - sw, ui.text_y(info, Face::MonoTiny)), &s.sizes, Face::MonoTiny, t.fg_faint, sw + 1);
                    if !s.sizes.is_empty() {
                        iright -= sw + ui.px(2.0 * GAP);
                    }
                    if let Some(label) = s.switch {
                        let lw = ui.text.measure(label, Face::Tiny).ceil() as i32;
                        let lx = iright - lw;
                        if lx > ix {
                            ui.text.draw(c, (lx, ui.text_y(info, Face::Tiny)), label, Face::Tiny, t.accent, lw + 1);
                            self.switch = Rect::new(lx - ui.px(GAP), info.y, lw + ui.px(2.0 * GAP), info.h);
                            iright = lx - ui.px(2.0 * GAP);
                        }
                    }
                    if let Some(k) = s.kind {
                        ix = chip(c, ui, info, ix, k, Face::MonoTiny, Swatch { fill: t.sel_blur, fg: t.fg_muted }) + ui.px(GAP);
                    }
                    if !s.note.is_empty() {
                        ui.text.draw(c, (ix, ui.text_y(info, Face::Tiny)), s.note, Face::Tiny, t.fg_faint, (iright - ix).max(0));
                    }
                    y = info.bottom();
                }
                if let Some(cut) = &s.cut {
                    let note = Rect::new(head.x, y, head.w, ui.line_h(Face::Small) + ui.px(NOTE_PAD));
                    c.fill(note, t.chrome);
                    // A value being prepared is no warning; one that could not be is.
                    let fg = if s.body == Body::Pending && self.background.waiting() { t.fg_muted } else { t.warn };
                    ui.text.draw(c, (note.x + ui.px(PANE_PAD), ui.text_y(note, Face::Small)), cut, Face::Small, fg, note.w - ui.px(2.0 * PANE_PAD));
                    y = note.bottom();
                }
            }
        }
        // Without a cell the hint stands in for the value.
        if self.shown.is_some() {
            let body = Rect::new(r.x + 1, y, r.w - 1, (r.bottom() - y).max(0));
            let w = self.view.text_width(ui, body);
            self.lay_out_hex(ui, w);
            let lines = Lines { shown: self.shown.as_ref(), blocks: &self.blocks };
            self.view.draw(c, ui, body, &lines);
        }
        // Drawn last, over everything, with a cell or without.
        if self.focused {
            c.fill(Rect::new(r.x, r.y, ui.px(ACCENT_LINE), r.h), t.accent);
        }
        c.set_clip(was);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::ColumnKind;
    use kvero_ui::widgets::textview::Spot;

    /// What the tests show whole: 256 KB.
    const SHOW: usize = 256 * 1024;

    fn col(kind: ColumnKind, ty: &str) -> Column {
        Column::new("v", ty, kind)
    }

    /// Widening the pane lays a hex dump out again with more bytes a line, so the text gets
    /// shorter: a selection near its end must not outlive it (Ctrl+C sliced past the end).
    #[test]
    fn hex_selection_survives_a_resize() {
        use kvero_ui::text::Text;
        use kvero_ui::theme::Theme;
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: std::time::Instant::now(), glide: false };
        let bytes: Vec<u8> = (0..=255).collect();
        let mut v = CellViewer::new();
        v.show(None, Some(shown(&col(ColumnKind::Binary, "bytea"), Cell::Bytes(&bytes), SHOW)));
        let (w, h) = (1200, 400);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        v.draw(&mut c, &mut ui, Rect::new(0, 0, 260, h));
        let narrow = v.shown().unwrap().text.len();
        let last = v.blocks.len() - 1;
        let end = v.lines().block(last).len();
        v.view.select(Spot::new(last, end - 10), Spot::new(last, end));
        assert!(v.selected_text().is_some());
        v.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));
        assert!(v.shown().unwrap().text.len() < narrow - 10, "more bytes a line, fewer lines");
        assert_eq!(v.selected_text(), None, "the selection started over");
        assert_eq!(v.copy_text().as_deref().map(|t| t.starts_with("0x0001")), Some(true), "Ctrl+C copies the value");
        v.view.select(Spot::new(usize::MAX, usize::MAX), Spot::default());
        assert!(v.selected_text().is_some(), "an offset past the end is cut to it");
    }

    /// Ctrl+C says whether the clipboard took the value, and why not, for the status bar; with
    /// no cell shown there is nothing to copy.
    #[test]
    fn ctrl_c_says_whether_the_copy_worked() {
        use kvero_ui::text::Text;
        use kvero_ui::theme::Theme;
        use kvero_ui::widgets::MemoryHost;
        use kvero_ui::window::ModifiersState;
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: std::time::Instant::now(), glide: false };
        let c = |mods| Input::chord("c", mods);
        let mut host = MemoryHost { copy_error: Some("no Wayland or X11 display".into()), ..MemoryHost::default() };
        let mut v = CellViewer::new();
        assert_eq!(v.handle(&mut ui, &mut host, &c(ModifiersState::CONTROL)), Reply::Handled);
        v.show(None, Some(shown(&col(ColumnKind::Text, "text"), Cell::Text("Zürich"), SHOW)));
        assert_eq!(
            v.handle(&mut ui, &mut host, &c(ModifiersState::CONTROL)),
            Reply::Action(ViewerAction::Text(TextAction::Copied(Err("no Wayland or X11 display".into()))))
        );
        assert_eq!(host.clipboard, None);
        host.copy_error = None;
        assert_eq!(v.handle(&mut ui, &mut host, &c(ModifiersState::CONTROL)), Reply::Action(ViewerAction::Text(TextAction::Copied(Ok(())))));
        assert_eq!(host.clipboard.as_deref(), Some("Zürich"));
        assert_eq!(v.handle(&mut ui, &mut host, &c(ModifiersState::empty())), Reply::Ignored);
    }

    /// B41: the pane with the focus shows its focus line also when it has no cell to show.
    #[test]
    fn an_empty_viewer_shows_its_focus() {
        use kvero_ui::text::Text;
        use kvero_ui::theme::Theme;
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: std::time::Instant::now(), glide: false };
        let (w, h) = (300, 200);
        // The pixel at the pane's left edge, near its foot.
        let edge = |v: &mut CellViewer, ui: &mut Ui| {
            let mut buf = vec![0u32; (w * h) as usize];
            let mut c = Canvas::new(&mut buf, w, h);
            v.draw(&mut c, ui, Rect::new(0, 0, w, h));
            buf[((h - 10) * w) as usize]
        };
        let mut with_cell = CellViewer::new();
        with_cell.show(None, Some(shown(&col(ColumnKind::Text, "text"), Cell::Text("Zürich"), SHOW)));
        with_cell.focused = true;
        let line = edge(&mut with_cell, &mut ui);
        let mut empty = CellViewer::new();
        empty.focused = true;
        assert_eq!(edge(&mut empty, &mut ui), line, "the focus line, as with a cell");
        empty.focused = false;
        assert_ne!(edge(&mut empty, &mut ui), line, "and none without the focus");
    }

    /// The stretches of the shown value drawn in a colour of their own, and which: a run of
    /// bytes in one colour is one stretch.
    fn colored(v: &CellViewer) -> Vec<(String, &'static str)> {
        let t = kvero_ui::theme::Theme::default();
        let names = [(t.kw, "keyword"), (t.string, "string"), (t.num, "number"), (t.punct, "punct")];
        let (lines, text) = (v.lines(), &v.shown().unwrap().text);
        let mut out: Vec<(String, &'static str)> = Vec::new();
        let mut end = usize::MAX;
        for i in 0..v.blocks.len() {
            let p = v.blocks.range(text, i);
            for (b, ch) in text[p.clone()].char_indices() {
                let Some(c) = lines.color_at(i, b, &t) else { continue };
                let name = names.iter().find(|(x, _)| *x == c).map_or("other", |(_, n)| *n);
                match out.last_mut() {
                    Some((s, n)) if *n == name && end == p.start + b => s.push(ch),
                    _ => out.push((ch.to_string(), name)),
                }
                end = p.start + b + ch.len_utf8();
            }
        }
        out
    }

    fn colors_of(column: &Column, value: &str) -> Vec<(String, &'static str)> {
        let mut v = CellViewer::new();
        v.show(None, Some(shown(column, Cell::Text(value), SHOW)));
        colored(&v)
    }

    fn stretches(want: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
        want.iter().map(|&(s, n)| (s.to_string(), n)).collect()
    }

    /// A pretty-printed value is coloured as code: JSON's punctuation, numbers, literals and
    /// strings, its keys in the text colour; XML's brackets, slashes and `=`, the tag names
    /// and the attributes' values, as written or reformatted. Plain text is not coloured.
    #[test]
    fn pretty_printed_values_are_coloured_as_code() {
        let json = col(ColumnKind::Json, "jsonb");
        let got = colors_of(&json, r#"{"a":1,"b":[true,null,"x,\"y"],"c":{},"d":[ ],"e":-2.5e3}"#);
        let want = [
            ("{", "punct"),
            (":", "punct"),
            ("1", "number"),
            (",", "punct"),
            (":", "punct"),
            ("[", "punct"),
            ("true", "keyword"),
            (",", "punct"),
            ("null", "keyword"),
            (",", "punct"),
            (r#""x,\"y""#, "string"),
            ("],", "punct"),
            (":", "punct"),
            ("{},", "punct"),
            (":", "punct"),
            ("[],", "punct"),
            (":", "punct"),
            ("-2.5e3", "number"),
            ("}", "punct"),
        ];
        assert_eq!(got, stretches(&want));
        assert_eq!(
            colors_of(&json, r#"["k", {"k": "v"}]"#),
            stretches(&[
                ("[", "punct"),
                (r#""k""#, "string"),
                (",", "punct"),
                ("{", "punct"),
                (":", "punct"),
                (r#""v""#, "string"),
                ("}", "punct"),
                ("]", "punct")
            ])
        );
        let xml = col(ColumnKind::Other, "xml");
        let got = colors_of(&xml, r#"<?xml version="1.0"?><order id="7" note="a>b"><line qty="2">Tea</line><line/><!-- x --><empty></empty></order>"#);
        let want = [
            ("<?", "punct"),
            ("xml", "keyword"),
            ("=", "punct"),
            (r#""1.0""#, "string"),
            ("?>", "punct"),
            ("<", "punct"),
            ("order", "keyword"),
            ("=", "punct"),
            (r#""7""#, "string"),
            ("=", "punct"),
            (r#""a>b""#, "string"),
            (">", "punct"),
            ("<", "punct"),
            ("line", "keyword"),
            ("=", "punct"),
            (r#""2""#, "string"),
            (">", "punct"),
            ("</", "punct"),
            ("line", "keyword"),
            (">", "punct"),
            ("<", "punct"),
            ("line", "keyword"),
            ("/>", "punct"),
            ("<!", "punct"),
            ("--", "keyword"),
            (">", "punct"),
            ("<", "punct"),
            ("empty", "keyword"),
            (">", "punct"),
            ("</", "punct"),
            ("empty", "keyword"),
            (">", "punct"),
            ("</", "punct"),
            ("order", "keyword"),
            (">", "punct"),
        ];
        assert_eq!(got, stretches(&want));
        // Shown as written, as text beside elements is, and in an element that keeps its spaces.
        let tags = |name: &'static str| [("<", "punct"), (name, "keyword"), (">", "punct"), ("</", "punct"), (name, "keyword"), (">", "punct")];
        assert_eq!(colors_of(&xml, "Hello <b>world</b>!"), stretches(&tags("b")));
        let got = colors_of(&xml, "<r><p xml:space='preserve'> <b>x</b> </p></r>");
        let mut want =
            vec![("<", "punct"), ("r", "keyword"), (">", "punct"), ("<", "punct"), ("p", "keyword"), ("=", "punct"), ("'preserve'", "string"), (">", "punct")];
        want.extend(tags("b"));
        want.extend([("</", "punct"), ("p", "keyword"), (">", "punct"), ("</", "punct"), ("r", "keyword"), (">", "punct")]);
        assert_eq!(got, stretches(&want));
        assert_eq!(colors_of(&col(ColumnKind::Text, "text"), "[not json]"), []);
    }

    /// A line longer than [`PIECE`] is shown in pieces, each at most that long, after a space
    /// in its last quarter where there is one and else on a character's edge. The pieces take
    /// no number of their own and copy back as the line they came from.
    #[test]
    fn a_long_line_is_shown_in_pieces_numbered_and_copied_as_one() {
        let words = "word ".repeat(2000);
        let solid = "é".repeat(3000);
        let text = format!("first\n{words}\n{solid}\nlast");
        let b = Blocks::of(&text);
        let numbers: Vec<Option<usize>> = (0..b.len()).map(|i| b.number(i)).collect();
        assert_eq!(numbers, [Some(1), Some(2), None, None, Some(3), None, Some(4)]);
        let pieces: Vec<&str> = (0..b.len()).map(|i| &text[b.range(&text, i)]).collect();
        assert!(pieces.iter().all(|p| p.len() <= PIECE));
        let chars: Vec<u32> = pieces.iter().map(|p| p.chars().count() as u32).collect();
        assert_eq!(b.chars, chars, "each block's characters, counted once");
        assert_eq!(b.chars[4..6], [2048, 952], "two bytes a character");
        assert_eq!((pieces[1].len(), pieces[2].len()), (4095, 4095), "after the last space");
        assert_eq!(pieces[4].len(), PIECE, "no space: on a character's edge");
        let mut joined = String::new();
        for (i, p) in pieces.iter().enumerate() {
            if i > 0 && !b.continues(i) {
                joined.push('\n');
            }
            joined.push_str(p);
        }
        assert_eq!(joined, text);
        let mut v = CellViewer::new();
        v.show(None, Some(shown(&col(ColumnKind::Text, "text"), Cell::Text(&text), SHOW)));
        v.select_all();
        assert_eq!(v.selected_text().as_deref(), Some(text.as_str()), "a selection copies the lines");
    }

    #[test]
    fn bytes_null_sizes_and_cuts() {
        let d = hex_dump(&[0x00, 0x41, 0x42, 0xff, 0x20, 0x7e, 0x7f, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        let lines: Vec<&str> = d.lines().collect();
        assert_eq!(lines[0], "00000000  00 41 42 ff 20 7e 7f 01  02 03 04 05 06 07 08 09  |.AB. ~..........|");
        assert_eq!(lines[1], "00000010  0a                                                |.|");
        let s = shown(&col(ColumnKind::Binary, "bytea"), Cell::Bytes(&[1, 2, 3]), SHOW);
        assert_eq!((s.format(), s.name.as_str(), s.ty.as_str(), s.sizes.as_str(), s.full.as_deref()), (Format::Hex, "v", "bytea", "3 bytes", Some("0x010203")));
        let s = shown(&col(ColumnKind::Text, ""), Cell::Null, SHOW);
        assert_eq!((s.format(), s.text.as_str(), s.ty.as_str(), s.sizes.as_str()), (Format::Null, "NULL", "text", ""));
        let s = shown(&col(ColumnKind::Text, "text"), Cell::Text("Zürich"), SHOW);
        assert_eq!(s.sizes, "6 chars · 7 bytes");
        let big = "x".repeat(SHOW * 3);
        let s = shown(&col(ColumnKind::Text, "text"), Cell::Text(&big), SHOW);
        assert_eq!(s.text.len(), SHOW);
        assert_eq!(s.cut.as_deref(), Some("Showing the first 256.0 KB of 768.0 KB"));
        assert_eq!(s.full, None, "a value cut copies what is shown");
        // Up to the size given the value is shown whole, and its text is what is copied.
        let s = shown(&col(ColumnKind::Text, "text"), Cell::Text(&big), SHOW * 3);
        assert_eq!((s.text.len(), s.cut.as_deref(), s.full.as_deref()), (SHOW * 3, None, None));
        let big = vec![7u8; SHOW_BINARY * 2];
        let s = shown(&col(ColumnKind::Binary, "blob"), Cell::Bytes(&big), SHOW);
        assert_eq!(s.text.lines().count(), SHOW_BINARY / 16);
        assert_eq!(s.cut.as_deref(), Some("Showing the first 64.0 KB of 128.0 KB"));
    }
}
