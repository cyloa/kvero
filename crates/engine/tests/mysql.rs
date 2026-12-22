//! The MySQL and MariaDB driver against `mysql:8.4` and `mariadb:11` behind an sshd, in Docker,
//! and a Local join across SQL Server and MySQL.
//!
//! These tests need Docker and are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p kvero-engine --test mysql -- --ignored --test-threads=3
//! ```
//!
//! Each test starts its own containers (`kvero-test-engine-…`, see `common/mod.rs`): an sshd
//! publishing port 22 on a loopback port Docker picks, and the servers in the sshd's network
//! namespace (MySQL on 3307, MariaDB on 3308, SQL Server on 1435) with a certificate for
//! `localhost` from the rig's CA. Through SSH the driver connects to a single-accept loopback
//! forward. Everything is removed when a test ends, also when it fails.

mod common;
#[path = "mysql/schema_session.rs"]
mod schema_session;

use std::time::Duration;

use common::{Harness, MSSQL_PASSWORD, MY_PASSWORD, Other, Rig, Target, paused, stored, test_steps, tx_state};
use kvero_core::assist::check::Purpose;
use kvero_core::config::{Connection, McpAccess, TlsMode};
use kvero_core::driver::{ColumnKind, MessageLevel, SqlPosition, Stage};
use kvero_core::result::ResultState;
use kvero_core::schema::{KeyKind, RoutineKind, SchemaPart, SchemaPath, SchemaRequest, TableKind, TriggerInfo};
use kvero_core::sql::Dialect;
use kvero_core::value::Cell;
use kvero_engine::{Command, Delivery, EngineOptions, Event, HistorySource, JobEnd, LOCAL_CONNECTION_ID, Split, TabEvent, TxState};

use schema_session::{enums_get_their_order, quoted_table_names, temporary_shadows, text_rules};

const T: Duration = Duration::from_secs(30);

/// The tests that run one scenario on each server: `$mysql` against MySQL and `$mariadb` against
/// MariaDB, each in containers of its own.
macro_rules! on_both {
    ($($scenario:ident: $mysql:ident, $mariadb:ident;)*) => {$(
        #[test]
        #[ignore = "needs Docker; see the file header"]
        fn $mysql() {
            $scenario(Other::Mysql);
        }

        #[test]
        #[ignore = "needs Docker; see the file header"]
        fn $mariadb() {
            $scenario(Other::Mariadb);
        }
    )*};
}

on_both! {
    types_and_more: mysql_types_batches_warnings_errors, mariadb_types_batches_warnings_errors;
    binary_floats_as_text: mysql_binary_floats_read_as_text, mariadb_binary_floats_read_as_text;
    binary_floats_match_text_on_random_values: mysql_binary_floats_match_text_on_random_values, mariadb_binary_floats_match_text_on_random_values;
    cancel_for_a_paused_result: mysql_cancel_for_a_paused_result_does_not_hit_the_next_query, mariadb_cancel_for_a_paused_result_does_not_hit_the_next_query;
    cancel_while_rows_stream: mysql_a_cancel_while_rows_stream_counts_the_rows_delivered, mariadb_a_cancel_while_rows_stream_counts_the_rows_delivered;
    error_while_rows_stream: mysql_an_error_while_rows_stream_counts_the_rows_delivered, mariadb_an_error_while_rows_stream_counts_the_rows_delivered;
    pause_outlasts_net_write_timeout: mysql_pause_outlasts_net_write_timeout, mariadb_pause_outlasts_net_write_timeout;
    transaction_state: mysql_transaction_state_is_the_servers, mariadb_transaction_state_is_the_servers;
    paused_big_result: mysql_paused_big_result_through_ssh_holds_nothing_up, mariadb_paused_big_result_through_ssh_holds_nothing_up;
    cancel_paging_reconnect: mysql_cancel_paging_reconnect, mariadb_cancel_paging_reconnect;
    tls_and_staged: mysql_tls_modes_and_staged_test, mariadb_tls_modes_and_staged_test;
    schema: mysql_schema_introspection, mariadb_schema_introspection;
    round_trip_of: mysql_values_answer_the_same_in_local, mariadb_values_answer_the_same_in_local;
    enums_get_their_order: mysql_enums_get_their_order_from_the_schema_session, mariadb_enums_get_their_order_from_the_schema_session;
    quoted_table_names: mysql_a_quote_in_a_table_name_stays_in_the_name, mariadb_a_quote_in_a_table_name_stays_in_the_name;
    text_rules: mysql_text_rules_come_from_the_schema_session, mariadb_text_rules_come_from_the_schema_session;
    temporary_shadows: mysql_a_temporary_table_never_takes_the_base_tables_order, mariadb_a_temporary_table_never_takes_the_base_tables_order;
}

/// An engine with `conns` and the rig's SSH profile, answering with the tester's password.
fn engine(rig: &Rig, conns: Vec<Connection>, tweak: impl FnOnce(&mut EngineOptions)) -> Harness {
    common::engine(rig, conns, MY_PASSWORD, tweak)
}

