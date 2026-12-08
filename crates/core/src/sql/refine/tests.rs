use super::*;

const PG: Dialect = Dialect::Postgres;
const MSSQL: Dialect = Dialect::Mssql;
const MYSQL: Dialect = Dialect::Mysql;
const SQLITE: Dialect = Dialect::Sqlite;

/// `sql` with `<column> = 1` on its result's column `col`.
fn add(d: Dialect, sql: &str, names: &[&str], col: usize) -> Result<String, Refusal> {
    add_filter(d, sql, names, col, |e| format!("{e} = 1")).map(|f| f.sql)
}

#[test]
fn a_where_of_its_own_goes_before_the_clauses_after_it() {
    let cases = [
        ("SELECT * FROM t", "SELECT * FROM t WHERE a = 1"),
        ("SELECT a, b FROM t ORDER BY b", "SELECT a, b FROM t WHERE a = 1 ORDER BY b"),
        ("SELECT a, b\nFROM t\nORDER BY b\nLIMIT 5", "SELECT a, b\nFROM t\nWHERE a = 1\nORDER BY b\nLIMIT 5"),
        ("select a, b from t group by a, b", "select a, b from t where a = 1 group by a, b"),
        ("SELECT a, b FROM t JOIN u ON u.id = t.id", "SELECT a, b FROM t JOIN u ON u.id = t.id WHERE a = 1"),
        ("SELECT a, b FROM t -- every row", "SELECT a, b FROM t WHERE a = 1 -- every row"),
        ("SELECT a, b FROM t;", "SELECT a, b FROM t WHERE a = 1;"),
        ("SELECT a, b FROM t /* ORDER BY */ LIMIT 3", "SELECT a, b FROM t WHERE a = 1 /* ORDER BY */ LIMIT 3"),
        ("SELECT a, b FROM (SELECT a, b FROM u ORDER BY a) s", "SELECT a, b FROM (SELECT a, b FROM u ORDER BY a) s WHERE a = 1"),
        ("SELECT t.limit, b FROM t", "SELECT t.limit, b FROM t WHERE t.limit = 1"),
        ("SELECT a, b FROM t FOR UPDATE", "SELECT a, b FROM t WHERE a = 1 FOR UPDATE"),
    ];
    for (sql, want) in cases {
        assert_eq!(add(PG, sql, &["a", "b"], 0).as_deref(), Ok(want), "{sql}");
    }
    assert_eq!(add(MSSQL, "SELECT a FROM t OPTION (RECOMPILE)", &["a"], 0).as_deref(), Ok("SELECT a FROM t WHERE a = 1 OPTION (RECOMPILE)"));
    let temporal = "SELECT a FROM t FOR SYSTEM_TIME AS OF '2024-01-01' ORDER BY a";
    assert_eq!(add(MSSQL, temporal, &["a"], 0).as_deref(), Ok("SELECT a FROM t FOR SYSTEM_TIME AS OF '2024-01-01' WHERE a = 1 ORDER BY a"));
    assert_eq!(add(MYSQL, "SELECT a FROM t LOCK IN SHARE MODE", &["a"], 0).as_deref(), Ok("SELECT a FROM t WHERE a = 1 LOCK IN SHARE MODE"));
}

#[test]
fn an_existing_where_is_anded() {
    let cases = [
        ("SELECT a FROM t WHERE b = 2 ORDER BY a", "SELECT a FROM t WHERE b = 2 AND a = 1 ORDER BY a"),
        ("SELECT a FROM t WHERE b = 2 OR c = 3", "SELECT a FROM t WHERE (b = 2 OR c = 3) AND a = 1"),
        ("SELECT a FROM t WHERE (b = 2 OR c = 3)", "SELECT a FROM t WHERE (b = 2 OR c = 3) AND a = 1"),
        ("SELECT a FROM t WHERE b IS DISTINCT FROM c LIMIT 1", "SELECT a FROM t WHERE b IS DISTINCT FROM c AND a = 1 LIMIT 1"),
        ("SELECT a FROM t WHERE b = 'x ORDER BY y'", "SELECT a FROM t WHERE b = 'x ORDER BY y' AND a = 1"),
        ("select a from t where b = 2", "select a from t where b = 2 and a = 1"),
        ("SELECT a\nFROM t\nWHERE b = 2\n  AND c = 3\nORDER BY a", "SELECT a\nFROM t\nWHERE b = 2\n  AND c = 3\n  AND a = 1\nORDER BY a"),
    ];
    for (sql, want) in cases {
        assert_eq!(add(PG, sql, &["a"], 0).as_deref(), Ok(want), "{sql}");
    }
    let f = add_filter(PG, "SELECT a FROM t WHERE b = 2", &["a"], 0, |e| format!("{e} = 1")).unwrap();
    assert_eq!(f.written, "AND a = 1");
    let f = add_filter(PG, "SELECT a FROM t", &["a"], 0, |e| format!("{e} = 1")).unwrap();
    assert_eq!(f.written, "WHERE a = 1");
}

