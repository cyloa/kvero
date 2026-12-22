use super::*;
use kvero_core::driver::Engine;
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::MemoryHost;
use kvero_ui::window::ModifiersState;

fn conn(id: &str, group: Option<&str>) -> Connection {
    let mut c = Connection::new(Engine::Postgres);
    c.id = id.into();
    c.name = id.to_uppercase();
    c.group = group.map(str::to_string);
    c
}

fn ui_for<'a>(text: &'a mut Text, theme: &'a Theme) -> Ui<'a> {
    Ui { text, theme, scale: 1.0, now: std::time::Instant::now(), glide: false }
}

/// The rows laid out in `r` as a draw lays them out.
fn lay_out(s: &mut Sidebar, ui: &mut Ui, r: Rect) {
    s.width = r.w;
    let (heights, parts) = (s.heights(ui), s.parts());
    s.list.set_rows(wheel_line(ui), &heights, &parts);
    let rects = s.part_rects(ui, r, &parts, &heights);
    s.list.layout(ui, wheel_line(ui), &heights, &rects);
}

fn group(g: &str) -> Row {
    Row::Group(Group::Named(g.into()))
}

/// Ungrouped first, then each group under its header, then Local with the pins as a group
/// of the same section, then the tab's header; the cursor stops on headers and skips notes
/// and the tab's header.
#[test]
fn rows_by_group() {
    let mut s = Sidebar::new();
    s.rebuild(&[conn("a", Some("ACME")), conn("b", None), conn("c", Some("ACME"))], &[], &[], None);
    assert_eq!(
        s.rows,
        [
            Row::Section(Section::Connections),
            Row::Conn { id: "b".into(), grouped: false },
            group("ACME"),
            Row::Conn { id: "a".into(), grouped: true },
            Row::Conn { id: "c".into(), grouped: true },
            Row::Group(Group::Local),
            Row::Local,
            Row::Note(Note::NoPins),
            Row::ThisTab,
        ]
    );
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let mut host = MemoryHost::default();
    lay_out(&mut s, &mut ui, Rect::new(0, 0, 256, 600));
    // The design's heights: the first header as tall as the tab bar, a row 24, at a sans face
    // whose line is the design's 15 pixels or less (Liberation Sans). A face with a taller
    // line grows both by what it needs more (DejaVu Sans, 16: 32 and 25; Segoe UI, 18).
    let line = ui.line_h(Face::Sans);
    assert_eq!((s.list.row_rect(0).h, s.list.row_rect(1).h), (32.max(line + 14), 24.max(line + 9)), "a line of {line}");
    let mut key = |s: &mut Sidebar, k| s.handle(&mut ui, &mut host, &Input::named(k, ModifiersState::empty()), None);
    s.select(&Row::Section(Section::Connections));
    assert!(key(&mut s, NamedKey::ArrowDown).redraw());
    assert_eq!(s.selected(), Some(&Row::Conn { id: "b".into(), grouped: false }));
    assert!(key(&mut s, NamedKey::ArrowDown).redraw());
    assert_eq!(s.selected(), Some(&group("ACME")), "a header takes the cursor");
    assert!(key(&mut s, NamedKey::End).redraw());
    assert_eq!(s.selected(), Some(&Row::Local), "the note and the tab's header are skipped");
    s.select(&Row::Conn { id: "c".into(), grouped: true });
    s.rebuild(&[conn("c", Some("ACME"))], &[], &[], None);
    assert_eq!(s.selected(), Some(&Row::Conn { id: "c".into(), grouped: true }), "kept across a rebuild");
    // A pin is one row, 38 high (or its line and 22 with a taller face), its source on a
    // second line.
    let pin = pin_info("orders");
    s.rebuild(&[], std::slice::from_ref(&pin), &[], None);
    let at = s.rows.iter().position(|r| *r == Row::Pin("orders".into())).unwrap();
    lay_out(&mut s, &mut ui_for(&mut Text::new(13.0).unwrap(), &theme), Rect::new(0, 0, 256, 600));
    assert_eq!(s.list.row_rect(at).h, 38.max(line + 22));
    // A pin under way has its row before it is a table; the refresh of one adds none.
    let job = |name: &str| Pinning { name: name.into(), connection_name: "shop".into(), stage: kvero_engine::PinStage::Connecting, cancelling: false };
    s.rebuild(&[], std::slice::from_ref(&pin), &[job("orders"), job("customers")], None);
    let pin_rows: Vec<&Row> = s.rows.iter().filter(|r| matches!(r, Row::Pin(_))).collect();
    assert_eq!(pin_rows, [&Row::Pin("orders".into()), &Row::Pin("customers".into())]);
    s.rebuild(&[], &[], &[job("customers")], None);
    assert!(!s.rows.contains(&Row::Note(Note::NoPins)));
}

