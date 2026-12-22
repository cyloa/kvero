//! The ways to a new connection: Ctrl+N wherever the keyboard is, the button of a list that has
//! none yet, the "+" on the Connections header, the menus of the list, and the switcher's last
//! line.

use kvero::sidebar::{Button, Group, Message, Note, Section, View};
use kvero_ui::canvas::Rect;

use super::*;

const NEW: &str = "New connection…";

fn middle(r: Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

/// The form of a new connection shows; Esc closes it again.
fn the_form_shows(r: &mut Rig, how: &str) {
    let f = r.top::<ConnForm>().unwrap_or_else(|| panic!("{how} opens the form: {:?}", r.notice()));
    assert!(f.draft.name.is_empty(), "{how}: a new one");
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal(), "{how}: Esc closes it");
}

fn conn(id: &str) -> Row {
    Row::Conn { id: id.into(), grouped: false }
}

/// Ctrl+N opens the form from the editor, the results, the find bar and the sidebar's list and
/// tree, and again after it was closed. Ctrl+D stays with the list.
#[test]
fn ctrl_n_from_everywhere() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.focus(Focus::Editor);
    r.set_sql("SELECT 1");
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N in the editor");
    assert_eq!(r.tab().editor().text(), "SELECT 1");
    r.chord("d", M::CONTROL);
    assert!(r.no_modal(), "Ctrl+D is the list's");

    r.key(NamedKey::Enter, M::CONTROL);
    r.start(r.tab_id()).one_row(&mut r, false);
    r.focus(Focus::Results);
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N in the results");

    r.focus(Focus::Editor);
    r.chord("f", M::CONTROL);
    assert_eq!(r.focused(), Focus::Find);
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N in the find bar");
    r.key(NamedKey::Escape, NONE);

    r.sidebar_select(conn("a"));
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N in the list");
    to_tree(&mut r);
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N in the tree");
    r.chord("M", M::CONTROL | M::SHIFT);
    assert_eq!((r.sidebar().view(), r.focused()), (View::Azure, Focus::Sidebar));
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N in the Azure view");

    let Some(mut r) = super::query_store::rig(super::query_store::SHOP) else { return };
    super::store_page::open_by_key(&mut r, super::query_store::recording("shop"));
    assert!(r.tab().page().is_some());
    r.chord("n", M::CONTROL);
    the_form_shows(&mut r, "Ctrl+N on a Query Store's page");
    assert!(r.tab().page().is_some());
}

/// Without connections the list says what one is for, over a button that opens the form with a
/// click, and with Enter or Space once the keyboard is on it. They go with the first connection,
/// and a list that has one shows neither.
#[test]
fn an_empty_list_offers_the_first_connection() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let button = Row::Button(Button::NewConnection);
    let rows = r.sidebar().rows.clone();
    assert_eq!(rows[..3], [Row::Section(Section::Connections), Row::Message(Message::NoConnections), button.clone()]);
    let row = r.sidebar().row_rect(&button).expect("the button shows");
    // Its left half: the button is as wide as its label, not as the row.
    r.click(row.x + 40, middle(row).1, MouseButton::Left);
    the_form_shows(&mut r, "a click on the button");

    r.focus(Focus::Sidebar);
    r.sidebar_list();
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.sidebar().selected(), Some(&button), "one step from the top: the text is no stop");
    r.key(NamedKey::Enter, NONE);
    the_form_shows(&mut r, "Enter on the button");

    r.rewrite_config(&sqlite("a", "A"));
    r.chord("p", M::CONTROL);
    r.key(NamedKey::Escape, NONE);
    let rows = &r.sidebar().rows;
    assert!(rows.contains(&conn("a")) && !rows.contains(&button) && !rows.contains(&Row::Message(Message::NoConnections)), "{rows:?}");
}

