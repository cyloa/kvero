//! A safety question, drawn as the request card (PLAN-MCP section 6, "The request card"):
//! something another program asks the user to approve, in a panel the user opened, and the
//! confirmation of a write on production. An environment strip on top, the title, a verdict
//! (what the SQL does, and to which tables), the highlighted SQL, and the buttons in a footer,
//! the safe one first. The focus starts where a stray Enter answers nothing: the reason field,
//! or the safe button.
//!
//! Besides those the card has facts (who asks), the asker's note, a text field for a reason,
//! switches, and a line saying what the switches mean. The field, the switches and the buttons
//! are a [`Form`]: the card adds only what a form does not do.
//!
//! It never opens by itself: the user may be typing, and Enter or Space would answer it. And the
//! buttons that wait stay inactive for a moment after the card appears and after the window
//! comes back ([`Card::arm`]), so a key meant for something else does not approve. The run key,
//! Ctrl+Enter, always waits for that moment, whichever button it presses.
//!
//! All of the code can be read before answering: a line longer than the box wraps (its
//! continuation marked), never cut, and code of more rows than show scrolls with the wheel or the
//! Up and Down keys, with the rows that show counted under it.
//!
//! Esc closes the card and answers nothing. Tab and Shift+Tab go through the field, the switches
//! and the buttons; Space toggles a switch, Enter or Space presses a button, Ctrl+Enter the
//! primary one; Enter in the field or on a switch answers nothing. PageUp and PageDown step to
//! the previous and next request.

use std::ops::Range;
use std::time::Instant;

use super::buttons::is_run_key;
use super::editor::Span;
use super::form::{Form, FormAction};
use super::frame::{self, Frame, fit_width};
use super::scroll::ScrollView;
use super::{ButtonKind, Host, Input, Reply, Ui, chip, chip_width, cut_to};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Dir, Icon};
use crate::metrics::{
    BLOCK_GAP, Bar, CODE_PAD_X, CODE_PAD_Y, CONTROL_RADIUS, EDITOR_LINE, GAP, GROUP_GAP, LABEL_GAP, LINE_GAP, PANEL_PAD, PANEL_RADIUS, PANEL_WIDE,
    SMALL_LINE_GAP, TITLE_GAP,
};
use crate::text::Face;
use crate::theme::{EnvColors, Swatch};

/// The card's own rows: the environment strip, the verdict and a fact.
const STRIP: Bar = Bar { least: 28.0, face: Face::Small, pad: 8.0 };
const VERDICT: Bar = Bar { least: 16.0, face: Face::Small, pad: 2.0 };
const FACT: Bar = Bar { least: 18.0, face: Face::Small, pad: 2.0 };

/// Logical sizes: the room over the title, the pager's width, its buttons and their chevrons,
/// the room between a fact's label and its value, between a verdict's tables and its detail,
/// the note's indent and the accent bar beside it.
const TITLE_TOP: f32 = 14.0;
const PAGER_W: f32 = 120.0;
const PAGER_BUTTON: f32 = 24.0;
const PAGER_CHEVRON: f32 = 10.0;
const FACT_GAP: f32 = 12.0;
const DETAIL_GAP: f32 = 6.0;
const NOTE_INDENT: f32 = 14.0;
const NOTE_BAR: f32 = 3.0;

/// The code box's sizes: its gutter's width, the room between the box and the count of rows
/// under it, and how far inside the box its clip keeps the code from the rounded corners.
const GUTTER_W: f32 = 24.0;
const COUNT_GAP: f32 = 6.0;
const CLIP_INSET: f32 = 4.0;
use crate::widgets::dialog::wrap;
use crate::window::{Key, MouseButton, NamedKey};

/// A line of facts above the code: a label and its value, the value as a pill in a colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub label: String,
    pub value: String,
    pub pill: Option<u32>,
}

/// A line of the code, with its highlighting; `statement` numbers the statement it starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeLine {
    pub text: String,
    pub spans: Vec<Span>,
    pub statement: Option<usize>,
}

/// The code's lines from a text and a highlighter of its lines, the statements' starts as byte
/// ranges of `text`: a caller with a lexer of its own hands over its spans.
pub fn code_lines(text: &str, statements: &[Range<usize>], mut spans: impl FnMut(&str) -> Vec<Span>) -> Vec<CodeLine> {
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let range = at..at + line.len();
        // The first statement that starts on this line.
        let statement = statements.iter().position(|s| range.start <= s.start && s.start < range.end.max(range.start + 1));
        out.push(CodeLine { text: line.to_string(), spans: spans(line), statement });
        at += line.len() + 1;
    }
    out
}

/// The first row of a safety question: where the SQL runs, as "PROD · ACME ERP prod · erp".
/// On production it is a solid block of the environment's colour; elsewhere a quiet tint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvStrip {
    /// The environment as a word ("PROD"), if the connection has one.
    pub word: Option<String>,
    pub connection: String,
    pub database: Option<String>,
    pub colors: EnvColors,
    /// A solid block (production), else a tint.
    pub solid: bool,
}

impl EnvStrip {
    /// The fill and the text colour of the strip.
    fn swatch(&self) -> Swatch {
        if self.solid { self.colors.solid() } else { self.colors.tinted() }
    }
}

/// What the SQL does, before it: a chip ("writes", "reads"), the tables it names in the
/// monospace face, and a detail ("DELETE, 1 statement").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub word: String,
    pub tables: Vec<String>,
    pub detail: String,
    /// It writes where that needs a confirmation: the chip takes the strip's colours.
    pub hot: bool,
}