fn types_and_more(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(o, "CREATE DATABASE shop; GRANT ALL ON shop.* TO 'tester'@'%'; GRANT ALL ON app.* TO 'tester'@'%'");
    let mut h = engine(&rig, vec![rig.other_connection("my1", o)], |_| {});
    h.open(1, "my1");
    let mariadb = o == Other::Mariadb;

    let setup = h.run(
        1,
        "CREATE TABLE types (
           ti tinyint, si smallint unsigned, mi mediumint, i int, bi bigint, ubi bigint unsigned, d decimal(10,2),
           f float, db double, bt bit(4), c char(5), vc varchar(20), t text, bl blob, bn binary(3), vb varbinary(10),
           dt date, tm time(3), dtm datetime, dtm6 datetime(6), ts timestamp NULL, y year, e enum('a','b'), st set('x','y'),
           j json);
         INSERT INTO types VALUES (-128, 65535, -8388608, 2147483647, -9223372036854775808, 18446744073709551615, 12345678.90,
           1.5, 3.141592653589793, b'1010', 'ab', 'grüße ''x''', 'long text', x'00FF10', x'0102', x'CAFE', '2024-02-29',
           '13:45:00.123', '2024-02-29 13:45:01', '2024-02-29 13:45:01.123456', '2024-02-29 13:45:01', 2024, 'b', 'x,y',
           '{\"b\": 1, \"a\": [1, 2]}');
         INSERT INTO types (i) VALUES (NULL);",
        false,
    );
    assert!(setup.summary.error.is_none(), "{:?}", setup.summary.error);
    let texts: Vec<&str> = setup.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["1 row affected", "1 row affected"], "{:?}", setup.messages);
    let o2 = h.run(1, "SELECT * FROM types ORDER BY i IS NULL", false);
    assert!(o2.summary.error.is_none(), "{:?}", o2.summary.error);
    let cols: Vec<(&str, &str, ColumnKind)> = o2.sets[0].columns().iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind)).collect();
    use ColumnKind as K;
    // MariaDB shows JSON as longtext (it is an alias there).
    let (json_type, json_kind, json_text) =
        if mariadb { ("longtext", K::Text, "{\"b\": 1, \"a\": [1, 2]}") } else { ("json", K::Json, "{\"a\": [1, 2], \"b\": 1}") };
    let want: Vec<(&str, &str, ColumnKind, &str)> = vec![
        ("ti", "tinyint", K::Integer, "-128"),
        ("si", "smallint unsigned", K::Integer, "65535"),
        ("mi", "mediumint", K::Integer, "-8388608"),
        ("i", "int", K::Integer, "2147483647"),
        ("bi", "bigint", K::Integer, "-9223372036854775808"),
        ("ubi", "bigint unsigned", K::Integer, "18446744073709551615"),
        ("d", "decimal(10,2)", K::Decimal, "12345678.90"),
        ("f", "float", K::Float, "1.5"),
        ("db", "double", K::Float, "3.141592653589793"),
        ("bt", "bit(4)", K::Integer, "10"),
        ("c", "char(5)", K::Text, "ab"),
        ("vc", "varchar(20)", K::Text, "grüße 'x'"),
        ("t", "text", K::Text, "long text"),
        ("bl", "blob", K::Binary, "0x00FF10"),
        ("bn", "binary(3)", K::Binary, "0x010200"),
        ("vb", "varbinary(10)", K::Binary, "0xCAFE"),
        ("dt", "date", K::Date, "2024-02-29"),
        ("tm", "time(3)", K::Time, "13:45:00.123"),
        ("dtm", "datetime", K::Timestamp, "2024-02-29 13:45:01"),
        ("dtm6", "datetime(6)", K::Timestamp, "2024-02-29 13:45:01.123456"),
        ("ts", "timestamp", K::Timestamp, "2024-02-29 13:45:01"),
        ("y", "year", K::Integer, "2024"),
        ("e", "enum", K::Text, "b"),
        ("st", "set", K::Text, "x,y"),
        ("j", json_type, json_kind, json_text),
    ];
    for (i, (name, type_name, kind, text)) in want.iter().enumerate() {
        assert_eq!(cols[i], (*name, *type_name, *kind), "column {i}");
        assert_eq!(o2.text(0, 0, i), *text, "value of {name}");
        assert_eq!(o2.text(0, 1, i), "NULL", "NULL of {name}");
    }
    assert_eq!(o2.sets[0].cell(0, 0), Some(Cell::Int(-128)));
    assert_eq!(o2.sets[0].cell(0, 13), Some(Cell::Bytes(&[0, 255, 16])));

    let info = h.seen.iter().find_map(|e| match e {
        Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } => Some(info.clone()),
        _ => None,
    });
    let info = info.expect("connected");
    assert!(info.tls, "prefer uses the server's TLS");
    let v = info.server_version.clone().unwrap_or_default();
    assert!(if mariadb { v.contains("MariaDB") } else { v.starts_with("8.4") }, "{info:?}");
    assert_eq!(info.database.as_deref(), Some("app"));

    // DELIMITER is the client's: a procedure with two result sets, called.
    let o3 = h.run(1, "DELIMITER //\nCREATE PROCEDURE two() BEGIN SELECT 1 AS a; SELECT 'x' AS b, 2 AS c; END//\nDELIMITER ;\nCALL two();", false);
    assert!(o3.summary.error.is_none(), "{:?}", o3.summary.error);
    assert_eq!(o3.statements.len(), 2);
    assert_eq!(o3.sets.len(), 2);
    assert_eq!(o3.rows(0), [["1"]]);
    assert_eq!(o3.rows(1), [["x", "2"]]);

    // R9: the mysql client's commands inside a statement are left out of what is sent, as the
    // client leaves them out, and an error's line is still the one in the text as written.
    let text = "SELECT 6 AS a \\d //\nFROM DUAL//\n\\d ;\nSELECT 7 \\W AS b, 8 \\u app; AS c;\nSELECT 9\nFROM\n\\W\n  WHERE;";
    let o = h.run(1, text, false);
    assert_eq!((o.rows(0), o.rows(1)), (vec![vec!["6".to_string()]], vec![vec!["7".to_string(), "8".to_string()]]));
    let e = o.summary.error.clone().expect("error");
    assert_eq!(e.position, Some(SqlPosition::Line(8)), "{e:?}");
    // The statement under the caret, with what the application found to leave out.
    let statement = "SELECT 7 \\W AS b, 8 \\u app; AS c";
    let batches = kvero_core::sql::run_at(Dialect::Mysql, statement, 0);
    let run = h.run_id();
    h.send(Command::Run { tab: 1, run, sql: statement.into(), delivery: Delivery::Grid, split: Split::Single { batches }, range: None, history: true });
    let o = h.collect(1, false, T);
    assert_eq!(o.rows(0), [["7", "8"]], "{:?}", o.summary.error);

    // Warnings become messages.
    let o4 = h.run(1, "SELECT 1/0 AS q, CAST('12abc' AS SIGNED) AS r", false);
    assert_eq!(o4.rows(0), [["NULL", "12"]]);
    let w: Vec<(MessageLevel, &str)> = o4.messages.iter().map(|m| (m.level, m.text.as_str())).collect();
    assert!(w.iter().any(|(l, t)| *l == MessageLevel::Warning && t.contains("1292")), "{w:?}");

    // An error with its line in the run's text.
    let o5 = h.run(1, "SELECT 1;\nSELECT 2 FROM\n  WHERE;\nSELECT 3", false);
    let e = o5.summary.error.clone().expect("error");
    assert_eq!((e.stage, e.server_code().as_deref()), (Stage::Query, Some("42000")), "{e:?}");
    assert_eq!(e.position, Some(SqlPosition::Line(3)), "{e:?}");
    assert_eq!(o5.statements.len(), 2);

    // USE changes the database the status bar shows.
    h.seen.clear();
    assert_eq!(h.run(1, "USE shop", false).summary.error, None);
    h.wait_for(T, |e| matches!(e, Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } if info.database.as_deref() == Some("shop")));
    assert_eq!(h.run(1, "SELECT DATABASE()", false).text(0, 0, 0), "shop");

    // Transaction state.
    h.seen.clear();
    h.run(1, "START TRANSACTION", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Open));
    h.run(1, "ROLLBACK", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Idle));

    h.open(2, "my1");
    assert_eq!(h.run(2, "SELECT 2", false).text(0, 0, 0), "2");
    h.send(Command::LoadSchema { connection: "my1".into(), request: SchemaRequest::Databases });
    h.wait_for(T, |e| matches!(e, Event::Schema { result: Ok(_), .. }));
    assert_eq!(h.asked, ["host key", "database password my1 retry=false"]);
}

