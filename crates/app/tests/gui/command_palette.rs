//! The palette of actions (F1): every action with its key and in plain words, opened from every
//! part of the window and leaving the keyboard where it was; what cannot be done now greyed with
//! why; the tables of the schema found after the actions and shown in the tree.

use kvero::keymap::{self, Action};
use kvero::state::CommandList;
use kvero_core::schema::{SchemaPart, SchemaPath, SchemaRequest, TableInfo, TableKind};
use kvero_ui::widgets::KeyInput;
use kvero_ui::widgets::palette::PaletteItem;
use kvero_ui::widgets::textfield::Pos;
use kvero_ui::window::Key;

use super::query_store::{SHOP, recording};
use super::store_page::open_by_key;
use super::*;

/// Opens the palette, which has to come up.
fn open(r: &mut Rig) {
    r.key(NamedKey::F1, NONE);
    assert!(r.top::<CommandList>().is_some(), "F1 opens the palette");
}

/// The texts it lists, top to bottom.
fn listed(r: &Rig) -> Vec<String> {
    r.modal::<CommandList>().palette.results().map(|(it, _)| it.text.clone()).collect()
}

/// The line `text`, which has to be listed.
fn line(r: &Rig, text: &str) -> PaletteItem {
    let found = r.modal::<CommandList>().palette.results().find(|(it, _)| it.text == text).map(|(it, _)| it.clone());
    found.unwrap_or_else(|| panic!("{text:?} is not listed: {:?}", listed(r)))
}

/// Why the line `text` is greyed; none where it is not.
fn why(r: &Rig, text: &str) -> Option<String> {
    let it = line(r, text);
    assert_eq!(it.dim, !it.secondary.is_empty(), "greyed and saying why go together: {it:?}");
    it.dim.then_some(it.secondary)
}

/// Opens the palette, types `words`, and takes the first line, which has to be `text`.
pub fn choose(r: &mut Rig, words: &str, text: &str) {
    open(r);
    r.type_text(words);
    assert_eq!(listed(r).first().map(String::as_str), Some(text), "{words:?} finds {:?}", listed(r));
    r.key(NamedKey::Enter, NONE);
}

fn one(id: &str) -> String {
    sqlite(id, "Orders")
}

/// Every key press there is, by itself and with every modifier.
fn presses() -> Vec<KeyInput> {
    use NamedKey::*;
    let named = [
        Enter, Escape, Space, Tab, Backspace, Delete, Insert, Home, End, PageUp, PageDown, ArrowLeft, ArrowRight, ArrowUp, ArrowDown, ContextMenu, F1, F2, F3,
        F4, F5, F6, F7, F8, F9, F10, F11, F12,
    ];
    let typed = (' '..='~').map(|c| Key::Character(c.to_string().into()));
    let keys: Vec<Key> = named.into_iter().map(Key::Named).chain(typed).collect();
    let mut out = Vec::new();
    for key in keys {
        for bits in 0..8 {
            let mut mods = NONE;
            for (bit, m) in [(1, M::CONTROL), (2, M::SHIFT), (4, M::ALT)] {
                if bits & bit != 0 {
                    mods |= m;
                }
            }
            out.push(KeyInput { key: key.clone(), text: None, mods, repeat: false });
        }
    }
    out
}

const PARTS: [Focus; 5] = [Focus::Editor, Focus::Results, Focus::Sidebar, Focus::Viewer, Focus::Find];