fn pin_info(name: &str) -> PinInfo {
    PinInfo {
        name: name.into(),
        connection: "a".into(),
        connection_name: "ACME ERP prod".into(),
        sql: String::new(),
        rows: 3,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    }
}

/// A pin's row has two lines, its name and where it came from: a press on either is the
/// pin's, the cursor keys go over a pin in one step and past the tab's header.
#[test]
fn a_pin_is_one_row_of_two_lines() {
    let mut s = Sidebar::new();
    s.rebuild(&[], &[pin_info("orders"), pin_info("customers")], &[], Some(&[]));
    assert_eq!(
        s.rows,
        [
            Row::Section(Section::Connections),
            Row::Message(Message::NoConnections),
            Row::Button(Button::NewConnection),
            Row::Group(Group::Local),
            Row::Local,
            Row::Pin("orders".into()),
            Row::Pin("customers".into()),
            Row::ThisTab,
            Row::Section(Section::History),
            Row::Note(Note::NoHistory),
        ]
    );
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let mut host = MemoryHost::default();
    lay_out(&mut s, &mut ui, Rect::new(0, 0, 256, 600));
    let rect = |s: &Sidebar, row: Row| s.row_rect(&row).unwrap();
    let (orders, customers, note) = (rect(&s, Row::Pin("orders".into())), rect(&s, Row::Pin("customers".into())), rect(&s, Row::Note(Note::NoHistory)));
    let mut input = |s: &mut Sidebar, i: Input| s.handle(&mut ui, &mut host, &i, None);
    let key = |k| Input::named(k, ModifiersState::empty());
    let press = |y: i32, button, clicks| Input::Press { x: 100.0, y: f64::from(y), button, clicks, mods: ModifiersState::empty() };

    s.select(&Row::Local);
    input(&mut s, key(NamedKey::ArrowDown));
    assert_eq!(s.selected(), Some(&Row::Pin("orders".into())));
    input(&mut s, key(NamedKey::ArrowDown));
    assert_eq!(s.selected(), Some(&Row::Pin("customers".into())), "one step over the pin's two lines");
    input(&mut s, key(NamedKey::ArrowDown));
    assert_eq!(s.selected(), Some(&Row::Section(Section::History)), "past the tab's header");
    input(&mut s, key(NamedKey::ArrowUp));
    assert_eq!(s.selected(), Some(&Row::Pin("customers".into())));

    let r = input(&mut s, press(orders.bottom() - 4, MouseButton::Right, 1));
    assert!(matches!(r, Reply::Action(SideAction::Menu(Row::Pin(ref n), _)) if n == "orders"), "{r:?}");
    assert_eq!(s.selected(), Some(&Row::Pin("orders".into())), "the menu's row takes the cursor");
    input(&mut s, press(customers.bottom() - 4, MouseButton::Left, 1));
    assert_eq!(s.selected(), Some(&Row::Pin("customers".into())), "a click on the source line");
    let r = input(&mut s, press(orders.y + 4, MouseButton::Left, 2));
    assert!(matches!(r, Reply::Action(SideAction::Activate(Row::Pin(ref n), false)) if n == "orders"), "{r:?}");
    input(&mut s, press(note.y + 4, MouseButton::Left, 1));
    assert_eq!(s.selected(), Some(&Row::Pin("orders".into())), "a note keeps the cursor where it was");
}

/// A double click opens a connection in a new tab, and with Ctrl in the tab that shows; Enter
/// opens it in the tab that shows, and Ctrl+Enter in a new one.
#[test]
fn a_double_click_opens_a_connection_in_a_new_tab() {
    let mut s = Sidebar::new();
    s.rebuild(&[conn("a", None)], &[], &[], Some(&[]));
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let mut host = MemoryHost::default();
    lay_out(&mut s, &mut ui, Rect::new(0, 0, 256, 600));
    let a = Row::Conn { id: "a".into(), grouped: false };
    let r = s.row_rect(&a).unwrap();
    let press = |clicks, mods| Input::Press { x: 60.0, y: f64::from(r.y + 4), button: MouseButton::Left, clicks, mods };
    let mut input = |s: &mut Sidebar, i: Input| s.handle(&mut ui, &mut host, &i, None);
    let opens = |reply: Reply<SideAction>| match reply {
        Reply::Action(SideAction::Activate(Row::Conn { id, .. }, new_tab)) if id == "a" => Some(new_tab),
        _ => None,
    };
    input(&mut s, press(1, ModifiersState::empty()));
    assert_eq!(opens(input(&mut s, press(2, ModifiersState::empty()))), Some(true), "a double click: a new tab");
    assert_eq!(opens(input(&mut s, press(2, ModifiersState::CONTROL))), Some(false), "with Ctrl: the tab that shows");
    assert_eq!(opens(input(&mut s, Input::named(NamedKey::Enter, ModifiersState::empty()))), Some(false), "Enter: the tab that shows");
    assert_eq!(opens(input(&mut s, Input::named(NamedKey::Enter, ModifiersState::CONTROL))), Some(true), "Ctrl+Enter: a new tab");
}

