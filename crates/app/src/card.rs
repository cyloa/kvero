//! A safety question, drawn as the request card (PLAN-MCP section 6, "The request card"):
//! something another program asks the user to approve, in a panel the user opened, and the
//! confirmation of a write on production, or of a `DELETE` or `UPDATE` without a `WHERE` on any
//! connection. An environment strip on top, the title, a verdict (what the SQL does, and to which
//! tables) with what it warns of, the highlighted SQL, and the buttons in a footer, the safe one
//! first. The focus starts where a stray Enter answers nothing: the reason field,
//! or the safe button. [`crate::safety`] builds the strip and the verdict.
//!
//! Besides those the card has facts (who asks), the asker's note, a text field for a reason,
//! switches, and a line saying what the switches mean. The field, the switches and the buttons
//! are a [`Form`]: the card adds only what a form does not do.
//!
//! It never opens by itself: the user may be typing, and Enter or Space would answer it. And the
//! buttons that wait stay inactive for a moment after the card appears and after the window
//! comes back ([`Card::arm`]), so a key meant for something else does not approve. The run key,
//! Ctrl+Enter, always waits for that moment, whichever button it presses. Both are the form's
//! arming ([`Form::arm`]).
//!
//! All of the code can be read before answering: it is a [`CodeBox`], where a line longer than
//! the box wraps (its continuation marked), never cut, and code of more rows than show scrolls
//! with the wheel or the Up and Down keys, with the rows that show counted under it.
//!
//! Esc closes the card and answers nothing. Tab and Shift+Tab go through the field, the switches
//! and the buttons; Space toggles a switch, Enter or Space presses a button, Ctrl+Enter the
//! primary one; Enter in the field or on a switch answers nothing. PageUp and PageDown step to
//! the previous and next request.

use std::time::Instant;

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Dir, Icon};
use kvero_ui::metrics::{BLOCK_GAP, Bar, GAP, GROUP_GAP, LABEL_GAP, LINE_GAP, PANEL_PAD, PANEL_RADIUS, PANEL_WIDE, SMALL_LINE_GAP, TITLE_GAP};
use kvero_ui::text::Face;
use kvero_ui::theme::{EnvColors, Swatch};
use kvero_ui::widgets::code_box::{CodeBox, CodeLine};
use kvero_ui::widgets::dialog::wrap;
use kvero_ui::widgets::form::{Form, FormAction};
use kvero_ui::widgets::frame::{self, Frame, fit_width};
use kvero_ui::widgets::{ButtonKind, Host, Input, Overlay, Reply, Ui, chip, chip_width};
use kvero_ui::window::{Key, MouseButton, NamedKey};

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

/// A line of facts above the code: a label and its value, the value as a pill in a colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub label: String,
    pub value: String,
    pub pill: Option<u32>,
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
fn strip_height(ui: &Ui) -> i32 {
    STRIP.height(ui)
}

