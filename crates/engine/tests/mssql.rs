//! The SQL Server driver against `mcr.microsoft.com/mssql/server:2022-latest` behind an sshd, in
//! Docker.
//!
//! These tests need Docker and are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p kvero-engine --test mssql -- --ignored --test-threads=3
//! ```
//!
//! Each test starts its own containers (`kvero-test-engine-…`, see `common/mod.rs`): an sshd
//! publishing port 22 on a loopback port Docker picks, and SQL Server in the sshd's network
//! namespace on port 1435 with a certificate for `localhost` from the rig's CA, reachable through
//! the tunnel as `localhost:1435` and, for the tests without SSH, on a published loopback port.
//! Everything is removed when a test ends, also when it fails. SQL Server takes 10 to 30 s to
//! start.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Harness, MSSQL_PASSWORD, Other, Rig, Target, tx_state};
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{ColumnKind, MessageLevel, SqlPosition, Stage};
use kvero_core::schema::{KeyKind, RoutineKind, SchemaPart, SchemaPath, SchemaRequest, TableKind, TriggerInfo};
use kvero_core::secrets::Secrets;
use kvero_core::value::Cell;
use kvero_engine::{Command, EngineOptions, Event, TabEvent, TxState};

const T: Duration = Duration::from_secs(30);

/// An engine with `conns` and the rig's SSH profile, answering with the `sa` password.
fn engine(rig: &Rig, conns: Vec<Connection>, tweak: impl FnOnce(&mut EngineOptions)) -> Harness {
    common::engine(rig, conns, MSSQL_PASSWORD, tweak)
}

/// Secrets with the `sa` password stored for `ids`, so no prompt is needed.
fn stored(ids: &[&str]) -> Arc<Secrets> {
    common::stored(&ids.iter().map(|id| (*id, MSSQL_PASSWORD)).collect::<Vec<_>>())
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn types_batches_messages_errors_transactions() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd("CREATE DATABASE shop");
    let ms = rig.other_connection("ms1", Other::Mssql);
    let mut h = engine(&rig, vec![ms], |_| {});
    h.open(1, "ms1");

    let types = "CREATE TABLE #types (
          ti tinyint, si smallint, i int, bi bigint, b bit, d decimal(10,2), n numeric(38,10), m money,
          sm smallmoney, r real, f float, c char(5), vc varchar(20), vmax varchar(max), nc nchar(3),
          nv nvarchar(20), nmax nvarchar(max), bin binary(3), vb varbinary(10), u uniqueidentifier,
          dt date, tm time, tm3 time(3), dtm datetime, sdt smalldatetime, dt2 datetime2, dt23 datetime2(3),
          dto datetimeoffset, x xml, rv rowversion, sv sql_variant);
        INSERT INTO #types (ti, si, i, bi, b, d, n, m, sm, r, f, c, vc, vmax, nc, nv, nmax, bin, vb, u, dt, tm, tm3,
          dtm, sdt, dt2, dt23, dto, x, sv) VALUES (255, -32768, 2147483647, 9223372036854775807, 1, 12345678.90,
          -1234567890123456789012345678.0123456789, 922337203685477.5807, -214748.3648, 1.5, 3.141592653589793,
          'ab', 'grüße ''x''', REPLICATE(CAST('y' AS varchar(max)), 9000), N'äö', N'東京', N'𝄞 clef', 0x00FF10, 0xCAFE,
          '6F9619FF-8B86-D011-B42D-00C04FC964FF', '2024-02-29', '13:45:00.1234567', '13:45:00.123',
          '2024-02-29 13:45:01.123', '2024-02-29 13:45:29', '2024-02-29 13:45:01.1234567', '0001-01-01 00:00:00.5',
          '2024-02-29 13:45:01.1234567 +02:00', '<a>1</a>', CAST(42 AS int));
        INSERT INTO #types (i) VALUES (NULL);
        SELECT ti, si, i, bi, b, d, n, m, sm, r, f, c, vc, vmax, nc, nv, nmax, bin, vb, u, dt, tm, tm3, dtm, sdt, dt2, dt23,
          dto, x, sv FROM #types ORDER BY CASE WHEN i IS NULL THEN 1 ELSE 0 END;";
    let o = h.run(1, types, false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.sets.len(), 1);
    let cols: Vec<(&str, &str, ColumnKind)> = o.sets[0].columns().iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind)).collect();
    use ColumnKind as K;
    let vmax = "y".repeat(9000);
    let want: Vec<(&str, &str, ColumnKind, &str)> = vec![
        ("ti", "tinyint", K::Integer, "255"),
        ("si", "smallint", K::Integer, "-32768"),
        ("i", "int", K::Integer, "2147483647"),
        ("bi", "bigint", K::Integer, "9223372036854775807"),
        ("b", "bit", K::Bool, "true"),
        ("d", "decimal(10,2)", K::Decimal, "12345678.90"),
        ("n", "numeric(38,10)", K::Decimal, "-1234567890123456789012345678.0123456789"),
        ("m", "money", K::Decimal, "922337203685477.5807"),
        ("sm", "smallmoney", K::Decimal, "-214748.3648"),
        ("r", "real", K::Float, "1.5"),
        ("f", "float", K::Float, "3.141592653589793"),
        ("c", "char(5)", K::Text, "ab   "),
        ("vc", "varchar(20)", K::Text, "grüße 'x'"),
        ("vmax", "varchar(max)", K::Text, &vmax),
        ("nc", "nchar(3)", K::Text, "äö "),
        ("nv", "nvarchar(20)", K::Text, "東京"),
        ("nmax", "nvarchar(max)", K::Text, "𝄞 clef"),
        ("bin", "binary(3)", K::Binary, "0x00FF10"),
        ("vb", "varbinary(10)", K::Binary, "0xCAFE"),
        ("u", "uniqueidentifier", K::Uuid, "6F9619FF-8B86-D011-B42D-00C04FC964FF"),
        ("dt", "date", K::Date, "2024-02-29"),
        ("tm", "time(7)", K::Time, "13:45:00.1234567"),
        ("tm3", "time(3)", K::Time, "13:45:00.123"),
        ("dtm", "datetime", K::Timestamp, "2024-02-29 13:45:01.123"),
        ("sdt", "smalldatetime", K::Timestamp, "2024-02-29 13:45:00"),
        ("dt2", "datetime2(7)", K::Timestamp, "2024-02-29 13:45:01.1234567"),
        ("dt23", "datetime2(3)", K::Timestamp, "0001-01-01 00:00:00.500"),
        ("dto", "datetimeoffset(7)", K::TimestampTz, "2024-02-29 13:45:01.1234567 +02:00"),
        ("x", "xml", K::Other, "<a>1</a>"),
        ("sv", "sql_variant", K::Other, "42"),
    ];
    for (i, (name, type_name, kind, text)) in want.iter().enumerate() {
        assert_eq!(cols[i], (*name, *type_name, *kind), "column {i}");
        assert_eq!(o.text(0, 0, i), *text, "value of {name}");
        assert_eq!(o.text(0, 1, i), "NULL", "NULL of {name}");
    }
    assert_eq!(o.sets[0].cell(0, 0), Some(Cell::Int(255)));
    assert_eq!(o.sets[0].cell(0, 4), Some(Cell::Bool(true)));
    assert_eq!(o.sets[0].cell(0, 17), Some(Cell::Bytes(&[0, 255, 16])));
    let texts: Vec<&str> = o.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["1 row affected", "1 row affected"]);

    let info = h.seen.iter().find_map(|e| match e {
        Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } => Some(info.clone()),
        _ => None,
    });
    let info = info.expect("connected");
    assert!(info.tls, "prefer encrypts the session");
    assert!(info.server_version.as_deref().unwrap_or("").starts_with("16."), "{info:?}");
    assert_eq!(info.database.as_deref(), Some("master"));

    // GO batches (GO 3 runs its batch three times), several result sets in one batch, PRINT
    // and RAISERROR below severity 11 as messages, row counts.
    let o = h.run(
        1,
        "CREATE TABLE #t (id int)\nGO\nINSERT INTO #t VALUES (1)\nGO 3\n\
         SELECT count(*) AS n FROM #t; PRINT 'hello'; SELECT 'x' AS a, 2 AS b;\n\
         RAISERROR('careful %d', 10, 1, 42) WITH NOWAIT; UPDATE #t SET id = 5",
        false,
    );
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.statements.len(), 5, "1 + 3 + 1 batch runs");
    assert_eq!(o.sets.len(), 2);
    assert_eq!(o.rows(0), [["3"]]);
    assert_eq!(o.rows(1), [["x", "2"]]);
    let m: Vec<(MessageLevel, &str)> = o.messages.iter().map(|m| (m.level, m.text.as_str())).collect();
    assert_eq!(
        m,
        [
            (MessageLevel::Info, "1 row affected"),
            (MessageLevel::Info, "1 row affected"),
            (MessageLevel::Info, "1 row affected"),
            (MessageLevel::Info, "hello"),
            (MessageLevel::Info, "careful 42"),
            (MessageLevel::Info, "3 rows affected"),
        ]
    );
    assert_eq!(o.summary.rows_affected, Some(6));

    // An error with its line in the run's text; the batches after it do not run.
    let o = h.run(1, "SELECT 1\nGO\nSELECT 2\nSELECT nope FROM #t\nGO\nSELECT 3", false);
    let e = o.summary.error.clone().expect("error");
    assert_eq!((e.stage, e.server_code().as_deref()), (Stage::Query, Some("207")), "{e:?}");
    assert_eq!(e.position, Some(SqlPosition::Line(4)));
    assert_eq!(o.statements.len(), 2);

    // USE changes the database the status bar shows.
    h.seen.clear();
    let o = h.run(1, "USE shop; SELECT DB_NAME()", false);
    assert_eq!(o.text(0, 0, 0), "shop");
    assert!(o.messages.iter().any(|m| m.text.contains("Changed database context to 'shop'")), "{:?}", o.messages);
    h.wait_for(T, |e| matches!(e, Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } if info.database.as_deref() == Some("shop")));

    // Transaction state follows the server's transaction descriptor.
    h.seen.clear();
    h.run(1, "BEGIN TRANSACTION", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Open));
    h.run(1, "ROLLBACK", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Idle));

    // The password was asked once; a second tab and the schema session reuse it.
    h.open(2, "ms1");
    assert_eq!(h.run(2, "SELECT 2", false).text(0, 0, 0), "2");
    h.send(Command::LoadSchema { connection: "ms1".into(), request: SchemaRequest::Databases });
    h.wait_for(T, |e| matches!(e, Event::Schema { result: Ok(_), .. }));
    assert_eq!(h.asked, ["host key", "database password ms1 retry=false"]);
}

