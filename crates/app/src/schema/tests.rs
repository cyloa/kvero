use super::*;
use kvero_core::driver::{ColumnKind, Engine, Stage};

fn conn(engine: Engine, db: Option<&str>) -> Connection {
    let mut c = Connection::new(engine);
    c.database = db.map(str::to_string);
    c
}

/// A session that works in database `db` after `USE` (`None`: the profile's).
fn in_db(db: Option<&str>) -> SchemaPath {
    SchemaPath::new(db, None)
}

fn ready(s: &ConnSchema) -> bool {
    matches!(s.tree.top(), Children::Loaded(_))
}

/// The top level loads once, a node's level comes from the cache when it is there, a
/// failure shows on its node, and names are qualified only as far as needed.
#[test]
fn levels_fill_from_the_cache_and_requests() {
    let mut s = ConnSchema::new(&conn(Engine::Mssql, Some("erp")));
    assert_eq!(s.load_roots(), Some(SchemaRequest::Databases));
    assert_eq!(s.load_roots(), None, "on its way");
    s.apply(&SchemaRequest::Databases, &Ok(SchemaPart::Databases(vec!["erp".into(), "archive".into()])));
    assert!(ready(&s));
    assert_eq!(s.tree.shown(), [(0, "erp".into()), (0, "archive".into())]);
    let erp = s.tree.roots()[0].id;
    let archive = s.tree.roots()[1].id;
    // The current database's schemas are the cache's `None`, shared with completion.
    s.tree.expand(erp);
    assert_eq!(s.expand(erp), [SchemaRequest::Schemas { database: None }]);
    s.apply(&SchemaRequest::Schemas { database: None }, &Ok(SchemaPart::Schemas(vec!["dbo".into(), "sales".into()])));
    s.tree.expand(archive);
    assert_eq!(s.expand(archive), [SchemaRequest::Schemas { database: Some("archive".into()) }]);
    let e = DbError::new(Stage::Schema, "permission denied");
    s.apply(&SchemaRequest::Schemas { database: Some("archive".into()) }, &Err(e));
    assert!(s.tree.shown().iter().any(|(_, l)| l == "permission denied"));

    // Tables of dbo, then the same level for another node comes from the cache.
    let dbo = s.items.iter().find(|(_, it)| matches!(it, Item::Schema { name, .. } if name == "dbo")).map(|(id, _)| *id).unwrap();
    let path = SchemaPath::new(None, Some("dbo"));
    s.tree.expand(dbo);
    assert_eq!(s.expand(dbo), [SchemaRequest::Tables { path: path.clone() }, SchemaRequest::Routines { path: path.clone() }]);
    let tables = vec![TableInfo::new("Order Lines", TableKind::Table), TableInfo::new("v", TableKind::View)];
    s.apply(&SchemaRequest::Tables { path: path.clone() }, &Ok(SchemaPart::Tables(tables)));
    assert!(s.items.values().all(|it| !matches!(it, Item::Table { .. })), "the schema waits for its routines too");
    s.apply(&SchemaRequest::Routines { path: path.clone() }, &Ok(SchemaPart::Routines(vec![])));
    let lines = s.items.iter().find(|(_, it)| matches!(it, Item::Table { info, .. } if info.name == "Order Lines")).map(|(id, _)| *id).unwrap();
    assert_eq!(s.insert_text(lines, &in_db(None)).as_deref(), Some("[Order Lines]"));
    assert_eq!(s.first_rows(lines).map(|f| f.1).as_deref(), Some("SELECT TOP 100 *\nFROM [Order Lines];"));
    // B33: completion in a tab after `USE archive` does not change how the tree names tables:
    // a path's `None` is the profile's database, and each name goes by the session that runs
    // it. The qualification rules themselves are core's (`kvero_core::schema::sql_name`).
    s.cache.set_default_database(Some("archive".into()));
    let archive_orders = SchemaPath::new(Some("archive"), Some("dbo"));
    let erp_orders = SchemaPath::new(None, Some("dbo"));
    assert_eq!(s.sql_name(&archive_orders, "orders", &in_db(None)), "archive.dbo.orders", "a new tab starts in erp");
    assert_eq!(s.sql_name(&erp_orders, "orders", &in_db(Some("archive"))), "erp.dbo.orders", "inserted in the USE archive tab");
    let mut my = ConnSchema::new(&conn(Engine::Mysql, Some("erp")));
    my.cache.set_default_database(Some("archive".into()));
    assert_eq!(my.sql_name(&SchemaPath::new(Some("archive"), None), "orders", &in_db(None)), "archive.orders");
    assert_eq!(my.sql_name(&SchemaPath::new(None, None), "orders", &in_db(Some("archive"))), "erp.orders");

    // Columns with their type and key marks.
    s.tree.expand(lines);
    let reqs = s.expand(lines);
    assert_eq!(reqs.len(), 2, "columns, then indexes and triggers");
    let col = |n: &str, key| ColumnInfo {
        name: n.into(),
        type_name: "int".into(),
        kind: ColumnKind::Integer,
        nullable: key == KeyKind::None,
        key,
        description: None,
    };
    let note = ColumnInfo {
        description: Some("What the clerk wrote about the line, if anything; it is printed on the invoice.".into()),
        ..col("note", KeyKind::None)
    };
    s.apply(&reqs[0], &Ok(SchemaPart::Columns(vec![col("id", KeyKind::Primary), note])));
    // The table's second level failed (no permission, say): the columns show without headings.
    s.apply(&reqs[1], &Err(DbError::new(Stage::Schema, "permission denied")));
    let id_node = s.items.iter().find(|(_, it)| matches!(it, Item::Column { info, .. } if info.name == "id")).map(|(id, _)| *id).unwrap();
    let id_col = s.tree.node(id_node).unwrap();
    assert_eq!((id_col.detail.as_str(), id_col.icon), ("int", Some(Icon::Key)));
    // A column's description shows on hover, under its name and type, folded into lines a
    // tooltip has room for; a column without one has no tooltip.
    let note_node = s.items.iter().find(|(_, it)| matches!(it, Item::Column { info, .. } if info.name == "note")).map(|(id, _)| *id).unwrap();
    assert_eq!(s.tip(note_node).as_deref(), Some("note · int\nWhat the clerk wrote about the line, if anything; it is printed\non the invoice."));
    assert_eq!(s.tip(id_node), None);

    // Switching the session database only changes the root marks: expanded children,
    // failed loads and the selected column all stay in place.
    s.tree.select(id_node, std::time::Instant::now());
    let shown = s.tree.shown();
    s.set_session_database(Some("archive".into()));
    assert_eq!(s.tree.node(erp).unwrap().detail, "database");
    assert_eq!(s.tree.node(archive).unwrap().detail, "database · current");
    assert_eq!(s.tree.shown(), shown);
    assert_eq!(s.tree.selected(), Some(id_node));
    s.set_session_database(Some("ERP".into()));
    assert_eq!(s.tree.node(erp).unwrap().detail, "database · current");
    assert_eq!(s.tree.node(archive).unwrap().detail, "database");
    assert_eq!(s.tree.shown(), shown);
    assert_eq!(s.tree.selected(), Some(id_node));

    // F5 forgets it all and asks for the top again; an answer that was on its way from
    // before is dropped, the one after F5 is taken.
    let sales = s.items.iter().find(|(_, it)| matches!(it, Item::Schema { name, .. } if name == "sales")).map(|(id, _)| *id).unwrap();
    let sales_path = SchemaPath::new(None, Some("sales"));
    s.tree.expand(sales);
    assert_eq!(s.expand(sales)[0], SchemaRequest::Tables { path: sales_path.clone() });
    assert_eq!(s.refresh(), Some(SchemaRequest::Databases));
    assert_eq!(s.tree.top(), &Children::Loading);
    assert!(s.tree.is_empty());
    let old = SchemaPart::Tables(vec![]);
    s.apply(&SchemaRequest::Tables { path: sales_path.clone() }, &Ok(old));
    assert_eq!(s.cache.tables(&sales_path), Lookup::Missing, "the answer from before F5 is dropped");
    s.apply(&SchemaRequest::Databases, &Ok(SchemaPart::Databases(vec!["erp".into()])));
    assert!(ready(&s));
}

