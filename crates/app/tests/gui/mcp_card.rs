//! The request card in windows of every size, with a note and SQL of every length: the SQL, the
//! reason field and the switches show, and the keyboard sets nothing that does not.

use super::*;

const REPLICA: &str = "[[connection]]\nid = \"dev\"\nname = \"ACME ERP reporting\"\nengine = \"postgres\"\nenv = \"dev\"\nhost = \"db.acme.example\"\n\
user = \"report\"\ndatabase = \"erp\"\nmcp = \"run\"\n";

/// A SQL Server login with Entra ID, whose card has a warning and no grants.
const ENTRA: &str = "[[connection]]\nid = \"az\"\nname = \"ACME ERP reporting\"\nengine = \"mssql\"\nenv = \"dev\"\n\
host = \"acme.database.windows.net\"\nauth = \"entra-cli\"\ndatabase = \"erp\"\nmcp = \"run\"\n";

/// The smallest window the app allows, and a usual one.
const SIZES: [(u32, u32); 2] = [(480, 300), (1200, 800)];

fn long_note() -> String {
    let lines: Vec<String> = (1..=60).map(|i| format!("{i}. more text")).collect();
    lines.join("\n")
}

fn long_sql() -> String {
    let columns: Vec<String> = (1..=40).map(|i| format!("  o.column_{i}")).collect();
    format!("SELECT\n{}\nFROM orders o", columns.join(",\n"))
}

/// The card of a run of `sql` with `note`, open in a window of `size`.
fn card_rig(size: (u32, u32), sql: &str, note: &str) -> Option<Rig> {
    card_rig_on(REPLICA, size, sql, note)
}

/// [`card_rig`], on the connection of `file`.
fn card_rig_on(file: &str, size: (u32, u32), sql: &str, note: &str) -> Option<Rig> {
    let mut r = Rig::builder().connections(file).window(size.0, size.1).mcp("/home/me/shop").mcp_client("claude-code").scripted()?;
    r.request(Request::Run { connection: "ACME ERP reporting".into(), sql: sql.into(), note: note.into(), timespan: None });
    r.open_card();
    Some(r)
}

fn wheel(r: &mut Rig, y: f32) {
    r.send(Input::WheelLines { x: 0.0, y, mods: NONE });
}

/// The warning of an Entra login takes no room from what the user decides by: the SQL and the
/// reason field show below it, in the smallest window too.
#[test]
fn the_warning_of_an_entra_login_leaves_the_sql_in_view() {
    for size in SIZES {
        for (sql, note) in [("SELECT 1".to_string(), String::new()), (long_sql(), long_note())] {
            let Some(r) = card_rig_on(ENTRA, size, &sql, &note) else { return };
            let c = &r.card().unwrap().card;
            assert_eq!(c.warnings.len(), 1);
            assert!(c.decision_shows(), "{size:?}");
        }
    }
}

/// Whatever the client wrote, the card opens with rows of the SQL, the reason field and both
/// switches in view, in the smallest window too, and the note takes a few rows at most. Down
/// goes through the rest of the SQL and then of the note, so all of both can be read.
#[test]
fn a_long_note_leaves_the_sql_and_the_switches_in_view() {
    let short = || "Counts the open orders.".to_string();
    for size in SIZES {
        for (sql, note) in [("SELECT 1".to_string(), long_note()), (long_sql(), short()), (long_sql(), long_note())] {
            let Some(mut r) = card_rig(size, &sql, &note) else { return };
            let of = |r: &Rig| {
                let c = &r.card().unwrap().card;
                (c.decision_shows(), c.code_rows(), c.note_rows())
            };
            let (shows, code, note_rows) = of(&r);
            assert!(shows, "{size:?}: the SQL, the reason field and the switches show");
            assert_eq!((code.0, note_rows.0), (0, 0), "both from their first row");
            assert_eq!((code.1, note_rows.1), (sql.lines().count(), note.lines().count()), "{size:?}: every row is counted");
            for _ in 0..code.1 + note_rows.1 {
                r.input_undrawn(Input::named(NamedKey::ArrowDown, NONE));
            }
            r.draw();
            let (_, code, note_rows) = of(&r);
            assert!(code.1 <= 2 || code.0 + 8 >= code.1, "{size:?}: down to the SQL's last rows: {code:?}");
            assert!(note_rows.0 + 3 >= note_rows.1, "{size:?}: down to the note's last rows: {note_rows:?}");
        }
    }
}

