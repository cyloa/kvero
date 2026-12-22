//! Tabs and the editor: their keys, find, fonts and sizes, long lines, and the status bar's
//! switcher.

use super::*;

/// Tabs: Ctrl+T keeps the connection, Ctrl+W closes, Ctrl+Tab and Ctrl+1 switch; font keys.
#[test]
fn tabs_and_fonts() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "First", "a.sqlite", "env = \"dev\"")).start() else { return };
    r.chord("t", M::CONTROL);
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.tab().connection().id, "a", "a new tab keeps the connection");
    r.key(NamedKey::Tab, M::CONTROL);
    assert_eq!(r.tabs().active_index(), 0);
    r.chord("2", M::CONTROL);
    assert_eq!(r.tabs().active_index(), 1);
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1);
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1, "the last tab is replaced, not gone");
    let px = r.text().px();
    r.chord("=", M::CONTROL);
    assert!(r.text().px() > px);
    r.chord("0", M::CONTROL);
    assert_eq!(r.text().px(), px);
}

/// The font keys keep the caret in view, at the end of a long line far down the text too: a step
/// to the left of there scrolls nothing.
#[test]
fn font_keys_keep_the_caret_in_view() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "First", "a.sqlite", "")).start() else { return };
    let text = format!("{}{}", "SELECT 1;\n".repeat(200), "SELECT 'a long line' ".repeat(100));
    r.active_editor_mut().set_text(&text);
    r.key(NamedKey::End, M::CONTROL);
    for key in ["-", "-", "-", "-", "=", "0"] {
        r.chord(key, M::CONTROL);
        r.draw();
        let shown = r.active_editor_mut().field().scroll();
        assert!(shown.0 > 0 && shown.1 > 0, "{key}: {shown:?}");
        r.key(NamedKey::ArrowLeft, NONE);
        r.draw();
        assert_eq!(r.active_editor_mut().field().scroll(), shown, "Ctrl+{key}");
        r.key(NamedKey::End, NONE);
    }
}

/// The editor, the grid and the UI each at their own configured size.
#[test]
fn sizes_from_the_settings() {
    let settings = Settings { ui_size: 10.0, editor_size: 14.0, grid_size: 8.0, ..Settings::default() };
    let Some(mut r) = Rig::builder().settings(settings).start() else { return };
    use kvero_ui::text::Face;
    let px = |pt: f32| pt * 4.0 / 3.0;
    assert_eq!((r.text().px_of(Face::Sans), r.text().px_of(Face::Mono), r.text().px_of(Face::Grid)), (px(10.0), px(14.0), px(8.0)));
}

/// At a UI font other than the default, the sidebar's first header is as tall as the tab bar
/// beside it, so the two stay in line (B36: one grew with the bold capitals, the other with
/// the body text).
#[test]
fn the_sidebars_first_header_is_as_tall_as_the_tab_bar_at_any_font() {
    use kvero::sidebar::{Row, Section};
    for ui_size in [7.0, 9.75, 18.0] {
        let Some(mut r) = Rig::builder().settings(Settings { ui_size, ..Settings::default() }).start() else { return };
        r.draw();
        let first = r.sidebar().row_rect(&Row::Section(Section::Connections)).expect("the first header");
        assert_eq!(first.h, r.layout().tabs.h, "at {ui_size} pt");
    }
}

/// A click on the connection's name at the left of the status bar opens the switcher; a click
/// further right does not.
#[test]
fn status_bar_name_opens_the_switcher() {
    let Some(mut r) = Rig::builder().connections("[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\nuser = \"u\"\n").scripted()
    else {
        return;
    };
    let bar = r.layout().status;
    r.click(bar.x + bar.w - 20, bar.y + bar.h / 2, MouseButton::Left);
    assert!(r.no_modal(), "the right of the bar does nothing");
    r.click(bar.x + 12, bar.y + bar.h / 2, MouseButton::Left);
    assert!(r.top::<Palette>().is_some(), "the name opens the switcher");
}