/// Whatever a key does, the palette has a line for: a new action is not forgotten. And a line
/// shows the key that does it.
#[test]
fn every_key_has_its_line() {
    let Some(mut r) = Rig::builder().connections(&one("a")).scripted() else { return };
    open(&mut r);
    let told: Vec<(String, String, Option<Action>, Option<Focus>)> =
        r.modal::<CommandList>().told().map(|(text, key, a, part)| (text.to_string(), key.to_string(), a, part)).collect();
    // These have a line that says more than the action does, or does less.
    let by_text = |a: Action| match a {
        Action::Commands => Some("Every action and its key: this list"),
        Action::Escape => Some("Cancel the query"),
        Action::Tab(_) => Some("Go to tab 1 to 8"),
        _ => None,
    };
    let mut reached = 0;
    for k in presses() {
        for part in PARTS {
            let Some(a) = keymap::action(&k, part) else { continue };
            reached += 1;
            let has = told.iter().any(|(text, _, does, _)| by_text(a).map_or(*does == Some(a), |t| t == text));
            assert!(has, "{:?} with {:?} in {part:?} is {a:?}, which has no line in the palette", k.key, k.mods);
        }
    }
    assert!(reached > 100, "{reached}");
    for (text, key, does, part) in &told {
        let press = keymap::key_named(key);
        if let Some(a) = does {
            let press = press.unwrap_or_else(|| panic!("{text}: {key:?} is a key"));
            assert!(PARTS.iter().any(|p| keymap::action(&press, *p) == Some(*a)), "{text}: {key} is not its key");
        } else if let Some(part) = part {
            // It goes to the widget: the application must not take it before.
            let press = press.unwrap_or_else(|| panic!("{text}: {key:?} is a key"));
            assert_eq!(keymap::action(&press, *part), None, "{text}: {key}");
        }
    }
    let mut texts: Vec<&String> = told.iter().map(|(t, ..)| t).collect();
    texts.sort();
    texts.dedup();
    assert_eq!(texts.len(), told.len(), "no line twice");
}

/// F1 opens it from every part of the window; F1 again and Esc close it, and the keyboard is
/// where it was.
#[test]
fn f1_from_every_part_and_back() {
    let Some(mut r) = Rig::builder().connections(&one("a")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("SELECT 1 AS n, 'x' AS word");
    r.key(NamedKey::F3, NONE);
    r.chord("f", M::CONTROL);
    let back = |r: &mut Rig, part: Focus| {
        for close in [NamedKey::F1, NamedKey::Escape] {
            assert_eq!(r.focused(), part);
            open(r);
            r.type_text("x");
            r.key(close, NONE);
            assert!(r.no_modal(), "{close:?} closes it");
            assert_eq!(r.focused(), part, "after {close:?}");
        }
    };
    back(&mut r, Focus::Find);
    for part in [Focus::Editor, Focus::Results, Focus::Viewer, Focus::Sidebar] {
        match part {
            // F6 passes the viewer by: a click gives it the keys.
            Focus::Viewer => {
                let v = r.layout().viewer;
                r.click(v.x + v.w / 2, v.y + v.h / 2, MouseButton::Left);
            }
            part => r.focus(part),
        }
        back(&mut r, part);
    }
    assert!(r.find_bar().is_some() && r.viewer_open(), "nothing else closed");
    assert_eq!(r.tab().editor().text(), "SELECT 1 AS n, 'x' AS word", "nothing was typed under it");
    // The Azure view.
    r.chord("M", M::CONTROL | M::SHIFT);
    back(&mut r, Focus::Sidebar);
    // Ctrl+Shift+P stays the pin's.
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.top::<PinForm>().is_some());
}

/// On a Query Store page it opens too, with the page's own keys first, which go to the page;
/// what a page has none of is greyed.
#[test]
fn on_a_query_store_page() {
    let Some(mut r) = Rig::builder().connections(SHOP).scripted() else { return };
    r.focus(Focus::Editor);
    open_by_key(&mut r, recording("shop"));
    assert!(r.tab().page().is_some());
    open(&mut r);
    assert_eq!(r.modal::<CommandList>().palette.titles().first().map(|t| t.0), Some("Query Store page"));
    for text in ["Save", "Find in the editor", "Export the result…", "Undo"] {
        assert_eq!(why(&r, text).as_deref(), Some("Not on a Query Store page"), "{text}");
    }
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.focused(), Focus::Editor);
    choose(&mut r, "measure", "Choose the measure…");
    assert!(r.menu_entries().iter().any(|it| it.label.contains("CPU")), "the page's menu: {:?}", r.menu_entries());
    r.key(NamedKey::Escape, NONE);
    choose(&mut r, "time range", "Choose the time range…");
    assert!(!r.menu_entries().is_empty(), "the page's ranges");
    r.key(NamedKey::Escape, NONE);
    // On an ordinary tab the group is not there.
    r.chord("t", M::CONTROL);
    open(&mut r);
    assert_eq!(r.modal::<CommandList>().palette.titles().first().map(|t| t.0), Some("Run"));
}