/// F5 while the top level is on its way asks for it again: the answer from before comes
/// first and is dropped, also when it failed, and the one after F5 fills the tree.
#[test]
fn f5_while_the_top_level_loads_takes_the_answer_after_it() {
    let mut s = ConnSchema::new(&conn(Engine::Mysql, Some("erp")));
    assert_eq!(s.load_roots(), Some(SchemaRequest::Databases));
    assert_eq!(s.refresh(), Some(SchemaRequest::Databases));
    assert_eq!(s.refresh(), Some(SchemaRequest::Databases));
    s.apply(&SchemaRequest::Databases, &Err(DbError::new(Stage::Schema, "from before")));
    assert_eq!(s.tree.top(), &Children::Loading, "a failure from before F5 is dropped");
    s.apply(&SchemaRequest::Databases, &Ok(SchemaPart::Databases(vec!["old".into()])));
    assert_eq!(s.tree.top(), &Children::Loading);
    assert_eq!(s.cache.databases(), Lookup::Loading);
    assert!(s.want_for_completion(vec![SchemaRequest::Databases]).is_empty(), "still on its way");
    s.apply(&SchemaRequest::Databases, &Ok(SchemaPart::Databases(vec!["erp".into()])));
    assert!(ready(&s));
    assert_eq!(s.tree.shown(), [(0, "erp".into())]);
}

