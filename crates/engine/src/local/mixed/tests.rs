//! The notices on comparisons across text rules, checked on SQLite's programs for each kind of
//! statement.

use super::instructions::key_collations;
use super::*;

/// The notices for `sql` on `conn`, read without a cancel.
fn notices(conn: &Connection, sql: &str) -> Vec<Message> {
    super::notices(conn, sql, &AtomicBool::new(false))
}

/// A connection with the tables of the tests: text compared by different rules, an index
/// on each kind, numbers.
fn conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    crate::local::register(&conn).unwrap();
    conn.execute_batch(
        "CREATE TABLE o (id INTEGER, code TEXT COLLATE ci, name TEXT, n INTEGER);
         CREATE TABLE c (id INTEGER, code TEXT, tag TEXT COLLATE ci_pad, day DATE TEXT COLLATE date);
         CREATE TABLE i (code TEXT COLLATE ci, other TEXT); CREATE INDEX i_code ON i (code); CREATE INDEX i_other ON i (other);",
    )
    .unwrap();
    conn
}

/// The notices for `sql`, by the columns they name: the one whose rule applied first.
fn told(conn: &Connection, sql: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for m in notices(conn, sql) {
        let mut names = m.text.split(" (COLLATE ").map(|p| p.rsplit(' ').next().unwrap_or(p).to_string());
        let by = names.next().unwrap();
        let other = names.next().unwrap();
        out.push((by, other));
    }
    out
}

fn pair(by: &str, other: &str) -> (String, String) {
    (by.to_string(), other.to_string())
}

/// Two columns of different rules compared in a join, a WHERE, a CASE, an IN list or a
/// BETWEEN: the notice names the column whose rule applied, which is the left one.
#[test]
fn comparisons_of_columns_with_different_rules_are_told() {
    let conn = conn();
    assert_eq!(told(&conn, "SELECT * FROM o JOIN c ON o.code = c.code"), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, "SELECT * FROM o JOIN c ON c.code = o.code"), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "SELECT * FROM o, c WHERE c.tag < o.code"), [pair("c.tag", "o.code")]);
    assert_eq!(told(&conn, "SELECT CASE o.code WHEN c.code THEN 1 END FROM o, c"), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, "SELECT o.code IN (c.code, c.tag) FROM o, c"), [pair("o.code", "c.code"), pair("o.code", "c.tag")]);
    assert_eq!(told(&conn, "SELECT count(*) FROM o, c WHERE o.name BETWEEN c.tag AND c.code"), [pair("o.name", "c.tag")]);
    assert_eq!(told(&conn, "UPDATE o SET n = 1 WHERE EXISTS (SELECT 1 FROM c WHERE c.code = o.code)"), [pair("c.code", "o.code")]);
    // Each pair once, also when the statement compares it twice.
    assert_eq!(told(&conn, "SELECT * FROM o JOIN c ON o.code = c.code WHERE o.code > c.code"), [pair("o.code", "c.code")]);
}

/// Comparisons through an index: one of the file (the key is the other column) and one
/// SQLite builds for the statement.
#[test]
fn comparisons_through_an_index_are_told() {
    let conn = conn();
    // `i.code` is indexed by `ci`; `c.code` is searched for in it.
    assert_eq!(told(&conn, "SELECT * FROM c JOIN i ON i.code = c.code"), [pair("i.code", "c.code")]);
    // The index on `i.other` is binary: `c.tag` is compared by it.
    assert_eq!(told(&conn, "SELECT * FROM c JOIN i ON i.other = c.tag"), [pair("i.other", "c.tag")]);
    // A covering index read for its column.
    assert_eq!(told(&conn, "SELECT i.other FROM c JOIN i ON i.other = c.tag"), [pair("i.other", "c.tag")]);
    // SQLite builds an index on `c` for the join (an automatic index).
    let mut plan = conn.prepare("EXPLAIN QUERY PLAN SELECT * FROM o JOIN c ON o.code = c.code").unwrap();
    let plan: Vec<String> = plan.query_map([], |r| r.get(3)).unwrap().collect::<Result<_, _>>().unwrap();
    assert!(plan.iter().any(|d| d.contains("AUTOMATIC")), "{plan:?}");
    assert_eq!(told(&conn, "SELECT * FROM o JOIN c ON o.code = c.code"), [pair("o.code", "c.code")]);
}