/// R9: the mysql client's commands on lines of their own, and inside a statement, as the app
/// carries them out in Run all and Ctrl+Enter: `\u db` and a line-start `use db` switch the
/// database (a table only `other` has is read after them, and the tab is told), the commands of
/// the client's display are not sent and say so, `\!` runs no program, and `\q` ends the run.
#[test]
#[ignore = "needs Docker; see the file header"]
fn mysql_client_commands_are_carried_out() {
    let o = Other::Mysql;
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "CREATE DATABASE shop; CREATE DATABASE other; CREATE TABLE other.only_other (n int); INSERT INTO other.only_other VALUES (42); \
         GRANT ALL ON shop.* TO 'tester'@'%'; GRANT ALL ON other.* TO 'tester'@'%'",
    );
    let mut h = engine(&rig, vec![rig.other_connection("my1", o)], |_| {});
    h.open(1, "my1");
    let dir = tempfile::tempdir().unwrap();
    let touched = dir.path().join("ran");
    let text = format!(
        "\\u other\nSELECT n FROM only_other;\n\\u shop\n\\W\n\\! touch {}\nSELECT DATABASE() AS here \\u other\n, (SELECT n FROM only_other) AS n;\n\
         use shop\nSELECT DATABASE();\nuse other\nSELECT n + 1 FROM only_other;\nstatus\n\\q\nSELECT 'not run';\n",
        touched.display()
    );
    h.seen.clear();
    let out = h.run(1, &text, false);
    assert!(out.summary.error.is_none(), "{:?}", out.summary.error);
    let rows: Vec<Vec<Vec<String>>> = (0..out.sets.len()).map(|i| out.rows(i)).collect();
    assert_eq!(rows, [vec![vec!["42"]], vec![vec!["other", "42"]], vec![vec!["shop"]], vec![vec!["43"]]]);
    // Each USE is a statement of the run; the commands that send nothing are none.
    assert_eq!(out.statements.len(), 9);
    let said: Vec<&str> = out.messages.iter().filter(|m| m.level == MessageLevel::Warning).map(|m| m.text.as_str()).collect();
    assert_eq!(
        said,
        [
            "`\\W` is a mysql client command; it was not sent.",
            "`\\!` is a mysql client command; it was not sent, and no program was run.",
            "`status` is a mysql client command; it was not sent.",
            "`\\q` is a mysql client command that ends the script; nothing after it was run.",
        ]
    );
    assert!(!touched.exists(), "\\! ran a program");
    h.wait_for(T, |e| matches!(e, Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } if info.database.as_deref() == Some("other")));

    // Ctrl+Enter on a statement with `\u` in it switches first; on a `\u` line it switches alone.
    let editor = "SELECT 1;\nSELECT DATABASE() AS here \\u shop\n, 2;\n\\u other\n";
    for (on, want) in [("here", "shop"), ("\\u other", "other")] {
        let found = kvero_core::sql::run_at(Dialect::Mysql, editor, editor.find(on).unwrap());
        let r = found.last().expect("a statement").sql.clone();
        let batches = found.iter().map(|b| b.from(r.start)).collect();
        let run = h.run_id();
        h.send(Command::Run { tab: 1, run, sql: editor[r].into(), delivery: Delivery::Grid, split: Split::Single { batches }, range: None, history: true });
        let o = h.collect(1, false, T);
        assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
        if on == "here" {
            assert_eq!(o.rows(0), [["shop", "2"]]);
        }
        assert_eq!(h.run(1, "SELECT DATABASE()", false).text(0, 0, 0), want);
    }
}

/// B53: doubles and floats read through the binary protocol (an MCP run, a prepared statement)
/// come out as the text protocol of the user's own tab writes them.
fn binary_floats_as_text(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "CREATE TABLE f (id int, d double, r float, d2 double(10,2), r3 float(7,3));
         INSERT INTO f VALUES (1, 1e300, 1e30, 1.5, 2.25), (2, 1e-7, 1e-7, 2.675, 0.0625), (3, 0.1, 0.1, -1.5, -2.25),
           (4, 1e15, 1e15, 12345678.9, 1234.5678), (5, 1.2345678901234567e-5, 1.2345678, 0.125, 4.35),
           (6, -1e-7, -1.2345678e-7, 1e7, 1e3), (7, 123456789012345678, 123456789, 0, 0), (8, 1.7976931348623157e308, 3.40282e38, NULL, NULL),
           (9, 5e-324, 1.17549435e-38, NULL, NULL), (10, 1e16, 16777217, NULL, NULL), (11, 1.5e-16, 1234565, NULL, NULL),
           (12, 1234567890123456.7, 1234575, NULL, NULL), (13, 9999999999999998, 999999.5, NULL, NULL), (14, 1e-15, 1e-45, NULL, NULL),
           (15, 0, 0, NULL, NULL), (16, -2.5, -2.5, NULL, NULL);
         GRANT SELECT ON app.f TO 'tester'@'%'",
    );
    let mut c = rig.other_connection("my1", o);
    c.mcp = McpAccess::Run;
    let mut h = engine(&rig, vec![c], |h| h.secrets = stored(&[("my1", MY_PASSWORD)]));
    let sql = "SELECT id, d, r, d2, r3, d * 1 AS dd, r + 0 AS rr, 0e0 * -1 AS z, 1 / 3e0 AS third FROM f ORDER BY id";
    h.open(1, "my1");
    let text = h.run(1, sql, false);
    assert!(text.summary.error.is_none(), "{:?}", text.summary.error);
    assert_eq!(text.rows(0)[0][1..3], ["1e300", "1e30"]);

    h.send(Command::OpenMcp { tab: 2, session: 0, connection: "my1".into() });
    h.send(Command::McpRun { tab: 2, run: 1, sql: sql.into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
    let binary = h.collect(2, true, T);
    assert!(binary.summary.error.is_none(), "{:?}", binary.summary.error);
    assert_eq!(binary.rows(0).len(), 16);
    for (t, b) in text.rows(0).iter().zip(binary.rows(0)) {
        assert_eq!(*t, b, "text protocol (left) and binary protocol (right)");
    }
}

/// Random numbers for the tests, the same on every run: xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A decimal number of up to `int` digits before the point and up to `frac` after it.
    fn decimal(&mut self, int: u32, frac: u32) -> f64 {
        let places = self.below(u64::from(frac) + 1) as u32;
        let v = self.below(10u64.pow(int + places)) as f64 / 10f64.powi(places as i32);
        if self.below(2) == 0 { -v } else { v }
    }

    /// Any finite double, by its bits, with a magnitude below `10^max_exp`.
    fn bits(&mut self, max_exp: i32) -> f64 {
        loop {
            let v = f64::from_bits(self.next());
            if v.is_finite() && v.abs() < 10f64.powi(max_exp) {
                return v;
            }
        }
    }

    /// A float, as the double it reads as: by its bits, or a decimal stored as a float.
    fn float(&mut self) -> f64 {
        loop {
            let v = if self.below(2) == 0 { f32::from_bits(self.next() as u32) } else { self.decimal(6, 4) as f32 };
            if v.is_finite() {
                return f64::from(v);
            }
        }
    }
}