/// With nothing typed it is the list of the keys in groups, each line with its key.
#[test]
fn nothing_typed_is_the_list_of_the_keys() {
    let Some(mut r) = Rig::builder().connections(&one("a")).scripted() else { return };
    open(&mut r);
    let palette = &r.modal::<CommandList>().palette;
    let titles: Vec<&str> = palette.titles().iter().map(|t| t.0).collect();
    assert_eq!(titles, ["Run", "Editor", "Results", "Chart", "Tabs and files", "Connections and schema", "Window"]);
    for (text, key) in [
        ("Run the statement under the cursor, or the selection", "Ctrl+Enter"),
        ("Pin the result into Local…", "Ctrl+Shift+P"),
        ("Filter the rows", "Type"),
        ("Open the row under itself, or close it", "Space"),
        ("Commit the transaction", ""),
        ("New connection…", "Ctrl+N"),
    ] {
        assert_eq!(line(&r, text).key, key, "{text}");
    }
    // A line that only tells keeps the list open, and the status bar says how.
    r.type_text("insert the name");
    assert!(line(&r, "Insert the name selected in the schema").tells);
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<CommandList>().is_some());
    assert_eq!(r.notice(), Some("Press Enter in the schema, on the name"));
}

/// Find and the two filters each go to their own part of the window, wherever the keyboard was:
/// Ctrl+F alone means one thing in the editor and another in the results.
#[test]
fn find_and_the_filters_go_where_they_belong() {
    let Some(mut r) = Rig::builder().connections(&one("a")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("CREATE TABLE orders (id INTEGER);\nSELECT 1 AS n, 'x' AS word UNION ALL SELECT 2, 'y'");
    let filter = |r: &Rig| r.tab().current_result().expect("a result").filter_open();

    r.focus(Focus::Results);
    choose(&mut r, "find in", "Find in the editor");
    assert!(r.find_bar().is_some() && !filter(&r), "the editor's, from the results");
    r.key(NamedKey::Escape, NONE);

    r.focus(Focus::Editor);
    choose(&mut r, "filter rows", "Filter the rows");
    assert!(r.find_bar().is_none() && filter(&r), "the rows', from the editor");
    assert_eq!(r.focused(), Focus::Results);
    r.type_text("y");
    assert_eq!(r.tab().current_result().expect("a result").filter.text(), "y");

    // A small tree offers no filter by itself: asked for, it is there to type in.
    choose(&mut r, "filter schema", "Filter the schema");
    r.pump_until("the schema", |r| r.schema_of("a").is_some_and(|s| s.tree.first().is_some()));
    r.draw();
    assert_eq!(r.focused(), Focus::Sidebar);
    assert!(r.sidebar().schema_filter()[0].h > 0, "the filter's field shows");
    r.type_text("ord");
    assert_eq!(r.schema_of("a").expect("the schema").tree.filter(), "ord");
    let sql = r.tab().editor().text().to_string();
    assert!(!sql.contains("ord,"), "nothing was typed into the editor: {sql}");
}

/// The tab the list was opened on goes while it is open (its COMMIT ended, which closing it waited
/// for): a line chosen then does nothing in the tab that shows in its place.
#[test]
fn a_tab_that_went_under_the_list() {
    use super::transactions::{commit_and_close, open_transaction, play_commit};
    let conns = format!("{}{}", sqlite("a", "A"), sqlite("b", "B"));
    for (typed, chosen) in [("roll back", "Roll back the transaction"), ("rows as a VALUES", "Copy the rows as a VALUES table"), ("new tab", "New tab")] {
        let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
        r.switch_to("B");
        let b = open_transaction(&mut r);
        r.chord("t", M::CONTROL);
        r.switch_to("A");
        let a = open_transaction(&mut r);
        commit_and_close(&mut r);
        open(&mut r);
        play_commit(&mut r, a, Default::default(), Some(TxState::Idle));
        assert!(!r.has_tab(a) && r.tab_id() == b && r.top::<CommandList>().is_some());
        let sent = r.sent_runs(b).len();
        r.type_text(typed);
        assert!(listed(&r)[0].starts_with(chosen), "{:?}", listed(&r));
        r.key(NamedKey::Enter, NONE);
        assert!(r.no_modal());
        assert_eq!((r.sent_runs(b).len(), r.tabs().len()), (sent, 1), "nothing was done in B");
        assert_eq!(r.notice(), Some("The tab changed since the list opened: nothing was done"));
    }
}

/// Lines that tell of a key on the chart say that none shows; the first line speaks of a query in
/// a KQL tab, as its empty editor does.
#[test]
fn lines_that_tell_fit_the_tab() {
    let Some(mut r) = Rig::builder().connections(&one("a")).scripted() else { return };
    open(&mut r);
    for text in ["Zoom into a part of the chart", "Move between the points of the chart", "Go to the row of the point"] {
        assert_eq!(why(&r, text).as_deref(), Some("No result yet"), "{text}");
    }
    r.key(NamedKey::Escape, NONE);
    let logs = "[[connection]]\nid = \"logs\"\nname = \"Logs\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\n";
    let Some(mut r) = Rig::builder().connections(logs).scripted() else { return };
    open(&mut r);
    assert_eq!(line(&r, "Run the query under the cursor, or the selection").key, "Ctrl+Enter");
}

/// The words people use for an action find it, and so does its key.
#[test]
fn found_by_what_it_does() {
    let Some(mut r) = Rig::builder().connections(&one("a")).scripted() else { return };
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    run.started(&mut r);
    open(&mut r);
    for (typed, text) in [
        ("stop", "Cancel the query"),
        ("abort", "Cancel the query"),
        ("cancel", "Cancel the query"),
        ("connect", "Switch the connection…"),
        ("switch connection", "Switch the connection…"),
        ("new connection", "New connection…"),
        ("add connection", "New connection…"),
        ("settings", "Settings…"),
        ("preferences", "Settings…"),
        ("ctrl+,", "Settings…"),
        ("dark", "Colors, dark or light"),
        ("theme", "Colors, dark or light"),
        ("bigger font", "Larger text"),
        ("ctrl+t", "New tab"),
        ("ctrl+k", "Switch the connection…"),
        ("ctrl+y", "Redo"),
        ("f5", "Refresh the schema"),
        ("shortcuts", "Keyboard shortcuts"),
        ("keybindings", "Keyboard shortcuts"),
        ("shift+f4", "Choose the kind of chart…"),
    ] {
        r.type_text(typed);
        assert_eq!(listed(&r).first().map(String::as_str), Some(text), "{typed:?} finds {:?}", listed(&r));
        for _ in typed.chars() {
            r.key(NamedKey::Backspace, NONE);
        }
    }
    r.type_text("execute");
    assert!(
        listed(&r).starts_with(&["Run the statement under the cursor, or the selection".into(), "Run everything in the editor".into()]),
        "{:?}",
        listed(&r)
    );
    r.key(NamedKey::Escape, NONE);
}

/// What cannot be done now is greyed and says why; choosing it says so and does nothing. As
/// what is under the palette changes, so does that.
#[test]
fn what_cannot_be_done_says_why() {
    let Some(mut r) = Rig::builder().connections(&one("a")).scripted() else { return };
    r.focus(Focus::Editor);
    open(&mut r);
    for (text, reason) in [
        ("Run everything in the editor", "The editor is empty"),
        ("Cancel the query", "Nothing is running"),
        ("Commit the transaction", "No transaction is open"),
        ("Roll back the transaction", "No transaction is open"),
        ("Choose the time range…", "This tab has no time range"),
        ("Ask the Query Store…", "Only SQL Server keeps one"),
        ("Look at the MCP request that waits", "No request waits"),
        ("Copy the selected text", "No text is selected"),
        ("Export the result…", "No result yet"),
        ("Pin the result into Local…", "No result yet"),
        ("Show the whole value", "No result yet"),
        ("Open the row under itself, or close it", "No result yet"),
        ("Zoom the chart out a step", "No result yet"),
        ("Reopen the closed tab", "No tab was closed"),
        ("Next tab", "There is only this tab"),
        ("Copy the path of the tab's file", "The tab has no file"),
        ("Refresh the pins in Local", "Nothing is pinned yet"),
    ] {
        assert_eq!(why(&r, text).as_deref(), Some(reason), "{text}");
    }
    r.type_text("export");
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<CommandList>().is_some(), "it stays open");
    assert_eq!(r.notice(), Some("Export the result: no result yet"));
    r.key(NamedKey::Escape, NONE);

    // A run that starts, and its result, while the palette is open.
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    open(&mut r);
    assert_eq!(why(&r, "Cancel the query"), None);
    assert_eq!(why(&r, "Run everything in the editor").as_deref(), Some("A query is running"));
    assert_eq!(why(&r, "Export the result…").as_deref(), Some("No result yet"));
    run.select(&mut r, "one", &[1]);
    run.tx(&mut r, TxState::Open);
    run.done(&mut r);
    assert_eq!(why(&r, "Export the result…"), None, "the result came");
    assert_eq!(why(&r, "Commit the transaction"), None);
    assert_eq!(why(&r, "Cancel the query").as_deref(), Some("Nothing is running"));
    assert_eq!(why(&r, "Zoom the chart out a step").as_deref(), Some("No chart shows"));
}