/// See [`common::cancel_and_reconnect`]: an Attention cancels, and `KILL` drops the session.
#[test]
#[ignore = "needs Docker; see the file header"]
fn cancel_and_reconnect() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    common::cancel_and_reconnect(&Target::mssql(&rig));
}

/// A paused result of some 600 MB through SSH: see [`common::paused_big_result`].
#[test]
#[ignore = "needs Docker; see the file header"]
fn paused_big_result_through_ssh_holds_nothing_up() {
    let _alone = common::alone();
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    common::paused_big_result(&Target::mssql(&rig), 5_000_000);
}

/// See [`common::paging`] and [`common::memory_budget_and_paused_timeout`].
#[test]
#[ignore = "needs Docker; see the file header"]
fn paging_pauses_reading_and_cancel_while_paused() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let t = Target::mssql(&rig);
    common::paging(&t);
    common::memory_budget_and_paused_timeout(&t);
}

/// See [`common::paused_cancel_is_isolated`]: the Attention that gives up a paused result does
/// not reach the next batch, nor roll back the transaction.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_cancel_for_a_paused_result_does_not_hit_the_next_query() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    common::paused_cancel_is_isolated(&Target::mssql(&rig));
}

/// See [`common::cancel_while_rows_stream_counts_the_rows_delivered`]. SQL Server ends the
/// statement it stops with a DONE of its own, which delivers the rows read since the last full
/// chunk, and acknowledges the Attention only after that, so no counted row is left undelivered.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_cancel_while_rows_stream_counts_the_rows_delivered() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    common::cancel_while_rows_stream_counts_the_rows_delivered(&Target::mssql(&rig));
}

/// See [`common::error_while_rows_stream_counts_the_rows_delivered`]: the division by zero is an
/// error message in the response, which goes on to the statement's DONE.
#[test]
#[ignore = "needs Docker; see the file header"]
fn an_error_while_rows_stream_counts_the_rows_delivered() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    common::error_while_rows_stream_counts_the_rows_delivered(&Target::mssql(&rig));
}

/// A server that knows only outdated TLS (TLS 1.0 with a CBC cipher and RSA key exchange)
/// refuses the `rustls` handshake. The login asks whether outdated TLS may be used; allowed, it gets through
/// OpenSSL and says so, with the certificate checked in `verify`. Declined, the refusal is the
/// error. A profile with `tls_legacy` asks nothing. Only a build with `legacy-tls` has OpenSSL.
#[test]
#[ignore = "needs Docker; see the file header"]
#[cfg(feature = "legacy-tls")]
fn outdated_tls_is_asked_for_and_works() {
    use kvero_engine::{Answer, PromptKind};

    let rig = Rig::start_with(&[], &[Other::MssqlLegacy]);
    let old = rig.other_connection("ml1", Other::MssqlLegacy);
    let mut h = engine(&rig, vec![], |_| {});

    // Declined: the server's refusal, at the TLS stage.
    let (_, r) = common::test_steps(&mut h, 1, old.clone(), &rig);
    let e = r.expect_err("no outdated TLS without leave");
    assert_eq!(e.stage, Stage::Tls, "{e:?}");
    assert!(h.asked.contains(&"legacy tls ml1".to_string()), "{:?}", h.asked);

    // Allowed: through OpenSSL, as the session says.
    h.answer = Box::new(|k| match k {
        PromptKind::LegacyTls { .. } => Answer::Allow { remember: false },
        k => common::answers(MSSQL_PASSWORD)(k),
    });
    h.asked.clear();
    let (steps, r) = common::test_steps(&mut h, 2, old.clone(), &rig);
    let info = r.unwrap_or_else(|e| panic!("connected with outdated TLS: {e:?}; asked {:?}", h.asked));
    assert!(info.tls && info.legacy_tls, "{info:?}");
    assert!(steps.contains(&Stage::Tls), "{steps:?}");
    assert_eq!(h.asked.iter().filter(|a| a.starts_with("legacy tls")).count(), 1, "{:?}", h.asked);

    // `verify` checks the certificate through OpenSSL too: the rig's CA passes, the system's
    // roots do not know it.
    let mut verify = old.clone();
    verify.tls = Some(TlsMode::Verify);
    verify.tls_ca = Some(rig.ca.display().to_string());
    let (_, r) = common::test_steps(&mut h, 3, verify.clone(), &rig);
    assert!(r.expect("the rig's CA checks out").legacy_tls);
    verify.tls_ca = None;
    let (_, r) = common::test_steps(&mut h, 4, verify, &rig);
    let e = r.expect_err("an unknown CA");
    assert_eq!(e.stage, Stage::Tls, "{e:?}");
    assert!(e.message.contains("with outdated TLS allowed"), "{}", e.message);

    // The profile allows it: no question, and a tab runs on it.
    let mut saved = old;
    saved.tls_legacy = true;
    let mut h = engine(&rig, vec![saved], |_| {});
    h.open(1, "ml1");
    let o = h.run(1, "SELECT 42 AS answer", true);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.text(0, 0, 0), "42");
    assert!(!h.asked.iter().any(|a| a.starts_with("legacy tls")), "{:?}", h.asked);
}

/// A profile with `tls_legacy` also reaches a current server, through OpenSSL: allowing outdated
/// TLS does not stop a server that was upgraded since. A build without `legacy-tls` keeps the
/// profile's `tls_legacy` and connects through `rustls`.
#[test]
#[ignore = "needs Docker; see the file header"]
fn outdated_tls_also_reaches_a_current_server() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let mut c = rig.other_connection("ms1", Other::Mssql);
    c.tls_legacy = true;
    let mut h = engine(&rig, vec![], |_| {});
    let (_, r) = common::test_steps(&mut h, 1, c, &rig);
    assert_eq!(r.expect("connected").legacy_tls, kvero_engine::LEGACY_TLS);
    assert!(!h.asked.iter().any(|a| a.starts_with("legacy tls")), "{:?}", h.asked);
}

