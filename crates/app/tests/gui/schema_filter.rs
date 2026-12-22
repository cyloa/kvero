//! The schema tree's filter: what typing in the tree finds and where the cursor goes, what it
//! loads to look through and what it says it did not, how it ends, whose it is, and a table
//! shown in the tree from elsewhere.

use kvero_core::driver::{ColumnKind, Engine as Server};
use kvero_core::schema::{ColumnInfo, KeyKind, RoutineInfo, RoutineKind, SchemaPart, SchemaPath, SchemaRequest, TableInfo, TableKind};
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::tree::{Children, Node};

use super::*;

const PG: &str = "[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\ndatabase = \"shop\"\nuser = \"u\"\n\n";
const MS: &str = "[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n\n";
const MY: &str = "[[connection]]\nid = \"my\"\nname = \"Web\"\nengine = \"mysql\"\nhost = \"db\"\ndatabase = \"web\"\nuser = \"u\"\n\n";
const LOGS: &str = "[[connection]]\nid = \"logs\"\nname = \"Telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n\n";

/// A server's schema as a test makes it up: its answers to what the tree asks for.
#[derive(Clone, Copy)]
struct Fake {
    /// The databases, or for a server without them none.
    databases: &'static [&'static str],
    schemas: &'static [&'static str],
    /// The tables by `database.schema`, `schema` or `database` as the tree asks for them; a name
    /// that ends in `()` is a routine, one that ends in `*` a view.
    tables: fn(&str) -> Vec<String>,
}

const SHOP: Fake = Fake {
    databases: &[],
    schemas: &["information_schema", "pg_catalog", "public", "sales"],
    tables: |at| {
        let list: &[&str] = match at {
            "public" => &["customers", "order_lines", "orders", "zebra_crossings", "open_orders*", "close_orders()"],
            "sales" => &["Leads", "orders", "sales_regions"],
            _ => &["columns", "tables"],
        };
        list.iter().map(|s| s.to_string()).collect()
    },
};

/// A SQL Server with three databases, whose tables tell where they are.
const ERP: Fake = Fake {
    databases: &["archive", "erp", "hr"],
    schemas: &["dbo", "sys"],
    tables: |at| vec!["orders".into(), format!("{}_log", at.split('.').next().unwrap())],
};

/// An App Insights resource's groups of tables.
const TELEMETRY: Fake = Fake {
    databases: &[],
    schemas: &["Application Insights", "Custom"],
    tables: |at| if at == "Custom" { vec!["Shop_CL".into()] } else { vec!["requests".into(), "dependencies".into(), "exceptions".into()] },
};

impl Fake {
    fn answer(&self, request: &SchemaRequest) -> SchemaPart {
        let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        let at = |p: &SchemaPath| [&p.database, &p.schema].into_iter().flatten().cloned().collect::<Vec<_>>().join(".");
        let named = |p: &SchemaPath| (self.tables)(&at(p));
        match request {
            SchemaRequest::Databases => SchemaPart::Databases(strings(self.databases)),
            SchemaRequest::Schemas { .. } => SchemaPart::Schemas(strings(self.schemas)),
            SchemaRequest::Tables { path } => SchemaPart::Tables(
                named(path)
                    .iter()
                    .filter(|n| !n.ends_with("()"))
                    .map(|n| match n.strip_suffix('*') {
                        Some(view) => TableInfo::new(view, TableKind::View),
                        None => TableInfo::new(n, TableKind::Table),
                    })
                    .collect(),
            ),
            SchemaRequest::Routines { path } => SchemaPart::Routines(
                named(path)
                    .iter()
                    .filter_map(|n| n.strip_suffix("()"))
                    .map(|n| RoutineInfo { name: n.into(), kind: RoutineKind::Procedure, arguments: None })
                    .collect(),
            ),
            SchemaRequest::Columns { .. } => SchemaPart::Columns(["id", "customer_id", "note"].map(column).into()),
            SchemaRequest::TableObjects { .. } => SchemaPart::TableObjects(Default::default()),
            SchemaRequest::QueryStore { .. } => unreachable!("no filter asks a Query Store"),
        }
    }
}