/// Completion may load the top level before the tree is used: the tree takes it then.
#[test]
fn completion_loads_fill_the_tree() {
    let mut s = ConnSchema::new(&conn(Engine::Sqlite, Some("/x.sqlite")));
    let req = s.root_request();
    assert_eq!(s.want_for_completion(vec![req.clone()]), std::slice::from_ref(&req));
    assert!(s.want_for_completion(vec![req.clone()]).is_empty(), "loading already");
    let tables = vec![TableInfo::new("orders", TableKind::Table)];
    s.apply(&req, &Ok(SchemaPart::Tables(tables)));
    assert!(ready(&s));
    assert_eq!(s.tree.shown(), [(0, "Tables".into()), (1, "orders".into())]);
    assert_eq!(s.load_roots(), None);
    let orders = s.items.iter().find(|(_, it)| matches!(it, Item::Table { info, .. } if info.name == "orders")).map(|(id, _)| *id).unwrap();
    assert_eq!(s.first_rows(orders).map(|f| f.1).as_deref(), Some("SELECT *\nFROM orders\nLIMIT 100;"));
}

fn routine(name: &str, kind: RoutineKind, arguments: Option<&str>) -> RoutineInfo {
    RoutineInfo { name: name.into(), kind, arguments: arguments.map(str::to_string) }
}