/// The height of the environment strip.
pub fn strip_height(ui: &Ui) -> i32 {
    STRIP.height(ui)
}

/// Draws `s` as the first row of panel `p`, inside its border; the height it took.
pub fn draw_strip(c: &mut Canvas, ui: &mut Ui, p: Rect, s: &EnvStrip) -> i32 {
    let h = strip_height(ui);
    let band = Rect::new(p.x, p.y, p.w, h);
    let was = c.narrow_clip(band);
    let Swatch { fill, fg } = s.swatch();
    // The panel's shape, cut to the strip: its top corners are the panel's.
    c.round_rect(p.inset(1, 1), PANEL_RADIUS * ui.scale - 1.0, fill);
    let mut x = p.x + ui.px(PANEL_PAD);
    let end = band.right() - ui.px(PANEL_PAD);
    let room = |x: i32| (end - x).max(0);
    let parts: Vec<(&str, Face)> =
        [s.word.as_deref().map(|w| (w, Face::Caps)), Some((s.connection.as_str(), Face::SmallBold)), s.database.as_deref().map(|d| (d, Face::Small))]
            .into_iter()
            .flatten()
            .collect();
    for (k, (text, face)) in parts.iter().enumerate() {
        if k > 0 {
            x += ui.px(GAP);
            x += ui.text.draw(c, (x, ui.text_y(band, Face::Small)), "·", Face::Small, fg, room(x));
            x += ui.px(GAP);
        }
        x += ui.text.draw(c, (x, ui.text_y(band, *face)), text, *face, fg, room(x));
    }
    c.set_clip(was);
    h
}

/// The height [`draw_verdict`] takes.
pub fn verdict_height(ui: &Ui) -> i32 {
    VERDICT.height(ui)
}

/// Draws `v` from (x, y), `w` wide: the chip in the strip's colours when it is hot, else the
/// neutral selection; the tables; the detail. The height it took.
pub fn draw_verdict(c: &mut Canvas, ui: &mut Ui, (x, y, w): (i32, i32, i32), v: &Verdict, strip: Option<&EnvStrip>) -> i32 {
    let t = ui.theme;
    let h = verdict_height(ui);
    let row = Rect::new(x, y, w, h);
    let swatch = match strip {
        Some(s) if v.hot => s.colors.tinted(),
        _ => Swatch { fill: t.sel_blur, fg: t.fg },
    };
    let mut at = chip(c, ui, row, x, &v.word, Face::Tiny, swatch) + ui.px(GAP);
    let end = row.right();
    let room = |at: i32| (end - at).max(0);
    if !v.tables.is_empty() {
        at += ui.text.draw(c, (at, ui.text_y(row, Face::MonoSmall)), &v.tables.join(", "), Face::MonoSmall, t.fg, room(at)) + ui.px(DETAIL_GAP);
    }
    if !v.detail.is_empty() {
        let detail = if v.tables.is_empty() { v.detail.clone() } else { format!("· {}", v.detail) };
        ui.text.draw(c, (at, ui.text_y(row, Face::Small)), &detail, Face::Small, t.fg_muted, room(at));
    }
    h
}

/// The title row of a safety question, under its strip: the title in the title face (wrapped),
/// then on its last line a tag chip and the subtitle in the small face. A subtitle that does
/// not fit whole there goes on a line of its own under the title, so that what it says (who
/// asks) is not cut short behind a long title. `right` is room kept free at the right of the
/// first line. Lays out only, without a canvas; the height it takes.
fn title_row(mut c: Option<&mut Canvas>, ui: &mut Ui, (x, y, w): (i32, i32, i32), (title, tag, subtitle): (&str, Option<&str>, &str), right: i32) -> i32 {
    let t = ui.theme;
    let lh = ui.line_h(Face::Title);
    let lines = wrap(ui.text, title, Face::Title, (w - right).max(ui.px(80.0)));
    // Where the last line ends, after its tag chip.
    let last_w = lines.last().map_or(0, |l| ui.text.measure(l, Face::Title).ceil() as i32);
    let end = x + last_w + tag.map_or(0, |tag| ui.px(GAP) + chip_width(ui, tag, Face::Tiny));
    let sub_w = if subtitle.is_empty() { 0 } else { ui.text.measure(subtitle, Face::Small).ceil() as i32 };
    let beside = subtitle.is_empty() || end + ui.px(TITLE_GAP) + sub_w <= x + w - right;
    let mut ly = y;
    for (k, l) in lines.iter().enumerate() {
        let last = k + 1 == lines.len();
        if let Some(c) = c.as_deref_mut() {
            let mut lx = x + ui.text.draw(c, (x, ly), l, Face::Title, t.fg, w);
            if last {
                let row = Rect::new(x, ly, w, lh);
                if let Some(tag) = tag {
                    lx = chip(c, ui, row, lx + ui.px(GAP), tag, Face::Tiny, Swatch { fill: t.sel, fg: t.accent_text });
                }
                if !subtitle.is_empty() && beside {
                    let sx = lx + ui.px(TITLE_GAP);
                    // On the title's baseline, as the design sets them.
                    let sy = ly + ui.text.metrics(Face::Title).ascent - ui.text.metrics(Face::Small).ascent;
                    ui.text.draw(c, (sx, sy), subtitle, Face::Small, t.fg_muted, (x + w - right - sx).max(0));
                }
            }
        }
        ly += lh;
    }
    if !beside {
        if let Some(c) = c {
            ui.text.draw(c, (x, ly), subtitle, Face::Small, t.fg_muted, w);
        }
        ly += ui.line_h(Face::Small);
    }
    ly - y
}