fn column(name: &str) -> ColumnInfo {
    ColumnInfo { name: name.into(), type_name: "int".into(), kind: ColumnKind::Integer, nullable: false, key: KeyKind::None, description: None }
}

/// The levels asked for so far on `connection`, in order.
fn asked(r: &Rig, connection: &str) -> Vec<SchemaRequest> {
    let sent = r.rec.0.lock().unwrap();
    let of = |c: &Command| if let Command::LoadSchema { connection: id, request } = c { (id == connection).then(|| request.clone()) } else { None };
    sent.iter().filter_map(of).collect()
}

/// Answers what `connection`'s tree asks from its `from`th request on, until it asks no more.
/// How many it has asked.
fn answer(r: &mut Rig, connection: &str, fake: Fake, from: usize) -> usize {
    let mut done = from;
    while let Some(request) = asked(r, connection).get(done).cloned() {
        done += 1;
        let result = Ok(fake.answer(&request));
        r.event(Event::Schema { connection: connection.into(), request, result });
    }
    done
}

fn selected(r: &Rig, conn: &str) -> Option<String> {
    let tree = &schema(r, conn).tree;
    tree.selected().and_then(|id| tree.node(id)).map(|n| n.label.clone())
}

fn filter<'a>(r: &'a Rig, conn: &str) -> &'a str {
    schema(r, conn).tree.filter()
}

/// The first node labelled `label`, in the whole tree.
fn find<'a>(nodes: &'a [Node], label: &str) -> Option<&'a Node> {
    nodes.iter().find_map(|n| match &n.children {
        _ if n.label == label => Some(n),
        Children::Loaded(kids) => find(kids, label),
        _ => None,
    })
}

fn id_of(r: &Rig, conn: &str, label: &str) -> u64 {
    find(schema(r, conn).tree.roots(), label).unwrap_or_else(|| panic!("no {label}")).id
}

/// Where the row of the node labelled `label` was drawn, a point on its label.
fn at_row(r: &Rig, conn: &str, label: &str) -> (i32, i32) {
    let side = r.layout().sidebar;
    let x = side.x + side.w / 2;
    let tree = &schema(r, conn).tree;
    let on = |y: i32| tree.node_id_at(f64::from(x), f64::from(y)).and_then(|id| tree.node(id)).is_some_and(|n| n.label == label);
    let y = (side.y..side.bottom()).find(|&y| on(y)).unwrap_or_else(|| panic!("{label} is in sight: {:?}", shown(r, conn)));
    (x, y + 5)
}

/// The rig on the PostgreSQL shop with its schemas listed, none open, the keys in the tree; and
/// how much its tree has asked.
fn shop() -> Option<(Rig, usize)> {
    let mut r = Rig::builder().connections(PG).scripted()?;
    to_tree(&mut r);
    let done = answer(&mut r, "pg", SHOP, 0);
    assert_eq!(shown(&r, "pg"), ["information_schema", "pg_catalog", "public", "sales"]);
    Some((r, done))
}

/// What the pane's last line says of what was not searched, and where nothing matches.
fn notes(r: &Rig, conn: &str) -> Vec<String> {
    schema(r, conn).unsearched().0
}