/// Nothing is said where the rules are the same, where the query names the collation, for a
/// number column, for what is no column, and for statements that compare nothing.
#[test]
fn nothing_is_told_where_the_rules_agree_or_the_query_decides() {
    let conn = conn();
    for sql in [
        "SELECT * FROM o a JOIN o b ON a.code = b.code",
        "SELECT * FROM o JOIN i ON o.code = i.code",
        "SELECT * FROM o JOIN c ON o.code = c.code COLLATE BINARY",
        "SELECT * FROM o JOIN c ON o.code = c.code COLLATE ci_ai",
        "SELECT * FROM o JOIN c ON o.n = c.code",
        "SELECT * FROM o JOIN c ON o.code = c.id",
        "SELECT * FROM o WHERE code = 'x'",
        "SELECT * FROM o WHERE lower(code) = 'x'",
        // A computed value of columns of different rules, and one that is no text.
        "SELECT * FROM o, c WHERE CASE WHEN o.n > 0 THEN o.code ELSE c.tag END = c.code",
        "SELECT * FROM o, c WHERE length(o.code) = length(c.code)",
        // An aggregate's result is not followed.
        "SELECT * FROM o WHERE o.code = (SELECT max(code) FROM c)",
        // Arms, groups and windows of one rule.
        "SELECT code FROM o UNION SELECT code FROM i",
        "SELECT code FROM o UNION VALUES ('a')",
        "SELECT o.code, count(*) FROM o JOIN c ON o.id = c.id GROUP BY o.code",
        "SELECT DISTINCT o.code FROM o, c WHERE o.id = c.id",
        "SELECT row_number() OVER (PARTITION BY code ORDER BY name) FROM o",
        // The user's COLLATE decides the comparison it stands in, also inside an expression and
        // in the first arm of a compound select.
        "SELECT * FROM o JOIN c ON lower(o.code COLLATE BINARY) = c.code",
        "SELECT * FROM o JOIN c ON o.code = c.code COLLATE \"ci\"",
        "SELECT code COLLATE binary FROM o UNION SELECT code FROM c",
        "SELECT * FROM o, c",
        "INSERT INTO o (code) VALUES ('a')",
        "PRAGMA table_info(o)",
        "SELECT * FROM nowhere WHERE a = b",
    ] {
        assert_eq!(told(&conn, sql), [], "{sql}");
    }
}

#[test]
fn the_notice_says_which_rule_applied() {
    let conn = conn();
    let m = notices(&conn, "SELECT * FROM o JOIN c ON o.code = c.code");
    assert_eq!(m.len(), 1);
    assert_eq!(
        m[0].text,
        "o.code (COLLATE ci) is compared with c.code (COLLATE BINARY) by ci: SQLite compares two columns by the collation of the one on the \
         left. Write COLLATE BINARY after either column to compare by the other's."
    );
}

