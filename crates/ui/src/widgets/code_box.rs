//! A box of highlighted code to be read whole before it is answered: a line longer than the box
//! wraps (its continuation marked), never cut, and code of more rows than show scrolls with the
//! wheel or a key, with the rows that show counted under it. The parts the code is made of (the
//! statements of a batch, say) are numbered in its gutter when there is more than one, a line
//! that starts several with the first and the last of them (`1–2`), and a line the reader is
//! warned of has a bar beside it.

use std::ops::Range;
use std::time::Instant;

use super::editor::Span;
use super::scroll::ScrollView;
use super::{Ui, cut_to};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{CODE_PAD_X, CODE_PAD_Y, CONTROL_RADIUS, EDITOR_LINE};
use crate::text::Face;

/// The code box's sizes: its gutter's least width, the least room between a number in it and the
/// code, the room between the box and the count of rows under it, and how far inside the box its
/// clip keeps the code from the rounded corners.
const GUTTER_W: f32 = 24.0;
const GUTTER_GAP: f32 = 8.0;
const COUNT_GAP: f32 = 6.0;
const CLIP_INSET: f32 = 4.0;

/// The bar before a line with an alert.
const ALERT_W: f32 = 2.0;

/// A line of the code, with its highlighting; `part` numbers the part (a statement) it starts,
/// from 0, the first where it starts several, and `more` counts the others that start on it;
/// `alert` marks it as what the reader is warned of, with a bar at the box's edge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeLine {
    pub text: String,
    pub spans: Vec<Span>,
    pub part: Option<usize>,
    pub more: usize,
    pub alert: bool,
}

impl CodeLine {
    /// The numbers of the parts that start on it as the gutter shows them, from 1: `3`, `1–2`
    /// where it starts several, nothing where it starts none.
    pub fn mark(&self) -> String {
        match (self.part, self.more) {
            (None, _) => String::new(),
            (Some(n), 0) => format!("{}", n + 1),
            (Some(n), more) => format!("{}–{}", n + 1, n + 1 + more),
        }
    }
}

/// The code's lines from a text and a highlighter of its lines, the parts as byte ranges of
/// `text`, in order: a caller with a lexer of its own hands over its spans.
pub fn code_lines(text: &str, parts: &[Range<usize>], mut spans: impl FnMut(&str) -> Vec<Span>) -> Vec<CodeLine> {
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let range = at..at + line.len();
        // The parts that start on this line.
        let first = parts.partition_point(|s| s.start < range.start);
        let starts = parts[first..].iter().take_while(|s| s.start < range.end.max(range.start + 1)).count();
        out.push(CodeLine { text: line.to_string(), spans: spans(line), part: (starts > 0).then_some(first), more: starts.saturating_sub(1), alert: false });
        at += line.len() + 1;
    }
    out
}

/// The code wrapped for a box: the width it was wrapped to, the code's size then, how wide its
/// gutter is (0 without one), and each row's line and bytes of it.
type Wrapped = (i32, usize, i32, Vec<(usize, Range<usize>)>);

/// Rows of code at most, before it scrolls.
pub const CODE_LINES: usize = 8;

/// Rows at least, however little room there is ([`CodeBox::fit`]).
const LEAST_LINES: usize = 2;

/// A box of highlighted code on the field colour, at most [`CODE_LINES`] rows high, or fewer
/// where that is too much ([`CodeBox::fit`]): a line longer than the box wraps, its continuation
/// marked in a gutter, and more rows scroll, whole rows at a time, with the rows that show counted
/// under the box. Parts are numbered in the gutter when there is more than one, also where they
/// all start on one line.
#[derive(Clone, Debug)]
pub struct CodeBox {
    /// This view counts rows, not pixels: its offset is the first row that shows. No bar (the
    /// rows that show are counted under it) and no glide.
    view: ScrollView,
    rows: usize,
    /// How many rows it shows at most.
    most: usize,
    wrapped: Option<Wrapped>,
    /// The box as of the last draw, for the wheel.
    rect: Rect,
    /// What a touchpad scrolled that does not make a whole row yet, in pixels.
    part_row: f64,
}

impl Default for CodeBox {
    fn default() -> Self {
        let mut view = ScrollView::new(false, false);
        view.set_glide(false);
        CodeBox { view, rows: 0, most: CODE_LINES, wrapped: None, rect: Rect::default(), part_row: 0.0 }
    }
}

impl CodeBox {
    fn line_h(ui: &Ui) -> i32 {
        EDITOR_LINE.height(ui)
    }