/// The code wrapped for a box: the width it was wrapped to, the code's size then, whether it
/// has a gutter, and each row's line and bytes of it.
type Wrapped = (i32, usize, bool, Vec<(usize, Range<usize>)>);

/// Rows of code at most, before it scrolls.
pub const CODE_LINES: usize = 8;

/// A box of highlighted SQL on the field colour, at most [`CODE_LINES`] rows high: a line
/// longer than the box wraps, its continuation marked in a gutter, and more rows scroll, whole
/// rows at a time, with the rows that show counted under the box. Statements are numbered in
/// the gutter when there is more than one.
#[derive(Clone, Debug)]
pub struct CodeBox {
    /// This view counts rows, not pixels: its offset is the first row that shows. No bar (the
    /// rows that show are counted under it) and no glide.
    view: ScrollView,
    rows: usize,
    wrapped: Option<Wrapped>,
    /// The box as of the last draw, for the wheel.
    rect: Rect,
}

impl Default for CodeBox {
    fn default() -> Self {
        let mut view = ScrollView::new(false, false);
        view.set_glide(false);
        CodeBox { view, rows: 0, wrapped: None, rect: Rect::default() }
    }
}

impl CodeBox {
    fn line_h(ui: &Ui) -> i32 {
        EDITOR_LINE.height(ui)
    }

    fn gutter_w(ui: &Ui) -> i32 {
        ui.px(GUTTER_W)
    }

    /// Wraps `lines` for a box `w` wide when that is not done yet; the rows.
    fn wrap_for(&mut self, ui: &mut Ui, w: i32, lines: &[CodeLine]) {
        let size: usize = lines.iter().map(|l| l.text.len() + 1).sum();
        if self.wrapped.as_ref().is_some_and(|(ww, n, _, _)| *ww == w && *n == size) {
            return;
        }
        let inner = w - 2 * ui.px(CODE_PAD_X);
        let rows_at = |ui: &mut Ui, cw: i32| -> Vec<(usize, Range<usize>)> {
            lines.iter().enumerate().flat_map(|(i, l)| wrap_code(ui, &l.text, cw).into_iter().map(move |r| (i, r))).collect()
        };
        let mut rows = rows_at(ui, inner);
        let numbered = lines.iter().filter(|l| l.statement.is_some()).count() > 1;
        let gutter = numbered || rows.iter().any(|(_, r)| r.start > 0);
        if gutter {
            rows = rows_at(ui, inner - Self::gutter_w(ui));
        }
        self.wrapped = Some((w, size, gutter, rows));
    }

    /// The height the box takes `w` wide for `lines`, the note under it included.
    pub fn height(&mut self, ui: &mut Ui, w: i32, lines: &[CodeLine]) -> i32 {
        self.wrap_for(ui, w, lines);
        let n = self.wrapped.as_ref().map_or(0, |(_, _, _, r)| r.len());
        let more = n > CODE_LINES;
        n.clamp(1, CODE_LINES) as i32 * Self::line_h(ui) + 2 * ui.px(CODE_PAD_Y) + if more { ui.px(COUNT_GAP) + ui.line_h(Face::Small) } else { 0 }
    }