/// Typing in the tree finds tables, views and routines by any part of their name in schemas
/// nobody opened: those of the server's own load for it, no table's columns do. What holds a find
/// is open and the cursor is on the best.
#[test]
fn typing_finds_what_nobody_opened() {
    let Some((mut r, done)) = shop() else { return };
    r.type_text("ORD");
    assert_eq!(filter(&r, "pg"), "ORD");
    assert_eq!(schema(&r, "pg").unsearched(), (vec![], true), "on their way");
    let done = answer(&mut r, "pg", SHOP, done);
    let hits = [
        "public", "  Tables", "    order_lines", "    orders", "  Views", "    open_orders", "  Procedures", "    close_orders", "sales", "  Tables",
        "    orders",
    ];
    assert_eq!(shown(&r, "pg"), hits);
    assert_eq!(selected(&r, "pg").as_deref(), Some("order_lines"), "the first of equals");
    let loaded: Vec<SchemaRequest> = asked(&r, "pg");
    let of = |s: &str| SchemaPath::new(None, Some(s));
    assert_eq!(
        loaded[1..],
        [
            SchemaRequest::Tables { path: of("public") },
            SchemaRequest::Routines { path: of("public") },
            SchemaRequest::Tables { path: of("sales") },
            SchemaRequest::Routines { path: of("sales") },
        ]
    );
    r.type_text("ers");
    assert_eq!(selected(&r, "pg").as_deref(), Some("orders"), "the whole name is better than a part");
    assert_eq!(asked(&r, "pg").len(), done, "typing on asks for nothing");
}

/// Several words all have to match, a word with a dot reads across the names, and what is over a
/// find may hold some of the words but not all.
#[test]
fn words_and_whole_names() {
    let Some((mut r, done)) = shop() else { return };
    r.type_text("x");
    answer(&mut r, "pg", SHOP, done);
    r.key(NamedKey::Backspace, NONE);
    let mut found = |text: &str| {
        r.type_text(text);
        let at = shown(&r, "pg");
        r.key(NamedKey::Escape, NONE);
        assert_eq!(filter(&r, "pg"), "");
        at
    };
    assert_eq!(found("sales.ord"), ["sales", "  Tables", "    orders"]);
    assert_eq!(found("orders sales"), ["sales", "  Tables", "    orders"]);
    assert_eq!(found("ines rder"), ["public", "  Tables", "    order_lines"]);
    assert_eq!(found("sales."), ["sales", "  Tables", "    Leads", "    orders", "    sales_regions"]);
    assert_eq!(found("sales"), ["sales", "  Tables", "    sales_regions"], "the schema, and what has it in its own name");
    assert_eq!(found("LEADS"), ["sales", "  Tables", "    Leads"]);
    assert_eq!(found("tables"), Vec::<String>::new(), "a heading is no name");
    assert_eq!(found("pg_"), ["pg_catalog"]);
}

/// The keys, the mouse and the menus work on what is found: Enter inserts the name, Right opens a
/// table with all its columns, Left folds, a double click inserts, the row has its menu.
#[test]
fn what_is_found_is_a_tree() {
    let Some((mut r, done)) = shop() else { return };
    r.type_text("sales.");
    let done = answer(&mut r, "pg", SHOP, done);
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(selected(&r, "pg").as_deref(), Some("orders"));
    r.key(NamedKey::ArrowRight, NONE);
    let done = answer(&mut r, "pg", SHOP, done);
    let open = ["sales", "  Tables", "    Leads", "    orders", "      id", "      customer_id", "      note", "    sales_regions"];
    assert_eq!(shown(&r, "pg"), open);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(selected(&r, "pg").as_deref(), Some("id"), "into its columns");
    r.key(NamedKey::ArrowLeft, NONE);
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(shown(&r, "pg").len(), 5, "folded again");
    // Left on the schema folds it; its chevron opens it.
    r.key(NamedKey::Home, NONE);
    assert_eq!(selected(&r, "pg").as_deref(), Some("sales"));
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(shown(&r, "pg"), ["sales"]);
    let (_, y) = at_row(&r, "pg", "sales");
    r.click(r.layout().sidebar.x + 18, y, MouseButton::Left);
    assert_eq!(shown(&r, "pg").len(), 5);

    // The menu of a row, then a double click and Enter: the name goes to the editor, and the
    // filter stays for the next.
    let (x, y) = at_row(&r, "pg", "Leads");
    r.click(x, y, MouseButton::Right);
    let items: Vec<String> = r.menu_items().expect("a menu").into_iter().map(|i| i.label).collect();
    assert!(items.contains(&"SELECT first 100 rows".to_string()), "{items:?}");
    r.key(NamedKey::Escape, NONE);
    r.double_click(x, y, NONE);
    assert_eq!((r.tab().editor().text(), r.focused()), ("sales.\"Leads\"".to_string(), Focus::Editor));
    r.set_sql("");
    to_tree(&mut r);
    assert_eq!(filter(&r, "pg"), "sales.");
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "sales.orders");
    assert_eq!(asked(&r, "pg").len(), done);

    // Up from the first row goes to the list above, as without a filter.
    to_tree(&mut r);
    r.key(NamedKey::Home, NONE);
    assert_eq!(selected(&r, "pg").as_deref(), Some("sales"));
    r.key(NamedKey::ArrowUp, NONE);
    assert!(!r.sidebar().tree_focused);
}