/// In the smallest window the title and the note are scrolled to. What has the keyboard shows,
/// and a switch scrolled out of view is not set by a key: the first Space brings it back, and
/// the next one, with the switch in view, sets it.
#[test]
fn a_key_sets_no_switch_that_does_not_show() {
    let Some(mut r) = card_rig(SIZES[0], &long_sql(), &long_note()) else { return };
    let card = |r: &Rig| {
        let c = &r.card().unwrap().card;
        (c.focus_shows(), c.toggle(0), c.toggle(1))
    };
    for (k, set) in [(0, (true, false)), (1, (true, true))] {
        r.key(NamedKey::Tab, NONE);
        let before = card(&r);
        assert!(before.0, "switch {k} shows as it gets the keyboard");
        // Up to the title: the switches lie under the footer.
        wheel(&mut r, 50.0);
        assert!(!card(&r).0, "scrolled out of view");
        r.key(NamedKey::Space, NONE);
        assert_eq!(card(&r), before, "it shows again and is as it was");
        r.key(NamedKey::Space, NONE);
        assert_eq!(card(&r), (true, set.0, set.1), "now it is set");
    }
    // Typed text goes into the reason field and brings it back.
    r.key(NamedKey::Tab, M::SHIFT);
    r.key(NamedKey::Tab, M::SHIFT);
    wheel(&mut r, 50.0);
    assert!(!card(&r).0);
    r.type_text("no");
    assert!(card(&r).0);
    assert_eq!(r.card().unwrap().card.field_text(), "no");
    // A window made larger shows all of it again.
    r.resize(1200, 800);
    assert!(r.card().unwrap().card.decision_shows());
}

/// The SQL on the card is numbered by its statements, as the verdict counts them, however they
/// are parted: by a `;`, by a `GO` line, which also parts what is sent at once, or in T-SQL by
/// nothing. A line that starts several shows the first and the last of them. What the verdict
/// says of the rollback goes by what is sent at once: that has one transaction. A single
/// statement, and a KQL query, have no number to tell apart.
#[test]
fn the_card_numbers_the_statements_its_verdict_counts() {
    let conns = "[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nenv = \"dev\"\nhost = \"db\"\nuser = \"u\"\nmcp = \"run\"\n\n";
    let Some(mut r) = Rig::builder().connections(&format!("{conns}{REPLICA}")).mcp("/home/me/shop").scripted() else { return };
    let (one, each) = ("read-only, rolled back", "each read-only and rolled back");
    let cases: &[(&str, &str, usize, &str, &[&str])] = &[
        ("ERP", "SELECT 1;\nSELECT 2", 2, one, &["1", "2"]),
        ("ERP", "SELECT 1\nGO\nSELECT 2", 2, each, &["1", "", "2"]),
        ("ERP", "SELECT 1; SELECT 2", 2, one, &["1–2"]),
        ("ERP", "SELECT 1 AS first SELECT 2\nSELECT 3\n  FROM t", 3, one, &["1–2", "3", ""]),
        ("ERP", "SELECT 1; SELECT 2\nGO\n-- three\nSELECT 3 SELECT 4 SELECT 5;", 5, each, &["1–2", "", "3", "4–5"]),
        ("ERP", "SELECT n FROM a\n ORDER BY n\nOFFSET 0 ROWS FETCH NEXT 5 ROWS ONLY", 1, one, &["1", "", ""]),
        ("ACME ERP reporting", "SELECT 1; SELECT 2;\nSELECT 3", 3, each, &["1–2", "3"]),
    ];
    for (connection, sql, count, rolled_back, marks) in cases {
        r.request(Request::Run { connection: (*connection).into(), sql: (*sql).into(), note: String::new(), timespan: None });
        r.open_card();
        let card = &r.card().unwrap().card;
        let detail = format!("SELECT, {count} statement{}, {rolled_back}", if *count == 1 { "" } else { "s" });
        assert_eq!(card.verdict.as_ref().map(|v| v.detail.as_str()), Some(detail.as_str()), "{sql:?}");
        assert_eq!(card.code.iter().map(|l| l.mark()).collect::<Vec<_>>(), *marks, "{sql:?}");
        assert_eq!(card.code.iter().filter(|l| l.part.is_some()).map(|l| 1 + l.more).sum::<usize>(), *count, "{sql:?}");
        r.wait_armed();
        r.press("Reject");
        assert_eq!(r.mcp_waiting(), 0);
    }
}