/// An operand that is computed (a function's result, a concatenation, a CASE, a subquery's
/// result) carries no collation: the comparison goes by the other side's, and the notice says
/// so, naming the column it was computed from.
#[test]
fn comparisons_with_a_computed_value_are_told() {
    let conn = conn();
    let text = |sql: &str| notices(&conn, sql).into_iter().map(|m| m.text).collect::<Vec<_>>();
    for sql in [
        "SELECT * FROM o, c WHERE lower(o.code) = c.code",
        "SELECT * FROM o, c WHERE c.code = lower(o.code)",
        "SELECT * FROM o, c WHERE o.code || '' = c.code",
        "SELECT * FROM o, c WHERE coalesce(o.code, '') = c.code",
        "SELECT * FROM o, c WHERE CASE WHEN o.n > 0 THEN o.code END = c.code",
        "SELECT * FROM o WHERE EXISTS (SELECT 1 FROM c WHERE c.code = lower(o.code))",
    ] {
        assert_eq!(told(&conn, sql), [pair("c.code", "o.code")], "{sql}");
        assert!(text(sql)[0].contains("with a value computed from o.code (COLLATE ci) by BINARY"), "{sql}: {:?}", text(sql));
    }
    // A CASE carries none even when each branch is the same column.
    assert_eq!(told(&conn, "SELECT * FROM o, c WHERE CASE o.code WHEN 'a' THEN c.code ELSE c.code END = o.code"), [pair("o.code", "c.code")]);
    // A subquery's result, on either side, and through a function in it.
    for sql in [
        "SELECT * FROM o WHERE o.code = (SELECT code FROM c WHERE c.id = o.id)",
        "SELECT * FROM o WHERE (SELECT code FROM c WHERE c.id = o.id) = o.code",
        "SELECT * FROM o WHERE (SELECT lower(code) FROM c WHERE c.id = o.id) = o.code",
        "SELECT * FROM c WHERE lower(c.code) IN (SELECT code FROM o)",
    ] {
        assert_eq!(told(&conn, sql), [pair("o.code", "c.code")], "{sql}");
        assert!(text(sql)[0].contains("with a value computed from c.code (COLLATE BINARY) by ci"), "{sql}: {:?}", text(sql));
    }
    // Both computed: by BINARY, which is neither's here.
    assert_eq!(
        text("SELECT * FROM o, c WHERE lower(o.code) = lower(c.tag)"),
        ["a value computed from o.code (COLLATE ci) is compared with a value computed from c.tag (COLLATE ci_pad) by BINARY: a computed value \
          (a function's result, a CASE, a subquery's result) has no collation of its own, and neither side is a column. Write COLLATE ci or \
          COLLATE ci_pad after either side to compare by that rule."]
    );
    assert_eq!(
        text("SELECT * FROM o, c WHERE lower(o.code) = c.code"),
        ["c.code (COLLATE BINARY) is compared with a value computed from o.code (COLLATE ci) by BINARY: a computed value (a function's \
          result, a CASE, a subquery's result) has no collation of its own, so SQLite compares by the column's. Write COLLATE ci after either \
          side to compare by the other's."]
    );
}

/// The rows of subqueries SQLite runs on its own: an `IN` list, a materialised `WITH`, a
/// subquery in `FROM`, a view, a correlated subquery. The notice names the table column the
/// subquery's column holds.
#[test]
fn comparisons_with_a_subquery_s_rows_are_told() {
    let conn = conn();
    conn.execute_batch("CREATE VIEW vo AS SELECT code FROM o").unwrap();
    assert_eq!(told(&conn, "SELECT * FROM o WHERE o.code IN (SELECT code FROM c)"), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, "SELECT * FROM c WHERE c.code IN (SELECT code FROM o)"), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "UPDATE o SET name = 'x' WHERE code IN (SELECT tag FROM c)"), [pair("o.code", "c.tag")]);
    assert_eq!(told(&conn, "SELECT * FROM o WHERE (o.code, o.name) IN (SELECT code, tag FROM c)"), [pair("o.code", "c.code"), pair("o.name", "c.tag")]);
    let with = "WITH m AS MATERIALIZED (SELECT code FROM c) SELECT * FROM o, m WHERE";
    assert_eq!(told(&conn, &format!("{with} o.code = m.code")), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, &format!("{with} m.code = o.code")), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "SELECT * FROM o, (SELECT DISTINCT code FROM c) s WHERE s.code = o.code"), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "SELECT * FROM (SELECT code FROM o ORDER BY code LIMIT 3) s JOIN c ON s.code = c.code"), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, "SELECT * FROM vo JOIN c ON vo.code = c.code"), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, "SELECT (SELECT count(*) FROM c WHERE c.code = o.code) FROM o"), [pair("c.code", "o.code")]);
    assert_eq!(
        told(&conn, "SELECT * FROM c LEFT JOIN (SELECT code, 1 AS one FROM o) s ON s.code = c.code WHERE s.one IS NULL OR s.code = c.tag"),
        [pair("o.code", "c.code"), pair("o.code", "c.tag")]
    );
}