/// Draws `s` as the first row of panel `p`, inside its border; the height it took.
fn draw_strip(c: &mut Canvas, ui: &mut Ui, p: Rect, s: &EnvStrip) -> i32 {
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
fn verdict_height(ui: &Ui) -> i32 {
    VERDICT.height(ui)
}

/// Draws `v` from (x, y), `w` wide: the chip in the strip's colours when it is hot, else the
/// neutral selection; the tables; the detail. The height it took.
fn draw_verdict(c: &mut Canvas, ui: &mut Ui, (x, y, w): (i32, i32, i32), v: &Verdict, strip: Option<&EnvStrip>) -> i32 {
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
    /// Under the verdict in the error colour, a line each: what the user may not have meant (a
    /// `DELETE` without a `WHERE`).
    pub warnings: Vec<String>,
    pub facts: Vec<Fact>,
    pub code: Vec<CodeLine>,
    /// Over the code when there is no verdict: what it is ("2 statements").
    pub code_label: String,
    /// The asker's note, if any, under `note_label`.
    pub note: Option<String>,
    pub note_label: String,
    /// The keys the footer names at its left ("Esc", "closes").
    pub keys: Vec<(String, String)>,
    /// The reason field, the switches and the buttons, some of which wait for the form to be
    /// armed.
    form: Form<B>,
    /// The reason field and the switches, by their fields in the form.
    field: Option<usize>,
    toggles: Vec<usize>,
    /// "2 of 5": this request among those waiting.
    pub position: Option<(usize, usize)>,
    /// A line under the switches (what a switch means, why a button is missing).
    pub hint: Option<String>,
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
        form.arm(now);
        Card {
            title: title.to_string(),
            subtitle: String::new(),
            tag: None,
            env: None,
            verdict: None,
            warnings: Vec::new(),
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
        let i = self.form.add_button(label, kind, value);
        if armed {
            self.form.set_waits(i);
        }
        if self.field.is_none() && i == 0 {
            self.form.focus_button(0);
        }
    }

    /// The buttons that wait, and the run key, act from `at` on: a moment after the card
    /// shows, and again after the window comes back to the front.
    pub fn arm(&mut self, at: Instant) {
        self.form.arm(at);
    }

    pub fn armed(&self, now: Instant) -> bool {
        self.form.armed(now)
    }

    /// The label of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.form.focused_button()
    }

    /// The labels of the switches, for tests and for reading the card out.
    pub fn toggle_labels(&self) -> Vec<&str> {
        self.toggles.iter().map(|&f| self.form.label(f)).collect()
    }

    /// What the buttons stand for, from the left: for a test of what a card offers.
    pub fn buttons(&self) -> Vec<B> {
        (0..).map_while(|i| self.form.button(i)).collect()
    }

    /// When the card becomes armed, for a redraw then; `None` once it is.
    pub fn arming_at(&self, now: Instant) -> Option<Instant> {
        self.form.arming_at(now)
    }

    /// Whether the card was last drawn with its buttons waiting and is armed now: it is to be
    /// drawn again, so they show they act.
    pub fn armed_since_drawn(&self, now: Instant) -> bool {
        self.form.armed_since_drawn(now)
    }

    /// The panel as of the last draw.
    pub fn rect(&self) -> Rect {
        self.frame.panel
    }

    pub fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.form.set_focused(host, focused);
    }

    /// Lays out what is under the title from (x, y), `w` wide, drawing it when there is a
    /// canvas: the facts, the verdict or the code's label, the warnings, the code, the note, the
    /// field and the switches, the hint. The height it takes; measuring and drawing are this one walk.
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
        if !self.warnings.is_empty() {
            y += ui.px(SMALL_LINE_GAP);
        }
        for l in self.warnings.iter().flat_map(|s| wrap(ui.text, s, Face::SmallBold, w)).collect::<Vec<_>>() {
            y += ui.px(SMALL_LINE_GAP);
            if let Some(c) = c.as_deref_mut() {
                ui.text.draw(c, (x, y), &l, Face::SmallBold, t.error, w);
            }
            y += small;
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
        let title = (self.title.as_str(), self.tag.as_deref(), self.subtitle.as_str());
        let head_h = strip_h + ui.px(TITLE_TOP) + title_row(None, ui, (0, 0, text_w), title, position_w) + ui.px(BLOCK_GAP);
        // In a window too short for all of it the code gives way: it scrolls, the rest does not.
        self.code_box.fit(ui, text_w, &self.code, i32::MAX);
        let mut body_h = self.lay(None, ui, (0, 0), text_w);
        let over = head_h + body_h + ui.px(GROUP_GAP) - Frame::content_room(ui, window);
        if over > 0 {
            let code_h = self.code_box.height(ui, text_w, &self.code);
            self.code_box.fit(ui, text_w, &self.code, code_h - over);
            body_h = self.lay(None, ui, (0, 0), text_w);
        }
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
        // A field the footer covers takes no press: in a window too short for the body, the
        // reason field and the grant switches lie under the buttons, and a click meant for Edit
        // or Reject must not turn on a grant nobody saw.
        self.form.set_view(Some(f.content(y)));
        self.lay(Some(c), ui, (x, y), text_w);
        c.set_clip(body);

        // The footer: the keys at the left, the buttons at the right; the form dims those that
        // wait until the card is armed. The run on production is filled with its colour.
        if let Some(s) = self.env.as_ref().filter(|s| s.solid)
            && let Some(i) = self.form.primary_button()
        {
            self.form.set_button_fill(i, s.colors.env, s.colors.on);
        }
        let buttons_x = f.footer.right() - self.form.right_buttons_width(ui);
        f.draw_keys(c, ui, x, buttons_x, &self.keys);
        self.form.draw_buttons(c, ui, f.footer, |_| true);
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
            Input::WheelLines { y, .. } if self.code_box.rect().contains(self.pointer.0, self.pointer.1) => {
                return Reply::changed(self.code_box.wheel(self.pointer, *y, now));
            }
            _ => {}
        }
        // The form arms: a button that waits, and the run key, press nothing before the card is
        // armed, and a click on a button leaves the focus where it was (on the reason field, or
        // on the safe button).
        match self.form.handle(ui, host, input) {
            Reply::Action(FormAction::Pressed(value)) => Reply::Action(CardAction::Pressed(value)),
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

impl<B: Copy> Overlay for Card<B> {
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        Card::set_focused(self, host, focused);
    }

    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        Card::draw(self, c, ui, window);
    }
}

#[cfg(test)]
mod tests;