/// A line does what its key would have, from where the keyboard was, and what a menu's item
/// does.
#[test]
fn a_line_does_what_its_key_does() {
    let Some(mut r) = Rig::builder().connections(&one("a")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.set_sql("SELECT 1 AS n, 'x' AS word UNION ALL SELECT 2, 'y'");
    r.focus(Focus::Editor);
    choose(&mut r, "execute", "Run the statement under the cursor, or the selection");
    assert!(r.no_modal());
    r.pump_until("the run", |r| r.tab().summary().is_some() && !r.tab().busy());

    // The editor's keys, from the results: the text goes, and comes back.
    r.focus(Focus::Results);
    let sql = r.tab().editor().text();
    choose(&mut r, "select text", "Select all the text");
    assert_eq!(r.focused(), Focus::Editor);
    choose(&mut r, "cut", "Cut the selected text");
    assert_eq!(r.tab().editor().text(), "");
    choose(&mut r, "undo", "Undo");
    assert_eq!(r.tab().editor().text(), sql);

    // The grid's.
    choose(&mut r, "open row", "Open the row under itself, or close it");
    assert_eq!(r.focused(), Focus::Results);
    assert!(r.tab().current_result().unwrap().grid.is_open(0));
    choose(&mut r, "column name", "Copy the column's name");
    assert_eq!(r.host.clipboard.as_deref(), Some("n"));
    choose(&mut r, "last row", "Go to the last row");
    assert_eq!(r.tab().current_result().unwrap().grid.cursor().row, 1);
    choose(&mut r, "sort", "Sort by the column under the cursor");
    assert!(r.tab().current_result().unwrap().sort().is_some());
    choose(&mut r, "messages", "Show the messages");
    assert_eq!(r.tab().view(), View::Messages);
    open(&mut r);
    assert_eq!(why(&r, "Copy the cells as CSV").as_deref(), Some("The messages show"));
    r.key(NamedKey::Escape, NONE);

    // The window's.
    choose(&mut r, "maximize", "Give the results the whole height, or show the editor again");
    assert!(r.results_maximized());
    choose(&mut r, "duplicate tab", "Duplicate the tab");
    assert_eq!(r.tabs().len(), 2);
    choose(&mut r, "rename", "Rename the tab…");
    assert!(r.top::<kvero_ui::widgets::tabs::NameEdit>().is_some());
    r.key(NamedKey::Escape, NONE);
    // A menu opened from it goes on by key, and leads on.
    choose(&mut r, "tab menu", "Open the tab's menu");
    assert_eq!(r.menu_lit().as_deref(), Some("Rename…"));
    r.key(NamedKey::Escape, NONE);
    choose(&mut r, "larger", "Larger text");
    assert!(r.notice().is_some_and(|n| n.starts_with("Font size")), "{:?}", r.notice());
}

/// Cancel stops the query, and only that: the filter typed in the results stays.
#[test]
fn cancel_from_the_palette() {
    let Some(mut r) = Rig::builder().connections(&one("a")).scripted() else { return };
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    run.started(&mut r);
    let cancels = |r: &Rig| r.count(|c| matches!(c, Command::Cancel { .. }));
    assert_eq!(cancels(&r), 0);
    choose(&mut r, "stop", "Cancel the query");
    assert_eq!(cancels(&r), 1);
}

const PROD: &str =
    "[[connection]]\nid = \"p\"\nname = \"Orders prod\"\nenv = \"prod\"\nengine = \"postgres\"\nhost = \"db\"\ndatabase = \"orders\"\nuser = \"u\"\n";

/// Commit and Roll back run as the user's own statements do: on production COMMIT asks first
/// and ROLLBACK does not, and a failed transaction can only be rolled back.
#[test]
fn commit_asks_on_production_and_roll_back_does_not() {
    let Some(mut r) = Rig::builder().connections(PROD).scripted() else { return };
    let tab = r.tab_id();
    r.tab_event(tab, TabEvent::Transaction(TxState::Open));
    choose(&mut r, "commit", "Commit the transaction");
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Run { .. })), "it asks");
    assert_eq!(r.safety_card().subtitle, "ends this tab's transaction");
    assert!(r.sent_runs(tab).is_empty());
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal() && r.sent_runs(tab).is_empty(), "cancelled, nothing ran");

    choose(&mut r, "roll back", "Roll back the transaction");
    assert!(r.no_modal());
    assert_eq!(r.sent_runs(tab), ["ROLLBACK"]);
    let run = r.start(tab);
    run.done(&mut r);

    r.tab_event(tab, TabEvent::Transaction(TxState::Failed));
    open(&mut r);
    assert_eq!(why(&r, "Commit the transaction").as_deref(), Some("It failed: it can only be rolled back"));
    assert_eq!(why(&r, "Roll back the transaction"), None);
}

