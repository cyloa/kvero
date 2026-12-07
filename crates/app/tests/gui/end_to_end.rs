//! The application through SSH against PostgreSQL, SQL Server and MySQL in Docker. Ignored: see
//! the header of `main.rs`.

use super::*;

/// The id of the shown node labelled `label` in `conn`'s tree.
fn node_id(r: &Rig, conn: &str, label: &str) -> u64 {
    fn find(nodes: &[kvero_ui::widgets::tree::Node], label: &str) -> Option<u64> {
        for n in nodes {
            if n.label == label {
                return Some(n.id);
            }
            if let kvero_ui::widgets::tree::Children::Loaded(k) = &n.children
                && let Some(id) = find(k, label)
            {
                return Some(id);
            }
        }
        None
    }
    find(schema(r, conn).tree.roots(), label).unwrap_or_else(|| panic!("no node {label} in {:?}", shown(r, conn)))
}

/// Expands the node `label` with the keyboard (cursor on it, →) and waits for its children.
fn expand(r: &mut Rig, pw: &[Reply<'_>], conn: &str, label: &str) -> Vec<String> {
    to_tree(r);
    let id = node_id(r, conn, label);
    r.select_in_tree(conn, id);
    r.key(NamedKey::ArrowRight, NONE);
    let c = conn.to_string();
    r.pump_answering(pw, label, Duration::from_secs(60), move |a| {
        !matches!(
            schema(a, &c).tree.node(id).map(|n| &n.children),
            Some(kvero_ui::widgets::tree::Children::Loading | kvero_ui::widgets::tree::Children::Unloaded)
        )
    });
    match &schema(r, conn).tree.node(id).unwrap().children {
        kvero_ui::widgets::tree::Children::Loaded(k) => k.iter().map(|n| n.label.clone()).collect(),
        other => panic!("{label}: {other:?}"),
    }
}

/// The tables in schema `name` of `conn`'s tree, after expanding it: they are listed under its
/// "Tables" heading.
fn tables_in(r: &mut Rig, pw: &[Reply<'_>], conn: &str, name: &str) -> Vec<String> {
    use kvero_ui::widgets::tree::Children;
    let kinds = expand(r, pw, conn, name);
    let id = node_id(r, conn, name);
    let Some(Children::Loaded(kids)) = schema(r, conn).tree.node(id).map(|n| &n.children) else { panic!("{name} is not loaded") };
    let Some(tables) = kids.iter().find(|n| n.label == "Tables") else { panic!("no Tables heading in {name}: {kinds:?}") };
    match &tables.children {
        Children::Loaded(k) => k.iter().map(|n| n.label.clone()).collect(),
        other => panic!("the tables of {name}: {other:?}"),
    }
}

/// The columns of table `table` in `conn`'s tree, after expanding it: its children before the
/// Indexes and Triggers headings.
fn columns_of(r: &mut Rig, pw: &[Reply<'_>], conn: &str, table: &str) -> Vec<String> {
    expand(r, pw, conn, table).into_iter().filter(|l| l != "Indexes" && l != "Triggers").collect()
}

/// Ctrl+Space at the end of `text`; waits until `want` is the first item and accepts it.
fn complete_to(r: &mut Rig, pw: &[Reply<'_>], text: &str, caret: usize, want: &str) -> String {
    r.focus(Focus::Editor);
    r.active_editor_mut().set_text(text);
    let p = r.tab().editor().field().pos_of(caret);
    r.active_editor_mut().field_mut().set_cursor(p);
    r.key(NamedKey::Space, M::CONTROL);
    let w = want.to_string();
    let deadline = Instant::now() + Duration::from_secs(60);
    while completion_labels(r).first().map(String::as_str) != Some(want) {
        assert!(Instant::now() < deadline, "no {want} in {:?}", completion_labels(r));
        let ww = w.clone();
        r.pump_answering(pw, want, Duration::from_secs(60), move |a| {
            a.tabs().active().editor().completion().is_some_and(|(i, _)| i.first().is_some_and(|x| x.label == ww))
                || a.notice().is_some_and(|n| n.contains("Nothing"))
        });
        if completion_labels(r).first().map(String::as_str) != Some(want) {
            r.key(NamedKey::Space, M::CONTROL);
        }
    }
    r.key(NamedKey::Enter, NONE);
    r.tab().editor().text()
}

/// Starts `sql`, cancels it with Esc once it runs, and checks that the cancel came quickly and
/// the session still works.
fn cancel_long(r: &mut Rig, pw: &[Reply<'_>], sql: &str) {
    let before = r.tab().run_id();
    r.active_editor_mut().set_text(sql);
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_answering(pw, "the long query to run", Duration::from_secs(60), move |a| {
        let t = a.tabs().active();
        t.run_id() != before && t.activity().running() && t.session_state() == TabState::Running
    });
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    r.key(NamedKey::Escape, NONE);
    r.pump_answering(pw, "the cancel", Duration::from_secs(20), |a| !a.tabs().active().busy());
    let took = t0.elapsed();
    assert!(r.tab().summary().unwrap().cancelled, "{sql}: {:?}", r.tab().messages().lines);
    assert!(took < Duration::from_secs(10), "cancelling {sql} took {took:?}");
    eprintln!("cancelled {sql:?} in {took:?}");
    run_through(r, pw, "SELECT 1");
}

/// The application driven through SSH against PostgreSQL, SQL Server and MySQL on shifted
/// ports: connecting from the switcher with the password asked and typed, the schema tree at
/// every level, completing a table and a column, running, cancelling, paging a large result,
/// pinning a result of two engines and joining them in Local.
#[test]
#[ignore = "needs Docker: an sshd, PostgreSQL 17, SQL Server 2022 and MySQL 8.4 (kvero-test-app-… containers)"]
fn end_to_end_through_ssh() {
    let rig = docker::Rig::start();
    let Some(mut r) = Rig::builder().connections(&rig.connections()).start() else { return };
    let pw: &[Reply] = &[Reply::Database("pg", docker::PG_PASSWORD), Reply::Database("ms", docker::MSSQL_PASSWORD), Reply::Database("my", docker::MY_PASSWORD)];
    let switch = |r: &mut Rig, name: &str, new_tab: bool| {
        r.chord("p", M::CONTROL);
        r.type_text(name);
        r.key(NamedKey::Enter, if new_tab { M::CONTROL } else { NONE });
        assert!(r.no_modal());
    };

    // PostgreSQL: the host key and the password are asked on the first run.
    switch(&mut r, "shop pg", false);
    assert_eq!(r.tab().connection().id, "pg");
    run_through(
        &mut r,
        pw,
        "CREATE TABLE e2e_orders (id int PRIMARY KEY, customer_id int NOT NULL, total numeric(10,2));\nINSERT INTO e2e_orders SELECT g, 10 + g % 3, g * 1.5 FROM generate_series(1, 5) g;\nSELECT * FROM e2e_orders ORDER BY id;",
    );
    assert_eq!(r.tab().results()[0].set.rows(), 5);
    assert!(r.status().iter().any(|s| s == "via jump"), "{:?}", r.status());
    r.key(NamedKey::F5, NONE);
    r.pump_answering(pw, "the schemas", Duration::from_secs(60), |a| matches!(schema(a, "pg").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    assert!(shown(&r, "pg").contains(&"public".to_string()), "{:?}", shown(&r, "pg"));
    assert!(tables_in(&mut r, pw, "pg", "public").contains(&"e2e_orders".to_string()));
    assert_eq!(columns_of(&mut r, pw, "pg", "e2e_orders"), ["id", "customer_id", "total"]);
    assert_eq!(complete_to(&mut r, pw, "SELECT * FROM e2e_ord", 21, "e2e_orders"), "SELECT * FROM e2e_orders");
    assert_eq!(complete_to(&mut r, pw, "SELECT o.cust FROM e2e_orders o", 13, "customer_id"), "SELECT o.customer_id FROM e2e_orders o");
    cancel_long(&mut r, pw, "SELECT pg_sleep(30)");
    // A large result pages in as the grid goes to its end.
    r.active_editor_mut().set_text("SELECT g, md5(g::text) AS h FROM generate_series(1, 30000) g");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_answering(pw, "the first page", Duration::from_secs(60), |a| a.tabs().active().session_state() == TabState::Paused);
    let first = r.tab().results()[0].set.rows();
    assert!(first < 30000, "{first}");
    r.focus(Focus::Results);
    let mut pages = 0;
    while r.tab().results()[0].set.state() != ResultState::Complete {
        r.key(NamedKey::End, M::CONTROL);
        r.pump_answering(pw, "a page", Duration::from_secs(30), |a| !a.tabs().active().fetch_pending());
        pages += 1;
        assert!(pages < 100);
    }
    assert_eq!(r.tab().results()[0].set.rows(), 30000);
    eprintln!("paged 30,000 rows in {pages} steps after a first page of {first}");
    // Pinned into Local.
    run_through(&mut r, pw, "SELECT * FROM e2e_orders");
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.top::<PinForm>().is_some());
    r.key(NamedKey::Enter, NONE);
    r.pump_answering(pw, "the PostgreSQL pin", Duration::from_secs(60), |a| a.pins().iter().any(|p| p.name == "e2e_orders"));

    // SQL Server, in a new tab.
    switch(&mut r, "erp sql", true);
    assert_eq!(r.tab().connection().id, "ms");
    run_through(
        &mut r,
        pw,
        "CREATE TABLE dbo.e2e_customers (id int PRIMARY KEY, name nvarchar(50) NOT NULL);\nINSERT INTO dbo.e2e_customers VALUES (10, N'Müller GmbH'), (11, N'Acme'), (12, N'O''Brien');\nSELECT id, name FROM dbo.e2e_customers ORDER BY id;",
    );
    assert_eq!(r.tab().results()[0].set.rows(), 3);
    r.key(NamedKey::F5, NONE);
    r.pump_answering(pw, "the databases", Duration::from_secs(60), |a| matches!(schema(a, "ms").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    assert!(expand(&mut r, pw, "ms", "master").contains(&"dbo".to_string()));
    assert!(tables_in(&mut r, pw, "ms", "dbo").contains(&"e2e_customers".to_string()));
    assert_eq!(columns_of(&mut r, pw, "ms", "e2e_customers"), ["id", "name"]);
    assert_eq!(complete_to(&mut r, pw, "SELECT * FROM e2e_cus", 21, "e2e_customers"), "SELECT * FROM e2e_customers");
    assert_eq!(complete_to(&mut r, pw, "SELECT c.na FROM e2e_customers c", 11, "name"), "SELECT c.name FROM e2e_customers c");
    cancel_long(&mut r, pw, "WAITFOR DELAY '00:00:30'");
    run_through(&mut r, pw, "SELECT id, name FROM dbo.e2e_customers");
    r.chord("P", M::CONTROL | M::SHIFT);
    let p = r.modal::<PinForm>();
    assert_eq!(p.name(), "e2e_customers");
    r.key(NamedKey::Enter, NONE);
    r.pump_answering(pw, "the SQL Server pin", Duration::from_secs(60), |a| a.pins().iter().any(|p| p.name == "e2e_customers"));

    // MySQL, in a new tab.
    switch(&mut r, "crm mysql", true);
    assert_eq!(r.tab().connection().id, "my");
    run_through(
        &mut r,
        pw,
        "CREATE TABLE e2e_notes (id int PRIMARY KEY, customer_id int, body text);\nINSERT INTO e2e_notes VALUES (1, 10, 'call back'), (2, 12, 'sent');\nSELECT * FROM e2e_notes;",
    );
    assert_eq!(r.tab().results()[0].set.rows(), 2);
    r.key(NamedKey::F5, NONE);
    r.pump_answering(pw, "the databases", Duration::from_secs(60), |a| matches!(schema(a, "my").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    assert!(tables_in(&mut r, pw, "my", "app").contains(&"e2e_notes".to_string()));
    assert_eq!(columns_of(&mut r, pw, "my", "e2e_notes"), ["id", "customer_id", "body"]);
    assert_eq!(complete_to(&mut r, pw, "SELECT * FROM e2e_no", 20, "e2e_notes"), "SELECT * FROM e2e_notes");
    assert_eq!(complete_to(&mut r, pw, "SELECT n.bo FROM e2e_notes n", 11, "body"), "SELECT n.body FROM e2e_notes n");
    cancel_long(&mut r, pw, "SELECT SLEEP(30)");

    // Local joins the PostgreSQL and the SQL Server pins.
    switch(&mut r, "local", true);
    assert_eq!(r.tab().connection().id, kvero_engine::LOCAL_CONNECTION_ID);
    run_through(
        &mut r,
        pw,
        "SELECT c.name, count(*) AS orders, sum(o.total) AS total FROM e2e_orders o JOIN e2e_customers c ON c.id = o.customer_id GROUP BY c.name ORDER BY c.name",
    );
    let t = r.tab();
    let rows: Vec<String> = (0..t.results()[0].set.rows())
        .map(|row| {
            (0..3)
                .map(|c| {
                    let mut s = String::new();
                    kvero_core::value::write_plain(t.results()[0].set.cell(row, c).unwrap(), &mut s);
                    s
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect();
    // customer_id = 10 + g % 3 for g = 1…5: 11, 12, 10, 11, 12.
    assert_eq!(rows, ["Acme|2|7.5", "Müller GmbH|1|4.5", "O'Brien|2|10.5"]);
    r.stop_events();
    drop(r);
    drop(rig);
}