/// The "+" on the Connections header opens the form and says so; pressing it does not fold the
/// header under it. It is there while the header is folded, and not in the Azure view.
#[test]
fn the_plus_on_the_connections_header() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let (x, y) = middle(r.sidebar().add_button());
    assert_eq!(r.rest_on(x, y).as_deref(), Some("New connection (Ctrl+N)"));
    r.click(x, y, MouseButton::Left);
    the_form_shows(&mut r, "the header's +");
    assert!(r.sidebar().rows.contains(&conn("a")), "the header stays open");

    let header = r.sidebar().row_rect(&Row::Section(Section::Connections)).unwrap();
    r.click(header.x + 30, middle(header).1, MouseButton::Left);
    assert!(!r.sidebar().rows.contains(&conn("a")), "beside it the header folds as before");
    let (x, y) = middle(r.sidebar().add_button());
    r.click(x, y, MouseButton::Left);
    the_form_shows(&mut r, "the + of a folded header");
    assert!(!r.sidebar().rows.contains(&conn("a")), "it stays folded");

    r.chord("M", M::CONTROL | M::SHIFT);
    assert_eq!(r.sidebar().view(), View::Azure);
    assert_eq!(r.sidebar().add_button(), Rect::default());
    r.click(x, y, MouseButton::Left);
    assert!(r.top::<ConnForm>().is_none());
}

/// "New connection…" is in the menu of the header, of a group, whose name the form then has, of
/// Local, and of the empty part under the list.
#[test]
fn the_lists_menus_offer_a_new_connection() {
    let grouped = sqlite_conn("g", "G", "g.sqlite", "group = \"Reports\"");
    let Some(mut r) = Rig::builder().connections(&format!("{}{grouped}", sqlite("a", "A"))).scripted() else { return };
    let group_of = |r: &Rig| {
        let f = r.modal::<ConnForm>();
        f.draft.group.clone()
    };
    for (row, group) in
        [(Row::Section(Section::Connections), None), (Row::Group(Group::Named("Reports".into())), Some("Reports")), (Row::Group(Group::Local), None)]
    {
        let at = middle(r.sidebar().row_rect(&row).unwrap_or_else(|| panic!("{row:?} shows")));
        r.click(at.0, at.1, MouseButton::Right);
        r.menu_pick(NEW);
        assert_eq!(group_of(&r).as_deref(), group, "from {row:?}");
        the_form_shows(&mut r, "the menu");
        // And with the Menu key.
        r.sidebar_select(row.clone());
        r.key(NamedKey::ContextMenu, NONE);
        r.menu_pick(NEW);
        assert_eq!(group_of(&r).as_deref(), group, "from {row:?} with the key");
        the_form_shows(&mut r, "the menu from the key");
    }

    // Where the list has a hint instead of rows, and under everything with the schema folded.
    let hint = r.sidebar().row_rect(&Row::Note(Note::NoPins)).expect("no pins yet");
    let head = r.sidebar().schema_header();
    r.click(head.x + 30, middle(head).1, MouseButton::Left);
    let side = r.layout().sidebar;
    for at in [middle(hint), (side.x + 60, side.bottom() - 30)] {
        r.click(at.0, at.1, MouseButton::Right);
        r.menu_pick(NEW);
        the_form_shows(&mut r, "the menu of the empty part");
    }
    // What belongs to the tab has none of it.
    let tab = middle(r.sidebar().row_rect(&Row::ThisTab).unwrap());
    r.click(tab.0, tab.1, MouseButton::Right);
    assert_eq!(r.menu_items(), None);

    // A list without connections offers it on its text too.
    let Some(mut r) = Rig::builder().scripted() else { return };
    let text = middle(r.sidebar().row_rect(&Row::Message(Message::NoConnections)).unwrap());
    r.click(text.0, text.1, MouseButton::Right);
    r.menu_pick(NEW);
    the_form_shows(&mut r, "the menu of the empty list");
}

/// Shift+F10 opens the menu of the row the cursor is on, as the Menu key does: in the list and
/// in the schema tree. The menu picks as the other's does.
#[test]
fn shift_f10_opens_the_rows_menu() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("CREATE TABLE orders (id INTEGER)");
    r.key(NamedKey::F5, NONE);
    r.pump_until("the tables", |r| shown(r, "a").iter().any(|l| l.trim() == "orders"));
    r.sidebar_select(conn("a"));
    let labels = |r: &Rig| r.menu_entries().into_iter().map(|it| it.label).collect::<Vec<_>>();
    r.key(NamedKey::ContextMenu, NONE);
    let menu = labels(&r);
    assert!(!menu.is_empty());
    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::F10, M::SHIFT);
    assert_eq!(labels(&r), menu, "the connection's menu, not the tab's");
    r.key(NamedKey::Escape, NONE);

    to_tree(&mut r);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ContextMenu, NONE);
    let table = labels(&r);
    assert!(table.iter().any(|l| l.starts_with("SELECT first")) && table != menu, "{table:?}");
    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::F10, M::SHIFT);
    assert_eq!(labels(&r), table, "the table's");
    r.menu_pick("SELECT first 100 rows");
    assert_eq!(r.tabs().len(), 2);
}

