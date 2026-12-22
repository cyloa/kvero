//! The messages pane of a query tab: what the run said (notices, warnings, "n rows affected",
//! errors with their place in the SQL), each set as a compiler sets its messages, in a
//! [`TextView`] that wraps, scrolls and selects them.

use std::ops::Range;
use std::time::Instant;

use kvero_core::driver::MessageLevel;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{EDITOR_LINE_HEIGHT, PANE_PAD};
use kvero_ui::text::Face;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::editor::{Class, Span};
use kvero_ui::widgets::textview::{TextAction, TextLook, TextSource, TextView};
use kvero_ui::widgets::{Host, Input, Reply, Ui};

/// A message in the messages pane: what was said, and how the pane shows it, in the layout a
/// compiler uses: "error: what", and for an error with a place in the SQL the line and column
/// after an arrow, then the line itself with marks under the column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageLine {
    pub level: MessageLevel,
    /// The message as it was said ("Error at line 4, column 8: …"): what copying all the
    /// messages and the tests go by.
    pub text: String,
    /// What the pane shows.
    shown: String,
    /// How stretches of `shown` are painted where not in the text colour.
    paints: Vec<(Range<usize>, Paint)>,
    /// The stretches of `shown` set in bold: an error's or a warning's first line, and the
    /// marks under the place it was.
    bold: Vec<Range<usize>>,
}

/// How a stretch of a message is painted; the theme gives the colour when it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paint {
    /// The level's colour: "error" and the marks in red, "warning" in yellow, "info" muted.
    Level,
    Faint,
    Muted,
    /// SQL, as the editor colours it.
    Code(Class),
}

/// Where in the SQL an error was: its line (from 1), its column (from 1) when the server says,
/// the line's text with the editor's highlighting, and how many characters the marks go under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Excerpt {
    pub line: usize,
    pub column: Option<usize>,
    pub source: String,
    pub spans: Vec<Span>,
    pub width: usize,
}

impl MessageLine {
    /// A message as the server or the app said it.
    pub fn new(level: MessageLevel, text: impl Into<String>) -> MessageLine {
        let text = text.into();
        let what = text.clone();
        MessageLine::compose(level, text, &what, None)
    }

    /// An error: its whole `text`, `what` it says, and where it was when the SQL says.
    pub fn error(text: String, what: &str, excerpt: Option<&Excerpt>) -> MessageLine {
        MessageLine::compose(MessageLevel::Error, text, what, excerpt)
    }

    fn compose(level: MessageLevel, text: String, what: &str, excerpt: Option<&Excerpt>) -> MessageLine {
        let word = match level {
            MessageLevel::Error => "error",
            MessageLevel::Warning => "warning",
            MessageLevel::Info => "info",
        };
        let mut shown = format!("{word}: {what}");
        let mut paints = vec![(0..word.len(), Paint::Level)];
        let mut bold = Vec::new();
        if level != MessageLevel::Info {
            bold.push(0..shown.len());
        }
        let mut put = |shown: &mut String, s: &str, paint: Paint| {
            paints.push((shown.len()..shown.len() + s.len(), paint));
            shown.push_str(s);
        };
        if let Some(x) = excerpt {
            // The line numbers' column: two wide at least, as rustc lays it out.
            let w = x.line.to_string().len().max(2);
            let pad = " ".repeat(w);
            shown.push('\n');
            put(&mut shown, &format!("{pad}--> "), Paint::Faint);
            let at = match x.column {
                Some(c) => format!("line {}, column {c}", x.line),
                None => format!("line {}", x.line),
            };
            put(&mut shown, &at, Paint::Muted);
            shown.push('\n');
            put(&mut shown, &format!("{pad} |"), Paint::Faint);
            shown.push('\n');
            put(&mut shown, &format!("{:>w$} | ", x.line), Paint::Faint);
            let base = shown.len();
            shown.push_str(&x.source);
            let spans: Vec<(Range<usize>, Paint)> = x.spans.iter().map(|sp| (base + sp.start..base + sp.end, Paint::Code(sp.class))).collect();
            if let Some(col) = x.column {
                shown.push('\n');
                put(&mut shown, &format!("{pad} | "), Paint::Faint);
                // Under the column: a tab where the line has one, so the marks line up.
                let lead: String = x.source.chars().take(col.saturating_sub(1)).map(|ch| if ch == '\t' { '\t' } else { ' ' }).collect();
                shown.push_str(&lead);
                let marks = shown.len()..shown.len() + x.width.max(1);
                put(&mut shown, &"^".repeat(x.width.max(1)), Paint::Level);
                bold.push(marks);
            }
            paints.extend(spans);
        }
        MessageLine { level, text, shown, paints, bold }
    }