#[test]
fn an_aliased_column_is_compared_as_its_expression() {
    let names = ["order_id", "amount", "n", "u"];
    let sql = "SELECT o.id AS order_id, price * qty AS amount, \"N\" n, upper(name) u FROM o";
    let want = ["o.id = 1", "(price * qty) = 1", "\"N\" = 1", "upper(name) = 1"];
    for (col, want) in want.iter().enumerate() {
        assert_eq!(add(PG, sql, &names, col), Ok(format!("{sql} WHERE {want}")), "{}", names[col]);
    }
    assert_eq!(add(MSSQL, "SELECT amount = price * qty FROM t", &["amount"], 0).as_deref(), Ok("SELECT amount = price * qty FROM t WHERE (price * qty) = 1"));
    assert_eq!(add(MYSQL, "SELECT a + 1 AS 'b' FROM t", &["b"], 0).as_deref(), Ok("SELECT a + 1 AS 'b' FROM t WHERE (a + 1) = 1"));
    assert_eq!(add(PG, "SELECT x::int FROM t", &["x"], 0).as_deref(), Ok("SELECT x::int FROM t WHERE (x::int) = 1"), "a cast, no alias");
    assert_eq!(add(PG, "SELECT (a + b) FROM t", &["?column?"], 0).as_deref(), Ok("SELECT (a + b) FROM t WHERE (a + b) = 1"));
}

/// An alias without AS after an expression that ends in a keyword (`CASE … END sign`, `x IS NULL
/// flag`, `CURRENT_DATE d`) names the column; it is no part of what is compared.
#[test]
fn an_alias_after_a_keyword_that_ends_an_expression_is_known() {
    let sql = "SELECT id, CASE WHEN x > 0 THEN 'pos' ELSE 'neg' END sign, x IS NULL flag, CURRENT_DATE d, TRUE yes FROM t";
    let names = ["id", "sign", "flag", "d", "yes"];
    let want = ["id = 1", "(CASE WHEN x > 0 THEN 'pos' ELSE 'neg' END) = 1", "(x IS NULL) = 1", "CURRENT_DATE = 1", "TRUE = 1"];
    for (col, want) in want.iter().enumerate() {
        assert_eq!(add(PG, sql, &names, col), Ok(format!("{sql} WHERE {want}")), "{}", names[col]);
    }
}