/// A schema's objects by kind in the design's order (Tables, Views, Procedures, Functions),
/// SQL Server's table-valued functions among the functions; under a table its columns, then
/// Indexes and Triggers. Kinds with nothing have no heading, and overloads show their
/// arguments. The database's Query Store stands after its schemas.
#[test]
fn routines_indexes_and_triggers_get_headings() {
    let mut s = ConnSchema::new(&conn(Engine::Mssql, Some("erp")));
    assert_eq!(s.load_roots(), Some(SchemaRequest::Databases));
    s.apply(&SchemaRequest::Databases, &Ok(SchemaPart::Databases(vec!["erp".into()])));
    let erp = s.tree.roots()[0].id;
    s.tree.expand(erp);
    let _ = s.expand(erp);
    s.apply(&SchemaRequest::Schemas { database: None }, &Ok(SchemaPart::Schemas(vec!["dbo".into()])));
    let dbo = s.tree.node(erp).map(|n| match &n.children {
        Children::Loaded(k) => k[0].id,
        _ => panic!("no schemas"),
    });
    let dbo = dbo.unwrap();
    s.tree.expand(dbo);
    let reqs = s.expand(dbo);
    // The routines first: the node waits for the tables still.
    let routines = vec![routine("usp_close_month", RoutineKind::Procedure, None), routine("vat", RoutineKind::Function, None)];
    s.apply(&reqs[1], &Ok(SchemaPart::Routines(routines)));
    assert!(matches!(s.tree.node(dbo).unwrap().children, Children::Loading));
    let tables = vec![TableInfo::new("orders", TableKind::Table), TableInfo::new("open_orders", TableKind::Function)];
    s.apply(&reqs[0], &Ok(SchemaPart::Tables(tables)));
    let shown: Vec<String> = s.tree.shown().into_iter().map(|(_, l)| l).collect();
    assert_eq!(shown, ["erp", "dbo", "Tables", "orders", "Procedures", "usp_close_month", "Functions", "open_orders", "vat", "Query Store"]);
    let open_orders = s.items.iter().find(|(_, it)| matches!(it, Item::Table { info, .. } if info.name == "open_orders")).map(|(id, _)| *id).unwrap();
    assert_eq!(s.first_rows(open_orders), None, "a function takes arguments");
    let close = s.items.iter().find(|(_, it)| matches!(it, Item::Routine { .. })).map(|(id, _)| *id).unwrap();
    assert!(s.insert_text(close, &in_db(None)).is_some());

    // Under a table: the columns, then the headings, once both levels are here.
    let orders = s.items.iter().find(|(_, it)| matches!(it, Item::Table { info, .. } if info.name == "orders")).map(|(id, _)| *id).unwrap();
    s.tree.expand(orders);
    let reqs = s.expand(orders);
    let col = ColumnInfo { name: "id".into(), type_name: "int".into(), kind: ColumnKind::Integer, nullable: false, key: KeyKind::Primary, description: None };
    s.apply(&reqs[0], &Ok(SchemaPart::Columns(vec![col])));
    let ix = |name: &str, cols: &[&str], clustered| IndexInfo {
        name: name.into(),
        parts: cols.iter().map(|c| IndexPart::Column(c.to_string())).collect(),
        unique: false,
        primary: clustered,
        partial: false,
        clustered,
        predicate: None,
    };
    let objects = kvero_core::schema::TableObjects {
        indexes: vec![ix("PK_orders", &["id"], true), ix("ix_orders_created_at", &["created_at", "id"], false)],
        triggers: vec![TriggerInfo { name: "orders_audit".into(), fires: "after insert, update".into() }],
    };
    s.apply(&reqs[1], &Ok(SchemaPart::TableObjects(objects)));
    let kids = match &s.tree.node(orders).unwrap().children {
        Children::Loaded(k) => k.clone(),
        other => panic!("{other:?}"),
    };
    let rows: Vec<(&str, &str)> = kids.iter().map(|n| (n.label.as_str(), n.detail.as_str())).collect();
    assert_eq!(rows, [("id", "int"), ("Indexes", "2"), ("Triggers", "1")]);
    let Children::Loaded(ixs) = &kids[1].children else { panic!() };
    let rows: Vec<(&str, &str, Option<Icon>)> = ixs.iter().map(|n| (n.label.as_str(), n.detail.as_str(), n.icon)).collect();
    assert_eq!(rows, [("PK_orders", "clustered", Some(Icon::Index)), ("ix_orders_created_at", "created_at, id", Some(Icon::Index))]);
    let Children::Loaded(trs) = &kids[2].children else { panic!() };
    assert_eq!((trs[0].label.as_str(), trs[0].detail.as_str(), trs[0].icon), ("orders_audit", "after insert, update", Some(Icon::Trigger)));

    // PostgreSQL: overloads show their arguments; a function alone does not.
    let mut pg = ConnSchema::new(&conn(Engine::Postgres, None));
    let _ = pg.load_roots();
    pg.apply(&SchemaRequest::Schemas { database: None }, &Ok(SchemaPart::Schemas(vec!["public".into()])));
    let public = pg.tree.roots()[0].id;
    pg.tree.expand(public);
    let reqs = pg.expand(public);
    pg.apply(&reqs[0], &Ok(SchemaPart::Tables(vec![])));
    let routines = vec![
        routine("touch", RoutineKind::Function, Some("")),
        routine("vat", RoutineKind::Function, Some("x numeric")),
        routine("vat", RoutineKind::Function, Some("x numeric, rate numeric")),
    ];
    pg.apply(&reqs[1], &Ok(SchemaPart::Routines(routines)));
    let Children::Loaded(heads) = &pg.tree.node(public).unwrap().children else { panic!() };
    assert_eq!(heads.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(), ["Functions"]);
    let Children::Loaded(fns) = &heads[0].children else { panic!() };
    let rows: Vec<(&str, &str)> = fns.iter().map(|n| (n.label.as_str(), n.detail.as_str())).collect();
    assert_eq!(rows, [("touch", ""), ("vat", "x numeric"), ("vat", "x numeric, rate numeric")]);

    // SQLite has no routines: a table list is the whole level.
    let mut lite = ConnSchema::new(&conn(Engine::Sqlite, Some("/x.sqlite")));
    let main = lite.node(Item::Schema { database: None, name: "main".into() }).id;
    assert_eq!(lite.expand(main), [SchemaRequest::Tables { path: SchemaPath::new(None, Some("main")) }]);
}