    /// Draws `lines` from (x, y), `w` wide; the height it took.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, (x, y, w): (i32, i32, i32), lines: &[CodeLine]) -> i32 {
        let t = ui.theme;
        let h = self.height(ui, w, lines);
        let Some((ww, size, gutter, rows)) = self.wrapped.take() else { return h };
        self.rows = rows.len();
        let more = rows.len() > CODE_LINES;
        let in_rows = Rect::new(0, 0, 0, CODE_LINES as i32);
        self.view.layout(in_rows, in_rows, (0, rows.len() as i64), ui.scale);
        let first = self.view.offset().1 as usize;
        let lh = Self::line_h(ui);
        let box_r = Rect::new(x, y, w, rows.len().clamp(1, CODE_LINES) as i32 * lh + 2 * ui.px(CODE_PAD_Y));
        self.rect = box_r;
        c.round_rect(box_r, CONTROL_RADIUS * ui.scale, t.field);
        let clip = c.narrow_clip(box_r.inset(ui.px(CLIP_INSET), ui.px(CLIP_INSET)));
        let gw = if gutter { Self::gutter_w(ui) } else { 0 };
        let mut ly = y + ui.px(CODE_PAD_Y);
        let theme = ui.theme;
        for (i, part) in rows.iter().skip(first).take(CODE_LINES) {
            let line = &lines[*i];
            let ty = ly + (lh - ui.line_h(Face::Mono)) / 2;
            if gutter {
                let mark = if part.start > 0 { "↪".to_string() } else { line.statement.map(|n| format!("{}", n + 1)).unwrap_or_default() };
                ui.text.draw(c, (x + ui.px(CODE_PAD_X), ty), &mark, Face::Mono, t.fg_faint, gw);
            }
            let at = (x + ui.px(CODE_PAD_X) + gw, ty);
            let (spans, from) = (&line.spans, part.start);
            ui.text.with_run(&line.text[part.clone()], Face::Mono, |txt, run| {
                txt.draw_run_styled(c, run, Face::Mono, at, &mut |b| {
                    let b = b + from;
                    spans.iter().find(|s| s.start <= b && b < s.end).and_then(|s| s.class.color(theme)).unwrap_or(theme.fg)
                })
            });
            ly += lh;
        }
        c.set_clip(clip);
        if more {
            // Said in the waiting colour: part of what is asked does not show yet.
            let note = format!("rows {}–{} of {} · ↑ ↓ or the wheel shows the rest", first + 1, (first + CODE_LINES).min(rows.len()), rows.len());
            ui.text.draw(c, (x, box_r.bottom() + ui.px(COUNT_GAP)), &note, Face::Small, t.warn, w);
        }
        self.wrapped = Some((ww, size, gutter, rows));
        h
    }

    /// The wheel at (x, y): whether the code scrolled.
    pub fn wheel(&mut self, (x, y): (f64, f64), dy: f32, now: Instant) -> bool {
        self.rect.contains(x, y) && self.view.wheel(0.0, dy, false, 1, now)
    }

    /// Up or Down (`down`): a row further; whether it moved.
    pub fn step(&mut self, down: bool, now: Instant) -> bool {
        let to = self.view.goal().1 + if down { 1 } else { -1 };
        self.view.go_y(to, false, now)
    }

    /// The first row that shows and how many rows the code makes, for tests.
    pub fn rows(&self) -> (usize, usize) {
        (self.view.offset().1 as usize, self.rows)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardAction<B> {
    /// The button standing for this value was pressed, and it acts now (it does not wait, or
    /// the card is armed).
    Pressed(B),
    /// Switch `i` changed; its state is in [`Card::toggle`].
    Toggled(usize),
    Previous,
    Next,
    /// Esc: the card goes, the request stays.
    Close,
}

/// A card whose buttons each stand for a value of `B`, which a press hands back, so a caller
/// never reads a button by its position.
pub struct Card<B> {
    pub title: String,
    /// After the title, in the small face (who asks).
    pub subtitle: String,
    pub tag: Option<String>,
    /// The first row: where it runs.
    pub env: Option<EnvStrip>,
    /// What the SQL does, over it; without one the code's label says what it is.
    pub verdict: Option<Verdict>,
    pub facts: Vec<Fact>,
    pub code: Vec<CodeLine>,
    /// Over the code when there is no verdict: what it is ("2 statements").
    pub code_label: String,
    /// The asker's note, if any, under `note_label`.
    pub note: Option<String>,
    pub note_label: String,
    /// The keys the footer names at its left ("Esc", "closes").
    pub keys: Vec<(String, String)>,
    /// The reason field, the switches and the buttons. Each button stands for its value and
    /// whether it waits for the card to be armed.
    form: Form<(B, bool)>,
    /// The reason field and the switches, by their fields in the form.
    field: Option<usize>,
    toggles: Vec<usize>,
    /// "2 of 5": this request among those waiting.
    pub position: Option<(usize, usize)>,
    /// A line under the switches (what a switch means, why a button is missing).
    pub hint: Option<String>,
    arm_at: Instant,
    /// The last draw showed the buttons that wait as waiting: once the card is armed it wants
    /// a new frame, which nothing else may bring.
    drawn_waiting: bool,
    /// Where the pointer is, for the wheel over the code.
    pointer: (f64, f64),
    code_box: CodeBox,
    frame: Frame,
    prev_rect: Rect,
    next_rect: Rect,
}

impl<B: Copy> Card<B> {
    pub fn new(title: &str, now: Instant) -> Card<B> {
        let mut form = Form::new();
        form.set_compact();
        form.set_quiet_enter();
        Card {
            title: title.to_string(),
            subtitle: String::new(),
            tag: None,
            env: None,
            verdict: None,
            facts: Vec::new(),
            code: Vec::new(),
            code_label: String::new(),
            note: None,
            note_label: String::new(),
            keys: Vec::new(),
            form,
            field: None,
            toggles: Vec::new(),
            position: None,
            hint: None,
            arm_at: now,
            drawn_waiting: false,
            pointer: (-1.0, -1.0),
            code_box: CodeBox::default(),
            frame: Frame::default(),
            prev_rect: Rect::default(),
            next_rect: Rect::default(),
        }
    }

    /// A text field under the code, labelled; it has the focus first, as the place where a
    /// stray Enter does nothing at all (a reason is typed, then a button chosen). Set it before
    /// the switches, which come after it.
    pub fn set_field(&mut self, label: &str, placeholder: &str) {
        let i = self.form.add_text(label, "");
        self.form.set_placeholder(i, placeholder);
        self.field = Some(i);
    }

    pub fn field_text(&self) -> String {
        self.field.map(|i| self.form.value(i)).unwrap_or_default()
    }

    pub fn add_toggle(&mut self, label: &str, on: bool) -> usize {
        self.toggles.push(self.form.add_checkbox(label, on));
        self.toggles.len() - 1
    }

    pub fn toggle(&self, i: usize) -> bool {
        self.toggles.get(i).is_some_and(|&f| self.form.checked(f))
    }

    pub fn set_toggle(&mut self, i: usize, on: bool) {
        if let Some(&f) = self.toggles.get(i) {
            self.form.set_checked(f, on);
        }
    }

    /// Adds a button standing for `value`; with `armed`, it acts only once the card is armed.
    /// The first button added is the safe one (Reject, Cancel): on a card without a field the
    /// focus starts on it, so a stray Enter never runs anything. The run key presses the
    /// primary one. On production the primary button is filled with the environment's colour.
    pub fn add_button(&mut self, label: &str, kind: ButtonKind, armed: bool, value: B) {
        let i = self.form.add_button(label, kind, (value, armed));
        if self.field.is_none() && i == 0 {
            self.form.focus_button(0);
        }
    }

    /// The buttons that wait, and the run key, act from `at` on: a moment after the card
    /// shows, and again after the window comes back to the front.
    pub fn arm(&mut self, at: Instant) {
        self.arm_at = at;
    }

    pub fn armed(&self, now: Instant) -> bool {
        now >= self.arm_at
    }

    /// The label of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.form.focused_button()
    }

    /// The labels of the switches, for tests and for reading the card out.
    pub fn toggle_labels(&self) -> Vec<&str> {
        self.toggles.iter().map(|&f| self.form.label(f)).collect()
    }

    /// When the card becomes armed, for a redraw then; `None` once it is.
    pub fn arming_at(&self, now: Instant) -> Option<Instant> {
        (now < self.arm_at).then_some(self.arm_at)
    }

    /// Whether the card was last drawn with its buttons waiting and is armed now: it is to be
    /// drawn again, so they show they act.
    pub fn armed_since_drawn(&self, now: Instant) -> bool {
        self.drawn_waiting && self.armed(now)
    }

    /// The panel as of the last draw.
    pub fn rect(&self) -> Rect {
        self.frame.panel
    }

    pub fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.form.set_focused(host, focused);
    }

    /// Lays out what is under the title from (x, y), `w` wide, drawing it when there is a
    /// canvas: the facts, the verdict or the code's label, the code, the note, the field and
    /// the switches, the hint. The height it takes; measuring and drawing are this one walk.
    fn lay(&mut self, mut c: Option<&mut Canvas>, ui: &mut Ui, (x, y0): (i32, i32), w: i32) -> i32 {
        let t = ui.theme;
        let small = ui.line_h(Face::Small);
        let mut y = y0;

        // Facts.
        if !self.facts.is_empty() {
            let label_w = self.facts.iter().map(|f| ui.text.measure(&f.label, Face::Small).ceil() as i32).max().unwrap_or(0) + ui.px(FACT_GAP);
            let fh = FACT.height(ui);
            for f in &self.facts {
                if let Some(c) = c.as_deref_mut() {
                    let row = Rect::new(x, y, w, fh);
                    ui.text.draw(c, (x, ui.text_y(row, Face::Small)), &f.label, Face::Small, t.fg_muted, label_w);
                    let vx = x + label_w;
                    match f.pill {
                        Some(color) => {
                            chip(c, ui, row, vx, &f.value, Face::Small, Swatch { fill: color, fg: t.bg });
                        }
                        None => {
                            ui.text.draw(c, (vx, ui.text_y(row, Face::Small)), &f.value, Face::Small, t.fg, w - label_w);
                        }
                    }
                }
                y += fh + ui.px(LABEL_GAP);
            }
            y += ui.px(BLOCK_GAP) - ui.px(LABEL_GAP);
        }

        // What the code does, and the code.
        match (&self.verdict, c.as_deref_mut()) {
            (Some(v), Some(c)) => y += draw_verdict(c, ui, (x, y, w), v, self.env.as_ref()),
            (Some(_), None) => y += verdict_height(ui),
            (None, c) => {
                if let Some(c) = c {
                    ui.text.draw(c, (x, y), &self.code_label, Face::Small, t.fg_muted, w);
                }
                y += small;
            }
        }
        y += ui.px(GAP);
        y += match c.as_deref_mut() {
            Some(c) => self.code_box.draw(c, ui, (x, y, w), &self.code),
            None => self.code_box.height(ui, w, &self.code),
        };

        // The asker's note.
        if let Some(n) = &self.note {
            y += ui.px(BLOCK_GAP);
            let lines = wrap(ui.text, n, Face::Sans, w - ui.px(NOTE_INDENT));
            let lh = ui.line_h(Face::Sans) + ui.px(LINE_GAP);
            if let Some(c) = c.as_deref_mut() {
                ui.text.draw(c, (x, y), &self.note_label, Face::Small, t.fg_muted, w);
                c.fill(Rect::new(x, y + small + ui.px(LABEL_GAP), ui.px(NOTE_BAR).max(1), lines.len() as i32 * lh - ui.px(LINE_GAP)), t.accent);
            }
            y += small + ui.px(LABEL_GAP);
            for l in &lines {
                if let Some(c) = c.as_deref_mut() {
                    ui.text.draw(c, (x + ui.px(NOTE_INDENT), y), l, Face::Sans, t.fg, w - ui.px(NOTE_INDENT));
                }
                y += lh;
            }
            y -= ui.px(LINE_GAP);
        }

        // The field and the switches.
        if self.form.has_fields() {
            y += ui.px(BLOCK_GAP);
            y += match c.as_deref_mut() {
                Some(c) => self.form.draw_fields(c, ui, Rect::new(x, y, w, 0)),
                None => self.form.fields_height(ui, w),
            };
        }

        // What the switches mean, or why a button is missing.
        if let Some(hint) = &self.hint {
            y += ui.px(GAP);
            for l in wrap(ui.text, hint, Face::Small, w) {
                if let Some(c) = c.as_deref_mut() {
                    ui.text.draw(c, (x, y), &l, Face::Small, t.fg_muted, w);
                }
                y += small + ui.px(SMALL_LINE_GAP);
            }
            y -= ui.px(SMALL_LINE_GAP);
        }
        y - y0
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        let t = ui.theme;
        let pad = frame::pad(ui);
        let w = fit_width(ui, window, ui.px(PANEL_WIDE));
        let text_w = w - 2 * pad;
        let strip_h = if self.env.is_some() { strip_height(ui) } else { 0 };
        let position_w = if self.position.is_some_and(|(_, n)| n > 1) { ui.px(PAGER_W) } else { 0 };
        let body_h = self.lay(None, ui, (0, 0), text_w);
        let title = (self.title.as_str(), self.tag.as_deref(), self.subtitle.as_str());
        let head_h = strip_h + ui.px(TITLE_TOP) + title_row(None, ui, (0, 0, text_w), title, position_w) + ui.px(BLOCK_GAP);
        let f = Frame::place(ui, window, w, head_h + body_h + ui.px(GROUP_GAP));
        self.frame = f;
        let p = f.panel;
        let was = c.narrow_clip(window);
        f.draw(c, ui, window, false);
        let inner = c.narrow_clip(p.inset(1, 1));
        if let Some(s) = &self.env {
            draw_strip(c, ui, p, s);
        }
        let x = f.x;
        let mut y = p.y + strip_h + ui.px(TITLE_TOP);

        // Where this request is among those waiting.
        self.prev_rect = Rect::default();
        self.next_rect = Rect::default();
        if let Some((k, n)) = self.position.filter(|(_, n)| *n > 1) {
            let label = format!("{} of {n}", k + 1);
            let lw = ui.text.measure(&label, Face::Small).ceil() as i32;
            let b = ui.px(PAGER_BUTTON);
            let row = Rect::new(x, y, text_w, ui.line_h(Face::Title));
            let by = row.y + (row.h - b) / 2;
            self.next_rect = Rect::new(row.right() - b, by, b, b);
            let lx = self.next_rect.x - ui.px(LABEL_GAP) - lw;
            ui.text.draw(c, (lx, ui.text_y(row, Face::Small)), &label, Face::Small, t.fg_muted, lw + 1);
            self.prev_rect = Rect::new(lx - ui.px(LABEL_GAP) - b, by, b, b);
            for (r, dir, on) in [(self.prev_rect, Dir::Left, k > 0), (self.next_rect, Dir::Right, k + 1 < n)] {
                let color = if on { t.fg } else { t.fg_faint };
                icons::draw_sized(c, ui, Icon::Chevron(dir), r, PAGER_CHEVRON, color);
            }
        }
        let title = (self.title.as_str(), self.tag.as_deref(), self.subtitle.as_str());
        y += title_row(Some(c), ui, (x, y, text_w), title, position_w);
        y += ui.px(BLOCK_GAP);
        let body = c.narrow_clip(f.content(y));
        self.lay(Some(c), ui, (x, y), text_w);
        c.set_clip(body);

        // The footer: the keys at the left, the buttons at the right; those that wait are
        // dimmed until the card is armed. The run on production is filled with its colour.
        if let Some(s) = self.env.as_ref().filter(|s| s.solid)
            && let Some(i) = self.form.primary_button()
        {
            self.form.set_button_fill(i, s.colors.env, s.colors.on);
        }
        let armed = self.armed(ui.now);
        self.drawn_waiting = !armed;
        let buttons_x = f.footer.right() - self.form.right_buttons_width(ui);
        f.draw_keys(c, ui, x, buttons_x, &self.keys);
        self.form.draw_buttons(c, ui, f.footer, |&(_, wait)| !wait || armed);
        c.set_clip(inner);
        c.set_clip(was);
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<CardAction<B>> {
        let now = ui.now;
        match input {
            Input::Press { button, .. } if *button != MouseButton::Left => return Reply::Handled,
            // A click outside does nothing: the card is closed with Esc.
            Input::Press { x, y, .. } if !self.frame.panel.contains(*x, *y) => return Reply::Handled,
            Input::Press { x, y, .. } if self.prev_rect.contains(*x, *y) => return Reply::Action(CardAction::Previous),
            Input::Press { x, y, .. } if self.next_rect.contains(*x, *y) => return Reply::Action(CardAction::Next),
            Input::PointerMove { x, y } => self.pointer = (*x, *y),
            Input::WheelLines { y, .. } if self.code_box.rect.contains(self.pointer.0, self.pointer.1) => {
                return Reply::changed(self.code_box.wheel(self.pointer, *y, now));
            }
            _ => {}
        }
        let run_key = matches!(input, Input::Key(k) if is_run_key(k));
        // A click on a button presses it and leaves the focus where it was: on the reason
        // field, or on the safe button.
        let clicked = match input {
            Input::Press { x, y, .. } => self.form.button_at(*x, *y).map(FormAction::Pressed).map(Reply::Action),
            _ => None,
        };
        match clicked.unwrap_or_else(|| self.form.handle(ui, host, input)) {
            // The run key waits for the card to be armed, whichever button it presses; a press
            // of a button that waits does too.
            Reply::Action(FormAction::Pressed((value, wait))) => {
                if (wait || run_key) && !self.armed(now) {
                    Reply::Handled
                } else {
                    Reply::Action(CardAction::Pressed(value))
                }
            }
            Reply::Action(FormAction::Changed(i)) => match self.toggles.iter().position(|&f| f == i) {
                Some(k) => Reply::Action(CardAction::Toggled(k)),
                None => Reply::Redraw,
            },
            Reply::Action(FormAction::Cancel) => Reply::Action(CardAction::Close),
            // What the field and the form left: the code's rows and the requests'.
            Reply::Ignored => match input {
                Input::Key(k) => match &k.key {
                    Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) => Reply::changed(self.code_box.step(k.key == Key::Named(NamedKey::ArrowDown), now)),
                    Key::Named(NamedKey::PageUp) => Reply::Action(CardAction::Previous),
                    Key::Named(NamedKey::PageDown) => Reply::Action(CardAction::Next),
                    _ => Reply::Handled,
                },
                _ => Reply::Handled,
            },
            r => r.forget(),
        }
    }

    /// The first row of the code that shows and how many rows it makes, for tests.
    pub fn code_rows(&self) -> (usize, usize) {
        self.code_box.rows()
    }

    /// Button `i`'s place as of the last draw, for tests.
    pub fn button_rect(&self, i: usize) -> Option<Rect> {
        self.form.button_rect(i)
    }
}

