//! The schema tree, loaded a level at a time and again with F5, and completion from it.

use super::*;

const SHOP_SQL: &str = "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL);\n\
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id), total NUMERIC(10,2));\n\
CREATE TABLE \"Order Lines\" (order_id INTEGER, line INTEGER, item TEXT);\n\
CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;";

/// The tree loads per level with a loading state, Enter on a table inserts its quoted name, its
/// menu runs "SELECT first 100 rows" in a new tab, F5 reloads, and a schema that cannot load
/// says why.
#[test]
fn schema_tree() {
    let conns = format!("{}{}", sqlite_conn("shop", "Shop", "shop.sqlite", ""), sqlite_conn("gone", "Gone", "no/such/dir/x.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).start() else { return };
    sqlite_file(r.dir.path(), "shop.sqlite");
    assert!(schema(&r, "shop").untouched(), "nothing loads before the tab is used");
    r.run_to_end(SHOP_SQL);
    // Using the tab loaded the top level, maybe before the tables were made: F5 loads it again.
    assert!(!schema(&r, "shop").untouched());
    r.key(NamedKey::F5, NONE);
    r.pump_until("the tables", |a| matches!(schema(a, "shop").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    // Tables and views under a heading of their kind each, the headings open.
    assert_eq!(shown(&r, "shop"), ["Tables", "  Order Lines", "  customers", "  orders", "Views", "  big_orders"]);
    let views = &schema(&r, "shop").tree.roots()[1];
    assert_eq!((views.label.as_str(), views.detail.as_str(), views.icon), ("Views", "1", Some(kvero_ui::icons::Icon::View)));

    // Into the tree: F6 to the sidebar, Tab to the tree, down to `orders`, Right expands.
    r.editor_mut(0).set_text("SELECT * FROM ");
    let end = r.tab().editor().field().end();
    r.editor_mut(0).field_mut().set_cursor(end);
    to_tree(&mut r);
    for _ in 0..3 {
        r.key(NamedKey::ArrowDown, NONE);
    }
    r.key(NamedKey::ArrowRight, NONE);
    let loading = shown(&r, "shop");
    r.pump_until("the columns", |a| schema(a, "shop").tree.shown().iter().any(|(_, l)| l == "customer_id"));
    if loading.iter().any(|l| l.contains("Loading…")) {
        assert_eq!(loading, ["Tables", "  Order Lines", "  customers", "  orders", "    Loading…", "Views", "  big_orders"]);
    }
    assert_eq!(shown(&r, "shop"), ["Tables", "  Order Lines", "  customers", "  orders", "    id", "    customer_id", "    total", "Views", "  big_orders"]);
    let id = schema(&r, "shop").tree.selected().expect("on orders");
    let kids: Vec<(String, Option<kvero_ui::icons::Icon>)> = match &schema(&r, "shop").tree.node(id).unwrap().children {
        kvero_ui::widgets::tree::Children::Loaded(k) => k.iter().map(|n| (n.detail.clone(), n.icon)).collect(),
        other => panic!("{other:?}"),
    };
    // The type at the right; the primary key's mark is the key icon.
    assert_eq!(kids[0], ("INTEGER".to_string(), Some(kvero_ui::icons::Icon::Key)), "{kids:?}");
    assert!(kids[2].0.starts_with("NUMERIC") && kids[2].1.is_none(), "{kids:?}");

    // Enter on the table: its name at the caret, the editor gets the focus.
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders");
    assert_eq!(r.focused(), Focus::Editor);
    // A name that needs quotes gets them.
    r.focus(Focus::Sidebar);
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders\"Order Lines\"");

    // The table's menu: "SELECT first 100 rows" runs in a new tab.
    r.focus(Focus::Sidebar);
    r.key(NamedKey::End, NONE);
    for _ in 0..5 {
        r.key(NamedKey::ArrowUp, NONE);
    }
    r.key(NamedKey::ContextMenu, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.tab().editor().text(), "SELECT *\nFROM orders\nLIMIT 100;");
    r.wait_run();
    assert!(r.tab().summary().unwrap().error.is_none(), "{:?}", r.tab().messages().lines);
    assert_eq!(r.tab().results().len(), 1);

    // F5 forgets and reloads: a table made since shows.
    r.run_to_end("CREATE TABLE added (x INTEGER)");
    r.key(NamedKey::F5, NONE);
    r.pump_until("the reload", |a| matches!(schema(a, "shop").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    assert!(shown(&r, "shop").contains(&"  added".to_string()), "{:?}", shown(&r, "shop"));

    // A connection whose schema cannot load says why in the pane.
    r.chord("p", M::CONTROL);
    r.type_text("gone");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().id, "gone");
    to_tree(&mut r);
    r.pump_until("the failure", |a| matches!(schema(a, "gone").tree.top(), kvero_ui::widgets::tree::Children::Failed(_)));
    let kvero_ui::widgets::tree::Children::Failed(why) = schema(&r, "gone").tree.top() else { unreachable!() };
    assert!(!why.is_empty());
}

/// Completion after FROM and after `alias.`, both with the schema arriving after the popup was
/// asked for; quotes only where the dialect needs them; Ctrl+Space.
#[test]
fn completion_with_late_schema() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("shop", "Shop", "shop.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "shop.sqlite");
    r.run_to_end(SHOP_SQL);
    // Forget what using the tab loaded (once it is here): completion must ask for it itself.
    r.pump_until("the first load", |a| matches!(schema(a, "shop").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    r.forget_schemas();
    r.editor_mut(0).set_text("");
    r.type_text("SELECT * FROM ");
    r.pump_until("the tables in the popup", |a| a.tabs()[0].editor().completion_open());
    assert_eq!(completion_labels(&r), ["Order Lines", "big_orders", "customers", "orders"]);
    r.type_text("or");
    assert_eq!(completion_labels(&r)[0], "orders", "{:?}", completion_labels(&r));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders");
    assert!(!r.tab().editor().completion_open());

    // `o.`: the alias's table's columns, loaded when asked for.
    r.type_text(" o WHERE o.");
    r.pump_until("the columns in the popup", |a| a.tabs()[0].editor().completion_open());
    assert_eq!(completion_labels(&r), ["id", "customer_id", "total"]);
    r.type_text("cu");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders o WHERE o.customer_id");

    // A name with a space is quoted when accepted; Ctrl+Space asks where nothing opened.
    r.editor_mut(0).set_text("SELECT * FROM orders JOIN Ord");
    let end = r.tab().editor().field().end();
    r.editor_mut(0).field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    assert_eq!(completion_labels(&r)[0], "Order Lines", "{:?}", completion_labels(&r));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders JOIN \"Order Lines\"");
    // Esc closes the popup and does not cancel anything.
    r.key(NamedKey::Space, M::CONTROL);
    assert!(r.tab().editor().completion_open());
    r.key(NamedKey::Escape, NONE);
    assert!(!r.tab().editor().completion_open());
    assert!(r.notice().is_none_or(|n| !n.contains("Cancelling")));
}

/// Accepting a completion with the caret inside a name replaces the whole name, the part after
/// the caret and the closing quote too (bug B73: `ord|ers` became `ordersers`, `"Order Lines|"`
/// got a second closing quote). At the end of a name, before a comma, nothing more goes.
#[test]
fn completion_replaces_the_whole_name_under_the_caret() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("shop", "Shop", "shop.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "shop.sqlite");
    r.run_to_end(SHOP_SQL);
    r.key(NamedKey::F5, NONE);
    r.pump_until("the tables", |a| matches!(schema(a, "shop").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    r.focus(Focus::Editor);
    // `|` marks the caret, before and after.
    let cases = [
        ("SELECT * FROM ord|ers", "orders", "SELECT * FROM orders|"),
        ("SELECT * FROM \"Order Lines|\"", "Order Lines", "SELECT * FROM \"Order Lines\"|"),
        ("SELECT * FROM \"Ord|er Lines\" l", "Order Lines", "SELECT * FROM \"Order Lines\"| l"),
        ("SELECT * FROM ord|, customers", "orders", "SELECT * FROM orders|, customers"),
    ];
    for (marked, label, want) in cases {
        r.editor_mut(0).set_text(&marked.replacen('|', "", 1));
        let at = r.tab().editor().field().pos_of(marked.find('|').unwrap());
        r.editor_mut(0).field_mut().set_cursor(at);
        r.key(NamedKey::Space, M::CONTROL);
        r.pump_until("the popup", |a| a.tabs()[0].editor().completion_open());
        let labels = completion_labels(&r);
        let i = labels.iter().position(|l| l == label).unwrap_or_else(|| panic!("{marked}: {label} not in {labels:?}"));
        for _ in 0..i {
            r.key(NamedKey::ArrowDown, NONE);
        }
        r.key(NamedKey::Enter, NONE);
        let f = r.tab().editor().field();
        let caret = f.offset_of(f.cursor());
        let mut got = f.text();
        got.insert(caret, '|');
        assert_eq!(got, want, "{marked}");
    }
}

/// The fixes from the M5 review: after `USE` the tree marks the session's database; closing an
/// untitled tab with text that never ran asks; F5 keeps what was expanded open; completion works
/// after an opening quote.
#[test]
fn review_fixes() {
    // USE, on scripted events.
    let Some(mut s) = Rig::builder()
        .connections("[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    to_tree(&mut s);
    let request = schema(&s, "ms").root_request();
    let part = kvero_core::schema::SchemaPart::Databases(vec!["archive".into(), "erp".into()]);
    s.event(Event::Schema { connection: "ms".into(), request, result: Ok(part) });
    s.draw();
    let details = |s: &Rig| schema(s, "ms").tree.roots().iter().map(|n| n.detail.clone()).collect::<Vec<_>>();
    assert_eq!(details(&s), ["database", "database · current"]);
    let tab = s.tabs()[0].id();
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Mssql,
        server_version: None,
        database: Some("archive".into()),
        schema: None,
        tls: false,
        legacy_tls: false,
        signed_in: None,
    };
    s.tab_event(tab, TabEvent::Connected(info));
    s.draw();
    assert_eq!(details(&s), ["database · current", "database"], "USE archive moved the mark");

    // Closing an untitled tab with text that never ran says Ctrl+Shift+T brings it back, which
    // it does; once run, the history holds the text.
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("shop", "Shop", "shop.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "shop.sqlite");
    r.chord("t", M::CONTROL);
    r.chord("w", M::CONTROL);
    assert!(r.no_modal() && r.notice().is_none(), "an empty tab closes at once");
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 'keep me'");
    r.chord("w", M::CONTROL);
    assert!(r.no_modal());
    assert_eq!((r.tabs().len(), r.notice()), (1, Some("Closed untitled (Shop). Ctrl+Shift+T brings it back with its text")));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!((r.tabs().len(), r.tab().editor().text()), (2, "SELECT 'keep me'".to_string()));
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.wait_run();
    assert!(!r.text_only_here());
    r.chord("w", M::CONTROL);
    assert!(r.no_modal());
    assert_eq!(r.tabs().len(), 1);

    // F5 keeps the expanded table open and the cursor on its column.
    r.run_to_end(SHOP_SQL);
    r.key(NamedKey::F5, NONE);
    r.pump_until("the tables", |a| matches!(schema(a, "shop").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    to_tree(&mut r);
    for _ in 0..3 {
        r.key(NamedKey::ArrowDown, NONE);
    }
    r.key(NamedKey::ArrowRight, NONE);
    r.pump_until("the columns", |a| schema(a, "shop").tree.shown().iter().any(|(_, l)| l == "customer_id"));
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    let before = shown(&r, "shop");
    r.key(NamedKey::F5, NONE);
    r.pump_until("the columns again", |a| schema(a, "shop").tree.shown().iter().any(|(_, l)| l == "customer_id"));
    assert_eq!(shown(&r, "shop"), before);
    let cs = schema(&r, "shop");
    let sel = cs.tree.selected().and_then(|id| cs.tree.node(id)).map(|n| n.label.clone());
    assert_eq!(sel.as_deref(), Some("customer_id"), "the cursor went back to its node");

    // Completion after an opening quote: the popup, and the item replaces the quote.
    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("");
    r.type_text("SELECT * FROM \"Ord");
    r.pump_until("the popup", |a| a.tabs()[0].editor().completion_open());
    assert_eq!(completion_labels(&r)[0], "Order Lines");
    r.type_text("er");
    assert!(r.tab().editor().completion_open(), "typing on keeps it open");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM \"Order Lines\"");
}

/// After `SET search_path = sales` the tab's session looks names up in `sales`, and so does
/// completion: `FROM` asks for the tables of `sales`, not of `public` (B31).
#[test]
fn completion_follows_the_session_schema() {
    let Some(mut r) = Rig::builder()
        .connections("[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\ndatabase = \"shop\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Postgres,
        server_version: None,
        database: Some("shop".into()),
        schema: Some("sales".into()),
        tls: false,
        legacy_tls: false,
        signed_in: None,
    };
    r.tab_event(tab, TabEvent::Connected(info));
    r.focus(Focus::Editor);
    r.type_text("SELECT * FROM ");
    let tables: Vec<kvero_core::schema::SchemaRequest> = rec
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            Command::LoadSchema { request: request @ kvero_core::schema::SchemaRequest::Tables { .. }, .. } => Some(request.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tables, [kvero_core::schema::SchemaRequest::Tables { path: kvero_core::schema::SchemaPath::new(None, Some("sales")) }]);
}

/// M19: a schema session that cannot connect is not dialled again on every keystroke; F5
/// tries again.
#[test]
fn a_failed_schema_load_waits() {
    failed_connect_waits(DbError::new(Stage::Tcp, "connection refused"));
}

/// A script before connecting that failed kept the schema session from opening as a refused
/// connection does, and every request would run it again: it waits the same way.
#[test]
fn a_failed_script_before_the_schema_session_waits() {
    failed_connect_waits(DbError::new(Stage::Script, "script fw: ended with exit code 3 after 0.1 s"));
}

/// The schema session's first request fails with `error`: typing asks for nothing more and
/// says F5 tries again, and F5 does.
fn failed_connect_waits(error: DbError) {
    let Some(mut r) = Rig::builder()
        .connections("[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\ndatabase = \"shop\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    let rec = r.rec.clone();
    let loads = |rec: &Recorder| commands(rec, "LoadSchema").len();
    r.focus(Focus::Editor);
    r.type_text("SELECT * FROM ");
    let asked = loads(&rec);
    assert!(asked > 0, "completion asks for the tables");
    let request = rec
        .0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::LoadSchema { request, .. } => Some(request.clone()),
            _ => None,
        })
        .unwrap();
    r.event(Event::Schema { connection: "pg".into(), request, result: Err(error) });
    r.type_text("o");
    r.key(NamedKey::Backspace, NONE);
    r.type_text("x JOIN ");
    r.key(NamedKey::Space, M::CONTROL);
    assert_eq!(loads(&rec), asked, "nothing more is asked while it waits");
    assert!(r.notice().unwrap().contains("F5"), "{:?}", r.notice());
    // Another level than the one that failed would dial the server again too.
    r.type_text("sales.");
    r.key(NamedKey::Space, M::CONTROL);
    assert_eq!(loads(&rec), asked, "no other level is asked for either");
    assert!(r.notice().unwrap().starts_with("The schema of Shop could not be loaded"), "{:?}", r.notice());
    r.key(NamedKey::F5, NONE);
    assert!(loads(&rec) > asked, "F5 tries again");
}