/// The level a node's children come from failed: the node says why at once, also while the
/// other level is still on its way, and that one's answer later changes nothing in the tree.
#[test]
fn a_failed_first_level_fails_the_node() {
    let mut s = ConnSchema::new(&conn(Engine::Mysql, Some("erp")));
    let _ = s.load_roots();
    s.apply(&SchemaRequest::Databases, &Ok(SchemaPart::Databases(vec!["erp".into()])));
    let erp = s.tree.roots()[0].id;
    s.tree.expand(erp);
    let reqs = s.expand(erp);
    assert_eq!(reqs.len(), 2);
    s.apply(&reqs[0], &Err(DbError::new(Stage::Schema, "no access")));
    assert!(s.tree.shown().iter().any(|(_, l)| l == "no access"));
    s.apply(&reqs[1], &Ok(SchemaPart::Routines(vec![routine("p", RoutineKind::Procedure, None)])));
    assert!(s.tree.shown().iter().any(|(_, l)| l == "no access"));
    assert!(!s.tree.shown().iter().any(|(_, l)| l == "p"));
}

/// An Azure Monitor Logs workspace's group (PLAN-APPINSIGHTS section 6, "Tables with data"):
/// the tables with data first, the most first, each with its volume, then all tables folded
/// away; the group says "group". Where `Usage` failed the tables come as on other engines,
/// after a note; an App Insights resource's tables, which have no volume, as on other engines.
#[test]
fn a_workspace_group_puts_the_tables_with_data_first() {
    let group = |tables: Vec<TableInfo>| {
        let mut s = ConnSchema::new(&conn(Engine::AzureLogs, None));
        assert_eq!(s.load_roots(), Some(SchemaRequest::Schemas { database: None }));
        s.apply(&SchemaRequest::Schemas { database: None }, &Ok(SchemaPart::Schemas(vec!["kvero-logs".into()])));
        let g = s.tree.roots()[0].id;
        assert_eq!(s.tree.node(g).unwrap().detail, "group");
        s.tree.expand(g);
        let reqs = s.expand(g);
        assert_eq!(reqs, [SchemaRequest::Tables { path: SchemaPath::new(None, Some("kvero-logs")) }], "no routines level");
        s.apply(&reqs[0], &Ok(SchemaPart::Tables(tables)));
        s
    };
    let t = |name: &str, recent: Recent| TableInfo { recent, ..TableInfo::new(name, TableKind::Table) };
    let mb = |m: f64| Recent::Bytes((m * 1e6) as u64);
    let s = group(vec![
        t("AppDependencies", mb(1.428756)),
        TableInfo {
            time_column: Some("TimeGenerated".into()),
            description: Some("Requests received by the application, one for each HTTP request.".into()),
            ..t("AppRequests", mb(1.436945))
        },
        t("AppTraces", mb(0.359679)),
        t("Heartbeat", Recent::Nothing),
        TableInfo::new("my_function", TableKind::Function),
    ]);
    let rows: Vec<(usize, String)> = s.tree.shown();
    let want: Vec<(usize, &str)> = vec![
        (0, "kvero-logs"),
        (1, "Tables with data"),
        (2, "AppRequests"),
        (2, "AppDependencies"),
        (2, "AppTraces"),
        (1, "All tables"),
        (1, "Functions"),
        (2, "my_function"),
    ];
    assert_eq!(rows.iter().map(|(d, l)| (*d, l.as_str())).collect::<Vec<_>>(), want, "All tables is folded");
    let g = s.tree.roots()[0].id;
    let Children::Loaded(heads) = &s.tree.node(g).unwrap().children else { panic!() };
    let Children::Loaded(with) = &heads[0].children else { panic!() };
    assert_eq!(with.iter().map(|n| n.detail.as_str()).collect::<Vec<_>>(), ["1.4 MB", "1.4 MB", "0.36 MB"]);
    assert_eq!((heads[1].detail.as_str(), heads[1].expanded), ("4", false), "every table, folded");
    let app_requests = with[0].id;
    assert_eq!(s.insert_text(app_requests, &SchemaPath::default()).as_deref(), Some("AppRequests"));
    // The latest rows of a table with a time column, the first of one without.
    let (label, query) = s.first_rows(app_requests).unwrap();
    assert_eq!((label, query.as_str()), ("Latest 100 rows", "AppRequests\n| top 100 by TimeGenerated desc"));
    assert_eq!(s.first_rows(with[1].id), Some(("First 100 rows", "AppDependencies\n| take 100".to_string())));
    // The description on hover, under the name, folded; none for a table without one.
    assert_eq!(s.tip(app_requests).as_deref(), Some("AppRequests\nRequests received by the application, one for each HTTP request."));
    assert_eq!(s.tip(with[1].id), None);

    // Usage answered, but none of the group's tables had data: all of them, open, after a note.
    let s = group(vec![t("Heartbeat", Recent::Nothing), t("Usage", Recent::Nothing)]);
    let rows: Vec<String> = s.tree.shown().into_iter().map(|(_, l)| l).collect();
    assert_eq!(rows, ["kvero-logs", NO_DATA, "All tables", "Heartbeat", "Usage"]);

    // Usage failed: the tables as before, after a note that says so, which inserts nothing.
    let s = group(vec![t("AppRequests", Recent::Unread), t("Heartbeat", Recent::Unread)]);
    let rows: Vec<String> = s.tree.shown().into_iter().map(|(_, l)| l).collect();
    assert_eq!(rows, ["kvero-logs", USAGE_UNREAD, "Tables", "AppRequests", "Heartbeat"]);
    let note = s.items.iter().find(|(_, it)| matches!(it, Item::Note { .. })).map(|(id, _)| *id).unwrap();
    assert_eq!(s.insert_text(note, &SchemaPath::default()), None);

    // App Insights: no volumes at all, so the usual Tables heading and no note.
    let s = group(vec![TableInfo::new("requests", TableKind::Table), TableInfo::new("traces", TableKind::Table)]);
    let rows: Vec<String> = s.tree.shown().into_iter().map(|(_, l)| l).collect();
    assert_eq!(rows, ["kvero-logs", "Tables", "requests", "traces"]);
}