/// The byte ranges of `line` that each fit `max_w` in the monospace face, in order and without
/// a gap: the rows a long line of code wraps into. Every row takes at least one character.
fn wrap_code(ui: &mut Ui, line: &str, max_w: i32) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut from = 0;
    while from < line.len() {
        // A row holds far less than this: the rest of a very long line is not measured for it.
        let mut window = (from + 1024).min(line.len());
        while !line.is_char_boundary(window) {
            window += 1;
        }
        let rest = &line[from..window];
        let mut n = cut_to(ui.text, rest, Face::Mono, max_w).len();
        if n == 0 {
            n = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        out.push(from..from + n);
        from += n;
    }
    if out.is_empty() {
        out.push(0..0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::widgets::{KeyInput, MemoryHost};
    use crate::window::ModifiersState;
    use std::time::Duration;

    const NONE: ModifiersState = ModifiersState::empty();

    fn card(now: Instant) -> Card<char> {
        let mut c = Card::new("An MCP client asks to run on Shop dev", now);
        c.tag = Some("plan only".into());
        c.facts.push(Fact { label: "From".into(), value: "/home/me/shop".into(), pill: None });
        c.code = code_lines("SELECT 1;\nSELECT 2", &[0..8, 10..18], |_| Vec::new());
        c.code_label = "2 statements".into();
        c.set_field("Reason, sent to the client as typed", "optional");
        c.add_toggle("Allow for this MCP session", false);
        c.add_button("Reject", ButtonKind::Normal, true, 'x');
        c.add_button("Run", ButtonKind::Primary, true, 'r');
        c.arm(now + Duration::from_secs(1));
        c
    }

    fn held(input: Input) -> Input {
        match input {
            Input::Key(k) => Input::Key(KeyInput { repeat: true, ..k }),
            other => other,
        }
    }

    /// The subtitle stays on the title's last line where it fits whole there, and takes a line
    /// of its own under the title where it does not, rather than being cut short.
    #[test]
    fn a_subtitle_too_long_for_the_title_line_goes_under_it() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let title = "An MCP client asks to run SQL on Shop dev";
        let w = ui.text.measure(title, Face::Title).ceil() as i32 + ui.px(GAP) + chip_width(&mut ui, "plan only", Face::Tiny) + ui.px(TITLE_GAP) + 120;
        let row = |ui: &mut Ui, subtitle: &str| title_row(None, ui, (0, 0, w), (title, Some("plan only"), subtitle), 0);
        let one = ui.line_h(Face::Title);
        assert_eq!(row(&mut ui, ""), one);
        assert_eq!(row(&mut ui, "~/shop via MCP"), one, "it fits beside the title");
        let long = "claude-code via MCP · /home/me/work/a-rather-long-project-name";
        assert_eq!(row(&mut ui, long), one + ui.line_h(Face::Small), "a line of its own");
        // Drawn as laid out: the same height.
        let mut buf = vec![0u32; (w * 200) as usize];
        let mut c = Canvas::new(&mut buf, w, 200);
        assert_eq!(title_row(Some(&mut c), &mut ui, (0, 0, w), (title, Some("plan only"), long), 0), one + ui.line_h(Face::Small));
    }

    /// Nothing answers before the card is armed: neither Enter on a button, nor Ctrl+Enter, nor
    /// a click; after, they do. Esc closes. The field, where Enter does nothing, has the focus
    /// first and takes typing; the switch toggles, and Enter on it does nothing either.
    #[test]
    fn buttons_wait_for_the_card_to_be_armed() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let t0 = Instant::now();
        let mut c = card(t0);
        assert_eq!(c.code.iter().map(|l| l.statement).collect::<Vec<_>>(), [Some(0), Some(1)]);
        let mut buf = vec![0u32; 900 * 700];
        let mut canvas = Canvas::new(&mut buf, 900, 700);
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
        c.set_focused(&mut host, true);
        c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 700));
        assert!(host.ime_allowed, "the reason field has the focus");
        for ch in ["n", "o"] {
            c.handle(&mut ui, &mut host, &Input::typed(ch));
        }
        assert_eq!(c.field_text(), "no");
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled, "Enter in the field answers nothing");
        c.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Space, NONE)), Reply::Action(CardAction::Toggled(0)));
        assert!(c.toggle(0));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled, "nor on a switch");
        c.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
        assert_eq!(c.focused_button(), Some("Reject"), "the safe button comes first");
        c.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
        assert_eq!(c.focused_button(), Some("Run"));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled, "not armed yet");
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)), Reply::Handled, "nor by Ctrl+Enter");
        let run = c.button_rect(1).unwrap();
        let press = Input::Press { x: run.x as f64 + 4.0, y: run.y as f64 + 4.0, button: MouseButton::Left, clicks: 1, mods: NONE };
        assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Handled, "a click does nothing either");
        assert_eq!(c.arming_at(t0), Some(t0 + Duration::from_secs(1)));
        assert!(!c.armed_since_drawn(t0), "drawn as it is");
        ui.now = t0 + Duration::from_secs(1);
        assert!(c.armed_since_drawn(ui.now), "drawn waiting, armed now: to be drawn again");
        c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 700));
        assert!(!c.armed_since_drawn(ui.now));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(CardAction::Pressed('r')));
        assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Action(CardAction::Pressed('r')));
        // Ctrl+Enter runs from anywhere, but not as the key repeats.
        c.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowLeft, NONE));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)), Reply::Action(CardAction::Pressed('r')));
        assert_eq!(c.handle(&mut ui, &mut host, &held(Input::named(NamedKey::Enter, ModifiersState::CONTROL))), Reply::Handled);
        // The window came back: a moment of waiting again.
        c.arm(ui.now + Duration::from_secs(1));
        assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Handled);
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Escape, NONE)), Reply::Action(CardAction::Close));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::PageDown, NONE)), Reply::Action(CardAction::Next));
    }

    /// A card without a field starts on its safe button. A button that does not wait answers
    /// Enter, Space or a click at once; the run key waits for the card to be armed whichever
    /// button it presses, and not as the key repeats.
    #[test]
    fn the_run_key_waits_whichever_button_it_presses() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let t0 = Instant::now();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
        let mut c = Card::new("Run 1 write on prod?", t0);
        c.env = Some(EnvStrip { word: Some("prod".into()), connection: "ERP".into(), database: Some("erp".into()), colors: theme.prod, solid: true });
        c.verdict = Some(Verdict { word: "writes".into(), tables: vec!["orders".into()], detail: "DELETE, 1 statement".into(), hot: true });
        c.code = code_lines("DELETE FROM orders\nWHERE id = 3;", &[], |_| Vec::new());
        c.add_button("Cancel", ButtonKind::Normal, false, 'c');
        c.add_button("Run on prod", ButtonKind::Primary, false, 'r');
        c.arm(t0 + Duration::from_millis(500));
        c.set_focused(&mut host, true);
        let mut buf = vec![0u32; 1000 * 600];
        let mut canvas = Canvas::new(&mut buf, 1000, 600);
        c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 1000, 600));
        assert_eq!(c.focused_button(), Some("Cancel"));
        let ctrl_enter = Input::named(NamedKey::Enter, ModifiersState::CONTROL);
        assert_eq!(c.handle(&mut ui, &mut host, &ctrl_enter), Reply::Handled, "not right away");
        let run = c.button_rect(1).unwrap();
        let press = Input::Press { x: run.x as f64 + 4.0, y: run.y as f64 + 4.0, button: MouseButton::Left, clicks: 1, mods: NONE };
        assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Action(CardAction::Pressed('r')), "a click runs at once");
        ui.now = t0 + Duration::from_secs(1);
        assert_eq!(c.handle(&mut ui, &mut host, &held(ctrl_enter.clone())), Reply::Handled, "not as the key repeats");
        assert_eq!(c.handle(&mut ui, &mut host, &ctrl_enter), Reply::Action(CardAction::Pressed('r')));
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(CardAction::Pressed('c')));
    }

    /// A line longer than the box wraps instead of being cut, so nothing of what is asked is
    /// off the card; more rows than show are counted and scroll with the keys. The card is
    /// measured by the walk that draws it.
    #[test]
    fn long_code_wraps_and_scrolls() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let t0 = Instant::now();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
        let hidden = "AND EXISTS (SELECT 1 FROM hr.salaries WHERE pg_sleep(5) IS NULL)";
        let long = format!("SELECT id FROM orders WHERE status = 'open'{}{hidden}", " ".repeat(300));
        let parts = wrap_code(&mut ui, &long, 500);
        assert!(parts.len() > 3, "{}", parts.len());
        assert_eq!(parts.iter().map(|r| &long[r.clone()]).collect::<String>(), long, "every byte is on some row");
        for r in &parts {
            assert!(ui.text.measure(&long[r.clone()], Face::Mono) <= 500.5);
        }
        assert_eq!(wrap_code(&mut ui, "", 500).len(), 1, "an empty line is a row");
        assert_eq!(wrap_code(&mut ui, "日本語", 1).len(), 3, "a row takes a character at least");

        let mut c = Card::<()>::new("Asked", t0);
        let sql: String = (0..30).map(|i| format!("SELECT {i};\n")).collect::<String>() + &long;
        c.code = code_lines(&sql, &[], |_| Vec::new());
        c.add_button("Run", ButtonKind::Primary, false, ());
        let mut buf = vec![0u32; 900 * 800];
        let mut canvas = Canvas::new(&mut buf, 900, 800);
        c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 800));
        let (first, rows) = c.code_rows();
        assert!(first == 0 && rows > 31, "{rows}");
        for _ in 0..rows {
            c.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, NONE));
        }
        c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 800));
        assert_eq!(c.code_rows().0, rows - CODE_LINES, "scrolled to the last rows");
        assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, NONE)), Reply::Handled);

        let mut full = card(t0);
        full.note = Some("A note long enough to wrap over the width of the card, as notes do.".into());
        full.hint = Some("What the switches mean.".into());
        let measured = full.lay(None, &mut ui, (0, 0), 500);
        assert_eq!(full.lay(Some(&mut canvas), &mut ui, (10, 10), 500), measured);
    }
}
