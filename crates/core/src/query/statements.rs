//! What a text of a connection's reads and changes, as the questions around a run ask it: before
//! it runs, whether it only reads and what the safety question says it runs; as its results
//! come, the table that names each one; after it ran, what it left in the session, the schema
//! and the temporary tables. SQL's answers come from [`crate::sql`] in the engine's dialect.
//! KQL's come from [`crate::kql`], or are the ones its query APIs make certain: they only read,
//! refuse management commands, and take each request on its own.

use std::ops::Range;

use crate::driver::Engine;
use crate::kql;
use crate::sql::{self, Script, Tally, Unfiltered};

/// Whether protect lets `text` run on a production connection without asking: SQL that only
/// reads ([`sql::is_plain_read`]). Every KQL text: both query APIs read only and refuse
/// management commands (PLAN-APPINSIGHTS section 6, "Protect"), so there is nothing to ask.
pub fn is_plain_read(engine: Engine, text: &str) -> bool {
    match engine.sql_dialect() {
        Some(dialect) => sql::is_plain_read(dialect, text),
        None => true,
    }
}

/// Whether `text` is nothing but SQL that begins a transaction, marks a savepoint or rolls back
/// ([`sql::begins_or_rolls_back`]): on a production connection the steps around a careful change
/// run without a question, the change and its `COMMIT` with one. `open`: a transaction is open
/// where it runs, or may be, which MySQL commits when another begins. It is no plain read
/// ([`is_plain_read`]): a pin or an export has no use for it. Never KQL.
pub fn begins_or_rolls_back(engine: Engine, text: &str, open: bool) -> bool {
    engine.sql_dialect().is_some_and(|dialect| sql::begins_or_rolls_back(dialect, text, open))
}

/// Each `DELETE` and `UPDATE` without a `WHERE` that running `text` carries out ([`Unfiltered`]),
/// in the order of the text: what is asked about on every connection, production or not. None in
/// KQL, which only reads.
pub fn unfiltered(engine: Engine, text: &str) -> Vec<Unfiltered> {
    engine.sql_dialect().map_or_else(Vec::new, |dialect| sql::unfiltered(&Script::new(dialect, text)))
}

/// The first table `text` reads from, as written and without its quotes: what names its
/// result, a pin of it, an upload's temporary table and an untitled tab. In SQL the outermost
/// query's first `FROM` (not one inside a CTE or a subquery), the last part of the name after it
/// (`Orders` of `dbo.Orders`), the statements taken in turn. In KQL the table its tabular
/// statement starts from, behind any `let` and `set` ([`kql::first_table`]).
pub fn first_table(engine: Engine, text: &str) -> Option<String> {
    match engine.sql_dialect() {
        Some(dialect) => sql::first_table(dialect, text),
        None => kql::first_table(text),
    }
}

/// What a text runs, as a safety question tells it before it runs ([`outline`]): the words
/// around these are the question's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outline {
    /// The tables it names, each once, in the order they first come: in SQL every table its
    /// statements read or write ([`sql::table_refs`]), their case ignored as SQL ignores it; in
    /// KQL the table each query starts from, whose case counts.
    pub tables: Vec<String>,
    /// How many statements run, in T-SQL those an `IF`, a `WHILE` or a block runs counted in its
    /// place ([`sql::tally`]); in KQL how many queries (blocks).
    pub count: usize,
    /// How many of them are not plain reads, at least one where the text as a whole is not
    /// ([`Tally::writes`]); none in KQL.
    pub writes: usize,
    /// Their verbs, upper-cased, each once, in the order they first come (`UPDATE`, `DELETE`);
    /// none in KQL.
    pub verbs: Vec<String>,
    /// Where its statements are in the text, in order (in T-SQL each with the statements it
    /// holds); in KQL its queries.
    pub ranges: Vec<Range<usize>>,
}

