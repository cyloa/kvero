//! The SQL editor with a 10,000-line script, drawn offscreen at 1920x1080 and timed: loading the
//! text, a keystroke (the input handled and the next frame drawn), and scroll frames. No window
//! is opened, so the compositor is not in these numbers (see `docs/dev/measurements.md`).
//!
//! `cargo run --release -p kvero-ui --example editor_bench`

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::editor::{Class, Editor, Highlighter, LineLexer, Span};
use kvero_ui::widgets::textfield::Pos;
use kvero_ui::widgets::{Input, MemoryHost, Ui};
use kvero_ui::window::{ModifiersState, NamedKey};
use std::time::{Duration, Instant};

const W: i32 = 1920;
const H: i32 = 1080;
const LINES: usize = 10_000;

/// A lexer for something SQL-like, as cheap as a real one: words (upper-case ones keywords),
/// numbers, strings, `--` and `/* */` comments, operators.
struct Lexer;

impl LineLexer for Lexer {
    fn lex(&mut self, line: &str, mut state: u32, out: &mut Vec<Span>) -> u32 {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let start = i;
            let class = if state == 1 {
                match line[i..].find("*/") {
                    Some(e) => {
                        i += e + 2;
                        state = 0;
                    }
                    None => i = b.len(),
                }
                Class::Comment
            } else if line[i..].starts_with("/*") {
                state = 1;
                i += 2;
                continue;
            } else if line[i..].starts_with("--") {
                i = b.len();
                Class::Comment
            } else if b[i] == b'\'' {
                i += 1;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                i = (i + 1).min(b.len());
                Class::String
            } else if b[i].is_ascii_digit() {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                Class::Number
            } else if b[i].is_ascii_alphabetic() || b[i] == b'_' {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                if line[start..i].bytes().all(|c| c.is_ascii_uppercase()) { Class::Keyword } else { Class::Identifier }
            } else if b"=<>+-*/(),.;".contains(&b[i]) {
                i += 1;
                Class::Operator
            } else {
                i += line[i..].chars().next().map_or(1, char::len_utf8);
                continue;
            };
            out.push(Span { start, end: i, class });
        }
        state
    }
}

fn script() -> String {
    let mut s = String::new();
    for i in 0..LINES {
        let line = match i % 8 {
            0 => format!("-- report {i}: orders per customer and month, open ones only"),
            1 => format!("SELECT c.id, c.name, count(o.id) AS orders_{i}, sum(o.total) AS total"),
            2 => "  FROM customers c".to_string(),
            3 => "  JOIN orders o ON o.customer_id = c.id AND o.state = 'open'".to_string(),
            4 => format!(" WHERE o.created_at >= '2026-{:02}-01' AND c.region IN ('north', 'süd', '東京')", i % 12 + 1),
            5 => " GROUP BY c.id, c.name".to_string(),
            6 => format!(" ORDER BY total DESC LIMIT {};", 10 + i % 90),
            _ => String::new(),
        };
        s.push_str(&line);
        s.push('\n');
    }
    s
}

struct Stats(Vec<Duration>);

impl Stats {
    fn line(&mut self, what: &str) {
        self.0.sort();
        let n = self.0.len();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!("{what:<44} median {:6.3} ms  p95 {:6.3} ms  max {:6.3} ms  ({n})", ms(self.0[n / 2]), ms(self.0[n * 95 / 100]), ms(self.0[n - 1]));
    }
}