/// With one `*`, the result's columns before and after its own are the select list's others,
/// in their order: a column of the star's is named by its table where the star says it.
#[test]
fn with_one_star_the_columns_around_it_are_known_by_their_place() {
    let sql = "SELECT t.*, x + 1 AS y FROM t";
    let names = ["a", "B", "y"];
    assert_eq!(add(PG, sql, &names, 0), Ok(format!("{sql} WHERE t.a = 1")));
    assert_eq!(add(PG, sql, &names, 1), Ok(format!("{sql} WHERE t.\"B\" = 1")), "PostgreSQL folds a name it is not to keep");
    assert_eq!(add(PG, sql, &names, 2), Ok(format!("{sql} WHERE (x + 1) = 1")));
    assert_eq!(
        add(MSSQL, "SELECT *, a AS Total FROM t", &["a", "total"], 1).as_deref(),
        Ok("SELECT *, a AS Total FROM t WHERE a = 1"),
        "a word's case is ignored"
    );
    assert_eq!(add(PG, "SELECT *, b AS a FROM t", &["a", "b", "a"], 0), Ok("SELECT *, b AS a FROM t WHERE a = 1".into()), "the star's a, by its place");
    assert_eq!(add(PG, "SELECT a, b FROM t", &["x"], 0), Err(Refusal::NotFound("x".into())));

    // A JOIN may hold the name twice: one table's star names its columns by that table.
    let join = "SELECT t.* FROM t JOIN u ON u.t_id = t.id";
    assert_eq!(add(PG, join, &["id", "name"], 0), Ok(format!("{join} WHERE t.id = 1")));
    assert_eq!(add(PG, "SELECT s.t.* FROM s.t", &["id"], 0).as_deref(), Ok("SELECT s.t.* FROM s.t WHERE s.t.id = 1"));
    // Every table's star: a name it gives once is one table's only; twice, it is refused.
    let every = "SELECT * FROM t JOIN u ON u.t_id = t.id";
    assert_eq!(add(PG, every, &["id", "name", "id", "t_id"], 3), Ok(format!("{every} WHERE t_id = 1")));
    assert_eq!(add(PG, every, &["id", "name", "id", "t_id"], 0), Err(Refusal::Ambiguous("id".into())));
    assert_eq!(add(MSSQL, every, &["ID", "id"], 1), Err(Refusal::Ambiguous("id".into())), "SQL Server's names ignore their case");

    // A column the SELECT computes without naming it, beside a star: by its place, not by the
    // name the server made up, which may be a table's column's.
    let unnamed = "SELECT *, upper(name) FROM t";
    assert_eq!(add(PG, unnamed, &["upper", "name", "upper"], 2), Ok(format!("{unnamed} WHERE upper(name) = 1")));
    assert_eq!(add(PG, unnamed, &["upper", "name", "upper"], 0), Ok(format!("{unnamed} WHERE upper = 1")));
    let window = "SELECT *, row_number() OVER () FROM t";
    assert_eq!(add(PG, window, &["a", "row_number"], 1), Err(Refusal::Window("row_number".into())));
}

/// With several stars, which table's columns are which is not known: only the select list's
/// named columns are.
#[test]
fn with_several_stars_only_the_named_columns_are_known() {
    let sql = "SELECT t.*, u.*, u.id AS uid FROM t JOIN u ON u.t_id = t.id";
    let names = ["id", "t_id", "uid"];
    assert_eq!(add(PG, sql, &names, 1), Err(Refusal::Stars("t_id".into())));
    assert_eq!(add(PG, sql, &names, 2), Ok(format!("{sql} WHERE u.id = 1")));
    assert!(Refusal::Stars("t_id".into()).to_string().contains("t_id"));
}

/// MySQL's `||` and XOR bind looser than AND, as OR does: an existing condition with them goes
/// in parentheses. Elsewhere `||` joins strings, closer than AND.
#[test]
fn mysqls_other_ors_are_kept_apart_too() {
    assert_eq!(add(MYSQL, "SELECT a FROM t WHERE x = 1 || y = 2", &["a"], 0).as_deref(), Ok("SELECT a FROM t WHERE (x = 1 || y = 2) AND a = 1"));
    assert_eq!(add(MYSQL, "SELECT a FROM t WHERE x = 1 XOR y = 2", &["a"], 0).as_deref(), Ok("SELECT a FROM t WHERE (x = 1 XOR y = 2) AND a = 1"));
    assert_eq!(add(MYSQL, "SELECT a FROM t WHERE x = '||'", &["a"], 0).as_deref(), Ok("SELECT a FROM t WHERE x = '||' AND a = 1"));
    assert_eq!(add(PG, "SELECT a FROM t WHERE b || c = 'xy'", &["a"], 0).as_deref(), Ok("SELECT a FROM t WHERE b || c = 'xy' AND a = 1"));
}

/// SQLite's `max(a, b)` and `min(a, b)` of two or more values are no aggregates: their column
/// is compared in WHERE.
#[test]
fn min_and_max_of_several_values_are_no_aggregates() {
    let sql = "SELECT id, max(a, b) AS m FROM t";
    assert_eq!(add(SQLITE, sql, &["id", "m"], 1), Ok(format!("{sql} WHERE max(a, b) = 1")));
    let one = "SELECT max(a) AS m FROM t";
    assert_eq!(add(SQLITE, one, &["m"], 0), Ok(format!("{one} HAVING max(a) = 1")));
    let nested = "SELECT min(coalesce(a, b)) AS m FROM t";
    assert_eq!(add(SQLITE, nested, &["m"], 0), Ok(format!("{nested} HAVING min(coalesce(a, b)) = 1")), "a comma inside a call of its own");
}