/// What `text` runs ([`Outline`]): its tables, how many statements and which verbs, and where
/// they are.
pub fn outline(engine: Engine, text: &str) -> Outline {
    match engine.sql_dialect() {
        Some(dialect) => {
            let script = Script::new(dialect, text);
            let Tally { statements, writes, verbs } = sql::tally(&script);
            Outline { tables: sql::named_tables(&script), count: statements, writes, verbs, ranges: script.statements().map(|s| s.range()).collect() }
        }
        None => {
            let blocks = kql::batches(text);
            let mut tables: Vec<String> = Vec::new();
            for t in blocks.iter().filter_map(|b| kql::first_table(&text[b.sql.clone()])) {
                if !tables.contains(&t) {
                    tables.push(t);
                }
            }
            Outline { tables, count: blocks.len(), writes: 0, verbs: Vec::new(), ranges: blocks.into_iter().map(|b| b.sql).collect() }
        }
    }
}

/// Whether running `text` gives the session something a fresh one would not have, so that a
/// full export, which runs on a fresh session, warns: in SQL a setting (`SET`, apart from SQL
/// Server's `SET NOCOUNT`, also one an `IF` or a block runs) or a temporary table, a guess from
/// the words that errs towards yes; `USE` does not count, since the export follows the session's
/// database itself. Never in KQL: each request stands alone, and its `set` statements hold for
/// that request only.
pub fn changes_session(engine: Engine, text: &str) -> bool {
    engine.sql_dialect().is_some_and(|dialect| sql::changes_session(dialect, text))
}

/// Whether running `text` may add, drop or reshape tables, so the schema shown is worth loading
/// again after it: a SQL statement that creates, drops, alters, renames, attaches or detaches
/// (behind an EXPLAIN too, and in T-SQL inside an `IF` or a block). A guess: a needless reload
/// costs little. Never KQL: the query APIs refuse management commands.
pub fn changes_schema(engine: Engine, text: &str) -> bool {
    engine.sql_dialect().is_some_and(|dialect| sql::changes_schema(dialect, text))
}

/// Whether a run of `text` may have dropped a temporary table, so the tables are asked for
/// again: a `DROP`, or PostgreSQL's `DISCARD`, also one that an `IF` or a block runs in T-SQL.
/// Never in KQL, which takes no upload.
pub fn may_drop_tables(engine: Engine, text: &str) -> bool {
    engine.sql_dialect().is_some_and(|dialect| sql::may_drop_tables(dialect, text))
}