/// B32: a segment of the status bar does what it stands for, and nothing else does. A click on
/// another segment at the left of the bar ("transaction failed: ROLLBACK") opens its own menu;
/// a notice that names MCP requests is not the MCP badge, and only the badge opens the card.
#[test]
fn status_segments_do_only_what_they_stand_for() {
    use kvero::control::ControlEvent;
    use kvero_core::assist::Request;
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Shop", "a.sqlite", "mcp = \"run\"")).scripted() else { return };
    let at = |r: &Rig, text: &str| {
        let s = r.status_rect(text).unwrap_or_else(|| panic!("{text:?} shows: {:?}", r.status()));
        (s.x + 4, s.y + s.h / 2)
    };
    let tab = r.tabs()[0].id();
    r.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Failed));
    let (x, y) = at(&r, "transaction failed: ROLLBACK");
    assert!(x < r.layout().status.w / 3, "in the left third, where any click used to open the switcher");
    r.click(x, y, MouseButton::Left);
    assert!(r.no_modal(), "the failed transaction opens no switcher");
    assert_eq!(r.menu_entries().len(), 2, "but its menu");
    r.key(NamedKey::Escape, NONE);

    // A notice about MCP requests, with a request waiting: the notice is not the badge.
    r.chord("A", M::CONTROL | M::SHIFT);
    assert_eq!(r.notice(), Some("No MCP request waits"));
    r.control(ControlEvent::Connected(1));
    r.control(ControlEvent::Request { bridge: 1, call: 0, request: Request::Hello { project: "~/shop".into(), client: None } });
    let ask = Request::Run { connection: "Shop".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None };
    r.control(ControlEvent::Request { bridge: 1, call: 1, request: ask });
    r.draw();
    let (x, y) = at(&r, "No MCP request waits");
    r.click(x, y, MouseButton::Left);
    assert!(r.no_modal(), "the notice opens no card");
    let (x, y) = at(&r, "MCP request · Ctrl+Shift+A");
    r.click(x, y, MouseButton::Left);
    assert!(r.top::<RequestCard>().is_some(), "the badge opens the card");
    r.key(NamedKey::Escape, NONE);

    let (x, y) = at(&r, "Shop");
    r.click(x, y, MouseButton::Left);
    assert!(r.top::<Palette>().is_some(), "the connection's name opens the switcher");
}

/// M7, M10, L30: Ctrl+Enter in the connection list opens the connection, it does not run the
/// editor's statement; Ctrl+Enter sends the statement under the caret whole; closing the tab
/// the find bar searched closes the bar.
#[test]
fn keys_that_did_the_wrong_thing() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = r.rec.clone();
    r.editor_mut(0).set_text("DELETE FROM t");
    r.sidebar_select(kvero::sidebar::Row::Conn { id: "a".into(), grouped: false });
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tabs().len(), 2, "opened in a new tab");
    assert!(commands(&rec, "Run").is_empty(), "nothing ran");

    r.focus(Focus::Editor);
    r.editor_mut(1).set_text("SELECT 1;\nSELECT 2;");
    r.key(NamedKey::Enter, M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let runs = commands(&rec, "Run");
    assert!(runs[0].contains("sql: \"SELECT 2\"") && runs[0].contains("split: Single"), "{runs:?}");
    assert!(runs[1].contains("split: Batches"), "{runs:?}");

    r.chord("f", M::CONTROL);
    assert!(r.find_bar().is_some());
    // The runs were only sent, so the history may not have the text (B72): closing says
    // Ctrl+Shift+T brings it back.
    assert!(r.text_only_here());
    r.chord("w", M::CONTROL);
    assert!(r.notice().is_some_and(|n| n.ends_with("Ctrl+Shift+T brings it back with its text")), "{:?}", r.notice());
    assert_eq!(r.tabs().len(), 1);
    assert!(r.find_bar().is_none(), "the bar went with its editor");
}