/// A compound select compares its arms' rows by the first arm's column that has a collation,
/// to drop duplicates and to sort them.
#[test]
fn compound_selects_across_rules_are_told() {
    let conn = conn();
    let text = |sql: &str| notices(&conn, sql).into_iter().map(|m| m.text).collect::<Vec<_>>();
    assert_eq!(
        text("SELECT code FROM o UNION SELECT code FROM c"),
        ["o.code (COLLATE ci) and c.code (COLLATE BINARY) are compared by ci: SQLite compares the rows of a UNION, INTERSECT or EXCEPT, to \
          drop duplicates and to sort them (and those of a UNION ALL for a DISTINCT, GROUP BY or ORDER BY), by the collation of the first \
          arm's column that has one (a computed value, also a CASE, has none). Write COLLATE BINARY after the first arm's column to compare \
          by that rule."]
    );
    assert_eq!(told(&conn, "SELECT code FROM o UNION SELECT code FROM c ORDER BY 1"), [pair("o.code", "c.code")]);
    assert_eq!(told(&conn, "SELECT code FROM c EXCEPT SELECT code FROM o"), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "SELECT code FROM c INTERSECT SELECT code FROM o"), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "SELECT code FROM o INTERSECT SELECT code FROM c INTERSECT SELECT tag FROM c"), [pair("o.code", "c.code"), pair("o.code", "c.tag")]);
    assert_eq!(told(&conn, "SELECT * FROM o WHERE code IN (SELECT code FROM o EXCEPT SELECT code FROM c)"), [pair("o.code", "c.code")]);
    // The first arm's column is computed: the second's collation applies.
    assert_eq!(told(&conn, "SELECT lower(code) FROM o UNION SELECT code FROM c"), [pair("c.code", "o.code")]);
    assert!(text("SELECT code FROM o UNION SELECT lower(code) FROM c")[0].starts_with("o.code (COLLATE ci) and a value computed from c.code"));
    // A COLLATE in a later arm does not decide.
    assert_eq!(told(&conn, "SELECT code FROM o UNION SELECT code COLLATE \"nocase\" FROM c"), [pair("o.code", "c.code")]);
}

/// A COLLATE decides the comparison it stands in; the statement's other comparisons are told.
#[test]
fn a_collate_decides_its_own_comparison_alone() {
    let conn = conn();
    assert_eq!(told(&conn, "SELECT * FROM o JOIN c ON o.code = c.code COLLATE BINARY WHERE o.code = c.tag"), [pair("o.code", "c.tag")]);
    assert_eq!(told(&conn, "SELECT * FROM o, c WHERE o.code = c.code AND lower(o.code) = c.tag COLLATE binary"), [pair("o.code", "c.code")]);
    assert_eq!(explained(&conn, "SELECT a COLLATE ci = b COLLATE 'x'").as_deref(), Some("SELECT a COLLATE kvero_user_0 = b COLLATE kvero_user_1"));
    assert_eq!(explained(&conn, "SELECT a = b").as_deref(), Some("SELECT a = b"));
    assert_eq!(explained(&conn, "SELECT a = b FROM t ORDER BY a COLLATE"), None);
    assert!(is_mark("kvero_user_12") && is_mark("KVERO_USER_0"));
    assert!(!is_mark("kvero_user_") && !is_mark("kvero_user_x") && !is_mark("ci"));
}