    /// What the pane shows for the message.
    pub fn shown(&self) -> &str {
        &self.shown
    }
}

/// The run's messages: notices, warnings, "n rows affected", errors with their position. The
/// pane is the messages and a [`TextView`] that shows them a message a block: wrapped to the
/// pane's width, a dot before a warning or an error in its colour, scrolled with the wheel and
/// the keys. A message is wrapped when it first comes into view, so a run with thousands of
/// messages costs the few on screen.
///
/// The text can be selected with the mouse, across messages; Ctrl+A selects all of it and
/// Ctrl+C copies the selection, else all the messages, as in the cell viewer
/// ([`Messages::handle`]).
///
/// Notes ([`Messages::note`]) are about no run (what is wrong in a configuration file). They
/// stand under the run's messages and stay through one run, so that a query sent right after
/// the start does not take them away unread.
pub struct Messages {
    pub lines: Vec<MessageLine>,
    /// How many of the last lines are notes a run has started over already, and how many after
    /// those are notes since.
    notes: (usize, usize),
    view: TextView,
}

/// How the messages are set: in the editor's face on lines as tall as the editor's, a blank
/// line between two messages, a pane's padding above and under them and 16 at their sides.
const MESSAGES_LOOK: TextLook =
    TextLook { face: Face::Mono, margins: [MESSAGES_SIDE, PANE_PAD, MESSAGES_SIDE, PANE_PAD], gap: EDITOR_LINE_HEIGHT, line_h: EDITOR_LINE_HEIGHT };
const MESSAGES_SIDE: f32 = 16.0;

impl Default for Messages {
    fn default() -> Self {
        let view = TextView::new(MESSAGES_LOOK);
        Messages { lines: Vec::new(), notes: (0, 0), view }
    }
}

/// The messages as the view reads them.
struct Shown<'a>(&'a [MessageLine]);

impl TextSource for Shown<'_> {
    fn blocks(&self) -> usize {
        self.0.len()
    }

    fn block(&self, i: usize) -> &str {
        &self.0[i].shown
    }

    fn color_at(&self, i: usize, byte: usize, t: &Theme) -> Option<u32> {
        let m = &self.0[i];
        let (_, paint) = m.paints.iter().find(|(r, _)| r.contains(&byte))?;
        Some(match paint {
            Paint::Level => match m.level {
                MessageLevel::Error => t.error,
                MessageLevel::Warning => t.warn,
                MessageLevel::Info => t.fg_muted,
            },
            Paint::Faint => t.fg_faint,
            Paint::Muted => t.fg_muted,
            Paint::Code(class) => class.color(t).unwrap_or(t.fg),
        })
    }

    fn bold(&self, i: usize) -> &[Range<usize>] {
        &self.0[i].bold
    }

    /// All the messages as they were said, one a line: an error's place is in its text.
    fn all_text(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n"))
    }
}

impl Messages {
    /// A run starts: its messages take the place of those of the run before. The notes since
    /// then stay.
    pub fn start_over(&mut self) {
        let (_, new) = self.notes;
        self.lines.drain(..self.lines.len() - new);
        self.notes = (new, 0);
        self.view.reset();
    }