/// The history comes last in the list, under its own header, with a note when it is empty
/// and no section at all when no history is kept.
#[test]
fn history_rows() {
    let entry = |id| HistoryLine {
        run: HistoryRun {
            id,
            time: SystemTime::now(),
            connection: "a".into(),
            duration: Default::default(),
            rows: 1,
            failed: false,
            source: Default::default(),
            range: None,
        },
        line: "SELECT 1".into(),
    };
    let mut s = Sidebar::new();
    s.rebuild(&[], &[], &[], Some(&[entry(7), entry(3)]));
    assert_eq!(s.rows[s.rows.len() - 3..], [Row::Section(Section::History), Row::History(7), Row::History(3)]);
    s.select(&Row::History(3));
    s.rebuild(&[], &[], &[], Some(&[entry(9), entry(7), entry(3)]));
    assert_eq!(s.selected(), Some(&Row::History(3)), "a new run keeps the cursor on its statement");
    s.rebuild(&[], &[], &[], Some(&[]));
    assert_eq!(s.rows[s.rows.len() - 2..], [Row::Section(Section::History), Row::Note(Note::NoHistory)]);
    s.rebuild(&[], &[], &[], None);
    assert!(!s.rows.contains(&Row::Section(Section::History)));
}

/// A folded header hides its rows, a folded section its groups too, and the cursor on a
/// hidden row goes to the header it went under; the folds outlast a rebuild and come back
/// from their keys.
#[test]
fn headers_fold() {
    let conns = [conn("a", Some("ACME")), conn("b", None), conn("c", Some("ACME"))];
    let mut s = Sidebar::new();
    s.rebuild(&conns, &[], &[], None);
    s.select(&Row::Conn { id: "c".into(), grouped: true });
    let acme = s.rows.iter().position(|r| *r == group("ACME")).unwrap();
    assert!(s.fold(acme, None));
    assert!(!s.rows.contains(&Row::Conn { id: "a".into(), grouped: true }) && !s.rows.contains(&Row::Conn { id: "c".into(), grouped: true }));
    assert!(s.rows.contains(&Row::Conn { id: "b".into(), grouped: false }), "ungrouped rows stay");
    assert_eq!(s.selected(), Some(&group("ACME")));
    assert!(!s.fold(acme, Some(true)), "already shut");

    // Local is a group of the section: folded with it.
    s.select(&Row::Conn { id: "b".into(), grouped: false });
    assert!(s.fold(0, Some(true)));
    assert_eq!(s.rows, [Row::Section(Section::Connections), Row::ThisTab]);
    assert_eq!(s.selected(), Some(&Row::Section(Section::Connections)));
    s.rebuild(&conns, &[], &[], None);
    assert_eq!(s.rows.len(), 2, "still folded after a rebuild");
    assert_eq!(s.folded(), ["connections", "group ACME"]);

    // Opening the section shows the group still shut; Left from a row goes to its header.
    assert!(s.fold(0, Some(false)));
    assert_eq!(s.rows[..4], [Row::Section(Section::Connections), Row::Conn { id: "b".into(), grouped: false }, group("ACME"), Row::Group(Group::Local)]);
    assert_eq!(s.header_of(1), Some(0));
    assert_eq!(s.header_of(2), Some(0), "a group's header is its section");
    assert_eq!(s.header_of(4), Some(3));

    // The cursor on a row that folds from the session goes to the row's header.
    s.select(&Row::Local);
    s.set_folded(&["local".to_string()]);
    assert_eq!(s.selected(), Some(&Row::Group(Group::Local)));

    let mut fresh = Sidebar::new();
    fresh.rebuild(&conns, &[], &[], None);
    fresh.set_folded(&["group ACME".to_string(), "schema".to_string()]);
    s.set_folded(&["group ACME".to_string()]);
    assert_eq!(fresh.rows, s.rows);
    assert!(fresh.schema_folded());
}

