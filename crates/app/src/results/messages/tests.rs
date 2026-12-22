use std::time::Instant;

use super::*;
use kvero_ui::widgets::MemoryHost;
use kvero_ui::widgets::dialog::wrap;
use kvero_ui::window::{ModifiersState, MouseButton};

/// Messages are wrapped when they come into view, and kept wrapped for the width.
#[test]
fn messages_wrap_only_what_shows() {
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    let mut m = Messages::default();
    for i in 0..5000 {
        m.push(MessageLevel::Info, format!("NOTICE {i}: {}", "word ".repeat(30)));
    }
    let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
    let (w, h) = (400, 300);
    let mut buf = vec![0u32; (w * h) as usize];
    let mut c = Canvas::new(&mut buf, w, h);
    m.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));
    let first = m.wrapped_count();
    assert!(first > 0 && first < 60, "{first} messages wrapped for one screen");
    m.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));
    assert_eq!(m.wrapped_count(), first, "the next frame wraps nothing again");
    assert!(m.max_scroll() > 100_000, "the rest is counted by estimate: {}", m.max_scroll());
}

/// An error's first line is bold, and so are the marks under the place it was, but not the
/// rest of the line they are on; an info is not bold.
#[test]
fn error_marks_are_bold() {
    let x = Excerpt { line: 4, column: Some(8), source: "SELECT\tnope FROM t".into(), spans: Vec::new(), width: 4 };
    let m = MessageLine::error("Error at line 4, column 8: no such column: nope".into(), "no such column: nope", Some(&x));
    let shown = m.shown();
    let first = "error: no such column: nope".len();
    assert_eq!(m.bold.len(), 2, "{:?}", m.bold);
    assert_eq!(m.bold[0], 0..first);
    assert_eq!(&shown[m.bold[1].clone()], "^^^^");
    let marks_line = shown.lines().last().unwrap();
    assert!(marks_line.ends_with("\t^^^^") && !marks_line.starts_with('^'), "{marks_line:?}");
    assert!(MessageLine::new(MessageLevel::Info, "2 rows affected").bold.is_empty());
}

/// The text of the messages is selected with the mouse, across wrapped lines and messages,
/// and copied as it was written: the breaks wrapping made are not in it.
#[test]
fn messages_select_and_copy() {
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    let long = format!("Error at line 1, column 8: {}", "no such column ".repeat(12).trim_end());
    let mut m = Messages::default();
    m.push(MessageLevel::Info, "2 rows affected");
    m.push(MessageLevel::Error, long.clone());
    m.push(MessageLevel::Warning, "Cancelled.");
    let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
    let (w, h) = (300, 400);
    let mut buf = vec![0u32; (w * h) as usize];
    let mut c = Canvas::new(&mut buf, w, h);
    m.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));

    // The pane shows each message after its level's word; the wrapped lines are the pieces
    // `wrap` makes of that, as ranges of it.
    let shown = format!("error: {long}");
    assert_eq!(m.lines[1].shown(), shown);
    let ranges = m.view.wrapped(1).unwrap().to_vec();
    assert!(ranges.len() > 2, "{ranges:?}");
    let pieces: Vec<&str> = ranges.iter().map(|r| &shown[r.clone()]).collect();
    assert_eq!(pieces, wrap(ui.text, &shown, Face::Mono, m.view.wrap_width().unwrap()));

    let nothing = ModifiersState::empty();
    let mut host = MemoryHost::default();
    let top = |m: &Messages, msg: usize, line: usize| m.view.lines().filter(|d| d.1 == msg).nth(line).unwrap().0 as f64 + 4.0;
    let press = |y: f64, mods| Input::Press { x: 0.0, y, button: MouseButton::Left, clicks: 1, mods };
    let release = Input::Release { x: 0.0, y: 0.0, button: MouseButton::Left };
    // From the start of the error's second line to the end of its last: one message, the
    // space at each break kept.
    assert!(m.handle(&mut ui, &mut host, &press(top(&m, 1, 1), nothing)).redraw());
    m.handle(&mut ui, &mut host, &Input::PointerMove { x: w as f64 - 1.0, y: top(&m, 1, ranges.len() - 1) });
    assert!(m.handle(&mut ui, &mut host, &release).redraw());
    assert_eq!(m.selected_text().as_deref(), Some(&shown[ranges[1].start..]));

    // Shift+press extends it to the start of the first message, across the messages.
    assert!(m.handle(&mut ui, &mut host, &press(top(&m, 0, 0), ModifiersState::SHIFT)).redraw());
    m.handle(&mut ui, &mut host, &release);
    assert_eq!(m.selected_text().as_deref(), Some(format!("info: 2 rows affected\n{}", &shown[..ranges[1].start]).as_str()));

    // A click selects nothing, and Ctrl+C then copies all the messages.
    m.handle(&mut ui, &mut host, &press(top(&m, 2, 0), nothing));
    m.handle(&mut ui, &mut host, &release);
    assert_eq!(m.selected_text(), None);
    // As they were said, one a line; selecting all of it takes what the pane shows.
    let all = format!("2 rows affected\n{long}\nCancelled.");
    assert_eq!(m.copy_text().as_deref(), Some(all.as_str()));
    assert!(m.handle(&mut ui, &mut host, &Input::chord("a", ModifiersState::CONTROL)).redraw());
    assert_eq!(m.selected_text().as_deref(), Some(format!("info: 2 rows affected\n{shown}\nwarning: Cancelled.").as_str()));
    m.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));

    m.start_over();
    assert_eq!(m.copy_text(), None);
}

/// The wheel over the messages glides, as it does over the other panes: nothing moves at
/// once, and the frames bring the view to where the notch sent it.
#[test]
fn messages_glide() {
    use kvero_ui::glide::GLIDE;
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    let mut m = Messages::default();
    for i in 0..200 {
        m.push(MessageLevel::Info, format!("NOTICE {i}"));
    }
    let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
    let t0 = Instant::now();
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
    let mut host = MemoryHost::default();
    let (w, h) = (300, 200);
    let mut buf = vec![0u32; (w * h) as usize];
    let mut c = Canvas::new(&mut buf, w, h);
    m.draw(&mut c, &mut ui, Rect::new(0, 0, w, h));
    m.handle(&mut ui, &mut host, &Input::PointerMove { x: 50.0, y: 50.0 });
    let wheel = Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::empty() };
    assert_eq!(m.handle(&mut ui, &mut host, &wheel), Reply::Redraw);
    assert!(m.animating());
    assert_eq!(m.view.offset(), 0, "nothing moved yet");
    assert!(!m.animate(t0 + GLIDE));
    assert!(m.view.offset() > 0);
}