/// R16, R17: over 1500 random values and the report's own, the binary protocol (an MCP run)
/// gives the same text as the text protocol (the user's tab), for DOUBLE, FLOAT, `double(255,30)`,
/// `double(30,5)`, `double(10,2)` and expressions on them.
fn binary_floats_match_text_on_random_values(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "CREATE TABLE rnd (id int PRIMARY KEY, d double, r float, a double(255,30), b double(30,5), c double(10,2));
         GRANT SELECT ON app.rnd TO 'tester'@'%'",
    );
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut rows: Vec<String> = vec![
        // The report's values: a halfway double, a fixed-decimal one, and `c / 32` cases.
        "(1, 186.607574462890625, 186.607574462890625, -487.925, -487.925, 0.01)".into(),
        "(2, -487.925, 0.1, 2.675, 2.675, 0.03)".into(),
        "(3, 1e15, 1e15, 1.2345678901234568e17, 0.000015, 0.05)".into(),
        "(4, 0.125, 0.125, 0.125, 0.125, 0.13)".into(),
    ];
    let lit = |v: f64| format!("{v:e}");
    while rows.len() < 1504 {
        let id = rows.len() + 1;
        let d = match rng.below(3) {
            0 => rng.bits(300),
            1 => rng.decimal(9, 6),
            _ => rng.float(),
        };
        let r = rng.float();
        let a = if rng.below(2) == 0 { rng.decimal(9, 9) } else { rng.bits(20) };
        let b = if rng.below(2) == 0 { rng.decimal(12, 7) } else { rng.bits(20) };
        let c = rng.decimal(7, 3);
        rows.push(format!("({id}, {}, {}, {}, {}, {})", lit(d), lit(r), lit(a), lit(b), lit(c)));
    }
    for chunk in rows.chunks(250) {
        rig.mysql(o, &format!("INSERT INTO rnd VALUES {}", chunk.join(", ")));
    }
    let mut c = rig.other_connection("my1", o);
    c.mcp = McpAccess::Run;
    let mut h = engine(&rig, vec![c], |h| h.secrets = stored(&[("my1", MY_PASSWORD)]));
    h.open(1, "my1");
    h.send(Command::OpenMcp { tab: 2, session: 0, connection: "my1".into() });
    let queries = [
        "SELECT id, d, r, a, b, c FROM rnd ORDER BY id",
        "SELECT id, d / 3, r * 2, a / 3, b / 3, c / 3, c / 32, c / 64 FROM rnd ORDER BY id",
        "SELECT id, ROUND(d, 3), ROUND(r, 2), ROUND(a, 4), ROUND(b, 1), ROUND(c, 1), d + r, a * 2 FROM rnd ORDER BY id",
        "SELECT id % 50 AS g, SUM(d), SUM(r), SUM(a), SUM(b), SUM(c), AVG(c), AVG(r) FROM rnd GROUP BY g ORDER BY g",
    ];
    let mut compared = 0;
    let mut mismatches = Vec::new();
    for (i, sql) in queries.iter().enumerate() {
        let text = h.run(1, sql, true);
        assert!(text.summary.error.is_none(), "{sql}: {:?}", text.summary.error);
        h.send(Command::McpRun { tab: 2, run: i as u64 + 1, sql: (*sql).into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
        let binary = h.collect(2, true, T);
        assert!(binary.summary.error.is_none(), "{sql}: {:?}", binary.summary.error);
        let names: Vec<String> = text.sets[0].columns().iter().map(|c| c.name.clone()).collect();
        let (t, b) = (text.rows(0), binary.rows(0));
        assert_eq!(t.len(), b.len(), "{sql}");
        for (tr, br) in t.iter().zip(&b) {
            for (col, (tv, bv)) in tr.iter().zip(br).enumerate() {
                compared += 1;
                if tv != bv {
                    mismatches.push(format!("{} of row {}: text {tv}, binary {bv}", names[col], tr[0]));
                }
            }
        }
    }
    assert!(compared > 30_000, "{compared}");
    assert!(mismatches.is_empty(), "{} of {compared} differ: {:#?}", mismatches.len(), &mismatches[..mismatches.len().min(30)]);
}

/// See [`common::cancel_and_reconnect`] (`KILL QUERY` cancels, `KILL` drops the session),
/// [`common::paging`] and [`common::memory_budget_and_paused_timeout`].
fn cancel_paging_reconnect(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    let t = Target::mysql(&rig, o);
    common::cancel_and_reconnect(&t);
    common::paging(&t);
    common::memory_budget_and_paused_timeout(&t);
}

/// See [`common::paused_cancel_is_isolated`]: the `KILL QUERY` that gives up a paused result must
/// not reach the next statement (`SLEEP` would return 1).
fn cancel_for_a_paused_result(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    common::paused_cancel_is_isolated(&Target::mysql(&rig, o));
}

/// See [`common::cancel_while_rows_stream_counts_the_rows_delivered`].
fn cancel_while_rows_stream(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    common::cancel_while_rows_stream_counts_the_rows_delivered(&Target::mysql(&rig, o));
}

/// See [`common::error_while_rows_stream_counts_the_rows_delivered`]: the row after the last
/// overflows an unsigned integer, an error of its own (these servers divide by zero without one).
fn error_while_rows_stream(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    common::error_while_rows_stream_counts_the_rows_delivered(&Target::mysql(&rig, o));
}

/// The server gives up writing to a client that does not read after `net_write_timeout`; the
/// session's is set beyond the paused timeout, so a result paused longer than the server's
/// default goes on. The default is made 5 s here so the test need not wait over a minute. A
/// session that is open takes a changed paused timeout from its next run.
fn pause_outlasts_net_write_timeout(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    let t = Target::mysql(&rig, o);
    rig.mysql(o, "SET GLOBAL net_write_timeout = 5");
    let mut h = engine(&rig, vec![rig.other_connection("my1", o)], |e| e.secrets = stored(&[("my1", MY_PASSWORD)]));
    h.open(1, "my1");
    // The default paused timeout of 10 minutes, and a minute more.
    assert_eq!(h.run(1, "SELECT @@SESSION.net_write_timeout", false).text(0, 0, 0), "660");
    h.seen.clear();
    h.send_run(1, t.big(500_000));
    h.wait_for(T, |e| paused(e, 1));
    std::thread::sleep(Duration::from_secs(12));
    h.send(Command::FetchMore { tab: 1 });
    let all = h.collect(1, true, Duration::from_secs(120));
    assert!(all.summary.error.is_none() && !all.summary.cancelled, "{:?}", all.summary);
    assert_eq!(all.sets[0].rows(), 500_000);
    assert_eq!(all.sets[0].state(), ResultState::Complete);

    // The open session follows the setting from its next run, inside a transaction too, and is
    // left alone while the setting stays as it is.
    let set_minutes = |h: &Harness, minutes: u64| {
        let settings = kvero_core::config::Settings { paused_timeout_minutes: minutes, ..h.default_settings() };
        h.send(Command::SetConfig { connections: vec![rig.other_connection("my1", o)], ssh: vec![], scripts: vec![], settings, script_scopes: vec![] });
    };
    let now = |h: &mut Harness| {
        let r = h.run(1, "SELECT CONNECTION_ID(), @@SESSION.net_write_timeout", false);
        assert!(r.summary.error.is_none(), "{:?}", r.summary.error);
        (r.text(0, 0, 0), r.text(0, 0, 1))
    };
    let (session, _) = now(&mut h);
    assert!(h.run(1, "START TRANSACTION", false).summary.error.is_none());
    set_minutes(&h, 30);
    assert_eq!(now(&mut h), (session.clone(), "1860".into()));
    assert_eq!(last_tx(&h, 1), TxState::Open);
    assert!(h.run(1, "ROLLBACK; SET SESSION net_write_timeout = 700", false).summary.error.is_none());
    assert_eq!(now(&mut h), (session.clone(), "700".into()), "the user's own value stays");
    set_minutes(&h, 0);
    assert_eq!(now(&mut h), (session.clone(), "31536000".into()), "paused for good");
    set_minutes(&h, 10);
    assert_eq!(now(&mut h), (session, "660".into()));
}

/// The last transaction state the engine told for `tab`, among the events seen.
fn last_tx(h: &Harness, tab: u64) -> TxState {
    h.seen
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Tab { tab: t, event: TabEvent::Transaction(state), .. } if *t == tab => Some(*state),
            _ => None,
        })
        .unwrap_or(TxState::Idle)
}

/// The transaction state is the server's: with `autocommit` off, after `ROLLBACK AND CHAIN`, and
/// after a deadlock, which rolls the whole transaction back.
fn transaction_state(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(o, "CREATE TABLE acc (id int PRIMARY KEY, n int) ENGINE=InnoDB; INSERT INTO acc VALUES (1, 0), (2, 0)");
    let conns = vec![rig.other_connection("my1", o)];
    let mut h = engine(&rig, conns, |e| e.secrets = stored(&[("my1", MY_PASSWORD)]));
    h.open(1, "my1");
    h.open(2, "my1");
    let ok = |h: &mut Harness, tab: u64, sql: &str| {
        let r = h.run(tab, sql, false);
        assert!(r.summary.error.is_none(), "{sql}: {:?}", r.summary.error);
    };
    ok(&mut h, 1, "SET autocommit = 0");
    assert_eq!(last_tx(&h, 1), TxState::Idle);
    ok(&mut h, 1, "UPDATE acc SET n = n + 1 WHERE id = 1");
    assert_eq!(last_tx(&h, 1), TxState::Open, "autocommit is off");
    ok(&mut h, 1, "COMMIT");
    assert_eq!(last_tx(&h, 1), TxState::Idle);
    ok(&mut h, 1, "SET autocommit = 1");
    ok(&mut h, 1, "START TRANSACTION");
    ok(&mut h, 1, "ROLLBACK AND CHAIN");
    assert_eq!(last_tx(&h, 1), TxState::Open, "the chain opened the next transaction");
    ok(&mut h, 1, "ROLLBACK");
    assert_eq!(last_tx(&h, 1), TxState::Idle);

    // Each tab holds one row and asks for the other's.
    ok(&mut h, 1, "START TRANSACTION");
    ok(&mut h, 1, "UPDATE acc SET n = 1 WHERE id = 1");
    ok(&mut h, 2, "START TRANSACTION");
    ok(&mut h, 2, "UPDATE acc SET n = 2 WHERE id = 2");
    h.send_run(1, "UPDATE acc SET n = 1 WHERE id = 2");
    std::thread::sleep(Duration::from_millis(500));
    let second = h.run(2, "UPDATE acc SET n = 2 WHERE id = 1", false);
    let first = h.collect(1, false, T);
    let code = |r: &common::Outcome| r.summary.error.as_ref().map(|e| e.message.contains("(error 1213)"));
    let (victim, survivor) = match (code(&first), code(&second)) {
        (Some(true), None) => (1, 2),
        (None, Some(true)) => (2, 1),
        other => panic!("one of the two is the deadlock's victim: {other:?}"),
    };
    assert_eq!(last_tx(&h, victim), TxState::Idle, "the server rolled the victim's transaction back");
    assert_eq!(last_tx(&h, survivor), TxState::Open);
    ok(&mut h, survivor, "ROLLBACK");
}

