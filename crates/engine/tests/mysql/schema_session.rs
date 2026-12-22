//! What the connection's schema session tells of MySQL's and MariaDB's result columns: the
//! order of an `ENUM` or `SET` and the collation of a text column, and never a base table's for
//! a temporary table that hides it.

use super::*;

/// A run's `ENUM` and `SET` columns get their order from the connection's schema session, from
/// the definition of the table column each comes from as the result names it (also under an
/// alias): an enum in its declared order, a set by its bits, both matched by the column's
/// collation. An expression's and a temporary table's stay text, and a result without such
/// columns asks nothing. Inside an open transaction the run's grid and a pin on the tab get the
/// order alike, and the transaction goes on untouched.
pub(super) fn enums_get_their_order(o: Other) {
    use common::{orders_of, pin_on_tab, told_orders};
    use kvero_core::driver::SchemaSource;
    use std::cmp::Ordering;
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "USE app;
         CREATE TABLE moods (id int PRIMARY KEY, v enum('sad', 'ok', 'happy'), t set('a', 'b', 'c'), x varchar(5)) ENGINE=InnoDB;
         INSERT INTO moods VALUES (1, 'happy', 'a,c', 'q'), (2, 'sad', 'b', 'r'), (3, 'ok', '', NULL);",
    );
    let mut h = engine(&rig, vec![rig.other_direct("my", o)], |e| e.secrets = stored(&[("my", MY_PASSWORD)]));
    h.open(1, "my");
    h.open(2, LOCAL_CONNECTION_ID);
    let r = h.run(1, "SELECT m.v AS mood, t, x, CAST(v AS CHAR) AS c FROM moods m ORDER BY id", true);
    assert!(r.summary.error.is_none(), "{:?}", r.summary.error);
    let columns = r.sets[0].columns();
    let of = |column: &str, enumerated| Some(SchemaSource::MysqlColumn { schema: "app".into(), table: "moods".into(), column: column.into(), enumerated });
    assert_eq!(columns[0].schema_source, of("v", true), "{columns:?}");
    assert_eq!((&columns[1].schema_source, &columns[2].schema_source), (&of("t", true), &of("x", false)), "{columns:?}");
    assert!(columns[3].schema_source.is_none(), "an expression is no table column: {columns:?}");
    let run = h.last_run[&1];
    let orders = orders_of(&mut h, 1, run, 0);
    assert!(orders[2].is_none() && orders[3].is_none(), "{orders:?}");
    let mood = orders[0].clone().expect("the enum's order");
    assert_eq!((mood.compare("sad", "ok"), mood.compare("ok", "happy"), mood.compare("HAPPY", "happy")), (Ordering::Less, Ordering::Less, Ordering::Equal));
    let tags = orders[1].clone().expect("the set's order");
    assert_eq!((tags.compare("a,b", "c"), tags.compare("", "a"), tags.compare("c,a", "a,c")), (Ordering::Less, Ordering::Less, Ordering::Equal));

    // Nothing to ask for a result without such columns, nor for a temporary table's, whose
    // columns the session names no source for (`information_schema` does not have them).
    let plain = h.run(1, "SELECT id, x FROM moods", true);
    assert!(plain.sets[0].columns().iter().all(|c| c.schema_source.as_ref().is_none_or(|s| !s.serves_grid())));
    let plain_run = h.last_run[&1];
    let made = h.run(1, "CREATE TEMPORARY TABLE tmp (v enum('z', 'a')); INSERT INTO tmp VALUES ('a'), ('z')", true);
    assert!(made.summary.error.is_none(), "{:?}", made.summary.error);
    h.run(1, "SELECT v FROM tmp", true);
    let temporary_run = h.last_run[&1];
    h.run(1, "SELECT v FROM moods", true);
    let run = h.last_run[&1];
    assert!(orders_of(&mut h, 1, run, 0)[0].is_some());
    assert!(!told_orders(&h, 1, plain_run), "a result without enums asked nothing");
    assert!(!told_orders(&h, 1, temporary_run), "a temporary table's enum stays text");

    // Inside an open transaction, with a row only it sees.
    let ok = |h: &mut Harness, sql: &str| {
        let r = h.run(1, sql, true);
        assert!(r.summary.error.is_none(), "{sql}: {:?}", r.summary.error);
    };
    ok(&mut h, "START TRANSACTION");
    ok(&mut h, "INSERT INTO moods (id, v) VALUES (4, 'ok')");
    ok(&mut h, "SELECT id, v FROM moods");
    let run = h.last_run[&1];
    assert!(orders_of(&mut h, 1, run, 0)[1].is_some());
    assert_eq!(pin_on_tab(&mut h, "in_tx", "my", "SELECT id, v FROM moods", 1), JobEnd::Done(4));
    let declared = h.run(2, "SELECT sql FROM sqlite_master WHERE name = 'in_tx'", false).text(0, 0, 0);
    assert!(declared.contains("ENUM TEXT COLLATE enum_"), "{declared}");
    let sorted = h.run(2, "SELECT group_concat(v, ' ') FROM (SELECT v FROM in_tx ORDER BY v, id)", false);
    assert_eq!(sorted.text(0, 0, 0), "sad ok ok happy");
    assert_eq!(last_tx(&h, 1), TxState::Open);
    assert_eq!(h.run(1, "SELECT count(*) FROM moods", false).text(0, 0, 0), "4");
    ok(&mut h, "ROLLBACK");
    assert_eq!(h.run(1, "SELECT count(*) FROM moods", false).text(0, 0, 0), "3");
}