/// Columns are found where their table was opened, and nowhere else are they asked for; the pane
/// says so while the filter looks at tables that were not. A found table stays folded over its
/// columns.
#[test]
fn columns_are_found_in_opened_tables() {
    const NOTE: &str = "Columns: only of tables you opened";
    let Some((mut r, done)) = shop() else { return };
    r.type_text("customer_id");
    let done = answer(&mut r, "pg", SHOP, done);
    assert_eq!(shown(&r, "pg"), Vec::<String>::new());
    assert_eq!(notes(&r, "pg"), [NOTE], "columns were not searched");
    assert!(asked(&r, "pg").iter().all(|q| !matches!(q, SchemaRequest::Columns { .. })));
    r.key(NamedKey::Escape, NONE);
    // Opened, a table's are.
    let public = id_of(&r, "pg", "public");
    r.select_in_tree("pg", public);
    r.key(NamedKey::ArrowRight, NONE);
    let orders = id_of(&r, "pg", "orders");
    r.select_in_tree("pg", orders);
    r.key(NamedKey::ArrowRight, NONE);
    answer(&mut r, "pg", SHOP, done);
    r.type_text("customer");
    let hits = ["public", "  Tables", "    customers", "    orders", "      customer_id"];
    assert_eq!(shown(&r, "pg"), hits);
    assert_eq!(selected(&r, "pg").as_deref(), Some("customers"), "a table before a column");
    assert_eq!(notes(&r, "pg"), [NOTE], "the other tables' were not searched");
    r.key(NamedKey::Escape, NONE);
    r.type_text("orders");
    assert_eq!(shown(&r, "pg")[2..4], ["    orders", "  Views"], "folded, though it was open");
    r.key(NamedKey::Escape, NONE);
    r.type_text("orders.cust");
    assert_eq!(shown(&r, "pg"), ["public", "  Tables", "    orders", "      customer_id"]);
}