    /// The gutter's width, with room for the longest of its marks (`10–12`).
    fn gutter_w(ui: &mut Ui, lines: &[CodeLine]) -> i32 {
        let longest = lines.iter().map(CodeLine::mark).max_by_key(|m| m.chars().count()).unwrap_or_default();
        ui.px(GUTTER_W).max(ui.text.measure(&longest, Face::Mono).ceil() as i32 + ui.px(GUTTER_GAP))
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
        let numbered = lines.iter().filter(|l| l.part.is_some()).map(|l| 1 + l.more).sum::<usize>() > 1;
        let mut gutter = 0;
        if numbered || rows.iter().any(|(_, r)| r.start > 0) {
            gutter = Self::gutter_w(ui, lines);
            rows = rows_at(ui, inner - gutter);
        }
        self.wrapped = Some((w, size, gutter, rows));
    }

    /// Shows as many rows as fit in `room`, the count under them included, so that what does not
    /// fit is scrolled to instead of being covered; two rows at least.
    pub fn fit(&mut self, ui: &mut Ui, w: i32, lines: &[CodeLine], room: i32) {
        self.most = CODE_LINES;
        if self.height(ui, w, lines) > room {
            let rows = room - 2 * ui.px(CODE_PAD_Y) - ui.px(COUNT_GAP) - ui.line_h(Face::Small);
            self.most = usize::try_from(rows / Self::line_h(ui)).unwrap_or(0).clamp(LEAST_LINES, CODE_LINES);
        }
    }

    /// The height the box takes `w` wide for `lines`, the note under it included.
    pub fn height(&mut self, ui: &mut Ui, w: i32, lines: &[CodeLine]) -> i32 {
        self.wrap_for(ui, w, lines);
        let n = self.wrapped.as_ref().map_or(0, |(_, _, _, r)| r.len());
        let more = n > self.most;
        n.clamp(1, self.most) as i32 * Self::line_h(ui) + 2 * ui.px(CODE_PAD_Y) + if more { ui.px(COUNT_GAP) + ui.line_h(Face::Small) } else { 0 }
    }