/// Ctrl+F: matches counted and selected in the editor, Enter and Shift+Enter step, Esc
/// closes and leaves the match selected.
#[test]
fn find_in_the_editor() {
    let Some(mut r) = Rig::builder().start() else { return };
    r.editor_mut(0).set_text("SELECT * FROM orders;\nSELECT id FROM Orders o\n  JOIN order_lines l ON l.order_id = o.id;");
    r.chord("f", M::CONTROL);
    assert_eq!(r.focused(), Focus::Find);
    r.type_text("orders");
    let f = r.find_bar().unwrap();
    assert_eq!(f.count_text(), "1 of 2");
    let sel = |r: &Rig| r.tab().editor().field().selected_text();
    assert_eq!(sel(&r).as_deref(), Some("orders"));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.find_bar().unwrap().count_text(), "2 of 2");
    assert_eq!(sel(&r).as_deref(), Some("Orders"), "case is ignored");
    r.key(NamedKey::Enter, M::SHIFT);
    assert_eq!(r.find_bar().unwrap().count_text(), "1 of 2");
    // Fewer letters, more matches.
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(r.find_bar().unwrap().count_text(), "1 of 4");
    r.type_text("zz");
    assert_eq!(r.find_bar().unwrap().count_text(), "No matches");
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::Escape, NONE);
    assert!(r.find_bar().is_none());
    assert_eq!(r.focused(), Focus::Editor);
    assert_eq!(sel(&r).as_deref(), Some("orde"));
    // Ctrl+F again starts from the selection.
    r.chord("f", M::CONTROL);
    assert_eq!(r.find_bar().unwrap().field.text(), "orde");
}

/// A new tab closes the find bar, as switching to another tab does: the bar belongs to the
/// editor it searched.
#[test]
fn a_new_tab_closes_the_find_bar() {
    let Some(mut r) = Rig::builder().start() else { return };
    r.editor_mut(0).set_text("SELECT 1;");
    r.chord("f", M::CONTROL);
    assert!(r.find_bar().is_some());
    r.chord("t", M::CONTROL);
    assert_eq!((r.tabs().len(), r.tabs().active_index()), (2, 1));
    assert!(r.find_bar().is_none());
    assert_eq!(r.focused(), Focus::Editor);
}

/// A line longer than the editor: Shift and the wheel scroll it sideways, End brings its end
/// into view and Home its start; the cut edge fades into the background.
#[test]
fn long_lines_scroll_sideways() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.focus(Focus::Editor);
    let long = format!("SELECT {} FROM orders;", (1..=40).map(|i| format!("column_{i}")).collect::<Vec<_>>().join(", "));
    r.editor_mut(0).set_text(&format!("{long}\nSELECT 1;"));
    r.draw();
    let e = r.layout().editor;
    let (x, y) = ((e.x + e.w / 2) as f32, (e.y + e.h / 2) as f32);
    let bg = r.theme().bg;
    let px = |r: &Rig, x: i32, y: i32| r.buf[(y as u32 * r.w + x as u32) as usize];
    // The right edge of the long line fades: its last pixels are the background, while the
    // text a little before it is drawn.
    let line_y = r.tab().editor().field().area().y + 8;
    // The last column: the fade covers it whole there, whatever glyph lies under it. The one
    // before it lets a little of the glyph through, so it is the background only where the
    // face happens to leave a gap between glyphs there (it does not with DejaVu Sans Mono).
    let edge = e.right() - 1;
    assert_eq!(px(&r, edge, line_y), bg, "faded at the very edge");
    assert_eq!(r.tab().editor().field().scroll().0, 0);
    r.send(Input::PointerMove { x: x as f64, y: y as f64 });
    r.send(Input::WheelLines { x: 0.0, y: -1.0, mods: M::SHIFT });
    let sx = r.tab().editor().field().scroll().0;
    assert!(sx > 0, "Shift and the wheel scroll sideways");
    r.send(Input::WheelLines { x: 0.0, y: 1.0, mods: M::SHIFT });
    assert_eq!(r.tab().editor().field().scroll().0, 0, "and back");
    // End: the caret at the line's end shows, inside the scrollbar's room.
    r.key(NamedKey::Home, M::CONTROL);
    r.key(NamedKey::End, NONE);
    let long_w = r.text().measure(&long, kvero_ui::text::Face::Mono).round() as i64;
    let f = r.tab().editor().field();
    assert!(f.scroll().0 > 0);
    let caret_x = f.area().x as i64 + long_w - f.scroll().0;
    assert!(caret_x <= (e.right() - 8) as i64 && caret_x > e.x as i64, "{caret_x} in {e:?}");
    r.key(NamedKey::Home, NONE);
    assert_eq!(r.tab().editor().field().scroll().0, 0);
}