/// A paused result of some 450 MB through SSH: see [`common::paused_big_result`].
fn paused_big_result(o: Other) {
    let _alone = common::alone();
    let rig = Rig::start_with(&[], &[o]);
    common::paused_big_result(&Target::mysql(&rig, o), 4_000_000);
}

/// See [`common::staged_tls`], against the server and the same one without TLS; then the logins
/// only MySQL has: `mysql_native_password` with and without TLS, and `caching_sha2_password`'s
/// full authentication without TLS, through the server's RSA key.
fn tls_and_staged(o: Other) {
    let plain = o.plain().expect("a server without TLS");
    let rig = Rig::start_with(&[], &[o, plain]);
    common::staged_tls(&Target::mysql(&rig, o), Some(&Target::mysql(&rig, plain)));

    // The tester account of the images uses the server's default plugin; a second one uses
    // mysql_native_password (MySQL 8.4 loads it only with --mysql-native-password=ON).
    rig.mysql(
        o,
        if o == Other::Mysql {
            "CREATE USER 'native'@'%' IDENTIFIED WITH mysql_native_password BY 'native-pw'; GRANT ALL ON app.* TO 'native'@'%'"
        } else {
            "CREATE USER 'native'@'%' IDENTIFIED BY 'native-pw'; GRANT ALL ON app.* TO 'native'@'%'"
        },
    );
    let native = Connection { user: Some("native".into()), ..rig.other_connection("n", o) };
    let saved = vec![rig.other_connection("a", o), native.clone()];
    let mut h = engine(&rig, saved, |e| e.secrets = stored(&[("a", MY_PASSWORD), ("n", "native-pw")]));
    for (i, tls) in [(8, TlsMode::Off), (9, TlsMode::Require)] {
        let n = Connection { tls: Some(tls), ..native.clone() };
        let (_, r) = test_steps(&mut h, i, n, &rig);
        assert!(r.is_ok(), "native {tls:?}: {r:?}");
    }
    if o == Other::Mysql {
        rig.mysql(o, "FLUSH PRIVILEGES");
        let mut c = rig.other_connection("a", o);
        c.tls = Some(TlsMode::Off);
        let (_, r) = test_steps(&mut h, 10, c, &rig);
        assert!(r.is_ok(), "caching_sha2_password without TLS: {r:?}");
    }
}

/// `verify` without a CA file in the profile trusts the system's CA bundle, here the rig's CA
/// named by `SSL_CERT_FILE` (the first place `kvero_platform::paths::ca_bundles` looks).
#[test]
#[ignore = "needs Docker; see the file header"]
fn mysql_verify_trusts_the_system_bundle() {
    // Runs alone: the variable is the whole process's, and other tests expect `verify` without
    // a CA file to fail against the rig.
    let _alone = common::alone();
    let rig = Rig::start_with(&[], &[Other::Mysql]);
    let mut h = engine(&rig, Vec::new(), |e| e.secrets = stored(&[("a", MY_PASSWORD), ("d", MY_PASSWORD)]));
    let mut c = rig.other_connection("a", Other::Mysql);
    c.tls = Some(TlsMode::Verify);
    // SAFETY: no other test runs in the process (see `alone`), and the engine reads the variable
    // only while connecting, which the test waits for.
    unsafe { std::env::set_var("SSL_CERT_FILE", &rig.ca) };
    let (steps, r) = test_steps(&mut h, 1, c.clone(), &rig);
    // Directly, the name is checked too: the certificate is for localhost, not 127.0.0.1.
    let mut direct = rig.other_direct("d", Other::Mysql);
    direct.tls = Some(TlsMode::Verify);
    let (_, rd) = test_steps(&mut h, 2, direct, &rig);
    unsafe { std::env::remove_var("SSL_CERT_FILE") };
    assert_eq!(steps, [Stage::SshAuth, Stage::Channel, Stage::Tls, Stage::Login], "{r:?}");
    assert!(r.unwrap().tls);
    let e = rd.unwrap_err();
    assert_eq!(e.stage, Stage::Tls, "{e:?}");
    // Without the variable the rig's CA is unknown again.
    let (_, r) = test_steps(&mut h, 3, c, &rig);
    assert_eq!(r.unwrap_err().stage, Stage::Tls);
}