/// The names of a result's tables reach the server as parameters. Under `NO_BACKSLASH_ESCAPES` a
/// backslash before a quote does not keep a string open, so a table's name written into the text
/// that way ends it: the rest of the name would run as statements of its own. The enum's order
/// comes back, and the question is the one statement the schema session runs for it.
pub(super) fn quoted_table_names(o: Other) {
    use common::orders_of;
    use std::cmp::Ordering;
    let rig = Rig::start_with(&[], &[o]);
    let table = "`m')); DROP TABLE victim; -- x`";
    rig.mysql(
        o,
        &format!(
            r"USE app;
              SET GLOBAL sql_mode = CONCAT(@@GLOBAL.sql_mode, ',NO_BACKSLASH_ESCAPES');
              CREATE TABLE victim (id int);
              CREATE TABLE {table} (id int, v enum('sad', 'it''s ok', 'happy'));
              INSERT INTO {table} VALUES (1, 'happy'), (2, 'sad'), (3, 'it''s ok');
              SET GLOBAL log_output = 'TABLE';
              SET GLOBAL general_log = ON;"
        ),
    );
    let mut h = engine(&rig, vec![rig.other_direct("my", o)], |e| e.secrets = stored(&[("my", MY_PASSWORD)]));
    h.open(1, "my");
    assert!(h.run(1, "SELECT @@sql_mode", false).text(0, 0, 0).contains("NO_BACKSLASH_ESCAPES"));
    let r = h.run(1, &format!("SELECT id, v FROM {table} ORDER BY v"), true);
    assert!(r.summary.error.is_none(), "{:?}", r.summary.error);
    let run = h.last_run[&1];
    let order = orders_of(&mut h, 1, run, 0)[1].clone().expect("the enum's order");
    assert_eq!((order.compare("sad", "it's ok"), order.compare("it's ok", "happy")), (Ordering::Less, Ordering::Less));
    assert_eq!(rig.mysql(o, "SELECT count(*) FROM information_schema.TABLES WHERE TABLE_NAME = 'victim'").trim(), "1", "the rest of the name ran");
    // `Execute` holds the text with the parameters filled in, as the server quotes them.
    let asked = "SELECT count(*) FROM mysql.general_log WHERE command_type IN ('Query', 'Execute') AND user_host LIKE '%tester%' AND";
    assert_eq!(rig.mysql(o, &format!("{asked} argument LIKE '%information_schema.COLUMNS%'")).trim(), "1");
    assert_eq!(rig.mysql(o, &format!("{asked} argument LIKE 'DROP%'")).trim(), "0");
}

/// A pin's text columns compare by the collation of the table column each comes from, which the
/// connection's schema session reads from `information_schema.COLUMNS` in the same query as an
/// enum's order: the result reports the connection's collation for every text column. Pinned
/// inside the tab's open transaction, nothing but the pin's statement runs on the tab's session
/// (it prepares nothing), and the transaction goes on. The grid asks nothing for text alone.
pub(super) fn text_rules(o: Other) {
    use common::{pin_on_tab, told_orders};
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "USE app;
         CREATE TABLE names (id int PRIMARY KEY, ci varchar(10) COLLATE utf8mb4_general_ci, cs varchar(10) COLLATE utf8mb4_bin, v enum('b', 'a')) ENGINE=InnoDB;
         INSERT INTO names VALUES (1, 'abc', 'B', 'a'), (2, 'Abc ', 'b', 'b');",
    );
    let mut h = engine(&rig, vec![rig.other_direct("my", o)], |e| e.secrets = stored(&[("my", MY_PASSWORD)]));
    h.open(1, "my");
    h.open(2, LOCAL_CONNECTION_ID);
    let ok = |h: &mut Harness, sql: &str| {
        let r = h.run(1, sql, true);
        assert!(r.summary.error.is_none(), "{sql}: {:?}", r.summary.error);
    };
    ok(&mut h, "SELECT id, ci, cs FROM names");
    let text_only = h.last_run[&1];
    ok(&mut h, "START TRANSACTION");
    ok(&mut h, "INSERT INTO names VALUES (3, 'ABC', 'b ', 'a')");
    let prepares = |h: &mut Harness| h.run(1, "SHOW SESSION STATUS LIKE 'Com_stmt_prepare'", false).text(0, 0, 1);
    let before = prepares(&mut h);
    let sql = "SELECT id, ci, cs, v FROM names";
    assert_eq!(pin_on_tab(&mut h, "names_pin", "my", sql, 1), JobEnd::Done(3));
    assert_eq!(prepares(&mut h), before, "the pin prepared nothing on the tab's session");
    assert_eq!(last_tx(&h, 1), TxState::Open);
    // Local answers as the server does, inside the transaction that holds the third row.
    for filter in ["ci = 'ABC'", "ci = 'abc  '", "cs = 'b'", "cs = 'B'", "cs = 'b  '", "v = 'A'"] {
        let server = h.run(1, &format!("SELECT group_concat(id ORDER BY id) FROM names WHERE {filter}"), false).text(0, 0, 0);
        let local = h.run(2, &format!("SELECT group_concat(id) FROM (SELECT id FROM names_pin WHERE {filter} ORDER BY id)"), false).text(0, 0, 0);
        assert_eq!(local, server, "{filter}");
    }
    let sorted = h.run(2, "SELECT group_concat(id) FROM (SELECT id FROM names_pin ORDER BY cs, id)", false).text(0, 0, 0);
    let server = h.run(1, "SELECT group_concat(id ORDER BY cs, id) FROM names", false).text(0, 0, 0);
    assert_eq!(sorted, server, "by the column's own collation, byte-wise");
    ok(&mut h, "ROLLBACK");
    assert_eq!(h.run(1, "SELECT count(*) FROM names", false).text(0, 0, 0), "2");
    assert!(!told_orders(&h, 1, text_only), "the grid asked nothing for text alone");
}