/// F5 puts the cursor back on the column or index it was on, not on the one of the same name in
/// another schema's table of the same name, whichever table's level comes back first.
#[test]
fn f5_puts_the_cursor_back_in_its_own_table() {
    let col = ColumnInfo { name: "id".into(), type_name: "int".into(), kind: ColumnKind::Integer, nullable: false, key: KeyKind::Primary, description: None };
    let ix = IndexInfo {
        name: "orders_pkey".into(),
        parts: vec![IndexPart::Column("id".into())],
        unique: true,
        primary: true,
        partial: false,
        clustered: false,
        predicate: None,
    };
    // Answers what is asked, then what the answers ask for, in the order asked: `archive`'s
    // levels before `sales`'.
    let answer = |s: &mut ConnSchema, mut reqs: Vec<SchemaRequest>| {
        while !reqs.is_empty() {
            for req in reqs {
                let part = match &req {
                    SchemaRequest::Schemas { .. } => SchemaPart::Schemas(vec!["archive".into(), "sales".into()]),
                    SchemaRequest::Tables { .. } => SchemaPart::Tables(vec![TableInfo::new("orders", TableKind::Table)]),
                    SchemaRequest::Routines { .. } => SchemaPart::Routines(vec![]),
                    SchemaRequest::Columns { .. } => SchemaPart::Columns(vec![col.clone()]),
                    SchemaRequest::TableObjects { .. } => {
                        SchemaPart::TableObjects(kvero_core::schema::TableObjects { indexes: vec![ix.clone()], triggers: vec![] })
                    }
                    other => panic!("{other:?}"),
                };
                s.apply(&req, &Ok(part));
            }
            reqs = s.take_requests();
        }
    };
    let schema =
        |s: &ConnSchema, name: &str| s.items.iter().find(|(_, it)| matches!(it, Item::Schema { name: n, .. } if n == name)).map(|(id, _)| *id).unwrap();
    let table = |s: &ConnSchema, schema: &str| {
        s.items.iter().find(|(_, it)| matches!(it, Item::Table { path, .. } if path.schema.as_deref() == Some(schema))).map(|(id, _)| *id).unwrap()
    };
    // The table's column, or the index under its Indexes heading.
    let under = |s: &ConnSchema, table: u64, index: bool| {
        let Children::Loaded(kids) = &s.tree.node(table).unwrap().children else { panic!("the table is not filled") };
        if !index {
            return kids[0].id;
        }
        let Children::Loaded(ixs) = &kids[1].children else { panic!("no indexes") };
        ixs[0].id
    };
    for index in [false, true] {
        let mut s = ConnSchema::new(&conn(Engine::Postgres, None));
        let roots = s.load_roots().into_iter().collect();
        answer(&mut s, roots);
        for name in ["archive", "sales"] {
            let id = schema(&s, name);
            s.tree.expand(id);
            let reqs = s.expand(id);
            answer(&mut s, reqs);
            let id = table(&s, name);
            s.tree.expand(id);
            let reqs = s.expand(id);
            answer(&mut s, reqs);
        }
        s.tree.select(under(&s, table(&s, "sales"), index), std::time::Instant::now());
        let reqs = s.refresh().into_iter().collect();
        answer(&mut s, reqs);
        assert_eq!(s.tree.selected(), Some(under(&s, table(&s, "sales"), index)), "index: {index}");
    }
}