/// The path of a schema of the profile's database.
fn at(database: Option<&str>, schema: &str) -> SchemaPath {
    SchemaPath::new(database, Some(schema))
}

fn tables(names: &[&str]) -> SchemaPart {
    SchemaPart::Tables(names.iter().map(|n| TableInfo::new(*n, TableKind::Table)).collect())
}

/// Typing finds the tables and views loaded, after the actions; choosing one opens the tree at
/// it, with the sidebar and the schema folded out, and asks for its columns.
#[test]
fn go_to_a_table() {
    let Some(mut r) = Rig::builder().connections(&one("a")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    let many: String = (0..60).map(|i| format!("CREATE TABLE filler_{i:02} (x INTEGER);\n")).collect();
    r.run_to_end(&format!("{many}CREATE TABLE exports (id INTEGER, what TEXT);\nCREATE VIEW open_orders AS SELECT 1 AS n;"));
    r.key(NamedKey::F5, NONE);
    r.pump_until("the tables", |r| shown(r, "a").iter().any(|l| l.contains("filler_59")));
    // The headings folded, the sidebar away, the keyboard in the editor.
    to_tree(&mut r);
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowLeft, NONE);
    assert!(!shown(&r, "a").iter().any(|l| l.contains("exports")), "{:?}", shown(&r, "a"));
    r.focus(Focus::Editor);
    r.chord("b", M::CONTROL);
    assert!(r.layout().sidebar.is_empty());

    open(&mut r);
    assert!(!listed(&r).iter().any(|l| l == "exports" || l.starts_with("filler")), "none with nothing typed");
    r.type_text("export");
    let found = listed(&r);
    let (action, table) = (found.iter().position(|l| l == "Export the result…"), found.iter().position(|l| l == "exports"));
    assert!(action.is_some() && action < table, "{found:?}");
    r.type_text("s");
    assert_eq!(listed(&r), ["exports"]);
    assert_eq!(r.modal::<CommandList>().palette.titles(), [("Tables and views", "exports")]);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert!(!r.layout().sidebar.is_empty(), "the sidebar is back");
    assert_eq!(r.focused(), Focus::Sidebar);
    r.pump_until("its columns", |r| shown(r, "a").iter().any(|l| l.trim() == "what"));
    let tree = &schema(&r, "a").tree;
    let id = tree.selected().expect("on it");
    assert_eq!(tree.node(id).map(|n| n.label.as_str()), Some("exports"));
    let side = r.layout().sidebar;
    assert!((side.y..side.bottom()).any(|y| tree.node_id_at(f64::from(side.x + side.w / 2), f64::from(y)) == Some(id)), "scrolled into sight");
    let below = |label: &str| {
        (side.y..side.bottom())
            .any(|y| tree.node_id_at(f64::from(side.x + side.w / 2), f64::from(y)).and_then(|id| tree.node(id)).is_some_and(|n| n.label == label))
    };
    assert!(below("id") && below("what"), "its columns with it");
    // The arrows go on from there: the tree has the keys.
    r.key(NamedKey::ArrowDown, NONE);
    let tree = &schema(&r, "a").tree;
    assert_eq!(tree.selected().and_then(|id| tree.node(id)).map(|n| n.label.as_str()), Some("id"));

    // A view says that it is one.
    open(&mut r);
    r.type_text("open_o");
    assert_eq!(line(&r, "open_orders").secondary, "view");
}