/// A build without `legacy-tls` asks nothing of a server that knows only outdated TLS, as
/// allowing it would change nothing: the refusal is the error, and says what build connects.
/// A profile with `tls_legacy` fails the same way.
#[test]
#[ignore = "needs Docker; see the file header"]
#[cfg(not(feature = "legacy-tls"))]
fn outdated_tls_is_not_in_this_build() {
    let rig = Rig::start_with(&[], &[Other::MssqlLegacy]);
    let mut old = rig.other_connection("ml1", Other::MssqlLegacy);
    let mut h = engine(&rig, vec![], |_| {});
    for (n, saved) in [(1, false), (2, true)] {
        old.tls_legacy = saved;
        let (_, r) = common::test_steps(&mut h, n, old.clone(), &rig);
        let e = r.expect_err("no outdated TLS in this build");
        assert_eq!(e.stage, Stage::Tls, "{e:?}");
        assert!(e.message.contains("a build with the legacy-tls feature"), "{}", e.message);
    }
    assert!(!h.asked.iter().any(|a| a.starts_with("legacy tls")), "{:?}", h.asked);
}

/// A named instance with its port: the server confirms the instance in the prelogin (SQL
/// Server on Linux is the default instance, MSSQLSERVER), and a port that leads to another
/// instance fails before the login, saying so.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_named_instance_is_confirmed_by_the_server() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let mut h = engine(&rig, vec![], |_| {});
    let mut c = rig.other_connection("ms1", Other::Mssql);
    c.instance = Some("mssqlserver".into());
    let (_, r) = common::test_steps(&mut h, 1, c.clone(), &rig);
    assert!(r.is_ok(), "{r:?}");

    c.instance = Some("SALES".into());
    let before = h.asked.len();
    let (_, r) = common::test_steps(&mut h, 2, c, &rig);
    let e = r.unwrap_err();
    assert_eq!(e.stage, Stage::Login);
    assert!(e.message.contains("is not instance SALES") && e.message.contains("another instance"), "{}", e.message);
    assert!(!h.asked[before..].iter().any(|a| a.contains("password")), "no password question: {:?}", h.asked);
}

/// See [`common::staged_tls`]. SQL Server always has TLS, so there is no server without it.
#[test]
#[ignore = "needs Docker; see the file header"]
fn tls_modes_and_staged_test() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    common::staged_tls(&Target::mssql(&rig), None);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn schema_introspection() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd(
        "CREATE DATABASE erp;
         EXEC('USE erp; EXEC(''CREATE SCHEMA crm'')');
         EXEC('USE erp;
           CREATE TABLE crm.customers (id int PRIMARY KEY, email nvarchar(200) UNIQUE, name nvarchar(max) NOT NULL,
             code nvarchar(20), region nvarchar(20), note nvarchar(20));
           CREATE UNIQUE INDEX customers_code ON crm.customers (code) INCLUDE (note);
           CREATE UNIQUE INDEX customers_region ON crm.customers (region) WHERE region IS NOT NULL;
           CREATE TABLE crm.orders (id int IDENTITY PRIMARY KEY, customer_id int REFERENCES crm.customers (id),
             total decimal(10,2), placed datetime2(3));
           CREATE TABLE dbo.ledger (id int);
           EXEC(''CREATE VIEW crm.big AS SELECT * FROM crm.orders WHERE total > 100'');')
         EXEC('USE erp; EXEC(''CREATE SCHEMA ops'')');
         EXEC('USE erp;
           EXEC(''CREATE PROCEDURE ops.close_month AS SET NOCOUNT ON'');
           EXEC(''CREATE FUNCTION ops.vat(@x decimal(10,2)) RETURNS decimal(10,2) AS BEGIN RETURN @x * 0.19 END'');
           EXEC(''CREATE FUNCTION ops.open_orders() RETURNS TABLE AS RETURN SELECT id FROM crm.orders'');
           EXEC(''CREATE TRIGGER dbo.ledger_audit ON dbo.ledger AFTER INSERT, UPDATE AS SET NOCOUNT ON'');
           CREATE INDEX ix_ledger_id ON dbo.ledger (id);')",
    );
    let mut c = rig.other_connection("ms1", Other::Mssql);
    c.database = Some("erp".into());
    let c_erp = c.clone();
    let mut h = engine(&rig, vec![c], |o| o.secrets = stored(&["ms1", "ms0"]));
    let load = |h: &mut Harness, request: SchemaRequest| common::schema(h, "ms1", request);
    let SchemaPart::Databases(dbs) = load(&mut h, SchemaRequest::Databases) else { panic!() };
    for d in ["erp", "master", "tempdb"] {
        assert!(dbs.contains(&d.to_string()), "{dbs:?}");
    }
    let SchemaPart::Schemas(schemas) = load(&mut h, SchemaRequest::Schemas { database: None }) else { panic!() };
    for s in ["crm", "dbo", "sys", "INFORMATION_SCHEMA"] {
        assert!(schemas.contains(&s.to_string()), "{schemas:?}");
    }
    assert!(!schemas.contains(&"db_owner".to_string()), "{schemas:?}");
    // Another database than the session's, by three-part names.
    let SchemaPart::Schemas(schemas) = load(&mut h, SchemaRequest::Schemas { database: Some("master".into()) }) else { panic!() };
    assert!(!schemas.contains(&"crm".to_string()), "{schemas:?}");
    let crm = SchemaPath::new(None, Some("crm"));
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: crm.clone() }) else { panic!() };
    let t: Vec<(&str, TableKind)> = tables.iter().map(|t| (t.name.as_str(), t.kind)).collect();
    assert_eq!(t, [("big", TableKind::View), ("customers", TableKind::Table), ("orders", TableKind::Table)]);
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: crm.clone(), table: "orders".into() }) else { panic!() };
    let c: Vec<(&str, &str, ColumnKind, bool, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind, c.nullable, c.key)).collect();
    assert_eq!(
        c,
        [
            ("id", "int", ColumnKind::Integer, false, KeyKind::Primary),
            ("customer_id", "int", ColumnKind::Integer, true, KeyKind::Foreign),
            ("total", "decimal(10,2)", ColumnKind::Decimal, true, KeyKind::None),
            ("placed", "datetime2(3)", ColumnKind::Timestamp, true, KeyKind::None),
        ]
    );
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: crm, table: "customers".into() }) else { panic!() };
    let c: Vec<(&str, &str, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.key)).collect();
    // A unique index is a unique key too (B68), not a filtered one or its included columns.
    assert_eq!(
        c,
        [
            ("id", "int", KeyKind::Primary),
            ("email", "nvarchar(200)", KeyKind::Unique),
            ("name", "nvarchar(max)", KeyKind::None),
            ("code", "nvarchar(20)", KeyKind::Unique),
            ("region", "nvarchar(20)", KeyKind::None),
            ("note", "nvarchar(20)", KeyKind::None),
        ]
    );
    // The default schema is dbo.
    let asked = SchemaPath::new(Some("erp"), None);
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: asked }) else { panic!() };
    assert_eq!(tables.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["ledger"]);

    // The tree's levels: a schema's procedures and functions (a table-valued one comes with the
    // tables, as a FROM takes it), a table's indexes and triggers.
    let ops = SchemaPath::new(None, Some("ops"));
    let SchemaPart::Routines(routines) = load(&mut h, SchemaRequest::Routines { path: ops.clone() }) else { panic!() };
    let r: Vec<(&str, RoutineKind)> = routines.iter().map(|r| (r.name.as_str(), r.kind)).collect();
    assert_eq!(r, [("close_month", RoutineKind::Procedure), ("vat", RoutineKind::Function)]);
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: ops }) else { panic!() };
    let t: Vec<(&str, TableKind)> = tables.iter().map(|t| (t.name.as_str(), t.kind)).collect();
    assert_eq!(t, [("open_orders", TableKind::Function)]);
    let ledger = SchemaRequest::TableObjects { path: SchemaPath::new(None, Some("dbo")), table: "ledger".into() };
    let SchemaPart::TableObjects(objects) = load(&mut h, ledger) else { panic!() };
    let ix: Vec<(&str, bool)> = objects.indexes.iter().map(|i| (i.name.as_str(), i.clustered)).collect();
    assert_eq!(ix, [("ix_ledger_id", false)]);
    assert_eq!(objects.triggers, [TriggerInfo { name: "ledger_audit".into(), fires: "after insert, update".into() }]);
    let orders = SchemaRequest::TableObjects { path: SchemaPath::new(None, Some("crm")), table: "orders".into() };
    let SchemaPart::TableObjects(objects) = load(&mut h, orders) else { panic!() };
    assert!(objects.indexes.iter().any(|i| i.primary && i.clustered), "{:?}", objects.indexes);
    assert!(objects.triggers.is_empty());

    // A backslash at the end of a line in a name is the name's. Written into the catalog query
    // as a string constant with only its quotes doubled, it was a line continuation there, and
    // the tree showed `oddname`'s table `tu` for `odd\⏎name`'s `t\⏎u`.
    h.open(1, "ms1");
    for sql in
        ["CREATE SCHEMA [odd\\\nname]", "CREATE SCHEMA oddname", "CREATE TABLE [odd\\\nname].[t\\\nu] (right_one int); CREATE TABLE oddname.tu (wrong_one int)"]
    {
        let o = h.run(1, sql, false);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
    }
    let odd = SchemaPath::new(None, Some("odd\\\nname"));
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: odd.clone() }) else { panic!() };
    assert_eq!(tables.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["t\\\nu"]);
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: odd, table: "t\\\nu".into() }) else { panic!() };
    assert_eq!(columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["right_one"]);

    // A profile without a database: the tree starts from the server's databases, then a
    // database's schemas and tables by three-part names.
    let mut none = rig.other_connection("ms0", Other::Mssql);
    none.database = None;
    h.send(Command::SetConfig {
        connections: vec![c_erp.clone(), none],
        ssh: vec![rig.ssh_profile()],
        scripts: Vec::new(),
        settings: h.default_settings(),
        script_scopes: Vec::new(),
    });
    let load0 = |h: &mut Harness, request: SchemaRequest| common::schema(h, "ms0", request);
    let SchemaPart::Databases(dbs) = load0(&mut h, SchemaRequest::Databases) else { panic!() };
    assert!(dbs.contains(&"erp".to_string()) && dbs.contains(&"master".to_string()), "{dbs:?}");
    let SchemaPart::Schemas(schemas) = load0(&mut h, SchemaRequest::Schemas { database: Some("erp".into()) }) else { panic!() };
    assert!(schemas.contains(&"crm".to_string()), "{schemas:?}");
    let SchemaPart::Schemas(schemas) = load0(&mut h, SchemaRequest::Schemas { database: None }) else { panic!() };
    assert!(schemas.contains(&"dbo".to_string()) && !schemas.contains(&"crm".to_string()), "the login's database: {schemas:?}");
    let erp_crm = SchemaPath::new(Some("erp"), Some("crm"));
    let SchemaPart::Tables(tables) = load0(&mut h, SchemaRequest::Tables { path: erp_crm.clone() }) else { panic!() };
    assert_eq!(tables.len(), 3, "{tables:?}");
    let SchemaPart::Columns(columns) = load0(&mut h, SchemaRequest::Columns { path: erp_crm, table: "orders".into() }) else { panic!() };
    assert_eq!(columns.len(), 4, "{columns:?}");
}