/// The note of a `run`, an `explain` or a `propose` is a few sentences in characters that read
/// as they are: a longer one, or one with invisible or reordering characters, is refused with
/// the reason, and nothing waits for the user.
#[test]
fn a_note_is_short_and_reads_as_it_is_written() {
    let Some(mut r) = Rig::builder().connections(REPLICA).mcp("/home/me/shop").scripted() else { return };
    let (conn, sql) = ("ACME ERP reporting".to_string(), "SELECT 1".to_string());
    let asks = |note: &str| {
        [
            Request::Run { connection: conn.clone(), sql: sql.clone(), note: note.into(), timespan: None },
            Request::Explain { connection: conn.clone(), sql: sql.clone(), note: note.into() },
            Request::Propose { connection: conn.clone(), sql: sql.clone(), note: note.into(), timespan: None },
        ]
    };
    for (note, why) in [("é".repeat(1001), "longer than 1000 characters"), ("reads \u{202E}sdaer".into(), "invisible characters")] {
        for ask in asks(&note) {
            let c = r.request(ask);
            let v = r.answer_to(c).expect("answered at once");
            assert!(v["refused"].as_str().is_some_and(|w| w.contains(why)), "{v}");
        }
    }
    assert_eq!(r.mcp_waiting(), 0);
    let [run, explain, _] = asks(&"é\n".repeat(500));
    r.request(run);
    r.request(explain);
    assert_eq!(r.mcp_waiting(), 2, "1000 characters are fine, line breaks among them");
}

/// Images of the card for a person to look at, as `mcp-card-<what>-<width>.ppm`.
#[test]
#[ignore = "writes snapshot images to look at; see the file header"]
fn mcp_card_snapshots() {
    let short = "Counts orders per customer, to check the numbers of the dashboard.";
    let two = "SELECT c.name, count(*) AS orders\n  FROM customers c JOIN orders o ON o.cust = c.id\n GROUP BY c.name";
    let parts = "SELECT count(*) FROM orders; SELECT count(*) FROM customers;\nSELECT max(day)\n  FROM orders;";
    let many = format!("{}\n{}", "SELECT 1; ".repeat(9), "SELECT 2; ".repeat(3));
    for size in SIZES.into_iter().chain([(700, 480)]) {
        for (what, file, sql, note) in [
            ("short", REPLICA, two, short),
            ("parts", REPLICA, parts, short),
            ("many", REPLICA, &many, short),
            ("long-note", REPLICA, two, &long_note()),
            ("long-sql", REPLICA, &long_sql(), short),
            ("long-both", REPLICA, &long_sql(), &long_note()),
            ("entra", ENTRA, two, short),
        ] {
            let Some(mut r) = card_rig_on(file, size, sql, note) else { return };
            r.wait_armed();
            r.draw();
            r.snap(&format!("mcp-card-{what}-{}", size.0));
            if size.1 < 800 {
                wheel(&mut r, 50.0);
                r.snap(&format!("mcp-card-{what}-{}-top", size.0));
                wheel(&mut r, -50.0);
                r.snap(&format!("mcp-card-{what}-{}-end", size.0));
            }
        }
    }
}