/// Esc ends the filter with the cursor on its row, in sight, the nodes over it opened, and all
/// else open or folded as before; a second Esc does what it does without a filter. Nothing found,
/// the cursor goes back to where it was.
#[test]
fn escape_leaves_the_tree_as_it_was() {
    let fake = Fake {
        tables: |at| match at {
            "public" => (0..200).map(|i| format!("t{i:03}")).collect(),
            "sales" => vec!["leads".into(), "t150_old".into()],
            _ => Vec::new(),
        },
        ..SHOP
    };
    let Some(mut r) = Rig::builder().connections(PG).scripted() else { return };
    to_tree(&mut r);
    let done = answer(&mut r, "pg", fake, 0);
    let public = id_of(&r, "pg", "public");
    r.select_in_tree("pg", public);
    r.key(NamedKey::ArrowRight, NONE);
    let done = answer(&mut r, "pg", fake, done);
    let before = shown(&r, "pg");
    assert_eq!(before.len(), 205);

    // Nothing found: the cursor goes back, and nothing opened.
    r.type_text("nope");
    answer(&mut r, "pg", fake, done);
    assert_eq!((shown(&r, "pg").len(), selected(&r, "pg")), (0, None));
    r.key(NamedKey::Escape, NONE);
    assert_eq!((shown(&r, "pg"), selected(&r, "pg").as_deref()), (before.clone(), Some("public")));

    // Folding what is found folds nothing in the whole tree.
    r.type_text("t150");
    r.key(NamedKey::ArrowLeft, NONE);
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(shown(&r, "pg")[..3], ["public", "  Tables", "sales"]);
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(selected(&r, "pg").as_deref(), Some("t150"));
    r.key(NamedKey::Escape, NONE);
    assert_eq!((shown(&r, "pg"), selected(&r, "pg").as_deref()), (before.clone(), Some("t150")));
    at_row(&r, "pg", "t150");

    // In a schema that was folded: it opens for the row, and nothing else does.
    r.type_text("t150_");
    assert_eq!(selected(&r, "pg").as_deref(), Some("t150_old"));
    r.key(NamedKey::Escape, NONE);
    let mut opened = before;
    opened.extend(["  Tables", "    leads", "    t150_old"].map(String::from));
    assert_eq!((shown(&r, "pg"), selected(&r, "pg").as_deref()), (opened, Some("t150_old")));
    at_row(&r, "pg", "t150_old");

    // The next Esc cancels the run, as Esc in the sidebar does; the first did not.
    let tab = r.tab_id();
    r.set_sql("SELECT 1 AS n");
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL);
    r.start(tab);
    to_tree(&mut r);
    r.type_text("t1");
    let cancels = |r: &Rig| commands(&r.rec, "Cancel").len();
    r.key(NamedKey::Escape, NONE);
    assert_eq!((filter(&r, "pg"), cancels(&r)), ("", 0));
    r.key(NamedKey::Escape, NONE);
    assert_eq!(cancels(&r), 1);
}

/// The field: it hints at typing where the tree has something to open, a click puts the keys
/// there with a caret, what is typed or pasted shows in it, and its button empties it. A short
/// tree without schemas keeps the room for its rows until something is typed.
#[test]
fn the_field_is_clicked_into_and_emptied() {
    let Some((mut r, done)) = shop() else { return };
    r.focus(Focus::Editor);
    let middle = |b: Rect| (b.x + b.w / 2, b.y + b.h / 2);
    let [field, clear] = r.sidebar().schema_filter();
    assert!(!field.is_empty() && clear.is_empty(), "nothing to empty");
    let accent = |r: &Rig| {
        let (y, blue) = (field.y + field.h / 2, Theme::default().accent);
        (field.x + 20..field.right() - 20).any(|x| r.buf[(y as u32 * r.w + x as u32) as usize] == blue)
    };
    assert!(!accent(&r));
    let (x, y) = middle(field);
    r.click(x, y, MouseButton::Left);
    assert_eq!((r.focused(), r.sidebar().tree_focused), (Focus::Sidebar, true));
    assert!(accent(&r), "a caret");
    r.type_text("zeb");
    answer(&mut r, "pg", SHOP, done);
    assert_eq!(selected(&r, "pg").as_deref(), Some("zebra_crossings"));
    let [_, clear] = r.sidebar().schema_filter();
    let (x, y) = middle(clear);
    assert_eq!(r.rest_on(x, y).as_deref(), Some("Empty the filter (Esc)"));
    r.click(x, y, MouseButton::Left);
    assert_eq!((filter(&r, "pg"), selected(&r, "pg").as_deref()), ("", Some("zebra_crossings")));
    r.host.clipboard = Some("  sales.leads\nnot this".into());
    r.chord("v", M::CONTROL);
    assert_eq!((filter(&r, "pg"), selected(&r, "pg").as_deref()), ("sales.leads", Some("Leads")));

    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    to_tree(&mut r);
    answer(&mut r, "a", Fake { databases: &[], schemas: &[], tables: |_| vec!["orders".into(), "customers".into()] }, 0);
    let top = at_row(&r, "a", "Tables").1;
    assert!(r.sidebar().schema_filter()[0].is_empty(), "a short tree");
    r.type_text("cust");
    assert_eq!(shown(&r, "a"), ["Tables", "  customers"]);
    assert!(!r.sidebar().schema_filter()[0].is_empty() && at_row(&r, "a", "Tables").1 > top);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(at_row(&r, "a", "Tables").1, top);
}