/// Where the engine has databases and schemas they stand before the name, and the levels of the
/// tree over the table that are not loaded there yet are opened as they arrive.
#[test]
fn go_to_a_table_of_a_schema_not_open_yet() {
    let Some(mut r) = Rig::builder().connections(SHOP).scripted() else { return };
    // Completion loaded the default schema's tables; the tree has not even its top level.
    r.set_sql("SELECT * FROM ");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.focus(Focus::Editor);
    r.key(NamedKey::Space, M::CONTROL);
    let asked = r.schema_requests("ms");
    let path = asked.iter().find_map(|q| if let SchemaRequest::Tables { path } = q { Some(path.clone()) } else { None }).expect("the tables");
    r.schema_part("ms", SchemaRequest::Tables { path: path.clone() }, tables(&["orders", "customers"]));
    r.key(NamedKey::Escape, NONE);
    open(&mut r);
    r.type_text("customers");
    let name = listed(&r)[0].clone();
    assert!(name.ends_with("customers"), "{name}");
    r.key(NamedKey::Enter, NONE);
    let selected = |r: &Rig| {
        let tree = &schema(r, "ms").tree;
        tree.selected().and_then(|id| tree.node(id)).map(|n| n.label.clone())
    };
    // Each level is asked for as the one over it comes.
    let schema_name = path.schema.clone().unwrap_or_else(|| "dbo".into());
    let mut answered = 0;
    for _ in 0..8 {
        if selected(&r).as_deref() == Some("customers") {
            break;
        }
        let asked = r.schema_requests("ms");
        for q in &asked[answered..] {
            let part = match q {
                SchemaRequest::Databases => SchemaPart::Databases(vec!["shop".into(), "other".into()]),
                SchemaRequest::Schemas { .. } => SchemaPart::Schemas(vec!["dbo".into(), schema_name.clone()]),
                SchemaRequest::Routines { .. } => SchemaPart::Routines(vec![]),
                SchemaRequest::Tables { path } if *path == at(None, &schema_name) || path.schema.is_none() => tables(&["orders", "customers"]),
                _ => continue,
            };
            r.schema_part("ms", q.clone(), part);
        }
        answered = asked.len();
        r.draw();
    }
    assert_eq!(selected(&r).as_deref(), Some("customers"), "{:?}", shown(&r, "ms"));
    assert_eq!(r.focused(), Focus::Sidebar);
}