#[test]
fn an_aggregate_goes_into_having() {
    let sql = "SELECT status, count(*) AS n FROM t GROUP BY status ORDER BY n";
    assert_eq!(add(PG, sql, &["status", "n"], 1).as_deref(), Ok("SELECT status, count(*) AS n FROM t GROUP BY status HAVING count(*) = 1 ORDER BY n"));
    assert_eq!(add(PG, sql, &["status", "n"], 0).as_deref(), Ok("SELECT status, count(*) AS n FROM t WHERE status = 1 GROUP BY status ORDER BY n"));
    let having = "SELECT a, SUM(b) FROM t GROUP BY a HAVING SUM(b) > 2";
    assert_eq!(add(MSSQL, having, &["a", ""], 1).as_deref(), Ok("SELECT a, SUM(b) FROM t GROUP BY a HAVING SUM(b) > 2 AND SUM(b) = 1"));
    let sub = "SELECT a, (SELECT max(b) FROM u) AS m FROM t";
    assert_eq!(add(PG, sub, &["a", "m"], 1), Ok(format!("{sub} WHERE (SELECT max(b) FROM u) = 1")), "a subquery's aggregate is its own");
}

#[test]
fn with_tables_and_modifiers_are_passed_over() {
    let with = "WITH x AS (SELECT a FROM t WHERE b = 2 ORDER BY a) SELECT a FROM x";
    assert_eq!(add(PG, with, &["a"], 0), Ok(format!("{with} WHERE a = 1")));
    let top = "SELECT TOP (10) WITH TIES a, b FROM t ORDER BY a";
    assert_eq!(add(MSSQL, top, &["a", "b"], 1).as_deref(), Ok("SELECT TOP (10) WITH TIES a, b FROM t WHERE b = 1 ORDER BY a"));
    assert_eq!(add(MSSQL, "SELECT TOP 5 PERCENT a FROM t", &["a"], 0).as_deref(), Ok("SELECT TOP 5 PERCENT a FROM t WHERE a = 1"));
    let on = "SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b";
    assert_eq!(add(PG, on, &["a", "b"], 1).as_deref(), Ok("SELECT DISTINCT ON (a) a, b FROM t WHERE b = 1 ORDER BY a, b"));
    assert_eq!(add(MYSQL, "SELECT SQL_NO_CACHE a FROM t LIMIT 5", &["a"], 0).as_deref(), Ok("SELECT SQL_NO_CACHE a FROM t WHERE a = 1 LIMIT 5"));
}

#[test]
fn what_cannot_be_placed_for_certain_is_refused() {
    assert_eq!(add(PG, "SELECT a FROM t UNION SELECT a FROM u", &["a"], 0), Err(Refusal::Combined));
    assert_eq!(add(PG, "INSERT INTO t SELECT 1", &["a"], 0), Err(Refusal::NotSelect));
    assert_eq!(add(PG, "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x", &["a"], 0), Err(Refusal::NotSelect));
    assert_eq!(add(MSSQL, "EXEC sp_who", &["a"], 0), Err(Refusal::NotSelect));
    assert_eq!(add(MYSQL, "SHOW TABLES", &["a"], 0), Err(Refusal::NotSelect));
    assert_eq!(add(MSSQL, "SELECT a INTO #t FROM s", &["a"], 0), Err(Refusal::Into));
    assert_eq!(add(PG, "SELECT 1; SELECT 2", &["a"], 0), Err(Refusal::NotOne));
    assert_eq!(add(PG, "", &["a"], 0), Err(Refusal::NotOne));
    let window = "SELECT a, row_number() OVER (ORDER BY a) AS rn FROM t";
    assert_eq!(add(PG, window, &["a", "rn"], 1), Err(Refusal::Window("rn".into())));
    for r in [Refusal::NotOne, Refusal::Combined, Refusal::Window("rn".into())] {
        assert!(!r.to_string().is_empty());
    }
}