/// One frame of `s` in a sidebar 256 by `h`, listing `conns`; where its schema pane begins.
fn frame(s: &mut Sidebar, ui: &mut Ui, conns: &[Connection], h: i32) -> Rect {
    let mut buf = vec![0u32; 256 * h as usize];
    let mut c = Canvas::new(&mut buf, 256, h);
    let content = SideContent { conns, pins: &[], pinning: &[], active: None, active_live: false, tab_name: "", elsewhere: &[], live: &[], history: &[] };
    s.draw(&mut c, ui, Rect::new(0, 0, 256, h), content, None, SystemTime::now());
    s.schema_header()
}

/// After a rebuild (a run ending, a pin, a config change), the first frame lays the list out
/// at the font in use: with a larger one, the schema pane stays under the whole list (B35).
#[test]
fn a_rebuild_keeps_the_heights_of_the_font_in_use() {
    let conns = [conn("a", None), conn("b", Some("ACME"))];
    let (Some(mut text), theme) = (Text::for_test(20.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let mut s = Sidebar::new();
    s.rebuild(&conns, &[], &[], Some(&[]));
    frame(&mut s, &mut ui, &conns, 900);
    let settled = frame(&mut s, &mut ui, &conns, 900);
    s.rebuild(&conns, &[], &[], Some(&[]));
    assert_eq!(frame(&mut s, &mut ui, &conns, 900), settled, "the frame after the rebuild");
}

/// Down past the rows that show scrolls the cursor's row into view whole, not only its top.
#[test]
fn the_cursor_row_scrolls_into_view_whole() {
    let conns: Vec<Connection> = (0..30).map(|i| conn(&format!("c{i:02}"), None)).collect();
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let mut host = MemoryHost::default();
    let mut s = Sidebar::new();
    s.rebuild(&conns, &[], &[], None);
    let list_end = frame(&mut s, &mut ui, &conns, 400).y;
    s.select(&Row::Section(Section::Connections));
    for _ in 0..20 {
        s.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, ModifiersState::empty()), None);
        let row = s.selected().cloned().unwrap();
        let rr = s.row_rect(&row).unwrap();
        assert!(rr.y >= 0 && rr.bottom() <= list_end, "{row:?} at {rr:?}, the list ends at {list_end}");
    }
}

/// A line of the wheel scrolls the list a connection's row at any font, three rows a notch,
/// as the schema tree's wheel does.
#[test]
fn the_wheel_scrolls_a_row_a_line_at_any_font() {
    let conns: Vec<Connection> = (0..30).map(|i| conn(&format!("c{i:02}"), None)).collect();
    for px in [13.0, 20.0] {
        let (Some(mut text), theme) = (Text::for_test(px), Theme::default()) else { return };
        let mut ui = ui_for(&mut text, &theme);
        let mut host = MemoryHost::default();
        let mut s = Sidebar::new();
        s.rebuild(&conns, &[], &[], None);
        frame(&mut s, &mut ui, &conns, 400);
        let row = s.row_rect(&Row::Conn { id: "c00".into(), grouped: false }).unwrap().h;
        assert_eq!(row, Tree::row_height(&ui), "a connection's row is a tree's at {px} px");
        s.handle(&mut ui, &mut host, &Input::PointerMove { x: 60.0, y: 100.0 }, None);
        s.handle(&mut ui, &mut host, &Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::empty() }, None);
        assert_eq!(s.list.offset_of(0), 3 * row as i64, "a notch at {px} px");
    }
}

/// The Azure view shows its own rows in the upper zone, the tab's zone under them as in the
/// Connections view; going back to Connections finds the cursor where it was there.
#[test]
fn a_view_shows_its_rows_and_keeps_its_cursor() {
    let mut s = Sidebar::new();
    let conns = [conn("a", None), conn("b", None)];
    s.rebuild(&conns, &[], &[], None);
    s.select(&Row::Conn { id: "b".into(), grouped: false });
    s.set_view(View::Azure);
    s.rebuild(&conns, &[], &[], None);
    assert_eq!(s.rows, [Row::Section(Section::Azure), Row::Message(Message::AzureNotSetUp), Row::Button(Button::UseAzureCli), Row::ThisTab]);
    assert_eq!(s.selected(), Some(&Row::Button(Button::UseAzureCli)), "Enter presses what the view is for");
    // Set up, the opt-in goes.
    s.set_azure_set_up(true);
    s.rebuild(&conns, &[], &[], None);
    assert_eq!(s.rows, [Row::Section(Section::Azure), Row::ThisTab]);
    s.set_view(View::Connections);
    s.rebuild(&conns, &[], &[], None);
    assert_eq!(s.selected(), Some(&Row::Conn { id: "b".into(), grouped: false }));
}