/// A copy that fails (no display, no clipboard tool) is said in the status bar wherever it was
/// made, not only from the grid: here from the editor's text field, with a clipboard in memory
/// that fails on request.
#[test]
fn a_failed_copy_from_the_editor_shows_in_the_status_bar() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.focus(Focus::Editor);
    r.type_text("SELECT 1");
    r.chord("a", M::CONTROL);
    r.host.copy_error = Some("no Wayland or X11 display".into());
    r.chord("c", M::CONTROL);
    assert_eq!(r.notice(), Some("Could not copy: no Wayland or X11 display"));
    // Cut too, and the text stays.
    r.key(NamedKey::Escape, NONE);
    r.chord("a", M::CONTROL);
    r.chord("x", M::CONTROL);
    assert_eq!(r.tab().editor().text(), "SELECT 1");
    assert_eq!(r.notice(), Some("Could not copy: no Wayland or X11 display"));
    assert_eq!(r.host.copy_failure, None, "taken by the app");
    // A copy that works says nothing of a failure.
    r.host.copy_error = None;
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("SELECT 1"));
}

/// With the keyboard in the grid the status bar tells its keys, as it does the chart's. They
/// give way to a notice, to a narrow window, and to the chart's own.
#[test]
fn the_grids_keys_in_the_status_bar() {
    let hints = ["filters", "opens the row", "the whole value", "every key"];
    let shown = |r: &Rig| hints.iter().filter(|h| r.status_rect(h).is_some_and(|at| at.w > 0)).count();
    let with_result = |w: u32| {
        let mut r = Rig::builder().connections(&sqlite("a", "Orders")).window(w, 700).scripted()?;
        r.run_all("SELECT 1 AS one");
        let run = r.start(r.tab_id());
        run.select(&mut r, "one", &[1, 2, 3]);
        run.done(&mut r);
        r.focus(Focus::Editor);
        assert_eq!(shown(&r), 0, "the editor has the keys");
        r.focus(Focus::Results);
        Some(r)
    };
    let Some(mut r) = with_result(1400) else { return };
    assert_eq!(shown(&r), 4, "{:?}", r.status());
    // A notice takes their place, until it goes.
    r.chord("=", M::CONTROL);
    assert!(r.notice().is_some());
    assert_eq!(shown(&r), 0);
    r.pass(Duration::from_secs(60));
    let now = r.now();
    r.wake(now);
    r.draw();
    assert_eq!((r.notice(), shown(&r)), (None, 4));
    // With the filter open a space is typed there, and opens no row.
    r.type_text("2");
    r.draw();
    let shows = |r: &Rig, h: &str| r.status_rect(h).is_some_and(|at| at.w > 0);
    assert!(shows(&r, "clears the filter") && !shows(&r, "opens the row") && !shows(&r, "filters"), "{:?}", r.status());
    r.key(NamedKey::Escape, NONE);
    assert_eq!(shown(&r), 4, "{:?}", r.status());
    // The chart has its own.
    r.key(NamedKey::F4, NONE);
    assert_eq!(shown(&r), 0, "{:?}", r.status());

    // Narrower they go, the last first, and all the others stay.
    let mut seen = Vec::new();
    for w in [1400, 700, 600, 500, 400] {
        let Some(r) = with_result(w) else { return };
        for text in ["Orders", "3 rows"] {
            assert!(r.status_rect(text).is_some_and(|at| at.w > 0), "{text} at {w}");
        }
        seen.push(shown(&r));
        assert!(hints[..shown(&r)].iter().all(|h| r.status_rect(h).is_some_and(|at| at.w > 0)), "the last first, at {w}");
    }
    assert!(seen.is_sorted_by(|a, b| a >= b) && seen[4] < 2, "{seen:?}");
}

/// The empty editor's keys end with the two that lead to all the others.
#[test]
fn the_empty_editor_ends_with_the_keys_to_all() {
    // Where the last text of the empty editor is drawn, F1's line is: a window with room for
    // one line less does not draw it.
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).scripted() else { return };
    r.draw();
    let e = r.layout().editor;
    let lines = |r: &Rig| {
        // The rows of pixels of the keys' column that hold anything but the background.
        let bg = r.theme().bg;
        let inked = |y: i32| (e.x + 60..e.x + 208).any(|x| r.buf[(y * r.w as i32 + x) as usize] & 0xff_ff_ff != bg & 0xff_ff_ff);
        let mut n = 0;
        let mut was = false;
        for y in e.y + 100..e.bottom() {
            let now = inked(y);
            n += usize::from(now && !was);
            was = now;
        }
        n
    };
    assert_eq!(lines(&r), 9, "seven keys, Shift+F1 and F1");
}