/// A column of a user-defined alias type is named in the schema tree as SSMS shows it, the alias
/// with its base type (`Phone (varchar(20))`), and has the base type's kind, so it sorts and
/// exports as that type. A result carries only the base type, which the server sends.
#[test]
#[ignore = "needs Docker; see the file header"]
fn alias_types_show_their_base_type() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd(
        "CREATE DATABASE erp;
         EXEC('USE erp; EXEC(''CREATE SCHEMA crm'')');
         EXEC('USE erp;
           CREATE TYPE dbo.Phone FROM varchar(20) NULL;
           CREATE TYPE crm.Amount FROM decimal(12,3) NOT NULL;
           CREATE TYPE dbo.Note FROM nvarchar(max);
           CREATE TYPE dbo.Stamp FROM datetime2(3);
           CREATE TYPE dbo.Counter FROM bigint;');
         EXEC('USE erp;
           CREATE TABLE crm.contacts (id dbo.Counter PRIMARY KEY, phone dbo.Phone, amount crm.Amount, note dbo.Note,
             at dbo.Stamp, owner sysname NULL, plain varchar(20));
           INSERT INTO crm.contacts VALUES (10, ''+49 1'', 2.5, N''x'', ''2024-02-29 13:45:01.123'', N''me'', ''p''),
             (9, ''+49 2'', 10.125, NULL, NULL, NULL, NULL);')",
    );
    let mut c = rig.other_connection("ms1", Other::Mssql);
    c.database = Some("erp".into());
    let mut h = engine(&rig, vec![c], |o| o.secrets = stored(&["ms1"]));
    let request = SchemaRequest::Columns { path: SchemaPath::new(None, Some("crm")), table: "contacts".into() };
    h.send(Command::LoadSchema { connection: "ms1".into(), request: request.clone() });
    let e = h.wait_for(T, |e| matches!(e, Event::Schema { request: r, .. } if *r == request));
    let Event::Schema { result: Ok(SchemaPart::Columns(columns)), .. } = e else { panic!("{e:?}") };
    let c: Vec<(&str, &str, ColumnKind, bool, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind, c.nullable, c.key)).collect();
    assert_eq!(
        c,
        [
            ("id", "Counter (bigint)", ColumnKind::Integer, false, KeyKind::Primary),
            ("phone", "Phone (varchar(20))", ColumnKind::Text, true, KeyKind::None),
            ("amount", "Amount (decimal(12,3))", ColumnKind::Decimal, false, KeyKind::None),
            ("note", "Note (nvarchar(max))", ColumnKind::Text, true, KeyKind::None),
            ("at", "Stamp (datetime2(3))", ColumnKind::Timestamp, true, KeyKind::None),
            ("owner", "sysname", ColumnKind::Text, true, KeyKind::None),
            ("plain", "varchar(20)", ColumnKind::Text, true, KeyKind::None),
        ]
    );

    h.open(1, "ms1");
    let o = h.run(1, "SELECT id, phone, amount, at FROM crm.contacts", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let c: Vec<(&str, ColumnKind)> = o.sets[0].columns().iter().map(|c| (c.type_name.as_str(), c.kind)).collect();
    assert_eq!(
        c,
        [("bigint", ColumnKind::Integer), ("varchar(20)", ColumnKind::Text), ("decimal(12,3)", ColumnKind::Decimal), ("datetime2(3)", ColumnKind::Timestamp)]
    );
    let sorted: Vec<String> = o.sets[0].sort(2, false).unwrap().iter().map(|&r| o.text(0, u64::from(r), 2)).collect();
    assert_eq!(sorted, ["2.500", "10.125"], "as numbers");
}

/// A result's alias types are named by the connection's schema session, which has the server
/// describe the tab's statement in the tab's database: `Phone (varchar(20))` as in the schema
/// tree. The id the result carries belongs to the database the type is in, so a function of
/// another database that returns its own type with the same id and base type is named by that
/// type, not by the tab's. A batch of more than one statement asks nothing, and inside an open
/// transaction the names come alike and the transaction goes on.
#[test]
#[ignore = "needs Docker; see the file header"]
fn alias_types_get_their_names_from_the_schema_session() {
    use common::{from_schema_of, told_orders};
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd(
        "CREATE DATABASE erp;
         CREATE DATABASE other;
         EXEC('USE erp; EXEC(''CREATE SCHEMA crm'')');
         EXEC('USE erp;
           CREATE TYPE dbo.Phone FROM varchar(20) NULL;
           CREATE TYPE crm.Amount FROM decimal(12,3) NOT NULL;');
         EXEC('USE erp;
           CREATE TABLE crm.contacts (phone dbo.Phone, amount crm.Amount, owner sysname NULL, plain varchar(20));
           INSERT INTO crm.contacts VALUES (''+49 1'', 2.5, N''me'', ''p'');');
         EXEC('USE other; CREATE TYPE dbo.Code FROM varchar(20);');
         EXEC('USE other; EXEC(''CREATE FUNCTION dbo.code() RETURNS dbo.Code AS BEGIN RETURN ''''c'''' END'')');",
    );
    let mut c = rig.other_connection("ms1", Other::Mssql);
    c.database = Some("erp".into());
    let mut h = engine(&rig, vec![c], |o| o.secrets = stored(&["ms1"]));
    h.open(1, "ms1");
    let names = |h: &mut Harness, sql: &str| -> Vec<Option<String>> {
        let o = h.run(1, sql, false);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        let run = h.last_run[&1];
        from_schema_of(h, 1, run, 0).into_iter().map(|f| f.type_name).collect()
    };
    let o = h.run(1, "SELECT phone, amount, owner, plain FROM crm.contacts", false);
    let shown: Vec<&str> = o.sets[0].columns().iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(shown, ["varchar(20)", "decimal(12,3)", "nvarchar(128)", "varchar(20)"], "the base types at first");
    let run = h.last_run[&1];
    let found: Vec<Option<String>> = from_schema_of(&mut h, 1, run, 0).into_iter().map(|f| f.type_name).collect();
    assert_eq!(found, [Some("Phone (varchar(20))".into()), Some("Amount (decimal(12,3))".into()), None, None]);

    // A backslash at the end of a line is the statement's own, not a line continuation of the
    // call that describes it.
    let found = names(&mut h, "SELECT phone -- from C:\\temp\\\n, amount FROM crm.contacts");
    assert_eq!(found, [Some("Phone (varchar(20))".into()), Some("Amount (decimal(12,3))".into())]);

    // `other.dbo.Code` has the id of `erp.dbo.Phone`, and the same base type.
    let found = names(&mut h, "SELECT other.dbo.code() AS c, phone FROM crm.contacts");
    assert_eq!(found, [Some("Code (varchar(20))".into()), Some("Phone (varchar(20))".into())]);

    let two = h.run(1, "SELECT 1 AS one; SELECT phone FROM crm.contacts", false);
    assert!(two.summary.error.is_none(), "{:?}", two.summary.error);
    let two_run = h.last_run[&1];
    assert!(two.sets.iter().all(|s| s.columns().iter().all(|c| c.schema_source.is_none())));

    let ok = |h: &mut Harness, sql: &str| assert!(h.run(1, sql, false).summary.error.is_none(), "{sql}");
    ok(&mut h, "BEGIN TRANSACTION");
    ok(&mut h, "INSERT INTO crm.contacts (phone, amount) VALUES ('+49 3', 1)");
    assert_eq!(names(&mut h, "SELECT phone FROM crm.contacts"), [Some("Phone (varchar(20))".into())]);
    let still = h.run(1, "SELECT @@TRANCOUNT, count(*) FROM crm.contacts", false);
    assert_eq!((still.text(0, 0, 0), still.text(0, 0, 1)), ("1".to_string(), "2".to_string()), "the transaction goes on");
    ok(&mut h, "ROLLBACK");
    assert!(!told_orders(&h, 1, two_run), "a batch of two statements asked nothing");
}

/// The row counts sqlcmd shows for `sql` (its "(n rows affected)" lines, with NOCOUNT off), in
/// order, run as `sa` in `shop`.
fn sqlcmd_counts(rig: &Rig, sql: &str) -> Vec<u64> {
    let s = rig.other(Other::Mssql);
    let out = kvero_testkit::docker(&[
        "exec",
        &s.container,
        "/opt/mssql-tools18/bin/sqlcmd",
        "-C",
        "-S",
        &format!("127.0.0.1,{}", s.port),
        "-U",
        "sa",
        "-P",
        MSSQL_PASSWORD,
        "-d",
        "shop",
        "-b",
        "-Q",
        sql,
    ]);
    out.lines()
        .filter_map(|l| {
            let (n, rest) = l.trim().strip_prefix('(')?.split_once(' ')?;
            if matches!(rest, "row affected)" | "rows affected)") { n.parse().ok() } else { None }
        })
        .collect()
}

/// B29: a variable assignment (`SET @x`, `SELECT @x =`, `DECLARE @x int =`) ends with a DONE
/// that counts 1 for a SELECT. That is no row count: the counts are the ones sqlcmd shows, also
/// in loops, for `SELECT INTO`, and in procedures and triggers.
#[test]
#[ignore = "needs Docker; see the file header"]
fn variable_assignments_are_no_row_counts() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd("CREATE DATABASE shop");
    let mut ms = rig.other_connection("ms1", Other::Mssql);
    ms.database = Some("shop".into());
    let mut h = engine(&rig, vec![ms], |o| o.secrets = stored(&["ms1"]));
    h.open(1, "ms1");
    let setup = h.run(
        1,
        "SET NOCOUNT ON; CREATE TABLE dbo.t (id int PRIMARY KEY, v int); CREATE TABLE dbo.audit (id int);
         INSERT INTO dbo.t VALUES (1, 10), (2, 20)
         GO
         CREATE PROCEDURE dbo.p AS BEGIN
           DECLARE @x int = 1; SET @x = 2; SELECT @x = v FROM dbo.t WHERE id = 1; UPDATE dbo.t SET v = v WHERE id = 1;
         END
         GO
         CREATE TRIGGER dbo.t_ins ON dbo.t AFTER INSERT AS BEGIN
           DECLARE @n int; SELECT @n = COUNT(*) FROM inserted; SET @n = @n + 1; INSERT INTO dbo.audit SELECT id FROM inserted;
         END
         GO
         SET NOCOUNT OFF",
        false,
    );
    assert!(setup.summary.error.is_none(), "{:?}", setup.summary.error);

    let batches: &[(&str, &[u64])] = &[
        // The report's batch.
        (
            "CREATE TABLE #z (i int); INSERT INTO #z VALUES (1); DECLARE @x int; SET @x = 1; SELECT @x = 2; \
             UPDATE #z SET i = @x WHERE 1 = 0",
            &[1, 0],
        ),
        // An assignment in each pass of a loop.
        (
            "DECLARE @i int = 0; CREATE TABLE #w (i int); WHILE @i < 3 BEGIN SET @i = @i + 1; INSERT INTO #w VALUES (@i) END; \
             SELECT @i = COUNT(*) FROM #w; DELETE FROM #w",
            &[1, 1, 1, 3],
        ),
        ("SELECT id INTO #s FROM dbo.t; SELECT id INTO #s0 FROM dbo.t WHERE 1 = 0", &[2, 0]),
        ("EXEC dbo.p", &[1]),
        ("INSERT INTO dbo.t VALUES (3, 30); DELETE FROM dbo.t WHERE id = 3; DELETE FROM dbo.audit", &[1, 1, 1, 1]),
    ];
    for (sql, want) in batches {
        assert_eq!(sqlcmd_counts(&rig, sql), *want, "sqlcmd for {sql}");
        let o = h.run(1, sql, false);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        let counts: Vec<u64> = o.messages.iter().filter_map(|m| m.rows_affected).collect();
        assert_eq!(counts, *want, "{sql}: {:?}", o.messages);
        assert_eq!(o.summary.rows_affected, Some(want.iter().sum()), "{sql}");
    }
    // A result set's own count is not shown either, nor the assignment after it.
    let o = h.run(1, "DECLARE @x int; SELECT v FROM dbo.t ORDER BY id; SET @x = 5", false);
    assert_eq!(o.rows(0), [["10"], ["20"]]);
    assert!(o.messages.is_empty(), "{:?}", o.messages);
    assert_eq!(o.summary.rows_affected, None);
}

/// B51: the columns the server adds without being asked (`fHidden` in COLINFO) are not shown,
/// in the columns nor in the rows: a browse-mode key and a keyset cursor's `ROWSTAT`.
#[test]
#[ignore = "needs Docker; see the file header"]
fn hidden_columns_are_not_shown() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let mut h = engine(&rig, vec![rig.other_connection("ms1", Other::Mssql)], |o| o.secrets = stored(&["ms1"]));
    h.open(1, "ms1");
    let setup = h.run(1, "CREATE TABLE dbo.b (id int PRIMARY KEY, v varchar(10)); INSERT INTO dbo.b VALUES (1, 'a'), (2, 'b')", false);
    assert!(setup.summary.error.is_none(), "{:?}", setup.summary.error);
    let names = |o: &common::Outcome, set: usize| -> Vec<String> { o.sets[set].columns().iter().map(|c| c.name.clone()).collect() };

    let o = h.run(1, "SELECT v FROM dbo.b ORDER BY id FOR BROWSE", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(names(&o, 0), ["v"]);
    assert_eq!(o.rows(0), [["a"], ["b"]]);
    // A key column that was asked for stays.
    let o = h.run(1, "SELECT v, id FROM dbo.b ORDER BY id FOR BROWSE", false);
    assert_eq!(names(&o, 0), ["v", "id"]);
    assert_eq!(o.rows(0), [["a", "1"], ["b", "2"]]);

    let o = h.run(
        1,
        "DECLARE c CURSOR KEYSET FOR SELECT v FROM dbo.b ORDER BY id; OPEN c; FETCH NEXT FROM c; FETCH NEXT FROM c; \
         CLOSE c; DEALLOCATE c; SELECT 'after' AS x",
        false,
    );
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.sets.len(), 3);
    assert_eq!(names(&o, 0), ["v"]);
    assert_eq!(o.rows(0), [["a"]]);
    assert_eq!(o.rows(1), [["b"]]);
    assert_eq!(names(&o, 2), ["x"]);
    assert_eq!(o.rows(2), [["after"]]);
}

/// R15: past 255 columns, COLINFO's one-byte column number wraps; the hidden columns are the ones
/// at their entries' places. With 299 columns asked for, the key is column 300, which the
/// number alone gives as column 44.
#[test]
#[ignore = "needs Docker; see the file header"]
fn hidden_columns_past_255_columns() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let mut h = engine(&rig, vec![rig.other_connection("ms1", Other::Mssql)], |o| o.secrets = stored(&["ms1"]));
    h.open(1, "ms1");
    let columns: Vec<String> = (1..300).map(|i| format!("c{i}")).collect();
    let list = columns.join(", ");
    let defs: Vec<String> = columns.iter().map(|c| format!("{c} int")).collect();
    let values: Vec<String> = (1..300).map(|i| i.to_string()).collect();
    let setup =
        h.run(1, &format!("CREATE TABLE dbo.w (k int PRIMARY KEY, {}); INSERT INTO dbo.w VALUES (1000, {})", defs.join(", "), values.join(", ")), false);
    assert!(setup.summary.error.is_none(), "{:?}", setup.summary.error);
    let names = |o: &common::Outcome, set: usize| -> Vec<String> { o.sets[set].columns().iter().map(|c| c.name.clone()).collect() };

    let o = h.run(1, &format!("SELECT {list} FROM dbo.w FOR BROWSE"), false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(names(&o, 0), columns, "FOR BROWSE");
    assert_eq!(o.rows(0), std::slice::from_ref(&values), "FOR BROWSE");

    let o = h.run(1, &format!("DECLARE c CURSOR KEYSET FOR SELECT {list} FROM dbo.w; OPEN c; FETCH NEXT FROM c; CLOSE c; DEALLOCATE c"), false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(names(&o, 0), columns, "keyset cursor");
    assert_eq!(o.rows(0), [values], "keyset cursor");
}

/// The round trip through Local (see `common::round_trip`): integers, bits, decimals too wide
/// for doubles and ones that fit, money, floats, uniqueidentifiers, text, bytes, dates and
/// times, also with different offsets. The server's answers are the expected ones.
#[test]
#[ignore = "needs Docker; see the file header"]
fn values_answer_the_same_in_local() {
    use common::{Trip, round_trip, same_bool, same_lowercase, same_number, same_text};
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd(
        "CREATE TABLE ints (id int PRIMARY KEY, v bigint);
         INSERT INTO ints VALUES (1, NULL), (2, 0), (3, -1), (4, -9223372036854775808), (5, 9223372036854775807), (6, 2), (7, 10), (8, 2);
         CREATE TABLE tiny (id int PRIMARY KEY, v tinyint);
         INSERT INTO tiny VALUES (1, 0), (2, 255), (3, 9), (4, 10), (5, NULL);
         CREATE TABLE bits (id int PRIMARY KEY, v bit);
         INSERT INTO bits VALUES (1, 1), (2, 0), (3, NULL), (4, 1);
         CREATE TABLE wide (id int PRIMARY KEY, v decimal(38,10));
         INSERT INTO wide VALUES (1, NULL), (2, 0), (3, 10.50), (4, 10.5), (5, 1234567890123456789012345678.0123456789),
           (6, -1234567890123456789012345678.0123456789), (7, 0.0000000001), (8, 9), (9, 100), (10, 0.1), (11, 1234567890123456), (12, -3);
         CREATE TABLE fits (id int PRIMARY KEY, v decimal(12,2));
         INSERT INTO fits VALUES (1, 10.50), (2, -3), (3, 9), (4, 100), (5, NULL), (6, 0.1), (7, 1234567890.12), (8, 10.5);
         CREATE TABLE cash (id int PRIMARY KEY, v money);
         INSERT INTO cash VALUES (1, 10.50), (2, -3), (3, 922337203685477.5807), (4, -922337203685477.5808), (5, NULL), (6, 9), (7, 100);
         CREATE TABLE floats (id int PRIMARY KEY, v float);
         INSERT INTO floats VALUES (1, 0.1), (2, 0), (3, 1e308), (4, 2.2250738585072014e-308), (5, NULL), (6, 9), (7, 100), (8, -1.5);
         CREATE TABLE reals (id int PRIMARY KEY, v real);
         INSERT INTO reals VALUES (1, 0.1), (2, 1.5), (3, NULL), (4, 9), (5, 3.4e38);
         CREATE TABLE guids (id int PRIMARY KEY, v uniqueidentifier);
         INSERT INTO guids VALUES (1, 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'), (2, 'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12'),
           (3, '00000000-0000-0000-0000-000000000000'), (4, NULL), (5, '01000000-0000-0000-0000-000000000000'), (6, '00000001-0000-0000-0000-000000000000'),
           (7, '00000000-0100-0000-0000-000000000000'), (8, '00000000-0001-0000-0000-000000000000'), (9, '00000000-0000-0100-0000-000000000000'),
           (10, '00000000-0000-0001-0000-000000000000'), (11, '00000000-0000-0000-0100-000000000000'), (12, '00000000-0000-0000-0001-000000000000'),
           (13, '00000000-0000-0000-0000-010000000000'), (14, '00000000-0000-0000-0000-000000000001'), (15, 'B0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A12');
         CREATE TABLE texts (id int PRIMARY KEY, v nvarchar(10));
         INSERT INTO texts VALUES (1, N'a'), (2, N'B'), (3, N'b '), (4, N''), (5, N'ä'), (6, NULL), (7, N'10'), (8, N'9');
         CREATE TABLE bytes (id int PRIMARY KEY, v varbinary(4));
         INSERT INTO bytes VALUES (1, 0x00), (2, 0x), (3, 0xff10), (4, 0x01), (5, NULL), (6, 0x0100), (7, 0x0001), (8, 0x010000), (9, 0xFF1000);
         CREATE TABLE days (id int PRIMARY KEY, v date);
         INSERT INTO days VALUES (1, '2024-02-29'), (2, '0001-01-01'), (3, '9999-12-31'), (4, NULL), (5, '2024-01-01');
         CREATE TABLE stamps (id int PRIMARY KEY, v datetime2(3));
         INSERT INTO stamps VALUES (1, '2024-02-29 13:45:01.123'), (2, '2024-02-29 13:45:01'), (3, '2024-02-29 09:00:00'), (4, NULL);
         CREATE TABLE zoned (id int PRIMARY KEY, v datetimeoffset(0));
         INSERT INTO zoned VALUES (1, '2024-02-29 12:00:00 +02:00'), (2, '2024-02-29 11:00:00 +00:00'), (3, '2024-02-29 10:00:00 +00:00'), (4, NULL);
         CREATE TABLE smalls (id int PRIMARY KEY, v smallint);
         INSERT INTO smalls VALUES (1, -32768), (2, 32767), (3, 9), (4, 10), (5, NULL);
         CREATE TABLE nums (id int PRIMARY KEY, v numeric(5,2));
         INSERT INTO nums VALUES (1, 10.50), (2, -3), (3, 9), (4, 100), (5, NULL);
         CREATE TABLE small_cash (id int PRIMARY KEY, v smallmoney);
         INSERT INTO small_cash VALUES (1, 10.50), (2, -3), (3, 9), (4, 214748.3647), (5, NULL);
         CREATE TABLE padded (id int PRIMARY KEY, v char(4));
         INSERT INTO padded VALUES (1, 'ab'), (2, 'ab  '), (3, 'abcd'), (4, NULL), (5, 'AB');
         CREATE TABLE wide_text (id int PRIMARY KEY, v nchar(4));
         INSERT INTO wide_text VALUES (1, N'ab'), (2, N'äb'), (3, N'AB'), (4, NULL);
         CREATE TABLE exact_text (id int PRIMARY KEY, v varchar(10) COLLATE Latin1_General_BIN2);
         INSERT INTO exact_text VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'b '), (5, NULL);
         CREATE TABLE ai_text (id int PRIMARY KEY, v nvarchar(10) COLLATE Latin1_General_CI_AI);
         INSERT INTO ai_text VALUES (1, N'a'), (2, N'Ä'), (3, N'b'), (4, N'B '), (5, NULL), (6, N'é');
         CREATE TABLE world_text (id int PRIMARY KEY, v nvarchar(10) COLLATE Latin1_General_100_CI_AI);
         INSERT INTO world_text VALUES (1, NCHAR(940)), (2, NCHAR(945)), (3, NCHAR(912)), (4, NCHAR(921)), (5, NCHAR(1081)), (6, NCHAR(1080)),
           (7, NCHAR(1025)), (8, NCHAR(1077)), (9, N'Vi' + NCHAR(7879) + N't'), (10, N'viet'), (11, NULL), (12, NCHAR(248)), (13, N'O'),
           (14, NCHAR(322) + N'a'), (15, N'LA'), (16, NCHAR(359)), (17, N't'), (18, NCHAR(962)), (19, NCHAR(963)), (20, NCHAR(931)),
           (21, NCHAR(1110)), (22, NCHAR(1103)), (23, NCHAR(331) + N'a'), (24, N'nz'), (25, NCHAR(230)), (26, N'b'), (27, NCHAR(254)), (28, N'u'),
           (29, NCHAR(1169)), (30, NCHAR(1075)), (31, NCHAR(1241)), (32, NCHAR(1574)), (33, NCHAR(1610)), (34, NCHAR(338)), (35, NCHAR(1106)),
           (36, N'ae'), (37, NCHAR(230) + N'b'), (38, N'az'), (39, NCHAR(254) + N'b'), (40, N'tz'), (41, N'th'), (42, NCHAR(568)), (43, N'db'),
           (44, NCHAR(307)), (45, N'ij'), (46, NCHAR(339) + N'uvre'), (47, N'opera');
         CREATE TABLE cyrillic_text (id int PRIMARY KEY, v nvarchar(10) COLLATE Cyrillic_General_CI_AS);
         INSERT INTO cyrillic_text VALUES (1, NCHAR(1110)), (2, NCHAR(1111)), (3, NCHAR(1080)), (4, NCHAR(1081)), (5, NCHAR(1103)), (6, NCHAR(1169)),
           (7, NCHAR(1075)), (8, NCHAR(1072)), (9, NULL), (10, NCHAR(1030)), (11, NCHAR(1028)), (12, NCHAR(1077)),
           (13, NCHAR(1077) + NCHAR(1078)), (14, NCHAR(1105) + NCHAR(1078)), (15, NCHAR(1077) + NCHAR(1105)), (16, NCHAR(1105) + NCHAR(1077)),
           (17, NCHAR(1045) + NCHAR(1105)), (18, NCHAR(1105) + NCHAR(1105));
         CREATE TABLE accented_text (id int PRIMARY KEY, v nvarchar(10) COLLATE Latin1_General_100_CI_AS);
         INSERT INTO accented_text VALUES (1, NCHAR(945) + NCHAR(946)), (2, NCHAR(940) + NCHAR(946)), (3, NCHAR(945) + NCHAR(940)),
           (4, NCHAR(940) + NCHAR(945)), (5, N'a' + NCHAR(963)), (6, NCHAR(259) + NCHAR(963)), (7, NCHAR(230)), (8, N'ae'), (9, NCHAR(225) + N'e'),
           (10, NCHAR(233)), (11, NCHAR(232)), (12, NCHAR(454)), (13, N'dz'), (14, N'd' + NCHAR(382)), (15, NCHAR(228)), (16, NCHAR(259)), (17, NULL),
           (18, N'e' + NCHAR(225)), (19, NCHAR(233) + N'a');
         CREATE TABLE greek_accents (id int PRIMARY KEY, v nvarchar(10) COLLATE Greek_CI_AS);
         INSERT INTO greek_accents VALUES (1, NCHAR(945) + NCHAR(946)), (2, NCHAR(940) + NCHAR(946)), (3, NCHAR(945) + NCHAR(940)),
           (4, NCHAR(940) + NCHAR(945)), (5, NCHAR(953)), (6, NCHAR(943)), (7, NCHAR(970)), (8, NCHAR(912)), (9, NULL);
         CREATE TABLE fixed_bytes (id int PRIMARY KEY, v binary(3));
         INSERT INTO fixed_bytes VALUES (1, 0x01), (2, 0x0100), (3, 0xff), (4, NULL);
         CREATE TABLE long_bytes (id int PRIMARY KEY, v varbinary(max));
         INSERT INTO long_bytes VALUES (1, 0x01), (2, 0x0100000000000000), (3, NULL), (4, 0x), (5, 0x00000001);
         CREATE TABLE clock (id int PRIMARY KEY, v time(3));
         INSERT INTO clock VALUES (1, '13:45:01.123'), (2, '13:45:01'), (3, '09:00:00'), (4, NULL), (5, '00:00:00');
         CREATE TABLE old_stamps (id int PRIMARY KEY, v datetime);
         INSERT INTO old_stamps VALUES (1, '2024-02-29 13:45:01.123'), (2, '2024-02-29 13:45:01'), (3, '2024-02-29 00:00:00'), (4, NULL);
         CREATE TABLE minutes (id int PRIMARY KEY, v smalldatetime);
         INSERT INTO minutes VALUES (1, '2024-02-29 13:45'), (2, '2024-02-29 00:00'), (3, NULL), (4, '1900-01-01 00:00');
         CREATE TABLE markup (id int PRIMARY KEY, v xml);
         INSERT INTO markup VALUES (1, '<a>1</a>'), (2, '<b/>'), (3, NULL);
         CREATE TABLE variants (id int PRIMARY KEY, v sql_variant);
         INSERT INTO variants VALUES (1, CAST(5 AS int)); INSERT INTO variants VALUES (2, CAST('x' AS varchar(3))); INSERT INTO variants VALUES (3, NULL);",
    );
    let mut ms = rig.other_direct("ms", Other::Mssql);
    ms.database = Some("master".into());
    let mut h = engine(&rig, vec![ms], |e| e.secrets = stored(&["ms"]));
    h.open(1, "ms");
    h.open(2, kvero_engine::LOCAL_CONNECTION_ID);
    let trips = [
        Trip::new("ints", same_number).probes(&["2", "-9223372036854775808", "1.5"]),
        Trip::new("tiny", same_number).probes(&["9", "255"]),
        Trip::new("bits", same_bool).probes(&["1"]),
        Trip::new("wide", same_number)
            .probes(&["0", "10.5", "9", "-3", "1234567890123456789012345678.0123456789", "-1234567890123456789012345678.0123456789"])
            .exact(),
        Trip::new("fits", same_number).probes(&["0", "10.5", "9", "1234567890.12"]),
        Trip::new("cash", same_number).probes(&["0", "10.5", "9"]).exact(),
        Trip::new("floats", same_number).probes(&["0", "0.1", "1e308"]),
        Trip::new("reals", same_number).probes(&["0.1", "1.5"]),
        // SQL Server sorts uniqueidentifiers by its own byte order: the last six bytes first, the
        // first four last.
        Trip::new("guids", same_lowercase).probes(&["'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12'", "'00000000-0000-0001-0000-000000000000'"]),
        Trip::new("texts", same_text).probes(&["'a'", "'b'", "'Ä'"]),
        // The server compares binary values as if padded with zero bytes (`0x00` = `0x`, `0x01` =
        // `0x0100`), where Local compares the bytes: SQLite applies no collation to a BLOB, and
        // storing them as text would break joins with other servers' binary and `x'…'` literals.
        Trip::new("bytes", same_text).collated(),
        Trip::new("long_bytes", same_text).collated(),
        Trip::new("days", same_text).probes(&["'2024-02-29'"]),
        Trip::new("stamps", same_text).probes(&["'2024-02-29 13:45:01'", "'2024-02-29'"]),
        Trip::new("zoned", same_text).probes(&["'2024-02-29 11:00:00 +00:00'", "'2024-02-29 12:00:00 +02:00'", "'2024-02-29'"]),
        Trip::new("smalls", same_number).probes(&["9", "-32768"]),
        Trip::new("nums", same_number).probes(&["10.5", "9"]),
        Trip::new("small_cash", same_number).probes(&["10.5", "9"]),
        Trip::new("padded", same_text).probes(&["'ab'", "'AB  '"]),
        Trip::new("wide_text", same_text).probes(&["'ab'", "'AB'"]),
        Trip::new("exact_text", same_text).probes(&["'a'", "'b'"]),
        Trip::new("ai_text", same_text).probes(&["'a'", "'e'", "'B'"]),
        // Accents beyond Latin: Greek tonos and dialytika, Cyrillic `ё` (`й` is a letter of its
        // own), Vietnamese stacked marks, letters with a stroke (`ŧ` is no `t`), Greek's final `ς`
        // (one letter with `σ` and `Σ`), and the letters beyond the basic alphabets among them
        // (Ukrainian `і` after `и`, `ŋ` after `n`, `ئ` and `ي` apart), and the letters it takes for
        // two as those (`þ` is `th`, `æb` before `az`, `ĳ` is `ij`). The values are written as code
        // points: `N'…'` is no literal in Local, and `'…'` holds no Greek here.
        Trip::new("world_text", same_text).probes(&["'viet'", "'o'", "'la'", "'t'", "'n'", "'b'", "'u'"]),
        // An older collation, with accents: `і`, `ї`, `ґ`, `є` in Ukrainian's order, and the
        // accents of letters in the same place compared left to right (`её` before `ёе`).
        Trip::new("cyrillic_text", same_text),
        // With accents: those of letters in the same place left to right (`αά` before `άα`), in
        // the server's order (`é` before `è`, `ä` before `ă`); `æ` is still `ae`, `ǆ` is `dž`.
        Trip::new("accented_text", same_text),
        Trip::new("greek_accents", same_text),
        Trip::new("fixed_bytes", same_text),
        Trip::new("clock", same_text).probes(&["'13:45:01'", "'09:00'"]),
        Trip::new("old_stamps", same_text).probes(&["'2024-02-29 13:45:01'", "'2024-02-29'"]),
        Trip::new("minutes", same_text).probes(&["'2024-02-29 13:45'", "'2024-02-29'"]),
        Trip::new("markup", same_text).values_only(),
        Trip::new("variants", same_text).values_only(),
    ];
    let problems = round_trip(&mut h, "ms", 1, 2, &trips);
    assert!(problems.is_empty(), "{} differences:\n{}", problems.len(), problems.join("\n"));
}

/// An Entra ID login (`entra-cli`) against SQL Server in Docker, which refuses a token as Azure
/// does an account it does not know (18456, checked in E1). The token comes from a fake Azure
/// CLI, a script in the rig's folder: the "token" stage passes first, before SSH; the refused
/// token is renewed once, and as the CLI hands out the same one again it is not sent a second
/// time; no password is ever asked; the message names the account and the database. A TLS mode
/// other than `verify` is refused before the CLI runs.
#[cfg(unix)]
#[test]
#[ignore = "needs Docker; see the file header"]
fn an_entra_token_the_server_refuses() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    // A token with the claims E1 found in a user's token; never signed, which no one checks here.
    let b64 = |s: &str| {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in s.as_bytes().chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            (0..=chunk.len()).for_each(|i| out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char));
        }
        out
    };
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3600;
    let token = format!("{}.{}.x", b64(r#"{"alg":"none"}"#), b64(&format!(r#"{{"upn":"ann@contoso.com","tid":"t-1","exp":{exp}}}"#)));
    let az = rig.dir.path().join("az");
    let runs = rig.dir.path().join("az-runs");
    std::fs::write(&az, format!("#!/bin/sh\necho run >> '{}'\necho '{{\"accessToken\": \"{token}\", \"tokenType\": \"Bearer\"}}'\n", runs.display())).unwrap();
    kvero_platform::process::make_executable(&az).unwrap();
    let ran = || std::fs::read_to_string(&runs).unwrap_or_default().lines().count();

    let mut conn = rig.other_connection("entra", Other::Mssql);
    conn.auth = kvero_core::config::DbAuth::EntraCli;
    conn.user = None;
    conn.database = Some("shop".into());
    conn.tls = Some(TlsMode::Verify);
    conn.tls_ca = Some(rig.ca.display().to_string());
    let az_path = az.display().to_string();
    let mut h = engine(&rig, vec![conn.clone()], |o| o.settings.azure_cli = Some(az_path));

    let (steps, result) = common::test_steps(&mut h, 1, conn.clone(), &rig);
    let e = result.expect_err("the container refuses every token");
    assert_eq!(steps.first(), Some(&Stage::Token), "the token comes first: {steps:?}");
    assert_eq!(e.stage, Stage::Login);
    assert_eq!(e.message, "the server refused the token of ann@contoso.com (tenant t-1): the account may have no user in database shop");
    assert!(!e.message.contains(&token));
    assert_eq!(ran(), 2, "the test's own run of az, and one more after the refusal");
    assert!(!h.asked.iter().any(|a| a.starts_with("database password")), "{:?}", h.asked);

    for tls in [TlsMode::Require, TlsMode::Prefer, TlsMode::Off] {
        let (_, result) = common::test_steps(&mut h, 2, Connection { tls: Some(tls), ..conn.clone() }, &rig);
        let e = result.err().unwrap();
        assert_eq!(
            (e.stage, e.message.as_str()),
            (Stage::Tls, "an Entra ID login always checks the certificate; set tls = \"verify\" or the login is refused")
        );
    }
    // A form's Test sends what the config would skip: an IP address instead of the name.
    let (_, result) = common::test_steps(&mut h, 2, Connection { host: Some("127.0.0.1".into()), ..conn.clone() }, &rig);
    let e = result.err().unwrap();
    assert_eq!((e.stage, e.message.as_str()), (Stage::Tls, kvero_core::config::ENTRA_NEEDS_A_NAME));
    assert_eq!(ran(), 2, "refused before the CLI runs");
}

/// A pasted Entra ID token (`entra-token`) outside a connection test: a tab's first run asks for it
/// (never for a password); the container refuses it, which forgets it, so the next open asks
/// again and says the one before was not accepted.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_pasted_entra_token_is_asked_for_and_forgotten_when_refused() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let mut conn = rig.other_connection("pasted", Other::Mssql);
    conn.auth = kvero_core::config::DbAuth::EntraToken;
    conn.user = None;
    conn.database = Some("shop".into());
    conn.tls = Some(TlsMode::Verify);
    conn.tls_ca = Some(rig.ca.display().to_string());
    let mut h = engine(&rig, vec![conn], |_| {});
    for (tab, again) in [(1, false), (2, true)] {
        h.open(tab, "pasted");
        let e = h.run(tab, "SELECT 1", false).summary.error.expect("the container refuses every token");
        assert_eq!(
            (e.stage, e.message.as_str()),
            (Stage::Login, "the server refused the token of an account the token does not name: the account may have no user in database shop")
        );
        assert!(!e.message.contains(MSSQL_PASSWORD));
        let asked: Vec<&String> = h.asked.iter().filter(|a| !a.starts_with("host key")).collect();
        assert_eq!(asked.last().map(|a| a.as_str()), Some(format!("entra token pasted again={again}").as_str()), "{asked:?}");
    }
    assert!(!h.asked.iter().any(|a| a.starts_with("database password")), "{:?}", h.asked);
}