/// The opt-in is pressed on its button: a click beside it, in its row, only puts the cursor
/// there.
#[test]
fn a_button_row_is_pressed_on_its_button() {
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let mut s = Sidebar::new();
    s.set_view(View::Azure);
    s.rebuild(&[], &[], &[], None);
    frame(&mut s, &mut ui, &[], 600);
    let rr = s.row_rect(&Row::Button(Button::UseAzureCli)).unwrap();
    let b = s.button;
    assert!(b.w > 0 && b.right() + 20 < rr.right(), "{b:?} in {rr:?}");
    let mut host = MemoryHost::default();
    let mut click = |s: &mut Sidebar, x: i32| {
        let press = Input::Press { x: f64::from(x), y: f64::from(b.y + b.h / 2), button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        s.handle(&mut ui, &mut host, &press, None)
    };
    assert_eq!(click(&mut s, b.right() + 10), Reply::Redraw);
    assert_eq!(click(&mut s, b.x + 10), Reply::Action(SideAction::Activate(Row::Button(Button::UseAzureCli), false)));
}

/// While the filter holds the Azure view's headers open, a click and the arrows leave what is
/// open without it as it was; a filter of spaces alone filters nothing, so they fold.
#[test]
fn the_filter_leaves_what_is_open_as_it_was() {
    let sub = AzRow { node: AzNode::Subscription("s".into()), depth: 1 };
    let app = AzRow { node: AzNode::Resource("az:a".into()), depth: 2 };
    let mut s = Sidebar::new();
    s.set_view(View::Azure);
    s.set_azure_set_up(true);
    s.set_azure(vec![(sub.clone(), AzLook::default()), (app.clone(), AzLook::default())], Vec::new(), false, None);
    s.set_opened(&[sub.node.open_key().unwrap()]);
    let at = |s: &Sidebar| s.rows.iter().position(|r| *r == Row::Az(sub.clone())).unwrap();
    let shown = |s: &Sidebar| s.rows.contains(&Row::Az(app.clone()));
    s.filter = "a".into();
    s.rebuild(&[], &[], &[], None);
    assert!(shown(&s) && s.turn(at(&s), None) == Reply::Redraw);
    assert!(shown(&s) && s.is_open(&sub.node), "kept open for when the filter goes");
    s.filter = "  ".into();
    s.rebuild(&[], &[], &[], None);
    assert_eq!(s.turn(at(&s), None), Reply::Action(SideAction::Folded));
    assert!(!shown(&s) && !s.is_open(&sub.node));
}

/// A paragraph's lines fit its height with a scrollbar beside the rows as without one: both
/// are worked out from one width, in whose padding the bar fits.
#[test]
fn a_paragraph_keeps_its_lines_beside_a_scrollbar() {
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let words = Message::Failed("the Azure CLI could not be run ".repeat(12));
    for width in 180..320 {
        let h = paint::message_height(&mut ui, &words, width);
        let line = ui.line_h(Face::Small) + ui.px(kvero_ui::metrics::LINE_GAP);
        let lines = kvero_ui::text::wrap(ui.text, words.text(), Face::Small, width - ui.px(2.0 * kvero_ui::metrics::PANE_PAD)).len() as i32;
        assert!(h >= lines * line, "{lines} lines in {h} at {width}");
    }
    const { assert!(kvero_ui::widgets::scrollbar::GUTTER <= kvero_ui::metrics::PANE_PAD) };
}

/// A name that does not fit leaves out the parts it starts with like the row beside it, only as
/// many as it has to; what tells it apart stays, and one that shares nothing is left to be cut
/// at its end.
#[test]
fn a_long_name_keeps_what_tells_it_apart() {
    let (prod, stage) = ("sqldb-contoso-billing-prod", "sqldb-contoso-billing-stage");
    let shared = shared_start(prod, stage);
    assert_eq!(&prod[..shared], "sqldb-contoso-billing-");
    assert_eq!(shared_start("orders", "orders2"), 0, "a part that is not whole is not shared");
    let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
    let mut ui = ui_for(&mut text, &theme);
    let width = |ui: &mut Ui, s: &str| ui.text.measure(s, Face::Sans).ceil() as i32;
    let all = width(&mut ui, prod);
    let mut cut = |room: i32, shared: usize| azure::told_apart(&mut ui, prod, Face::Sans, shared, room).into_owned();
    assert_eq!(cut(all, shared), prod);
    assert_eq!(cut(all - 1, shared), "…contoso-billing-prod");
    assert_eq!(cut(1, shared), "…prod", "no more goes than what is shared");
    assert_eq!(cut(1, 0), prod);
}