/// A temporary table that hides a base table of the same name is named in the result as the
/// base table would be, but its enum's order and its text's collation are its own: the grid
/// gets no order from the base table, and a pin compares as the server does on the temporary
/// table (B96). Once it is dropped, the base table's order comes back.
pub(super) fn temporary_shadows(o: Other) {
    use common::{orders_of, pin_on_tab, told_orders};
    use std::cmp::Ordering;
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "USE app;
         CREATE TABLE moods (id int PRIMARY KEY, v enum('sad', 'ok', 'happy'), t varchar(10) COLLATE utf8mb4_bin) ENGINE=InnoDB;
         INSERT INTO moods VALUES (1, 'sad', 'x');",
    );
    let mut h = engine(&rig, vec![rig.other_direct("my", o)], |e| e.secrets = stored(&[("my", MY_PASSWORD)]));
    h.open(1, "my");
    h.open(2, LOCAL_CONNECTION_ID);
    let ok = |h: &mut Harness, sql: &str| {
        let r = h.run(1, sql, true);
        assert!(r.summary.error.is_none(), "{sql}: {:?}", r.summary.error);
        r
    };
    ok(&mut h, "CREATE TEMPORARY TABLE moods (id int, v enum('happy', 'sad'), t varchar(10) COLLATE utf8mb4_general_ci)");
    ok(&mut h, "INSERT INTO moods VALUES (1, 'sad', 'a'), (2, 'happy', 'A')");
    let r = ok(&mut h, "SELECT id, v, t FROM moods");
    let run = h.last_run[&1];
    assert_eq!(pin_on_tab(&mut h, "shadow", "my", "SELECT id, v, t FROM moods", 1), JobEnd::Done(2));
    let server = h.run(1, "SELECT group_concat(v ORDER BY v SEPARATOR ' ') FROM moods", false).text(0, 0, 0);
    let local = h.run(2, "SELECT group_concat(v, ' ') FROM (SELECT v FROM shadow ORDER BY v)", false).text(0, 0, 0);
    assert_eq!((local.as_str(), server.as_str()), ("happy sad", "happy sad"));
    let server = h.run(1, "SELECT group_concat(id ORDER BY id) FROM moods WHERE t = 'a'", false).text(0, 0, 0);
    let local = h.run(2, "SELECT group_concat(id) FROM (SELECT id FROM shadow WHERE t = 'a' ORDER BY id)", false).text(0, 0, 0);
    assert_eq!((local.as_str(), server.as_str()), ("1,2", "1,2"), "by the temporary table's collation, not the base table's");
    let declared = h.run(2, "SELECT sql FROM sqlite_master WHERE name = 'shadow'", false).text(0, 0, 0);
    assert!(!declared.contains("ENUM"), "{declared}");
    assert!(r.sets[0].columns().iter().all(|c| c.schema_source.is_none()), "{:?}", r.sets[0].columns());
    assert!(!told_orders(&h, 1, run), "the grid got no order from the base table");

    ok(&mut h, "DROP TEMPORARY TABLE moods");
    ok(&mut h, "SELECT id, v FROM moods");
    let run = h.last_run[&1];
    let mood = orders_of(&mut h, 1, run, 0)[1].clone().expect("the base table's order again");
    assert_eq!((mood.compare("sad", "ok"), mood.compare("ok", "happy")), (Ordering::Less, Ordering::Less));
}