/// The switcher ends on "New connection…", also when nothing matches what was typed, where Enter
/// picks it. While a connection matches, Enter picks that one, and so it does with nothing typed.
#[test]
fn the_switcher_ends_on_a_new_connection() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{}", sqlite("a", "Orders"), sqlite("n", "New connections"))).scripted() else { return };
    let texts = |r: &Rig| r.modal::<Palette>().results().map(|(it, _)| it.text.clone()).collect::<Vec<_>>();
    r.chord("p", M::CONTROL);
    let all = texts(&r);
    assert_eq!(all.last().map(String::as_str), Some(NEW));
    assert_eq!(all.len(), 4, "with the two and Local: {all:?}");
    // Each has its dot, as in the sidebar, one without an environment too.
    let dots: Vec<bool> = r.modal::<Palette>().results().map(|(it, _)| it.color.is_some()).collect();
    assert_eq!(dots, [true, true, true, false]);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal() && r.top::<ConnForm>().is_none(), "Enter takes a connection");

    r.chord("p", M::CONTROL);
    r.type_text("new conn");
    assert_eq!(texts(&r), ["New connections", NEW], "a connection comes first, however well the last line matches");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().name, "New connections");

    r.chord("p", M::CONTROL);
    r.type_text("orders");
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    the_form_shows(&mut r, "the last line, picked with the keys");

    r.chord("p", M::CONTROL);
    r.type_text("zzz");
    assert_eq!(texts(&r), [NEW], "nothing matches");
    r.key(NamedKey::Enter, NONE);
    the_form_shows(&mut r, "Enter where nothing matches");
}

/// Images of the empty list, a list with the "+", the switcher and the row's buttons, for a
/// person to look at: dark at scale 1, light at scale 2, and in the smallest window.
#[test]
#[ignore = "writes images to look at"]
fn first_connection_snapshots() {
    let conns = format!(
        "{}{}{}",
        sqlite("a", "Orders"),
        sqlite_conn("p", "ERP", "p.sqlite", "env = \"prod\""),
        sqlite_conn("g", "Archive of the customer reports 2019", "g.sqlite", "group = \"Reports\"\nenv = \"dev\"")
    );
    for (name, theme, scale, (w, h)) in
        [("dark", Theme::default(), 1.0, (1280, 800)), ("light", Theme::of(LATTE), 2.0, (1280, 800)), ("small", Theme::default(), 1.0, (480, 300))]
    {
        let Some(mut r) = Rig::builder().theme(theme.clone(), scale).window(w, h).scripted() else { return };
        r.snap(&format!("first-empty-{name}"));
        r.focus(Focus::Sidebar);
        r.sidebar_list();
        r.key(NamedKey::Home, NONE);
        r.key(NamedKey::ArrowDown, NONE);
        r.snap(&format!("first-empty-keys-{name}"));
        r.chord("p", M::CONTROL);
        r.type_text("zz");
        r.snap(&format!("first-switcher-none-{name}"));

        let Some(mut r) = Rig::builder().connections(&conns).theme(theme.clone(), scale).window(w, h).scripted() else { return };
        r.sidebar_select(Row::Conn { id: "p".into(), grouped: false });
        r.snap(&format!("first-list-{name}"));
        let (x, y) = middle(r.sidebar().add_button());
        r.rest_on(x, y);
        r.snap(&format!("first-plus-{name}"));
        r.chord("p", M::CONTROL);
        r.snap(&format!("first-switcher-{name}"));
        r.key(NamedKey::Escape, NONE);
        let at = middle(r.sidebar().row_rect(&Row::Section(Section::Connections)).unwrap());
        r.click(at.0, at.1, MouseButton::Right);
        r.snap(&format!("first-menu-{name}"));
    }
}