    /// Where the run's next message goes: after its others, over the notes.
    pub fn next_line(&self) -> usize {
        self.lines.len() - self.notes.0 - self.notes.1
    }

    /// Adds a message that is about no run.
    pub fn note(&mut self, line: MessageLine) {
        self.lines.push(line);
        self.notes.1 += 1;
    }

    /// How many messages have been wrapped for the width they were last drawn at, for tests.
    pub fn wrapped_count(&self) -> usize {
        self.view.wrapped_count()
    }

    pub fn push(&mut self, level: MessageLevel, text: impl Into<String>) {
        self.push_line(MessageLine::new(level, text));
    }

    /// A message made already: an error with its place in the SQL.
    pub fn push_line(&mut self, line: MessageLine) {
        let at = self.next_line();
        if at == self.lines.len() {
            self.lines.push(line);
        } else {
            self.insert(at, line);
        }
    }

    /// Adds the message, if there is one.
    pub fn extend(&mut self, line: Option<MessageLine>) {
        if let Some(l) = line {
            self.push_line(l);
        }
    }

    /// Message `i` says more now (an error found its place): the pane lays it out again.
    pub fn replace(&mut self, i: usize, line: MessageLine) {
        if let Some(l) = self.lines.get_mut(i) {
            *l = line;
            self.view.relaid();
        }
    }

    /// A message put before message `i` (after the last when there are fewer).
    pub fn insert(&mut self, i: usize, line: MessageLine) {
        self.lines.insert(i.min(self.lines.len()), line);
        self.view.relaid();
    }

    /// Message `i` no longer holds (a hint said before, which the schema now says otherwise of):
    /// it goes.
    pub fn remove(&mut self, i: usize) {
        if i < self.lines.len() {
            self.lines.remove(i);
            self.view.relaid();
        }
    }

    pub fn errors(&self) -> usize {
        self.lines.iter().filter(|l| l.level == MessageLevel::Error).count()
    }

    /// The selected text, if any: the parts of the messages it covers, one message a line.
    pub fn selected_text(&self) -> Option<String> {
        self.view.selected_text(&Shown(&self.lines))
    }

    /// What Ctrl+C copies: the selection, else all the messages.
    pub fn copy_text(&self) -> Option<String> {
        self.view.copy_text(&Shown(&self.lines))
    }

    /// All the messages, one a line.
    pub fn copy_all(&self) -> Option<String> {
        Shown(&self.lines).all_text()
    }

    pub fn select_all(&mut self) {
        self.view.select_all(&Shown(&self.lines));
    }

    /// How far the pane scrolls, as of the last draw.
    pub fn max_scroll(&self) -> i64 {
        self.view.max_scroll()
    }

    /// The message drawn at (x, y), if any (not the gap between two).
    pub fn message_at(&self, x: f64, y: f64) -> Option<usize> {
        self.view.block_at(x, y)
    }

    /// Takes one input, as the cell viewer does: the keys (the scrolling keys, Ctrl+A, and
    /// Ctrl+C, which copies and says how that went), and the pointer and the wheel over the
    /// pane. A press in it puts the caret there (Shift extends the selection), and a drag
    /// selects.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<TextAction> {
        self.view.handle(ui, host, input, &Shown(&self.lines))
    }

    /// Whether the pane's scrolling glides.
    pub fn animating(&self) -> bool {
        self.view.animating()
    }

    /// Moves the glide on to `now`; whether another frame is wanted.
    pub fn animate(&mut self, now: Instant) -> bool {
        self.view.animate(now)
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.bg);
        if self.lines.is_empty() {
            let text_w = self.view.text_width(ui, r);
            ui.text.draw(c, (r.x + ui.px(12.0), r.y + ui.px(10.0)), "No messages", Face::Sans, t.fg_faint, text_w);
        }
        self.view.draw(c, ui, r, &Shown(&self.lines));
        c.set_clip(was);
    }
}

#[cfg(test)]
mod tests;