fn main() {
    let mut text = Text::new(14.0).expect("fonts");
    let theme = Theme::default();
    let mut host = MemoryHost::default();
    let mut buf = vec![0u32; (W * H) as usize];
    let rect = Rect::new(0, 0, W, H);
    let src = script();

    let t = Instant::now();
    let mut ed = Editor::new();
    ed.set_highlighter(Some(Highlighter::new(Lexer)));
    ed.set_text(&src);
    let load = t.elapsed();
    let t = Instant::now();
    {
        let mut c = Canvas::new(&mut buf, W, H);
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        ed.set_focused(&mut host, true);
        ed.draw(&mut c, &mut ui, rect);
    }
    let first = t.elapsed();
    println!("{} lines, {} bytes", ed.field().line_count(), src.len());
    println!("load (set_text + highlight all)              {:.2} ms", load.as_secs_f64() * 1000.0);
    println!("first frame                                  {:.2} ms", first.as_secs_f64() * 1000.0);

    let mut frame = |ed: &mut Editor, text: &mut Text, host: &mut MemoryHost, input: Option<Input>| -> (Duration, Duration) {
        let mut c = Canvas::new(&mut buf, W, H);
        let mut ui = Ui { text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let t = Instant::now();
        if let Some(i) = input {
            ed.handle(&mut ui, host, &i);
        }
        let handled = t.elapsed();
        ed.draw(&mut c, &mut ui, rect);
        (handled, t.elapsed())
    };

    // Keystrokes in the middle of the script: a character typed, the frame after it.
    ed.field_mut().set_cursor(Pos::new(LINES / 2 + 1, 20));
    frame(&mut ed, &mut text, &mut host, None);
    let (mut handle, mut total) = (Stats(Vec::new()), Stats(Vec::new()));
    for k in 0..300 {
        let ch = ["x", "y", " ", "z"][k % 4];
        let (h, t) = frame(&mut ed, &mut text, &mut host, Some(Input::typed(ch)));
        handle.0.push(h);
        total.0.push(t);
    }
    handle.line("keystroke: input handled");
    total.line("keystroke: input handled + frame");
    // Enter, which splits a line: everything below moves.
    let (mut handle, mut total) = (Stats(Vec::new()), Stats(Vec::new()));
    for _ in 0..100 {
        let (h, t) = frame(&mut ed, &mut text, &mut host, Some(Input::named(NamedKey::Enter, ModifiersState::empty())));
        handle.0.push(h);
        total.0.push(t);
    }
    handle.line("Enter (line split): input handled");
    total.line("Enter (line split): input handled + frame");
    // Opening a block comment: highlighting runs to the end of the script.
    let t = Instant::now();
    ed.field_mut().set_cursor(Pos::new(2, 0));
    frame(&mut ed, &mut text, &mut host, Some(Input::typed("/")));
    let (h, tot) = frame(&mut ed, &mut text, &mut host, Some(Input::typed("*")));
    println!("'/*' at the top, relexing everything below   {:.2} ms handled, {:.2} ms with frame", h.as_secs_f64() * 1000.0, tot.as_secs_f64() * 1000.0);
    let _ = t;
    frame(&mut ed, &mut text, &mut host, Some(Input::chord("z", ModifiersState::CONTROL)));

    // Scroll frames: the wheel by three lines, and by a page, each frame from a new place.
    let mut wheel = Stats(Vec::new());
    ed.field_mut().scroll_to(0, 0);
    for _ in 0..300 {
        let (_, t) = frame(&mut ed, &mut text, &mut host, Some(Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::empty() }));
        wheel.0.push(t);
    }
    wheel.line("scroll frame, wheel (3 lines)");
    let mut page = Stats(Vec::new());
    let lh = ed.field().line_height() as i64;
    for k in 0..200 {
        ed.field_mut().scroll_to(0, (k * 40 + 20) as i64 * lh);
        let (_, t) = frame(&mut ed, &mut text, &mut host, None);
        page.0.push(t);
    }
    page.line("scroll frame, a page (every line new)");
    let mut redraw = Stats(Vec::new());
    for _ in 0..100 {
        let (_, t) = frame(&mut ed, &mut text, &mut host, None);
        redraw.0.push(t);
    }
    redraw.line("redraw, nothing moved");

    // Pasting the whole script once more, at the end, and taking it back.
    let end = ed.field().end();
    ed.field_mut().set_cursor(end);
    host.clipboard = Some(src.clone());
    let (h, _) = frame(&mut ed, &mut text, &mut host, Some(Input::chord("v", ModifiersState::CONTROL)));
    println!("paste of {LINES} lines                          {:.2} ms handled ({} lines now)", h.as_secs_f64() * 1000.0, ed.field().line_count());
    let (h, _) = frame(&mut ed, &mut text, &mut host, Some(Input::chord("z", ModifiersState::CONTROL)));
    println!("undo of that paste                           {:.2} ms handled ({} lines now)", h.as_secs_f64() * 1000.0, ed.field().line_count());
    println!("lines shaped in all: {}", ed.field().lines_shaped());
}