/// An enum's collation is longer than the 18 bytes `EXPLAIN` writes of a comparison's: it is
/// still found, and two that the 18 bytes do not tell apart are not told.
#[test]
fn long_collation_names_are_matched_by_what_explain_writes() {
    let conn = conn();
    conn.execute_batch("CREATE TABLE e (m ENUM TEXT COLLATE enum_x_736164_6f6b_6162); CREATE TABLE e2 (m ENUM TEXT COLLATE enum_x_736164_6f6b_6163);").unwrap();
    assert_eq!(told(&conn, "SELECT * FROM e, c WHERE e.m < c.code"), [pair("e.m", "c.code")]);
    assert_eq!(told(&conn, "SELECT * FROM e, c WHERE c.code < e.m"), [pair("c.code", "e.m")]);
    assert_eq!(told(&conn, "SELECT * FROM e, e2 WHERE e.m < e2.m"), []);
    assert!(applies("enum_x_736164_6f6b", "enum_x_736164_6f6b_6162") && !applies("enum_x_736164_6f", "enum_x_736164_6f6b_6162"));
}

/// Comparisons of columns of different rules that the statement's words hide or that SQLite
/// makes in other ways than an operator: a compound select sorted by another column than its
/// first, views, a `DISTINCT` or `GROUP BY` of a `UNION ALL`, the arguments of scalar `min`,
/// `max` and `nullif`, a compound select whose first arm is itself one. `o.code` holds `A` and
/// `c.code` `a`, so each statement's one row shows that SQLite found them equal by `ci` (B92).
#[test]
fn comparisons_the_words_do_not_show_are_told() {
    let conn = conn();
    conn.execute_batch(
        "INSERT INTO o (id, code, n) VALUES (1, 'A', 1); INSERT INTO c (id, code, tag) VALUES (1, 'a', 'a');
         CREATE VIEW mix AS SELECT code FROM o UNION SELECT code FROM c;
         CREATE VIEW j AS SELECT o.code FROM o JOIN c ON o.code = c.code;",
    )
    .unwrap();
    let rows = |sql: &str| conn.query_row(&format!("SELECT count(*) FROM ({sql})"), [], |r| r.get::<_, i64>(0)).unwrap();
    let both = [pair("o.code", "c.code")];
    for sql in [
        "SELECT n, code FROM o UNION SELECT id, code FROM c ORDER BY 2",
        "SELECT code, n FROM o UNION SELECT code, id FROM c ORDER BY 2",
        "SELECT * FROM mix",
        "SELECT * FROM j",
        "SELECT DISTINCT x FROM (SELECT code x FROM o UNION ALL SELECT code FROM c)",
        "SELECT x FROM (SELECT code x FROM o UNION ALL SELECT code FROM c) GROUP BY x",
    ] {
        assert_eq!(rows(sql), 1, "{sql}");
        assert_eq!(told(&conn, sql), both, "{sql}");
    }
    // The first arm decides: here its column is exact.
    assert_eq!(told(&conn, "SELECT DISTINCT x FROM (SELECT code x FROM c UNION ALL SELECT code FROM o)"), [pair("c.code", "o.code")]);
    // Scalar min, max and nullif compare their arguments by the first one's collation.
    let first: (String, Option<String>) =
        conn.query_row("SELECT max(o.code, 'B'), nullif(o.code, c.code) FROM o, c", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(first, ("B".to_string(), None), "by ci: 'B' is above 'A', and 'A' is 'a'");
    assert_eq!(told(&conn, "SELECT max(o.code, c.code) FROM o, c"), both);
    assert_eq!(told(&conn, "SELECT nullif(o.code, c.code) = 'A' FROM o, c"), both);
    assert_eq!(told(&conn, "SELECT nullif(c.code, o.code) FROM o, c"), [pair("c.code", "o.code")]);
    assert_eq!(told(&conn, "SELECT min(c.code, 'x', o.code) FROM o, c"), [pair("c.code", "o.code")]);
    let max = notices(&conn, "SELECT max(o.code, c.code) FROM o, c");
    assert!(max[0].text.contains("min, max and nullif compare their arguments by the collation of the first one"), "{max:?}");
    assert_eq!(told(&conn, "SELECT max(o.code, o.name) FROM o"), [pair("o.code", "o.name")]);
    assert_eq!(told(&conn, "SELECT max(lower(o.code), c.code) FROM o, c"), [pair("c.code", "o.code")]);
    // The rows of `VALUES (1) UNION SELECT code FROM o` are compared with c.tag by the first
    // collation of that compound's arms.
    assert_eq!(told(&conn, "VALUES (1) UNION SELECT code FROM o INTERSECT SELECT tag FROM c"), [pair("o.code", "c.tag")]);
    // No view, no comparison word: nothing is read.
    let plain = Connection::open_in_memory().unwrap();
    assert_eq!(explained(&plain, "SELECT * FROM t"), None);
    assert_eq!(explained(&conn, "SELECT * FROM t").as_deref(), Some("SELECT * FROM t"));
}

/// A `RETURNING` clause compares the columns of the row the statement wrote, by their own
/// collations: `SET z = excluded.z` puts c.tag's value into u.z, which is compared as u.z (B94).
#[test]
fn a_returning_clause_compares_the_row_it_wrote() {
    let conn = conn();
    conn.execute_batch("CREATE TABLE u (code TEXT COLLATE ci UNIQUE, z TEXT); CREATE TABLE w (id INTEGER PRIMARY KEY, code TEXT COLLATE ci, z TEXT);").unwrap();
    let upsert = "INSERT INTO u (code, z) SELECT code, tag FROM c WHERE true ON CONFLICT (code) DO UPDATE SET z = excluded.z RETURNING code = z";
    // The conflict is found by u.code's index, which compares c.code by ci.
    assert_eq!(told(&conn, upsert), [pair("u.code", "c.code"), pair("u.code", "u.z")]);
    let said = notices(&conn, upsert);
    assert!(said[1].text.contains("Write COLLATE BINARY after either column"), "{said:?}");
    assert_eq!(told(&conn, "UPDATE w SET z = 'q' RETURNING code = z, z < code"), [pair("w.code", "w.z"), pair("w.z", "w.code")]);
    // Before the row is written, its values are the columns they come from.
    assert_eq!(told(&conn, "INSERT INTO u (code, z) SELECT code, tag FROM c WHERE code = tag"), [pair("c.code", "c.tag"), pair("u.code", "c.code")]);
}

/// The notices of a statement are read within a budget of work that a few milliseconds hold,
/// which a cancel of the run ends too; a program over it gets no notice. A `UNION` of 100 joins
/// of columns of different rules took 1.2 s in a release build (12 s in a debug one for 80) for
/// a notice: its subroutines' callers were walked again for each value (B87).
#[test]
fn reading_the_notices_is_bounded() {
    let conn = conn();
    let union = |n: usize| (0..n).map(|k| format!("SELECT o.code FROM o JOIN c ON o.code = c.code WHERE o.id = {k}")).collect::<Vec<_>>().join(" UNION ");
    let stop = AtomicBool::new(false);
    let told = within(&conn, &union(30), &Budget::new(budget::WORK, &stop)).expect("within the budget");
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(within(&conn, &union(150), &Budget::new(budget::WORK, &stop)), None);
    assert!(notices(&conn, &union(150)).is_empty());
    assert_eq!(within(&conn, "SELECT * FROM o JOIN c ON o.code = c.code", &Budget::new(1_000, &stop)), None);
    let cancelled = AtomicBool::new(true);
    assert!(super::notices(&conn, "SELECT * FROM o JOIN c ON o.code = c.code", &cancelled).is_empty());
    // However large the program, the statement waits for its notices a short while: some tens of
    // milliseconds in a debug build, at most.
    for n in [100, 300] {
        let started = std::time::Instant::now();
        let _ = notices(&conn, &union(n));
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{n} arms: {:?}", started.elapsed());
    }
}

#[test]
fn key_collations_as_explain_writes_them() {
    assert_eq!(key_collations("k(3,ci,,-B)").unwrap(), ["ci", "BINARY", "BINARY"]);
    assert_eq!(key_collations("k(1,N.ci_pad)").unwrap(), ["ci_pad"]);
    assert_eq!(key_collations("3"), None);
}