/// Esc closes a filter that was asked for and left empty, and only the next one cancels the run;
/// one with text in it goes with its text at once.
#[test]
fn esc_closes_a_field_that_was_asked_for() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.set_sql("SELECT 1 AS n");
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL);
    r.start(tab);
    to_tree(&mut r);
    answer(&mut r, "a", Fake { databases: &[], schemas: &[], tables: |_| vec!["orders".into(), "customers".into()] }, 0);
    let ask = |r: &mut Rig| {
        super::command_palette::choose(r, "filter schema", "Filter the schema");
        r.draw();
        assert!(open(r), "the field shows");
    };
    fn open(r: &Rig) -> bool {
        !r.sidebar().schema_filter()[0].is_empty()
    }
    let cancels = |r: &Rig| commands(&r.rec, "Cancel").len();

    ask(&mut r);
    r.key(NamedKey::Escape, NONE);
    r.draw();
    assert_eq!((open(&r), cancels(&r)), (false, 0));

    ask(&mut r);
    r.type_text("cust");
    r.key(NamedKey::Escape, NONE);
    r.draw();
    assert_eq!((filter(&r, "a"), open(&r), cancels(&r)), ("", false, 0));

    r.key(NamedKey::Escape, NONE);
    assert_eq!(cancels(&r), 1);
}

/// Each connection has its own filter, which its tabs share as they share its tree; F5 keeps the
/// filter, the cursor and what was opened among what it found.
#[test]
fn a_filter_is_its_connections_and_outlasts_f5() {
    let Some(mut r) = Rig::builder().connections(&format!("{PG}{MY}")).scripted() else { return };
    // The tab's own database is asked for without its name.
    let web =
        Fake { databases: &["mysql", "web", "web_old"], schemas: &[], tables: |at| vec![if at.is_empty() { "w_orders" } else { "w_old_orders" }.to_string()] };
    to_tree(&mut r);
    let done = answer(&mut r, "pg", SHOP, 0);
    r.type_text("orders");
    let done = answer(&mut r, "pg", SHOP, done);
    r.key(NamedKey::ArrowRight, NONE);
    let done = answer(&mut r, "pg", SHOP, done);
    r.key(NamedKey::ArrowDown, NONE);
    let before = shown(&r, "pg");
    assert!(before.contains(&"      customer_id".to_string()));
    assert_eq!(selected(&r, "pg").as_deref(), Some("id"));
    r.key(NamedKey::F5, NONE);
    let done = answer(&mut r, "pg", SHOP, done);
    assert_eq!((filter(&r, "pg"), shown(&r, "pg"), selected(&r, "pg").as_deref()), ("orders", before.clone(), Some("id")));

    // Another connection's tab has its own tree and no filter yet. MySQL's databases are what
    // other servers call schemas: they all load for it but the server's own.
    r.chord("t", M::CONTROL);
    r.switch_to("Web");
    to_tree(&mut r);
    let asked_web = answer(&mut r, "my", web, 0);
    assert_eq!((filter(&r, "my"), shown(&r, "my")), ("", vec!["mysql".into(), "web".into(), "web_old".into()]));
    r.type_text("w_");
    answer(&mut r, "my", web, asked_web);
    assert_eq!(shown(&r, "my"), ["web", "  Tables", "    w_orders", "web_old", "  Tables", "    w_old_orders"]);
    assert_eq!(filter(&r, "pg"), "orders");
    r.chord("1", M::CONTROL);
    assert_eq!((r.tab().connection().id.as_str(), filter(&r, "pg")), ("pg", "orders"));
    assert_eq!(shown(&r, "pg"), before);
    assert_eq!(asked(&r, "pg").len(), done, "coming back asks for nothing");
}