/// Where the statements of `batch` are, in order, when every one of them is a plain read: then
/// each made at most one result, and a batch with as many results as statements made one per
/// statement (in T-SQL statements need no `;` between them, so a batch may hold several). None
/// when one is not a plain read, and for KQL, whose block is sent whole: its statements need the
/// `let`s before them.
pub fn statements_if_all_read(engine: Engine, batch: &str) -> Option<Vec<Range<usize>>> {
    sql::statements_if_all_read(engine.sql_dialect()?, batch)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first table of the outermost query, by statement as the statement model cuts the
    /// text: a parenthesis the mysql client's `;` ends no longer hides the next statement's
    /// table. In KQL, the table a query starts from.
    #[test]
    fn the_first_table_by_statement() {
        let first = |e: Engine, text: &str| first_table(e, text);
        assert_eq!(first(Engine::Mssql, "SELECT * FROM dbo.Orders WHERE x = 1").as_deref(), Some("Orders"));
        assert_eq!(first(Engine::Mssql, "SELECT * FROM [dbo].[Orders]").as_deref(), Some("Orders"));
        assert_eq!(first(Engine::Postgres, "SELECT 1"), None);
        assert_eq!(first(Engine::Postgres, "select * from \"Kunden Liste\"").as_deref(), Some("Kunden Liste"));
        // The outermost FROM, not one in a CTE or a subquery.
        let cte = "WITH recent AS (SELECT * FROM orders WHERE day > 3) SELECT r.*, (SELECT max(x) FROM limits) FROM recent r";
        assert_eq!(first(Engine::Postgres, cte).as_deref(), Some("recent"));
        assert_eq!(first(Engine::Mssql, "SELECT * FROM (SELECT * FROM dbo.Inner) AS x"), None);
        assert_eq!(first(Engine::Mysql, "SELECT (1;\nSELECT * FROM orders").as_deref(), Some("orders"));
        assert_eq!(first(Engine::Mssql, "SELECT 1\nGO\nSELECT * FROM [dbo].[Order Lines]").as_deref(), Some("Order Lines"));
        // PostgreSQL holds the `;` in the parenthesis, as psql does: still inside it.
        assert_eq!(first(Engine::Postgres, "SELECT (1;\nSELECT * FROM orders"), None);
        // The first statement with a FROM answers, a name after it or not.
        assert_eq!(first(Engine::Sqlite, "SELECT 1 FROM (VALUES (1));\nSELECT * FROM t"), None);
        assert_eq!(first(Engine::Sqlite, "SELECT a.b. FROM t;"), Some("t".into()));
        // A dot with no name after it ends the name.
        assert_eq!(first(Engine::Postgres, "SELECT * FROM s. , t").as_deref(), Some("s"));
        // KQL: the table a query starts from, also behind `let` statements, never SQL's FROM.
        assert_eq!(first(Engine::AzureLogs, "let n = 5;\nAppRequests | take n").as_deref(), Some("AppRequests"));
        assert_eq!(first(Engine::AzureLogs, "['My Logs_CL'] | take 5").as_deref(), Some("My Logs_CL"));
        assert_eq!(first(Engine::AzureLogs, "print 1"), None);
        assert_eq!(first(Engine::AzureLogs, "SELECT * FROM orders"), kql::first_table("SELECT * FROM orders"));
    }

    /// What a safety question says a text runs: the tables its statements name, each once, and
    /// the count and verbs of the statements that run, in T-SQL looked through `IF` and blocks.
    /// KQL: the table each query starts from and the count of queries.
    #[test]
    fn what_a_text_runs() {
        let text = "UPDATE orders SET n = 1;\nDELETE FROM Orders WHERE id IN (SELECT id FROM lines)";
        let o = outline(Engine::Postgres, text);
        assert_eq!(o.tables, ["orders", "lines"], "each once, its case ignored");
        assert_eq!((o.count, o.writes, o.verbs.clone()), (2, 2, vec!["UPDATE".to_string(), "DELETE".to_string()]));
        assert_eq!(o.ranges, [0..23, 25..text.len()]);
        let o = outline(Engine::Mssql, "IF @x = 1 BEGIN UPDATE a SET n = 1; DELETE FROM b END\nSELECT * FROM c");
        assert_eq!(
            (o.tables.clone(), o.count, o.writes, o.verbs.clone()),
            (vec!["a".into(), "b".into(), "c".into()], 3, 2, vec!["UPDATE".into(), "DELETE".into(), "SELECT".into()])
        );
        assert_eq!(o.ranges.len(), 2, "the IF with what it holds, and the SELECT");
        let o = outline(Engine::Sqlite, "SELECT 1");
        assert_eq!((o.tables.is_empty(), o.count, o.writes), (true, 1, 0));

        let kql = "AppRequests | take 5\n\nlet n = 1;\nappRequests | take n\n\nAppRequests | count";
        let o = outline(Engine::AzureLogs, kql);
        assert_eq!(o.tables, ["AppRequests", "appRequests"], "KQL's names keep their case");
        assert_eq!((o.count, o.writes, o.verbs.len()), (3, 0, 0));
        assert_eq!(o.ranges, kql::batches(kql).into_iter().map(|b| b.sql).collect::<Vec<_>>());
    }

    /// Settings and temporary tables count as session state; plain statements and `USE` do not.
    #[test]
    fn session_state_words() {
        assert!(changes_session(Engine::Postgres, "SET search_path = tenant_b; SELECT 1"));
        assert!(changes_session(Engine::Postgres, "select 1; set role reader"));
        assert!(changes_session(Engine::Postgres, "CREATE TEMP TABLE t AS SELECT 1"));
        assert!(changes_session(Engine::Mssql, "SELECT * INTO #orders FROM orders"));
        assert!(!changes_session(Engine::Mssql, "SET NOCOUNT ON; SELECT 1"));
        assert!(!changes_session(Engine::Mysql, "USE shop; SELECT * FROM orders"));
        assert!(!changes_session(Engine::Postgres, "UPDATE t SET a = 1"));
        assert!(!changes_session(Engine::Postgres, "SELECT 'set temp' AS s"));
        // KQL's `set` holds for its request only.
        assert!(!changes_session(Engine::AzureLogs, "set truncationmaxrecords = 10;\nAppRequests | take 5"));
    }

    /// Where the statement model cuts a text differently from the word loop this used to be,
    /// which started a statement only after a `;`: a `GO` line and the line break that ends a
    /// mysql client command line start one too.
    #[test]
    fn session_state_by_statement() {
        assert!(changes_session(Engine::Mssql, "SELECT 1\nGO\nSET LANGUAGE French"));
        assert!(!changes_session(Engine::Mssql, "SELECT 1\nGO\nSET NOCOUNT ON"));
        assert!(changes_session(Engine::Mysql, "USE shop\nSET @a = 1"));
        assert!(changes_session(Engine::Mysql, "/*!40101 SET NAMES utf8 */;"));
    }

    /// B25: T-SQL needs no `;` before a `SET`, so a setting on the line after a query counts
    /// too. It was missed when the statements were the text's pieces, cut at `;`: one piece,
    /// headed `SELECT`. One that an `IF` or a block runs counts as well.
    #[test]
    fn session_state_of_tsql_statements_without_semicolons() {
        assert!(changes_session(Engine::Mssql, "SELECT 1\nSET LANGUAGE French"));
        assert!(changes_session(Engine::Mssql, "SELECT 1 SET DATEFORMAT dmy SELECT 2"));
        assert!(changes_session(Engine::Mssql, "IF @x = 1 SET LANGUAGE French"));
        assert!(changes_session(Engine::Mssql, "BEGIN TRY\n SET LANGUAGE French\nEND TRY\nBEGIN CATCH\nEND CATCH"));
        assert!(!changes_session(Engine::Mssql, "SELECT 1\nSET NOCOUNT ON"));
        assert!(!changes_session(Engine::Mssql, "UPDATE a SET n = 1\nSELECT 1"));
    }

    /// What changes the schema, read from each statement's head: a word that only names a right
    /// or a column no longer counts. In T-SQL the statements need no `;` between them, and an
    /// `IF`, a `WHILE` or a block runs others: their heads count too.
    #[test]
    fn statements_that_change_the_schema() {
        let cases: &[(Engine, &str, bool)] = &[
            (Engine::Postgres, "select 1; create table t (a int)", true),
            (Engine::Postgres, "EXPLAIN ANALYZE CREATE TABLE t AS SELECT 1", true),
            (Engine::Sqlite, "attach 'x.db' as x", true),
            (Engine::Mysql, "/*!50001 DROP VIEW IF EXISTS v */;", true),
            (Engine::Mysql, "RENAME TABLE a TO b", true),
            (Engine::Mssql, "IF OBJECT_ID('t') IS NOT NULL DROP TABLE t", true),
            (Engine::Mssql, "SELECT 1 CREATE TABLE t (a int)", true),
            (Engine::Mssql, "IF @x = 1\nBEGIN\n SELECT 1;\n ALTER TABLE t ADD m int;\nEND", true),
            (Engine::Mssql, "WHILE @i < 2 BEGIN TRY DROP TABLE t END TRY BEGIN CATCH SELECT 1 END CATCH", true),
            (Engine::Mssql, "CREATE OR ALTER VIEW v AS SELECT 1", true),
            (Engine::Mssql, "GRANT ALTER ON t TO reader", false),
            (Engine::Mssql, "SELECT create_date FROM sys.tables WHERE name = 'drop'", false),
            (Engine::Postgres, "select * from t where a = 'drop'", false),
            // Rights and names that used to count as words.
            (Engine::Postgres, "GRANT CREATE ON SCHEMA public TO reader", false),
            (Engine::Mysql, "GRANT ALTER, DROP ON shop.* TO 'u'@'%'", false),
            (Engine::Postgres, "SELECT rename FROM moves", false),
            // KQL's query APIs refuse management commands.
            (Engine::AzureLogs, ".create table T (a: int)", false),
            (Engine::AzureLogs, "AppRequests | where name == 'drop table'", false),
        ];
        for (e, sql, want) in cases {
            assert_eq!(changes_schema(*e, sql), *want, "{e:?}: {sql}");
        }
    }

    /// A run with a `DROP` or PostgreSQL's `DISCARD` asks which tables are still there; a
    /// `SELECT` naming them does not, nor anything in KQL.
    #[test]
    fn runs_that_may_drop_tables() {
        assert!(may_drop_tables(Engine::Postgres, "DISCARD TEMP"));
        assert!(may_drop_tables(Engine::Mssql, "UPDATE t SET a = 1\nDROP TABLE #fixes"));
        assert!(!may_drop_tables(Engine::Mysql, "SELECT * FROM u_fixes WHERE note = 'drop'"));
        assert!(!may_drop_tables(Engine::AzureLogs, ".drop table T"));
    }

    /// In T-SQL a `DROP` that an `IF` or a block runs counts too: the idiom SQL Server 2012 and
    /// 2014 drop a temporary table with, which the upload writes itself
    /// ([`crate::upload::table::drop_sql`]). It was missed, as only the statements' own heads were
    /// read.
    #[test]
    fn a_drop_inside_an_if_or_a_block() {
        assert!(may_drop_tables(Engine::Mssql, &crate::upload::table::drop_sql(Engine::Mssql, "fixes", None)));
        assert!(may_drop_tables(Engine::Mssql, "IF OBJECT_ID('tempdb..#fixes') IS NOT NULL DROP TABLE #fixes"));
        assert!(may_drop_tables(Engine::Mssql, "IF @x = 1\nBEGIN\n SELECT 1;\n DROP TABLE #fixes;\nEND"));
        assert!(may_drop_tables(Engine::Mssql, "BEGIN TRY DROP TABLE #fixes END TRY BEGIN CATCH SELECT 1 END CATCH"));
        assert!(!may_drop_tables(Engine::Mssql, "IF OBJECT_ID('tempdb..#fixes') IS NOT NULL SELECT * FROM #fixes"));
        assert!(!may_drop_tables(Engine::Mssql, "IF @x = 1 BEGIN SELECT 'drop' END"));
    }

    /// Statements nested as deep as the text goes (each `BEGIN … END` holding the next) are
    /// read without a frame per level, as protect's count reads them. The three questions that
    /// look into what a statement holds took one per level: a debug build overflowed a test
    /// thread's 2 MiB stack at about 5,500 levels, where each question takes seconds, since
    /// every level is cut again. On a 128 KiB stack 600 levels show it (300 did not); the
    /// walk itself needs less than 48 KiB at any depth.
    #[test]
    fn deeply_nested_tsql_blocks() {
        let depth = 600;
        let nested = move |inner: &str| format!("{}{inner}{}", "BEGIN ".repeat(depth), " END".repeat(depth));
        let ask = move || {
            assert!(changes_session(Engine::Mssql, &nested("SET LANGUAGE French")));
            assert!(!changes_session(Engine::Mssql, &nested("SELECT 1")));
            assert!(changes_schema(Engine::Mssql, &nested("ALTER TABLE t ADD m int")));
            assert!(!changes_schema(Engine::Mssql, &nested("SELECT 1")));
            assert!(may_drop_tables(Engine::Mssql, &nested("DROP TABLE #fixes")));
            assert!(!may_drop_tables(Engine::Mssql, &nested("SELECT 1")));
        };
        std::thread::Builder::new().stack_size(128 * 1024).spawn(ask).unwrap().join().unwrap();
    }

    /// A T-SQL batch of reads gives each statement's range; one write among them, or KQL, none.
    #[test]
    fn the_statements_of_a_batch_of_reads() {
        let batch = "SELECT * FROM a\nSELECT * FROM b";
        assert_eq!(statements_if_all_read(Engine::Mssql, batch), Some(vec![0..15, 16..31]));
        assert_eq!(statements_if_all_read(Engine::Mssql, "SELECT * FROM a\nDELETE FROM b"), None);
        assert_eq!(statements_if_all_read(Engine::Postgres, "SELECT 1; SELECT 2"), Some(vec![0..8, 10..18]));
        assert_eq!(statements_if_all_read(Engine::AzureLogs, "let n = 1;\nT | take n"), None);
    }
}