fn schema(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "CREATE TABLE customers (id int PRIMARY KEY, email varchar(200) UNIQUE, name text NOT NULL);
         CREATE TABLE orders (id int AUTO_INCREMENT PRIMARY KEY, customer_id int, total decimal(10,2),
           FOREIGN KEY (customer_id) REFERENCES customers (id));
         CREATE VIEW big AS SELECT * FROM orders WHERE total > 100;
         CREATE PROCEDURE close_month() SELECT 1;
         CREATE FUNCTION vat(x decimal(10,2)) RETURNS decimal(10,2) DETERMINISTIC RETURN x * 0.19;
         CREATE INDEX ix_orders_total ON orders (total);
         CREATE TRIGGER orders_touch BEFORE UPDATE ON orders FOR EACH ROW SET NEW.total = NEW.total;",
    );
    let mut h = engine(&rig, vec![rig.other_connection("my1", o)], |e| e.secrets = stored(&[("my1", MY_PASSWORD)]));
    let load = |h: &mut Harness, request: SchemaRequest| common::schema(h, "my1", request);
    let SchemaPart::Databases(dbs) = load(&mut h, SchemaRequest::Databases) else { panic!() };
    assert!(dbs.contains(&"app".to_string()) && dbs.contains(&"information_schema".to_string()), "{dbs:?}");
    let SchemaPart::Schemas(schemas) = load(&mut h, SchemaRequest::Schemas { database: None }) else { panic!() };
    assert!(schemas.contains(&"app".to_string()), "{schemas:?}");
    let app = SchemaPath::new(Some("app"), None);
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: app.clone() }) else { panic!() };
    let t: Vec<(&str, TableKind)> = tables.iter().map(|t| (t.name.as_str(), t.kind)).collect();
    assert_eq!(t, [("big", TableKind::View), ("customers", TableKind::Table), ("orders", TableKind::Table)]);
    // Without a database, the session's.
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: SchemaPath::default() }) else { panic!() };
    assert_eq!(tables.len(), 3);
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: app.clone(), table: "orders".into() }) else { panic!() };
    let c: Vec<(&str, &str, ColumnKind, bool, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind, c.nullable, c.key)).collect();
    // The declared type as the server writes it: MariaDB keeps the display width.
    let int = if o == Other::Mariadb { "int(11)" } else { "int" };
    assert_eq!(
        c,
        [
            ("id", int, ColumnKind::Integer, false, KeyKind::Primary),
            ("customer_id", int, ColumnKind::Integer, true, KeyKind::Foreign),
            ("total", "decimal(10,2)", ColumnKind::Decimal, true, KeyKind::None),
        ]
    );
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: app, table: "customers".into() }) else { panic!() };
    let c: Vec<(&str, &str, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.key)).collect();
    assert_eq!(c, [("id", int, KeyKind::Primary), ("email", "varchar(200)", KeyKind::Unique), ("name", "text", KeyKind::None)]);

    // The tree's levels: the database's procedures and functions, a table's indexes (the
    // foreign key's own among them) and triggers.
    let app = SchemaPath::new(Some("app"), None);
    let SchemaPart::Routines(routines) = load(&mut h, SchemaRequest::Routines { path: app.clone() }) else { panic!() };
    let r: Vec<(&str, RoutineKind)> = routines.iter().map(|r| (r.name.as_str(), r.kind)).collect();
    assert_eq!(r, [("close_month", RoutineKind::Procedure), ("vat", RoutineKind::Function)]);
    let SchemaPart::TableObjects(objects) = load(&mut h, SchemaRequest::TableObjects { path: app, table: "orders".into() }) else { panic!() };
    let ix: Vec<&str> = objects.indexes.iter().map(|i| i.name.as_str()).collect();
    assert!(ix.contains(&"PRIMARY") && ix.contains(&"ix_orders_total"), "{ix:?}");
    assert_eq!(objects.triggers, [TriggerInfo { name: "orders_touch".into(), fires: "before update".into() }]);

    // A profile without a database: the tree starts from the databases; a database's tables and
    // columns come by its name; without one there is no current database, so no tables.
    let mut none = rig.other_connection("my0", o);
    none.database = None;
    let mut h = engine(&rig, vec![none], |e| e.secrets = stored(&[("my0", MY_PASSWORD)]));
    let load0 = |h: &mut Harness, request: SchemaRequest| common::schema(h, "my0", request);
    let SchemaPart::Databases(dbs) = load0(&mut h, SchemaRequest::Databases) else { panic!() };
    assert!(dbs.contains(&"app".to_string()), "{dbs:?}");
    let SchemaPart::Schemas(schemas) = load0(&mut h, SchemaRequest::Schemas { database: None }) else { panic!() };
    assert!(schemas.contains(&"app".to_string()), "{schemas:?}");
    let app = SchemaPath::new(Some("app"), None);
    let SchemaPart::Tables(tables) = load0(&mut h, SchemaRequest::Tables { path: app.clone() }) else { panic!() };
    assert_eq!(tables.len(), 3, "{tables:?}");
    let SchemaPart::Columns(columns) = load0(&mut h, SchemaRequest::Columns { path: app, table: "orders".into() }) else { panic!() };
    assert_eq!(columns.len(), 3, "{columns:?}");
    let SchemaPart::Tables(tables) = load0(&mut h, SchemaRequest::Tables { path: SchemaPath::default() }) else { panic!() };
    assert!(tables.is_empty(), "{tables:?}");
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn local_joins_mssql_and_mysql() {
    let rig = Rig::start_with(&[], &[Other::Mssql, Other::Mysql]);
    rig.sqlcmd(
        "CREATE TABLE dbo.orders (id int, customer_id uniqueidentifier, total decimal(20,4), code char(6));
         INSERT INTO dbo.orders VALUES
           (1, 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', 10.50, 'ab'),
           (2, 'B0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A12', 1234567890123.4567, 'cd'),
           (3, 'C0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A13', 1, 'zz');",
    );
    rig.mysql(
        Other::Mysql,
        "CREATE TABLE customers (id char(36) PRIMARY KEY, name varchar(20), code varchar(6));
         INSERT INTO customers VALUES
           ('a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'Alice', 'ab'),
           ('b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12', 'Bob', 'cd');",
    );
    let mut ms = rig.other_connection("ms", Other::Mssql);
    ms.database = Some("master".into());
    let my = rig.other_connection("my", Other::Mysql);
    let mut h = engine(&rig, vec![ms, my], |e| e.secrets = stored(&[("ms", MSSQL_PASSWORD), ("my", MY_PASSWORD)]));
    let pin = |h: &mut Harness, name: &str, conn: &str, sql: &str, trim: bool| common::done(common::pin(h, name, conn, sql, trim));
    assert_eq!(pin(&mut h, "orders", "ms", "SELECT * FROM dbo.orders", true), 3);
    assert_eq!(pin(&mut h, "customers", "my", "SELECT * FROM customers", false), 2);
    h.open(9, LOCAL_CONNECTION_ID);
    // SQL Server's upper-case GUIDs are lower-cased when pinned, so they meet MySQL's keys.
    let join = "SELECT o.id, c.name, o.total, typeof(o.total) FROM orders o JOIN customers c ON c.id = o.customer_id ORDER BY o.id";
    let r = h.run(9, join, false);
    assert!(r.summary.error.is_none(), "{:?}", r.summary.error);
    assert_eq!(r.rows(0), [["1", "Alice", "10.5", "text"], ["2", "Bob", "1234567890123.4567", "text"]]);
    // 17 digits are more than SQLite's numbers hold: the column is exact text, and still a
    // number to compare with.
    let r = h.run(9, "SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total > 5 ORDER BY total DESC)", false);
    assert_eq!(r.text(0, 0, 0), "2,1");
    let r = h.run(9, "SELECT count(*) FROM orders o JOIN customers c ON c.code = o.code", false);
    assert_eq!(r.text(0, 0, 0), "2", "char(6) keys trimmed");
    let r = h.run(9, "SELECT name, type FROM pragma_table_info('orders')", false);
    assert_eq!(r.rows(0), [["id", "INTEGER"], ["customer_id", "GUID TEXT"], ["total", "DECIMAL TEXT"], ["code", "TEXT"]]);
}

/// The round trip through Local (see `common::round_trip`) on `o`: integers, unsigned and
/// `bit(64)` keys beyond `i64::MAX`, decimals too wide for doubles and ones that fit, doubles,
/// `tinyint(1)` booleans, text, bytes, dates and times. The server's answers are the expected
/// ones.
fn round_trip_of(o: Other) {
    use common::{Trip, round_trip, same_bool, same_number, same_text};
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "USE app;
         CREATE TABLE ints (id int PRIMARY KEY, v bigint);
         INSERT INTO ints VALUES (1, NULL), (2, 0), (3, -1), (4, -9223372036854775808), (5, 9223372036854775807), (6, 2), (7, 10), (8, 2);
         CREATE TABLE unsigned_keys (id int PRIMARY KEY, v bigint unsigned);
         INSERT INTO unsigned_keys VALUES (1, 0), (2, 5), (3, 9223372036854775807), (4, 9223372036854775808), (5, 18446744073709551615),
           (6, NULL), (7, 18446744073709551614), (8, 10);
         CREATE TABLE bits (id int PRIMARY KEY, v bit(64));
         INSERT INTO bits VALUES (1, 0), (2, 5), (3, 0xFFFFFFFFFFFFFFFF), (4, 0x8000000000000000), (5, NULL), (6, 10);
         CREATE TABLE wide (id int PRIMARY KEY, v decimal(65,30));
         INSERT INTO wide VALUES (1, NULL), (2, 0), (3, 10.50), (4, 10.5), (5, 12345678901234567890123456789012345.123456789012345678901234567891),
           (6, -12345678901234567890123456789012345.1), (7, 0.000000000000000000000000000001), (8, 9), (9, 100), (10, 0.1),
           (11, 1234567890123456), (12, -3);
         CREATE TABLE fits (id int PRIMARY KEY, v decimal(12,2));
         INSERT INTO fits VALUES (1, 10.50), (2, -3), (3, 9), (4, 100), (5, NULL), (6, 0.1), (7, 1234567890.12), (8, 10.5);
         CREATE TABLE floats (id int PRIMARY KEY, v double);
         INSERT INTO floats VALUES (1, 0.1), (2, -0.0), (3, 0), (4, 1e308), (5, 2.2250738585072014e-308), (6, NULL), (7, 9), (8, 100);
         CREATE TABLE bools (id int PRIMARY KEY, v tinyint(1));
         INSERT INTO bools VALUES (1, 1), (2, 0), (3, NULL), (4, 1);
         CREATE TABLE texts (id int PRIMARY KEY, v varchar(10));
         INSERT INTO texts VALUES (1, 'a'), (2, 'B'), (3, 'b '), (4, ''), (5, 'ä'), (6, NULL), (7, '10'), (8, '9');
         CREATE TABLE bytes (id int PRIMARY KEY, v varbinary(4));
         INSERT INTO bytes VALUES (1, 0x00), (2, ''), (3, 0xff10), (4, 0x01), (5, NULL);
         CREATE TABLE days (id int PRIMARY KEY, v date);
         INSERT INTO days VALUES (1, '2024-02-29'), (2, '1000-01-01'), (3, '9999-12-31'), (4, NULL), (5, '2024-01-01');
         CREATE TABLE stamps (id int PRIMARY KEY, v datetime(3));
         INSERT INTO stamps VALUES (1, '2024-02-29 13:45:01.123'), (2, '2024-02-29 13:45:01'), (3, '2024-02-29 09:00:00'), (4, NULL),
           (5, '2024-02-29 00:00:00');
         CREATE TABLE smalls (id int PRIMARY KEY, v tinyint unsigned);
         INSERT INTO smalls VALUES (1, 0), (2, 255), (3, 9), (4, 10), (5, NULL);
         CREATE TABLE mediums (id int PRIMARY KEY, v mediumint);
         INSERT INTO mediums VALUES (1, -8388608), (2, 8388607), (3, 9), (4, 10), (5, NULL);
         CREATE TABLE years (id int PRIMARY KEY, v year);
         INSERT INTO years VALUES (1, 2024), (2, 1901), (3, 2155), (4, NULL), (5, 1999);
         CREATE TABLE small_bits (id int PRIMARY KEY, v bit(8));
         INSERT INTO small_bits VALUES (1, b'00000101'), (2, b'11111111'), (3, b'00001010'), (4, NULL);
         CREATE TABLE singles (id int PRIMARY KEY, v float);
         INSERT INTO singles VALUES (1, 1.5), (2, 0.1), (3, 9), (4, 100), (5, NULL);
         CREATE TABLE padded (id int PRIMARY KEY, v char(4));
         INSERT INTO padded VALUES (1, 'ab'), (2, 'ab  '), (3, 'abcd'), (4, NULL), (5, 'AB');
         CREATE TABLE world_text (id int PRIMARY KEY, v varchar(10));
         INSERT INTO world_text VALUES (1, 'ά'), (2, 'α'), (3, 'ΐ'), (4, 'Ι'), (5, 'й'), (6, 'и'), (7, 'Ё'), (8, 'е'), (9, 'Việt'), (10, 'viet'),
           (11, NULL), (12, 'ø'), (13, 'O'), (14, 'ła'), (15, 'LA'), (18, 'ŧ'), (19, 't'), (20, 'ς'), (21, 'σ'), (22, 'Σ'), (23, 'ך'), (24, 'כ'),
           (25, 'ﬁ'), (26, 'fi'), (27, 'Ａ'), (28, 'ﺑ'), (29, 'ب'), (30, 'שׁ'), (31, 'ש'), (32, 'x²'), (33, 'x2'), (34, 'і'), (35, 'ŋa'), (36, 'nz'),
           (37, 'æ'), (38, 'b'), (39, 'þ'), (40, 'z'), (41, 'Œ'), (42, 'ґ'), (43, 'г'), (44, 'ә'), (45, 'ئ'), (46, 'ي'), (47, 'ə'), (48, 'ʃ'), (49, 'ђ'),
           (50, 'ae'), (51, 'æb'), (52, 'az'), (53, 'ȸ'), (54, 'db'), (55, 'ʦ'), (56, 'ts'), (57, 'œuvre'), (58, 'opera');
         CREATE TABLE greek_text (id int PRIMARY KEY, v varchar(10) COLLATE utf8mb4_general_ci);
         INSERT INTO greek_text VALUES (1, 'ς'), (2, 'σ'), (3, 'Σ'), (4, 'ך'), (5, 'כ'), (6, NULL), (7, 'οδός'), (8, 'ΟΔΟΣ'), (9, 'і'), (10, 'а'), (11, 'Ђ'),
           (12, 'я'), (13, 'ŋ'), (14, 'z');
         CREATE TABLE accented_greek (id int PRIMARY KEY, v varchar(10) COLLATE utf8mb4_0900_as_ci);
         INSERT INTO accented_greek VALUES (1, 'ς'), (2, 'σ'), (3, 'Σ'), (4, 'ך'), (5, 'כ'), (6, NULL), (7, 'שׁ'), (8, 'ש'), (9, 'ﬁ'), (10, 'fi'),
           (11, 'еж'), (12, 'ёж'), (13, 'её'), (14, 'ёе'), (15, 'αβ'), (16, 'άβ'), (17, 'αά'), (18, 'άα'), (19, 'æ'), (20, 'ae'), (21, 'áe'),
           (22, 'é'), (23, 'è'), (24, 'aé'), (25, 'ä');
         CREATE TABLE unicode_text (id int PRIMARY KEY, v varchar(10) COLLATE utf8mb4_unicode_ci);
         INSERT INTO unicode_text VALUES (1, 'æ'), (2, 'ae'), (3, 'æb'), (4, 'az'), (5, 'b'), (6, 'œuvre'), (7, 'oe'), (8, 'opera'), (9, 'ȸ'),
           (10, 'db'), (11, 'þ'), (12, 'z'), (13, 'Straße'), (14, 'strasse'), (15, NULL), (16, 'ŋa'), (17, 'nz'), (18, 'і'), (19, 'й');
         CREATE TABLE unicode_520_text (id int PRIMARY KEY, v varchar(10) COLLATE utf8mb4_unicode_520_ci);
         INSERT INTO unicode_520_text VALUES (1, 'æ'), (2, 'ae'), (3, 'æb'), (4, 'az'), (5, 'b'), (6, 'œuvre'), (7, 'oe'), (8, 'opera'), (9, 'ȸ'),
           (10, 'db'), (11, 'þ'), (12, 'z'), (13, 'Straße'), (14, 'strasse'), (15, NULL), (16, 'ŋa'), (17, 'nz'), (18, 'і'), (19, 'й');
         CREATE TABLE ukrainian_text (id int PRIMARY KEY, v varchar(10));
         INSERT INTO ukrainian_text VALUES (1, 'ї'), (2, 'і'), (3, 'и'), (4, 'Ї'), (5, 'й'), (6, 'я');
         CREATE TABLE exact_text (id int PRIMARY KEY, v varchar(10) COLLATE utf8mb4_bin);
         INSERT INTO exact_text VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'b '), (5, NULL);
         CREATE TABLE moods (id int PRIMARY KEY, v enum('sad', 'ok', 'happy', 'Ärger'));
         INSERT INTO moods VALUES (1, 'happy'), (2, 'sad'), (3, 'ok'), (4, NULL), (5, 'sad'), (6, 'OK'), (7, 'Ärger');
         CREATE TABLE exact_moods (id int PRIMARY KEY, v enum('b', 'B', 'a') COLLATE utf8mb4_bin);
         INSERT INTO exact_moods VALUES (1, 'a'), (2, 'B'), (3, 'b'), (4, NULL), (5, 'a');
         CREATE TABLE tags (id int PRIMARY KEY, v set('a', 'b', 'c'));
         INSERT INTO tags VALUES (1, 'a,c'), (2, 'b'), (3, ''), (4, NULL), (5, 'c'), (6, 'a,b'), (7, 'c,a'), (8, 'A,B,C');
         CREATE TABLE docs (id int PRIMARY KEY, v json);
         INSERT INTO docs VALUES (1, '{\"a\": 1, \"b\": [1, 2]}'), (2, '[]'), (3, NULL), (4, '\"x\"');
         CREATE TABLE clock (id int PRIMARY KEY, v time(3));
         INSERT INTO clock VALUES (1, '13:45:01.123'), (2, '13:45:01'), (3, '09:00:00'), (4, NULL), (5, '-01:00:00'), (6, '100:00:00');
         CREATE TABLE moments (id int PRIMARY KEY, v timestamp);
         INSERT INTO moments VALUES (1, '2024-02-29 13:45:01'), (2, '2024-02-29 09:00:00'), (3, NULL), (4, '2024-02-29 00:00:00');
         CREATE TABLE blobs (id int PRIMARY KEY, v blob);
         INSERT INTO blobs VALUES (1, 0x00), (2, ''), (3, 0xff10), (4, NULL);",
    );
    let mut h = engine(&rig, vec![rig.other_direct("my", o)], |e| e.secrets = stored(&[("my", MY_PASSWORD)]));
    h.open(1, "my");
    h.open(2, LOCAL_CONNECTION_ID);
    let trips = [
        Trip::new("ints", same_number).probes(&["2", "-9223372036854775808", "1.5"]),
        Trip::new("unsigned_keys", same_number).probes(&["5", "9223372036854775807"]).exact(),
        // MySQL 8.4 counts 4 distinct values in this column of 5 (`count(DISTINCT v + 0)` is 5).
        Trip::new("bits", same_number).probes(&["5"]).exact().skip(&["SELECT count(DISTINCT v) FROM {t}"]),
        Trip::new("wide", same_number).probes(&["0", "10.5", "9", "-3"]).exact(),
        Trip::new("fits", same_number).probes(&["0", "10.5", "9", "1234567890.12"]),
        Trip::new("floats", same_number).probes(&["0", "0.1", "1e308"]),
        Trip::new("bools", same_bool).probes(&["1"]),
        Trip::new("texts", same_text).probes(&["'a'", "'b'", "'Ä'"]),
        Trip::new("bytes", same_text),
        Trip::new("days", same_text).probes(&["'2024-02-29'"]),
        Trip::new("stamps", same_text).probes(&["'2024-02-29 13:45:01'", "'2024-02-29'"]),
        Trip::new("smalls", same_number).probes(&["9", "255"]),
        Trip::new("mediums", same_number).probes(&["9", "-8388608"]),
        Trip::new("years", same_number).probes(&["2024"]),
        Trip::new("small_bits", same_number).probes(&["5"]),
        Trip::new("singles", same_number).probes(&["1.5"]),
        Trip::new("padded", same_text).probes(&["'ab'", "'AB  '"]),
        Trip::new("exact_text", same_text).probes(&["'a'", "'b'"]),
        // Accents beyond Latin under the server's default collation (`utf8mb4_0900_ai_ci`,
        // MariaDB's `utf8mb4_uca1400_ai_ci`): Greek tonos and dialytika, Cyrillic `ё` (`й` is a
        // letter of its own), Vietnamese stacked marks, letters with a stroke (`ŧ` is no `t`).
        // Greek's final `ς` is `σ`; so are Hebrew's final letters, ligatures, fullwidth letters,
        // superscripts and Arabic's presentation forms their letters, and Hebrew's points accents.
        // Letters beyond the basic alphabets sort among them (`і` after `и`, `ŋ` after `n`, `þ`
        // after `z`, `ئ` and `ي` apart), and the letters it takes for two as those (`æb` before
        // `az`, `ȸ` is `db`, `œuvre` before `opera`).
        Trip::new("world_text", same_text)
            .probes(&["'α'", "'и'", "'е'", "'viet'", "'t'", "'σ'", "'כ'", "'fi'", "'a'", "'ب'", "'ש'", "'x2'", "'і'", "'n'", "'œ'", "'г'", "'æ'", "'oe'"]),
        // `utf8mb4_general_ci` takes `ς` for `σ`, and no other form for its letter; it weighs a
        // letter by its capital's code point (`Ђ` and `і` before `а`).
        Trip::new("greek_text", same_text).probes(&["'σ'", "'כ'", "'οδος'", "'а'"]),
        // `_as_ci`: the forms are still their letters, but a point is an accent. The accents of
        // letters in the same place meet, left to right (`её` before `ёе`), in the server's order
        // (`é` before `è`), and `æ` sorts after `ae` with any accents.
        Trip::new("accented_greek", same_text).probes(&["'σ'", "'כ'", "'ש'", "'fi'", "'ёе'", "'ae'", "'é'"]),
        // The algorithm's older versions: 4.0.0 takes `œ` for `oe` but keeps `æ` and `ȸ` letters of
        // their own, 5.2.0 takes all three for two letters.
        Trip::new("unicode_text", same_text).probes(&["'æ'", "'ae'", "'oe'", "'db'", "'strasse'"]),
        Trip::new("unicode_520_text", same_text).probes(&["'æ'", "'ae'", "'oe'", "'db'", "'strasse'"]),
        // Ukrainian `ї` is `і` without its accent, and `і` sorts between `и` and `й`.
        Trip::new("ukrainian_text", same_text).probes(&["'і'", "'й'"]),
        // An enum sorts in the order its values were declared, a set by its bits, and both
        // equal text by their collation. MySQL compares them with text by `<` and `>` as text,
        // which Local does not copy (PLAN section 9).
        Trip::new("moods", same_text).probes(&["'ok'", "'HAPPY'", "'ärger'"]).skip(&[
            "SELECT id FROM {t} WHERE v < 'ok' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'ok' ORDER BY id",
            "SELECT id FROM {t} WHERE v < 'HAPPY' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'HAPPY' ORDER BY id",
            "SELECT id FROM {t} WHERE v < 'ärger' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'ärger' ORDER BY id",
        ]),
        Trip::new("exact_moods", same_text)
            .probes(&["'b'"])
            .skip(&["SELECT id FROM {t} WHERE v < 'b' ORDER BY id", "SELECT id FROM {t} WHERE v > 'b' ORDER BY id"]),
        Trip::new("tags", same_text).probes(&["'a,c'", "'B'"]).skip(&[
            "SELECT id FROM {t} WHERE v < 'a,c' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'a,c' ORDER BY id",
            "SELECT id FROM {t} WHERE v < 'B' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'B' ORDER BY id",
        ]),
        Trip::new("docs", same_text).values_only(),
        Trip::new("clock", same_text).probes(&["'13:45:01'", "'09:00'"]),
        Trip::new("moments", same_text).probes(&["'2024-02-29 09:00:00'", "'2024-02-29'"]),
        Trip::new("blobs", same_text),
    ];
    let problems = round_trip(&mut h, "my", 1, 2, &trips);
    assert!(problems.is_empty(), "{} differences on {o:?}:\n{}", problems.len(), problems.join("\n"));
}