/// On SQL Server the filter looks through the schemas of the database the tab works in and says
/// how many databases it did not look through; one the user opens, or `USE`s, it does.
#[test]
fn other_databases_are_searched_once_opened() {
    let Some(mut r) = Rig::builder().connections(MS).scripted() else { return };
    to_tree(&mut r);
    let done = answer(&mut r, "ms", ERP, 0);
    r.type_text("log");
    let done = answer(&mut r, "ms", ERP, done);
    assert_eq!(shown(&r, "ms"), ["erp", "  dbo", "    Tables", "      dbo_log"]);
    assert_eq!(notes(&r, "ms"), ["Not searched: 2 databases not opened", "Columns: only of tables you opened"]);
    let tab = r.tab_id();
    r.tab_event(
        tab,
        TabEvent::Connected(kvero_engine::SessionInfo {
            engine: Server::Mssql,
            server_version: None,
            database: Some("archive".into()),
            schema: None,
            tls: false,
            legacy_tls: false,
            signed_in: None,
        }),
    );
    answer(&mut r, "ms", ERP, done);
    assert_eq!(notes(&r, "ms")[0], "Not searched: 1 database not opened");
    assert_eq!(shown(&r, "ms")[..4], ["archive", "  dbo", "    Tables", "      archive_log"]);
}

/// A database with very many schemas is not asked for all of them: the default one is searched,
/// and the pane says how many were not.
#[test]
fn very_many_schemas_are_not_all_loaded() {
    let Some(mut r) = Rig::builder().connections(PG).scripted() else { return };
    to_tree(&mut r);
    let request = asked(&r, "pg")[0].clone();
    let names = (0..300).map(|i| format!("tenant_{i:03}")).chain(["public".to_string()]).collect();
    r.event(Event::Schema { connection: "pg".into(), request, result: Ok(SchemaPart::Schemas(names)) });
    r.type_text("orders");
    answer(&mut r, "pg", SHOP, 1);
    assert_eq!(asked(&r, "pg").len(), 3, "the top level, public's tables and its routines");
    assert_eq!(notes(&r, "pg")[0], "Not searched: 300 schemas not opened");
    assert_eq!(shown(&r, "pg")[0], "public");
}

/// The tree of an Azure Monitor Logs target filters as the others do.
#[test]
fn a_kql_tabs_tree_filters() {
    let Some(mut r) = Rig::builder().connections(LOGS).scripted() else { return };
    to_tree(&mut r);
    let done = answer(&mut r, "logs", TELEMETRY, 0);
    r.type_text("depend");
    answer(&mut r, "logs", TELEMETRY, done);
    assert_eq!(shown(&r, "logs"), ["Application Insights", "  Tables", "    dependencies"]);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "dependencies");
}