    /// Draws `lines` from (x, y), `w` wide; the height it took.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, (x, y, w): (i32, i32, i32), lines: &[CodeLine]) -> i32 {
        let t = ui.theme;
        let h = self.height(ui, w, lines);
        let Some((ww, size, gutter, rows)) = self.wrapped.take() else { return h };
        self.rows = rows.len();
        let more = rows.len() > self.most;
        let in_rows = Rect::new(0, 0, 0, self.most as i32);
        self.view.layout(in_rows, in_rows, (0, rows.len() as i64), ui.scale);
        let first = self.view.offset().1 as usize;
        let lh = Self::line_h(ui);
        let box_r = Rect::new(x, y, w, rows.len().clamp(1, self.most) as i32 * lh + 2 * ui.px(CODE_PAD_Y));
        self.rect = box_r;
        c.round_rect(box_r, CONTROL_RADIUS * ui.scale, t.field);
        let clip = c.narrow_clip(box_r.inset(ui.px(CLIP_INSET), ui.px(CLIP_INSET)));
        let mut ly = y + ui.px(CODE_PAD_Y);
        let theme = ui.theme;
        for (i, part) in rows.iter().skip(first).take(self.most) {
            let line = &lines[*i];
            let ty = ly + (lh - ui.line_h(Face::Mono)) / 2;
            if line.alert {
                c.fill(Rect::new(x + ui.px(CLIP_INSET), ly, ui.px(ALERT_W).max(1), lh), t.error);
            }
            if gutter > 0 {
                let mark = if part.start > 0 { "↪".to_string() } else { line.mark() };
                ui.text.draw(c, (x + ui.px(CODE_PAD_X), ty), &mark, Face::Mono, t.fg_faint, gutter);
            }
            let at = (x + ui.px(CODE_PAD_X) + gutter, ty);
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
            let note = format!("rows {}–{} of {} · ↑ ↓ or the wheel shows the rest", first + 1, (first + self.most).min(rows.len()), rows.len());
            ui.text.draw(c, (x, box_r.bottom() + ui.px(COUNT_GAP)), &note, Face::Small, t.warn, w);
        }
        self.wrapped = Some((ww, size, gutter, rows));
        h
    }

    /// The box as of the last draw.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Whether it has rows that do not show, as of the last draw.
    pub fn scrolls(&self) -> bool {
        self.rows > self.most
    }

    /// The wheel at (x, y): whether the code scrolled.
    pub fn wheel(&mut self, (x, y): (f64, f64), dy: f32, now: Instant) -> bool {
        self.rect.contains(x, y) && self.view.wheel(0.0, dy, false, 1, now)
    }

    /// A touchpad at (x, y), in pixels: scrolls a row for each row's height. Whether the box takes
    /// it, which it does until its code ends that way.
    pub fn wheel_pixels(&mut self, ui: &Ui, (x, y): (f64, f64), dy: f64) -> bool {
        let (at, last) = (self.view.offset().1, self.view.max().1);
        if !self.rect.contains(x, y) || if dy < 0.0 { at >= last } else { at <= 0 } {
            self.part_row = 0.0;
            return false;
        }
        let lh = f64::from(Self::line_h(ui));
        self.part_row += dy;
        let rows = (self.part_row / lh).trunc();
        self.part_row -= rows * lh;
        self.view.wheel_pixels(0.0, rows);
        true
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

    /// The parts that start on each line, as its gutter shows them: one a line, several on a
    /// line, both in one text; a line inside a part and an empty one start none.
    #[test]
    fn lines_are_marked_with_the_parts_that_start_on_them() {
        // The parts are the texts between the `|`, as a caller finds the statements of a text.
        let marks = |marked: &str| -> Vec<String> {
            let (mut text, mut parts) = (String::new(), Vec::new());
            for (i, piece) in marked.split('|').enumerate() {
                if i % 2 == 1 {
                    parts.push(text.len()..text.len() + piece.len());
                }
                text.push_str(piece);
            }
            code_lines(&text, &parts, |_| Vec::new()).iter().map(CodeLine::mark).collect()
        };
        assert_eq!(marks("|SELECT 1|;\n|SELECT 2|"), ["1", "2"]);
        assert_eq!(marks("|SELECT 1|; |SELECT 2|"), ["1–2"]);
        assert_eq!(marks("|SELECT 1|; |SELECT 2|;\n|SELECT 3|;"), ["1–2", "3"], "the count goes on");
        assert_eq!(marks("|SELECT 1|\nGO\n\n|SELECT\n 2| |SELECT 3| |SELECT 4\nFROM t| |SELECT 5|"), ["1", "", "", "2", "3–4", "5"]);
        assert_eq!(marks("|SELECT 1|"), ["1"], "numbered only where the box has more than one");
        assert_eq!(marks("SELECT 1\n"), ["", ""]);
    }

    /// The box has a gutter when the code has more than one part, on one line or on several,
    /// or a line wraps; one part alone is not numbered. A longer mark widens it, so that the
    /// code never starts right after a number.
    #[test]
    fn a_gutter_for_more_than_one_part() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let gutter = |ui: &mut Ui, code: &str, parts: &[(usize, usize)]| {
            let parts: Vec<Range<usize>> = parts.iter().map(|&(from, to)| from..to).collect();
            let lines = code_lines(code, &parts, |_| Vec::new());
            let mut b = CodeBox::default();
            b.wrap_for(ui, 600, &lines);
            let (_, _, gutter, _) = b.wrapped.expect("wrapped");
            for mark in lines.iter().map(CodeLine::mark).filter(|_| gutter > 0) {
                assert!(ui.text.measure(&mark, Face::Mono).ceil() as i32 + ui.px(GUTTER_GAP) <= gutter, "{mark} has room in {gutter}");
            }
            gutter
        };
        assert_eq!(gutter(&mut ui, "SELECT 1", &[(0, 8)]), 0, "one part");
        assert_eq!(gutter(&mut ui, "SELECT 1\nFROM t", &[(0, 15)]), 0, "one part of two lines");
        assert!(gutter(&mut ui, "SELECT 1;\nSELECT 2", &[(0, 8), (10, 18)]) > 0);
        assert!(gutter(&mut ui, "SELECT 1; SELECT 2", &[(0, 8), (10, 18)]) > 0, "two on one line");
        assert!(gutter(&mut ui, &"SELECT 1 ".repeat(40), &[(0, 360)]) > 0, "a line wraps");
        let many: Vec<(usize, usize)> = (0..120).map(|i| (i * 2, i * 2 + 1)).collect();
        assert!(gutter(&mut ui, &"1;".repeat(120), &many) > ui.px(GUTTER_W), "1–120");
    }

    /// A line longer than the box wraps instead of being cut, so nothing of what is asked is
    /// off the box: every byte is on some row, and every row fits.
    #[test]
    fn long_code_wraps() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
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
    }
}