/// The palette and the ways by mouse beside it, for a person to look at.
#[test]
#[ignore = "writes snapshot images to look at; see the file header"]
fn command_palette_snapshots() {
    let sizes = [("dark", Theme::default(), 1.0, 1280, 800), ("light", Theme::of(LATTE), 1.0, 1280, 800), ("dark-2x", Theme::default(), 2.0, 1280, 800)];
    let small = [("small", Theme::default(), 1.0, 480, 300), ("small-light-2x", Theme::of(LATTE), 2.0, 480, 300)];
    for (variant, theme, scale, w, h) in sizes.into_iter().chain(small) {
        let conns = PROD.replace("orders", "shop");
        let Some(mut r) = Rig::builder().connections(&conns).theme(theme, scale).window(w, h).scripted() else { return };
        let snap = |r: &mut Rig, name: &str| r.snap(&format!("palette-{name}-{variant}"));
        r.focus(Focus::Editor);
        r.set_sql("SELECT * FROM ");
        r.key(NamedKey::Space, M::CONTROL);
        let asked = r.schema_requests("p");
        if let Some(q) = asked.iter().find(|q| matches!(q, SchemaRequest::Tables { .. })) {
            r.schema_part("p", q.clone(), tables(&["customers", "exports", "export_jobs", "expected_deliveries", "orders"]));
        }
        r.key(NamedKey::Escape, NONE);
        r.set_sql("");
        r.draw();
        snap(&mut r, "0-empty-editor");
        open(&mut r);
        snap(&mut r, "1-keys");
        for _ in 0..24 {
            r.key(NamedKey::ArrowDown, NONE);
        }
        snap(&mut r, "2-further-down");
        r.type_text("exp");
        snap(&mut r, "3-typed");
        r.key(NamedKey::Escape, NONE);
        r.set_sql("SELECT id, total\nFROM orders\nWHERE total > 100;\n\nUPDATE orders SET total = 0 WHERE id = 1;");
        r.active_editor_mut().field_mut().select(Pos::new(1, 5), Pos::new(1, 11));
        r.key(NamedKey::F10, M::SHIFT);
        snap(&mut r, "4-editor-menu");
        r.key(NamedKey::Escape, NONE);
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        if r.top::<Confirm>().is_some() {
            r.wait_armed();
            r.key(NamedKey::Enter, M::CONTROL);
        }
        let run = r.start(r.tab_id());
        run.started(&mut r);
        run.tx(&mut r, TxState::Open);
        let band = r.layout().band;
        r.rest_on(band.x + band.w / 2, band.y + band.h / 2);
        r.draw();
        snap(&mut r, "5-band");
        run.select(&mut r, "id", &[1, 2, 3, 4]);
        run.done(&mut r);
        r.focus(Focus::Results);
        r.pass(Duration::from_secs(60));
        let now = r.now();
        r.wake(now);
        snap(&mut r, "6-grid-keys");
        if let Some(at) = r.status_rect("transaction open").filter(|at| at.w > 0) {
            r.click(at.x + at.w / 2, at.y + at.h / 2, MouseButton::Left);
        }
        snap(&mut r, "7-transaction-menu");
        r.key(NamedKey::Escape, NONE);
        let g = r.layout().grid;
        r.click(g.x + 40, g.y + g.h / 2, MouseButton::Right);
        snap(&mut r, "8-grid-menu");
        r.key(NamedKey::Escape, NONE);
        choose(&mut r, "commit", "Commit the transaction");
        snap(&mut r, "9-commit-asks");
    }
    // A line that only tells, in the status bar beside the block of production; and a table far
    // down in a long schema, with its columns.
    for (variant, w, h) in [("dark", 1280, 800), ("small", 480, 300)] {
        let Some(mut r) = Rig::builder().connections(&PROD.replace("orders", "shop")).window(w, h).scripted() else { return };
        open(&mut r);
        r.type_text("settings");
        r.key(NamedKey::Enter, NONE);
        r.snap(&format!("palette-10-tells-{variant}"));
        let Some(mut r) = Rig::builder().connections(&one("a")).window(w, h).start() else { return };
        sqlite_file(r.dir.path(), "a.sqlite");
        let many: String = (0..90).map(|i| format!("CREATE TABLE filler_{i:02} (x INTEGER);\n")).collect();
        r.run_to_end(&format!("{many}CREATE TABLE holidays (id INTEGER, day TEXT, country TEXT, note TEXT);"));
        r.key(NamedKey::F5, NONE);
        r.pump_until("the tables", |r| shown(r, "a").iter().any(|l| l.contains("holidays")));
        open(&mut r);
        r.type_text("holid");
        r.key(NamedKey::Enter, NONE);
        r.pump_until("its columns", |r| shown(r, "a").iter().any(|l| l.trim() == "country"));
        r.snap(&format!("palette-11-far-table-{variant}"));
    }
}