/// A table shown in the tree from elsewhere: the levels over it load, it is open to its columns
/// and under the cursor, a filter that hides it goes and one that shows it stays, and the sidebar and
/// the pane open for it. A table that is not there moves nothing.
#[test]
fn a_table_is_shown_in_the_tree() {
    let Some((mut r, done)) = shop() else { return };
    let sales = SchemaPath::new(None, Some("sales"));
    let head = r.sidebar().schema_header();
    r.click(head.x + 40, head.y + head.h / 2, MouseButton::Left);
    assert!(r.sidebar().schema_folded());
    r.chord("b", M::CONTROL);
    assert_eq!(r.focused(), Focus::Editor);
    r.show_in_tree(&sales, "orders");
    let done = answer(&mut r, "pg", SHOP, done);
    assert!(!r.sidebar().schema_folded() && r.sidebar().tree_focused && r.focused() == Focus::Sidebar);
    let rows = shown(&r, "pg");
    assert_eq!(rows[3..8], ["sales", "  Tables", "    Leads", "    orders", "      id"], "open to its columns: {rows:?}");
    assert_eq!(selected(&r, "pg").as_deref(), Some("orders"));
    at_row(&r, "pg", "orders");

    // One the filter hides, one it shows, one that is not there.
    r.type_text("zebra");
    let done = answer(&mut r, "pg", SHOP, done);
    r.show_in_tree(&sales, "Leads");
    assert_eq!((filter(&r, "pg"), selected(&r, "pg").as_deref()), ("", Some("Leads")));
    r.type_text("e");
    r.show_in_tree(&sales, "sales_regions");
    assert_eq!((filter(&r, "pg"), selected(&r, "pg").as_deref()), ("e", Some("sales_regions")));
    r.show_in_tree(&sales, "nothing_like_it");
    assert_eq!((filter(&r, "pg"), selected(&r, "pg").as_deref()), ("e", Some("sales_regions")));
    // Without a schema it is the default one's.
    r.show_in_tree(&SchemaPath::new(None, None), "orders");
    let tree = &schema(&r, "pg").tree;
    assert_eq!(schema(&r, "pg").insert_text(tree.selected().unwrap(), &SchemaPath::default()).as_deref(), Some("orders"));
    let more: Vec<_> = asked(&r, "pg").split_off(done);
    assert!(more.iter().all(|q| !matches!(q, SchemaRequest::Tables { .. } | SchemaRequest::Schemas { .. })), "no other level: {more:?}");
}

/// Images of the filter, for a person to look at.
#[test]
#[ignore = "writes images to look at"]
fn schema_filter_snapshots() {
    let many: fn(&str) -> Vec<String> = |at| match at {
        "public" => (0..120)
            .map(|i| format!("{}_{i:03}", ["customer", "order", "invoice", "stock_level"][i % 4]))
            .chain(["zebra_crossings".into(), "open_orders*".into()])
            .collect(),
        "sales" => (SHOP.tables)("sales"),
        _ => Vec::new(),
    };
    let fake = Fake { tables: many, ..SHOP };
    for (name, theme, scale, (w, h)) in
        [("dark", Theme::default(), 1.0, (1280, 800)), ("light", Theme::of(LATTE), 2.0, (1280, 800)), ("small", Theme::default(), 1.0, (480, 300))]
    {
        let Some(mut r) = Rig::builder().connections(PG).theme(theme.clone(), scale).window(w, h).scripted() else { return };
        to_tree(&mut r);
        let done = answer(&mut r, "pg", fake, 0);
        r.snap(&format!("schema-filter-empty-{name}"));
        let [field, _] = r.sidebar().schema_filter();
        if !field.is_empty() {
            r.click(field.x + field.w / 2, field.y + field.h / 2, MouseButton::Left);
            r.snap(&format!("schema-filter-asked-{name}"));
        }
        r.type_text("ord");
        r.snap(&format!("schema-filter-loading-{name}"));
        let done = answer(&mut r, "pg", fake, done);
        r.snap(&format!("schema-filter-hits-{name}"));
        r.key(NamedKey::ArrowRight, NONE);
        answer(&mut r, "pg", fake, done);
        r.snap(&format!("schema-filter-opened-{name}"));
        r.type_text("zz");
        r.snap(&format!("schema-filter-none-{name}"));
        let Some(mut r) = Rig::builder().connections(MS).theme(theme.clone(), scale).window(w, h).scripted() else { return };
        to_tree(&mut r);
        let done = answer(&mut r, "ms", ERP, 0);
        r.type_text("log");
        answer(&mut r, "ms", ERP, done);
        r.snap(&format!("schema-filter-databases-{name}"));
        let Some(mut r) = Rig::builder().connections(LOGS).theme(theme, scale).window(w, h).scripted() else { return };
        to_tree(&mut r);
        let done = answer(&mut r, "logs", TELEMETRY, 0);
        r.type_text("e");
        answer(&mut r, "logs", TELEMETRY, done);
        r.snap(&format!("schema-filter-kql-{name}"));
    }
}