/// Answers what `s` asked with `requests`, and what it asks on those answers, until it asks no
/// more: two schemas and the server's own, each with a table `orders` and one named after it. What
/// is in a table is asked for only where one is gone to, never for a filter: it fails the test.
fn answer_all(s: &mut ConnSchema, requests: Vec<SchemaRequest>) -> Vec<SchemaRequest> {
    let asked = answer_all_into_tables(s, requests);
    assert!(!asked.iter().any(in_a_table), "the filter asks for {asked:?}");
    asked
}

/// Whether `r` asks for what is in a table.
fn in_a_table(r: &SchemaRequest) -> bool {
    matches!(r, SchemaRequest::Columns { .. } | SchemaRequest::TableObjects { .. })
}

/// As [`answer_all`], a table's own levels among them.
fn answer_all_into_tables(s: &mut ConnSchema, mut requests: Vec<SchemaRequest>) -> Vec<SchemaRequest> {
    let mut asked = Vec::new();
    while !requests.is_empty() {
        for r in std::mem::take(&mut requests) {
            let part = match &r {
                SchemaRequest::Databases => SchemaPart::Databases(vec!["archive".into(), "erp".into()]),
                SchemaRequest::Schemas { .. } => SchemaPart::Schemas(vec!["dbo".into(), "sales".into(), "sys".into()]),
                SchemaRequest::Tables { path } => {
                    let own = format!("{}_log", path.schema.as_deref().unwrap_or("db"));
                    SchemaPart::Tables(vec![TableInfo::new("orders", TableKind::Table), TableInfo::new(&own, TableKind::Table)])
                }
                SchemaRequest::Routines { .. } => SchemaPart::Routines(Vec::new()),
                SchemaRequest::Columns { .. } => SchemaPart::Columns(Vec::new()),
                SchemaRequest::TableObjects { .. } => SchemaPart::TableObjects(Default::default()),
                other => panic!("nothing asks for {other:?}"),
            };
            s.apply(&r, &Ok(part));
            requests.extend(s.take_requests());
            asked.push(r);
        }
    }
    asked
}

fn cursor(s: &ConnSchema) -> Option<&str> {
    s.tree.selected().and_then(|id| s.tree.node(id)).map(|n| n.label.as_str())
}

/// A table wanted from elsewhere brings the levels over it, one after the other, and then has the
/// cursor; the other database stays as it is. One that is not there, or whose level failed, is
/// not looked for any more.
#[test]
fn a_wanted_table_brings_its_levels() {
    let mut s = ConnSchema::new(&conn(Engine::Mssql, Some("erp")));
    let first = s.show_table(&SchemaPath::new(None, Some("sales")), "sales_log");
    assert_eq!(first, [SchemaRequest::Databases]);
    let sales = SchemaPath::new(None, Some("sales"));
    let (inside, over): (Vec<_>, Vec<_>) = answer_all_into_tables(&mut s, first).into_iter().partition(in_a_table);
    assert_eq!(
        over,
        [
            SchemaRequest::Databases,
            SchemaRequest::Schemas { database: None },
            SchemaRequest::Tables { path: sales.clone() },
            SchemaRequest::Routines { path: sales.clone() },
        ]
    );
    assert_eq!(cursor(&s), Some("sales_log"));
    let columns = SchemaRequest::Columns { path: sales.clone(), table: "sales_log".into() };
    assert!(inside.contains(&columns), "it opens to its columns: {inside:?}");
    let top = |s: &ConnSchema| s.tree.shown().into_iter().filter(|(depth, _)| *depth < 2).map(|(_, l)| l).collect::<Vec<_>>();
    assert_eq!(top(&s), ["archive", "erp", "dbo", "sales", "sys", "Query Store"]);
    // The default schema's, in the other database.
    let other = SchemaPath::new(Some("archive"), None);
    let more = s.show_table(&other, "orders");
    answer_all_into_tables(&mut s, more);
    assert_eq!((cursor(&s), s.wanted.is_none()), (Some("orders"), true));
    let id = s.tree.selected().unwrap();
    assert_eq!(s.insert_text(id, &in_db(None)).as_deref(), Some("archive.dbo.orders"));
    // Not there.
    assert_eq!(s.show_table(&sales, "nothing"), []);
    assert_eq!((s.tree.selected(), s.wanted.is_none()), (Some(id), true));
    // Its level fails: the schema says why, and a later answer moves no cursor.
    let dbo = SchemaPath::new(None, Some("dbo"));
    let more = s.show_table(&dbo, "orders");
    assert_eq!(more[0], SchemaRequest::Tables { path: dbo });
    s.apply(&more[0], &Err(DbError::new(Stage::Schema, "permission denied")));
    assert!(s.wanted.is_none());
}

/// F5 keeps the filter with what was folded among its finds, and what it looks through loads
/// again, also a schema nobody opened.
#[test]
fn f5_keeps_the_filter() {
    let mut s = ConnSchema::new(&conn(Engine::Mssql, Some("erp")));
    let roots = s.load_roots().into_iter().collect();
    answer_all(&mut s, roots);
    s.tree.set_filter("orders");
    let more = s.filter_changed();
    answer_all(&mut s, more);
    let label = |s: &ConnSchema, text: &str| s.items.iter().find(|(id, _)| s.tree.node(**id).is_some_and(|n| n.label == text)).map(|(id, _)| *id).unwrap();
    let dbo = label(&s, "dbo");
    s.tree.select(dbo, Instant::now());
    s.tree.collapse(dbo);
    let before = s.tree.shown();
    assert_eq!(before.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(), ["erp", "dbo", "sales", "Tables", "orders"]);
    let again = s.refresh();
    let again = answer_all(&mut s, again.into_iter().collect());
    assert_eq!((s.tree.filter(), s.tree.shown()), ("orders", before));
    assert!(!again.iter().any(|r| matches!(r, SchemaRequest::Schemas { database: Some(_) })), "{again:?}");
    // Without it, what is over the cursor's row is open and nothing else.
    s.tree.set_filter("");
    assert_eq!(cursor(&s), Some("dbo"));
    assert_eq!(s.tree.shown().iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(), ["archive", "erp", "dbo", "sales", "sys", "Query Store"]);
}
