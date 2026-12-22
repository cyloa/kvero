//! The statement check for the client's `run` and `explain` (PLAN-MCP section 7): protect on
//! prod (`sql::is_plain_read`), plus rules of its own. It runs in the app before a request is
//! queued and again in the engine before anything is sent, on the text that will run (also an
//! edited one). It is a backstop: the user's approval is the real check, and the read-only
//! session and transaction undo what slips past both.
//!
//! KQL (Azure Monitor Logs) has rules of its own (PLAN-APPINSIGHTS section 9): one query block
//! that the `getschema` check takes, and nothing that reaches past the connection's target
//! ([`crate::kql::gate`]). The query APIs only read, so there is no transaction to roll back.

use std::ops::Range;

pub use super::kql::{check_kql, kql_tables};
use super::refusal;
use crate::driver::Engine;
use crate::query::{invisible, unclear_characters};
use crate::sql::{Batch, Code, Dialect, Head, Script, batches_of, script_reads};

/// What the checked text is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Run, each batch in turn, in a read-only transaction that is rolled back.
    Run,
    /// The estimated plan of one statement, never executed.
    Explain,
}

/// Whether text of the client's that the user reads and may run (a `propose` and its note)
/// reads as it runs: none of the characters `check` refuses as unclear.
pub fn plain_text(text: &str) -> Result<(), &'static str> {
    if unclear_characters(text) { Err(refusal::CONTROL_CHARACTERS) } else { Ok(()) }
}

/// The most characters of an MCP client's name the request card shows.
pub const NAME_CHARS: usize = 40;

/// An MCP client's name (`clientInfo.name`) as the request card may show it, or `None` when
/// nothing is left to show: [`display_line`], and a name longer than [`NAME_CHARS`] is cut
/// there, ending in "…".
pub fn display_name(raw: &str) -> Option<String> {
    let name = display_line(raw)?;
    if name.chars().count() <= NAME_CHARS {
        return Some(name);
    }
    let cut: String = name.chars().take(NAME_CHARS - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// Text a bridge sent about itself (the client's name, the asking project) as one line to
/// show, or `None` when nothing is left. It is whatever the client, or any process of the
/// user's on the control socket, sent: it must not reorder, hide or break the line it shows
/// in. So whitespace runs (line breaks too) become one space; control characters, and those
/// that do not show as what they are (bidi overrides and isolates, zero-width and other format
/// characters), are dropped; and the ends are trimmed.
pub fn display_line(raw: &str) -> Option<String> {
    let mut name = String::new();
    for c in raw.chars() {
        if c.is_whitespace() {
            if !name.is_empty() && !name.ends_with(' ') {
                name.push(' ');
            }
        } else if !c.is_control() && !invisible(c) {
            name.push(c);
        }
    }
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// The batches to run (one statement each, or what lies between two `GO` lines in SQL Server),
/// or why the text does not run for the client. The text is cut into statements once, as
/// Protect and the run cut it, and each statement's head is read once.
pub fn check(engine: Engine, sql: &str, purpose: Purpose) -> Result<Vec<Range<usize>>, &'static str> {
    Ok(check_batches(engine, sql, purpose)?.into_iter().map(|b| b.sql).collect())
}

/// [`check`], with the batches as they are sent: what of each the mysql client would take out
/// of it is left out ([`Batch::text`]).
pub fn check_batches(engine: Engine, sql: &str, purpose: Purpose) -> Result<Vec<Batch>, &'static str> {
    let Some(dialect) = engine.sql_dialect() else {
        return check_kql(sql, purpose).map(|read| vec![Batch::whole(read.block())]);
    };
    if unclear_characters(sql) {
        return Err(refusal::CONTROL_CHARACTERS);
    }
    let script = Script::new(dialect, sql);
    // The user's run carries such a command out or leaves it out with a message; the client
    // gets no messages, and a database switched under it would outlast the rollback.
    if !script.commands().is_empty() {
        return Err(refusal::CLIENT_COMMAND);
    }
    let runs = batches_of(&script);
    if runs.is_empty() {
        return Err(refusal::EMPTY);
    }
    // `GO 1000` would repeat a guess a thousand times, for a duration to time.
    if runs.iter().any(|b| b.repeat != 1) {
        return Err(refusal::GO_COUNT);
    }
    if !script_reads(&script) {
        return Err(refusal::NOT_A_READ);
    }
    let heads: Vec<Head> = script.statements().map(|s| s.head()).collect();
    // Protect lets `EXPLAIN ANALYZE` of a read through; it executes the statement, which
    // `explain` must never do and `run` has no use for. PostgreSQL also takes the option as a
    // quoted name (`EXPLAIN ("analyze") …`).
    if heads.iter().any(|h| h.explain().is_some_and(|e| e.analyzes)) {
        return Err(refusal::ANALYZE);
    }
    let code = Code::new(sql, script.code());
    for (i, t) in script.code().iter().enumerate() {
        if t.is_word(sql, &["ANALYZE", "ANALYSE"]) {
            return Err(refusal::ANALYZE);
        }
        // Protect looks into EXPLAIN only with ANALYZE; MySQL's `EXPLAIN … INTO @v` stores.
        if t.is_word(sql, &["INTO"]) {
            return Err(refusal::INTO);
        }
        // MySQL's `@a := value` sets a variable that the rollback leaves in place.
        if dialect == Dialect::Mysql && code.ops(i, ":=") {
            return Err(refusal::ASSIGNMENT);
        }
    }
    // Protect lets any SHOW through; its WHERE and LIKE escape the function list, and its column
    // names are the server's own (`Tables_in_<database>`, `Grants for <user>@<host>`).
    if heads.iter().any(|h| h.first_is(&["SHOW"])) {
        return Err(refusal::SHOW);
    }
    if purpose == Purpose::Explain {
        // One statement: in T-SQL, which needs no `;` between statements, `SELECT 1 SELECT 2`
        // is two, and would come back as two plans.
        if heads.len() != 1 {
            return Err(refusal::ONE_STATEMENT);
        }
        if heads[0].explain().is_some() {
            return Err(refusal::EXPLAIN_TAKES_THE_STATEMENT);
        }
    }
    Ok(runs)
}

/// The one statement of a `check_sql`, which prepares it and runs nothing: any kind of
/// statement, but only one.
pub fn one_statement(engine: Engine, sql: &str) -> Result<Batch, &'static str> {
    // `check_sql` for KQL is the `getschema` check, which takes what a run takes.
    let Some(dialect) = engine.sql_dialect() else {
        return check_kql(sql, Purpose::Run).map(|read| Batch::whole(read.block()));
    };
    if unclear_characters(sql) {
        return Err(refusal::CONTROL_CHARACTERS);
    }
    let script = Script::new(dialect, sql);
    if !script.commands().is_empty() {
        return Err(refusal::CLIENT_COMMAND);
    }
    let mut statements = script.statements();
    let one = match (statements.next(), statements.next()) {
        (None, _) => return Err(refusal::EMPTY),
        (Some(one), None) => one,
        (Some(_), Some(_)) => return Err(refusal::ONE_STATEMENT),
    };
    let head = one.head();
    if head.first_is(&["SHOW"]) {
        Err(refusal::SHOW)
    } else if dialect == Dialect::Sqlite && head.verb_is(&["PRAGMA"]) {
        Err(refusal::PRAGMA)
    } else {
        Ok(Batch { left_out: one.left_out(), ..Batch::whole(one.range()) })
    }
}

/// Whether a statement of the SQLite text `sql` is a `PRAGMA`, also behind `EXPLAIN` or
/// `EXPLAIN QUERY PLAN`. SQLite carries out some pragmas while preparing them (`query_only`,
/// `busy_timeout`), with EXPLAIN in front too, so preparing one is not a check: it changes the
/// session.
pub fn sqlite_pragma(sql: &str) -> bool {
    Script::new(Dialect::Sqlite, sql).statements().any(|s| s.head().verb_is(&["PRAGMA"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client's name shows as one plain line of at most `NAME_CHARS` characters: what would
    /// reorder, hide or break it is gone, and nothing is left of a name of only such characters.
    #[test]
    fn client_names_show_plainly() {
        assert_eq!(display_name("claude-code").as_deref(), Some("claude-code"));
        assert_eq!(display_name("  Claude\u{A0}\u{A0}Code\n ").as_deref(), Some("Claude Code"));
        assert_eq!(display_name("good\u{202E}edoc\u{202C}\u{200B}\u{1b}[31m").as_deref(), Some("goodedoc[31m"));
        assert_eq!(display_name("tab\tand\r\nlines").as_deref(), Some("tab and lines"));
        assert_eq!(display_name(" \u{200B}\u{7}\u{FEFF} "), None);
        assert_eq!(display_name(""), None);
        let long = display_name(&"a".repeat(500)).unwrap();
        assert_eq!(long.chars().count(), NAME_CHARS);
        assert!(long.ends_with("a…"), "{long}");
        // Cut where a space was: the cut does not end in it.
        let spaced = display_name(&format!("{} bbbb", "a".repeat(NAME_CHARS - 2))).unwrap();
        assert_eq!(spaced, format!("{}…", "a".repeat(NAME_CHARS - 2)));
    }

    /// A project path shows as one plain line too, however long: the card fits it to its width.
    #[test]
    fn projects_show_plainly() {
        let long = format!("/home/me/{}", "deep/".repeat(40));
        assert_eq!(display_line(&long).as_deref(), Some(long.as_str()));
        assert_eq!(display_line("/home/me/shop\n\u{202E}SELECT 1").as_deref(), Some("/home/me/shop SELECT 1"));
        assert_eq!(display_line("/home/me/shop\nDROP TABLE t;\u{202E}").as_deref(), Some("/home/me/shop DROP TABLE t;"));
        assert_eq!(display_line("\u{2066}\n"), None);
    }

    /// Every case of PLAN-MCP section 7, per dialect: what runs for the client and what is refused,
    /// and why.
    #[test]
    fn accepted_and_refused_statements() {
        use Purpose::{Explain, Run};
        let ok = Ok(());
        let no = |why: &'static str| Err(why);
        let cases: &[(Engine, &str, Purpose, Result<(), &str>)] = &[
            (Engine::Postgres, "SELECT * FROM orders WHERE id = 5", Run, ok),
            (Engine::Postgres, "select 1; select 2", Run, ok),
            (Engine::Postgres, "with a as (select 1) select * from a", Run, ok),
            (Engine::Postgres, "", Run, no(refusal::EMPTY)),
            (Engine::Postgres, "-- only a comment\n", Run, no(refusal::EMPTY)),
            (Engine::Postgres, "EXPLAIN ANALYZE SELECT 1", Run, no(refusal::ANALYZE)),
            (Engine::Postgres, "EXPLAIN ANALYSE SELECT 1", Run, no(refusal::ANALYZE)),
            (Engine::Postgres, "EXPLAIN (ANALYZE, BUFFERS) SELECT 1", Run, no(refusal::ANALYZE)),
            (Engine::Postgres, "select 'analyze' as w", Run, ok),
            (Engine::Postgres, "with d as (delete from t returning *) select * from d", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select * from t for update", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select dblink_exec('x', 'delete from t')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select * from dblink('x', 'delete from t') as r(n int)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select pg_terminate_backend(1)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select set_config('search_path', 'x', false)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "set search_path = x", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "prepare p as select 1", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "execute p", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "begin", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select 1; commit", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "select 1 /* nested /* comment */ still */", Run, ok),
            (Engine::Postgres, "select 1 /* open", Run, no(refusal::NOT_A_READ)),
            // The lexer reads escape strings as the server does: this is one string.
            (Engine::Postgres, "select E'\\'; delete from t; --'", Run, ok),
            // A plain string ends at the quote after the backslash, so the DELETE is seen. A
            // server where the two read differently is what the single-statement prepare is for.
            (Engine::Postgres, "select '\\'; delete from t; --'", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select * into outfile '/tmp/x' from t", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select * from t into outfile '/tmp/x'", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "desc analyze delete from t", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "describe t", Run, ok),
            (Engine::Mysql, "select 1 /*! ; drop table t */", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select get_lock('a', 1)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select benchmark(1000000, md5('x'))", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "attach database 'x' as y", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT * FROM t DELETE FROM t", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT 1 KILL 52", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT * FROM OPENQUERY(srv, 'select 1')", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "EXEC sp_executesql N'select 1'", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT 1 /* a /* nested */ comment */ SELECT 2", Run, ok),
            (Engine::Mssql, "SELECT 1\nGO\nSELECT 2", Run, ok),
            (Engine::Mssql, "SELECT 1\nGO 1000", Run, no(refusal::GO_COUNT)),
            (Engine::Mssql, "SELECT 1 /* open", Run, no(refusal::NOT_A_READ)),
            (Engine::Sqlite, "pragma table_info(t)", Run, no(refusal::NOT_A_READ)),
            (Engine::Sqlite, "attach 'x.db' as x", Run, no(refusal::NOT_A_READ)),
            (Engine::Sqlite, "select * from t", Run, ok),
            // Explain: one statement, given without EXPLAIN, never ANALYZE.
            (Engine::Postgres, "SELECT * FROM orders WHERE id = 5", Explain, ok),
            (Engine::Postgres, "select 1; select 2", Explain, no(refusal::ONE_STATEMENT)),
            (Engine::Postgres, "EXPLAIN SELECT 1", Explain, no(refusal::EXPLAIN_TAKES_THE_STATEMENT)),
            (Engine::Postgres, "explain analyze select 1", Explain, no(refusal::ANALYZE)),
            (Engine::Mysql, "describe select 1", Explain, no(refusal::EXPLAIN_TAKES_THE_STATEMENT)),
            (Engine::Mysql, "show tables", Explain, no(refusal::SHOW)),
            (Engine::Mysql, "delete from t", Explain, no(refusal::NOT_A_READ)),
            // What the review found (2026-11-13): a lone CR ends a PostgreSQL comment; SHOW, INTO
            // and MySQL's assignment are not for the client.
            (Engine::Postgres, "SELECT --\rpg_terminate_backend(4242)", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Mssql, "SELECT 1 --\r; DELETE FROM t", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT 1\u{2028}", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT 1 -- note\r\nFROM t", Run, ok),
            (Engine::Postgres, "SELECT 1\tAS a", Run, ok),
            // What the review found (2026-11-14): text that reads differently on the card.
            (Engine::Postgres, "SELECT id FROM t /*\u{202E} */", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT 1 -- \u{2066}x\u{2069}", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT a\u{200B}b FROM t", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "\u{FEFF}SELECT 1", Explain, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT 'Grüße', 'שלום'", Run, ok),
            // What the review of that fix found: blank characters that are not Cf.
            (Engine::Postgres, "SELECT a\u{3164} FROM t", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT a\u{34F}b FROM t", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT 1\u{A0}AS a", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "SELECT 'x\u{1D173}'", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Postgres, "EXPLAIN --\rANALYZE SELECT 1", Run, no(refusal::CONTROL_CHARACTERS)),
            (Engine::Mysql, "SHOW TABLES WHERE GET_LOCK('x', 0)", Run, no(refusal::SHOW)),
            (Engine::Mysql, "show grants", Run, no(refusal::SHOW)),
            (Engine::Postgres, "show search_path", Run, no(refusal::SHOW)),
            (Engine::Mysql, "EXPLAIN FORMAT=JSON INTO @v SELECT 1", Run, no(refusal::INTO)),
            (Engine::Mysql, "SELECT @a := secret FROM t", Run, no(refusal::ASSIGNMENT)),
            (Engine::Mysql, "SELECT @a = 1, ':=' AS s", Run, ok),
            (Engine::Postgres, "SELECT f(a := 1)", Run, ok),
            // What bug review 2 found: ANALYZE as a quoted option, EXPLAIN in T-SQL, T-SQL
            // statements after a SELECT, and MySQL's planning.
            (Engine::Postgres, "EXPLAIN (\"analyze\") DELETE FROM t", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "EXPLAIN (\"analyze\") SELECT pg_sleep(1)", Run, no(refusal::ANALYZE)),
            (Engine::Postgres, "EXPLAIN (U&\"\\0061nalyze\") SELECT 1", Run, no(refusal::ANALYZE)),
            (Engine::Postgres, "EXPLAIN (costs false) SELECT * FROM t", Run, ok),
            (Engine::Postgres, "EXPLAIN SELECT 1", Run, ok),
            (Engine::Mssql, "EXPLAIN DELETE FROM t", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT 1 AS one ADD SENSITIVITY CLASSIFICATION TO dbo.t.a WITH (LABEL = 'x')", Run, no(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT 1 END CONVERSATION @h", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "EXPLAIN SELECT 1 FROM dual WHERE 1 = (SELECT 1 FROM dual WHERE GET_LOCK('x', 0))", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "EXPLAIN SELECT * FROM t WHERE id = 5", Run, ok),
            // PostgreSQL functions that run SQL handed to them as text, which is only a string
            // here: whatever that SQL calls is as good as not checked.
            (Engine::Postgres, "SELECT query_to_xml('SELECT pg_advisory_lock(1)', true, false, '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT query_to_xmlschema('SELECT 1', true, false, '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT query_to_xml_and_xmlschema('SELECT 1', true, false, '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT cursor_to_xml('c', 1, true, false, '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT cursor_to_xmlschema('c', true, false, '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT * FROM ts_stat($$SELECT ''::tsvector$$)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT ts_rewrite('a'::tsquery, 'SELECT t, s FROM aliases')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT * FROM crosstab('SELECT 1, 2, 3') AS ct(a int, b int)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT * FROM crosstab3('SELECT 1, 2, 3')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT * FROM connectby('t', 'id', 'parent', '1', 0) AS c(id int, parent int, level int)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT * FROM xpath_table('id', 'doc', 't', '/a', 'true') AS x(id int, a text)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT \"query_to_xml\"('SELECT 1', true, false, '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT query_to_xml('SELECT 1', true, false, '')", Explain, no(refusal::NOT_A_READ)),
            // What a read-only transaction lets happen and its rollback leaves in place.
            (Engine::Postgres, "SELECT brin_summarize_new_values('t_idx')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT brin_summarize_range('t_idx', 0)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT brin_desummarize_range('t_idx', 0)", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT gin_clean_pending_list('t_idx')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_log_backend_memory_contexts(pg_backend_pid())", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_log_standby_snapshot()", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_stat_force_next_flush()", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_stat_statements_reset()", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_sync_replication_slots()", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT heap_force_kill('t', ARRAY['(0,1)']::tid[])", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT heap_force_freeze('t', ARRAY['(0,1)']::tid[])", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_truncate_visibility_map('t')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_buffercache_evict(bufferid) FROM pg_buffercache", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT * FROM pg_buffercache_evict_relation('t')", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT autoprewarm_dump_now()", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT postgres_fdw_disconnect_all()", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT pg_restore_relation_stats('schemaname', 'public', 'relname', 't', 'reltuples', 7::real)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select service_get_write_locks('ns', 'l', 1)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select service_get_read_locks('ns', 'l', 1)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select service_release_locks('ns')", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select version_tokens_lock_exclusive('a', 1)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select asynchronous_connection_failover_add_source('ch', 'h', 3306, '', 50)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select group_replication_disable_member_action('a', 'AFTER_PRIMARY_ELECTION')", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select innodb_redo_log_archive_start('here', '')", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select innodb_set_open_files_limit(777)", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select load_rewrite_rules()", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "select spider_direct_sql('delete from t', '', 'srv \"far\"')", Run, no(refusal::NOT_A_READ)),
            (Engine::Mysql, "explain select 1 from dual where 1 = (select service_get_write_locks('ns', 'l', 1))", Run, no(refusal::NOT_A_READ)),
            (Engine::Sqlite, "SELECT * FROM pragma_optimize", Run, no(refusal::NOT_A_READ)),
            // Functions beside them that only read. The XML ones read the tables they are given.
            (Engine::Postgres, "SELECT table_to_xml('t', true, false, '')", Run, ok),
            (Engine::Postgres, "SELECT schema_to_xml('public', true, false, '')", Run, ok),
            (Engine::Postgres, "SELECT database_to_xml(true, false, '')", Run, ok),
            (Engine::Postgres, "SELECT ts_rank(words, 'a'::tsquery), setseed(0.5) FROM t", Run, ok),
            (Engine::Postgres, "SELECT count(*) FROM pg_buffercache, pg_stat_statements, pg_visibility_map_summary('t')", Run, ok),
            (Engine::Postgres, "SELECT brin_page_type(get_raw_page('t_idx', 0)), xpath_string(doc, '/a') FROM t", Run, ok),
            (Engine::Mysql, "SELECT version_tokens_show(), @@group_replication_group_name, @@innodb_redo_log_archive_dirs", Run, ok),
            (Engine::Mysql, "SELECT group_replication_get_write_concurrency()", Run, ok),
            (Engine::Mysql, "SELECT * FROM performance_schema.replication_asynchronous_connection_failover, performance_schema.innodb_redo_log_files", Run, ok),
            (Engine::Sqlite, "SELECT * FROM pragma_table_info('t')", Run, ok),
            (Engine::Sqlite, "SELECT * FROM pragma_integrity_check, pragma_journal_mode", Run, ok),
            // `crosstab` counts where it is called; the other names of the list wherever they
            // stand. Around a name, and in a string, there is no match.
            (Engine::Postgres, "SELECT crosstab FROM t", Run, ok),
            (Engine::Mssql, "SELECT crosstab_id FROM dbo.crosstab_2024", Run, ok),
            (Engine::Sqlite, "SELECT * FROM t WHERE name = 'pragma_optimize'", Run, ok),
            (Engine::Sqlite, "SELECT * FROM t, 'pragma_optimize'", Run, no(refusal::NOT_A_READ)),
            (Engine::Postgres, "SELECT t.is_crosstab, \"cross tab\", ts_stats, query_to_xml_at FROM my_crosstab t", Run, ok),
            (Engine::Postgres, "SELECT 'crosstab', 'query_to_xml' FROM t WHERE kind = 'ts_stat'", Run, ok),
            (Engine::Mysql, "SELECT service, service_id, service_locks FROM services", Run, ok),
        ];
        for (d, sql, purpose, want) in cases {
            let got = check(*d, sql, *purpose).map(|_| ());
            assert_eq!(got, *want, "{d:?} {purpose:?}: {sql}");
        }
    }

    /// Where the check cut or read a text differently from Protect and the run before they
    /// shared the statement model: each statement's head is read past its parentheses, and the
    /// statements are those the run sends.
    #[test]
    fn statements_and_heads_as_every_pass_reads_them() {
        use Purpose::{Explain, Run};
        let cases: &[(Engine, &str, Purpose, Result<(), &str>)] = &[
            (Engine::Mysql, "(SHOW TABLES)", Run, Err(refusal::SHOW)),
            (Engine::Sqlite, "EXPLAIN PRAGMA query_only = ON", Run, Err(refusal::NOT_A_READ)),
            (Engine::Mssql, "SELECT 1 RECEIVE * FROM q", Run, Err(refusal::NOT_A_READ)),
            (Engine::Sqlite, "EXPLAIN CREATE TRIGGER tr AFTER INSERT ON a BEGIN SELECT 1; END", Run, Ok(())),
            (Engine::Sqlite, "EXPLAIN CREATE TRIGGER tr AFTER INSERT ON a BEGIN SELECT 1; END", Explain, Err(refusal::EXPLAIN_TAKES_THE_STATEMENT)),
        ];
        for (d, sql, purpose, want) in cases {
            assert_eq!(check(*d, sql, *purpose).map(|_| ()), *want, "{d:?} {purpose:?}: {sql}");
        }
        // SQL Server takes `OPENROWSET`'s arguments with `;` between them: one statement.
        let sql = "SELECT * FROM OPENROWSET('SQLNCLI', 'srv';'sa';'pw', 'SELECT 1')";
        assert_eq!(one_statement(Engine::Mssql, sql), Ok(Batch::whole(0..sql.len())));
        assert_eq!(one_statement(Engine::Mysql, "(SHOW GRANTS)"), Err(refusal::SHOW));
        // A pragma anywhere in the text, not only in its first statement.
        assert!(sqlite_pragma("SELECT 1; PRAGMA query_only = ON"));
        assert!(!sqlite_pragma("SELECT * FROM pragma_table_info('t')"));
    }

    /// T-SQL needs no `;` between statements, so EXPLAIN counts its statements, not the pieces
    /// the text is cut into: `SELECT 1 SELECT 2` is one piece, which used to pass.
    #[test]
    fn tsql_explain_takes_one_statement() {
        let cases: &[(&str, Result<(), &str>)] = &[
            ("SELECT 1 SELECT 2", Err(refusal::ONE_STATEMENT)),
            ("SELECT * FROM a\nSELECT * FROM b;", Err(refusal::ONE_STATEMENT)),
            ("SELECT 1\nGO\nSELECT 2", Err(refusal::ONE_STATEMENT)),
            ("SELECT * FROM a WHERE n IN (SELECT n FROM b);", Ok(())),
            ("WITH c AS (SELECT 1 AS n) SELECT * FROM c", Ok(())),
            ("SELECT n FROM a UNION ALL SELECT n FROM b", Ok(())),
        ];
        for (sql, want) in cases {
            assert_eq!(check(Engine::Mssql, sql, Purpose::Explain).map(|_| ()), *want, "{sql}");
            assert!(check(Engine::Mssql, sql, Purpose::Run).is_ok(), "{sql}");
        }
    }

    #[test]
    fn batches_come_back_as_ranges() {
        let sql = "select 1;\n select 2 ;";
        let b = check(Engine::Postgres, sql, Purpose::Run).unwrap();
        assert_eq!(b.iter().map(|r| &sql[r.clone()]).collect::<Vec<_>>(), ["select 1", "select 2"]);
        let sql = "SELECT 1\nSELECT 2\nGO\nSELECT 3";
        let b = check(Engine::Mssql, sql, Purpose::Run).unwrap();
        assert_eq!(b.iter().map(|r| &sql[r.clone()]).collect::<Vec<_>>(), ["SELECT 1\nSELECT 2", "SELECT 3"]);
    }

    /// R9: the MCP client's SQL with a mysql client command in it, a line of its own or inside
    /// a statement, is refused by `run`, `explain` and `check_sql` alike: the user's run would
    /// carry it out or leave it out with a message the client never sees. `\d`, `\c` and `\g`
    /// only cut statements, and a `USE` typed out is SQL (refused as no plain read).
    #[test]
    fn mysql_client_commands_are_refused() {
        for sql in ["\\u shop\nSELECT 1", "status\nSELECT 1", "SELECT 1 \\W", "SELECT 1 \\u shop\n, 2", "\\! ls\nSELECT 1", "SELECT 1;\nquit", "SELECT 1 \\q"]
            .into_iter()
            // B90: also a named command that the delimiter ends.
            .chain(["status;\nSELECT 1", "SELECT 1; quit;", "SELECT 1;\nsource /tmp/x.sql;"])
        {
            for purpose in [Purpose::Run, Purpose::Explain] {
                assert_eq!(check(Engine::Mysql, sql, purpose), Err(refusal::CLIENT_COMMAND), "{sql:?}");
            }
            assert_eq!(one_statement(Engine::Mysql, sql), Err(refusal::CLIENT_COMMAND), "{sql:?}");
        }
        assert!(check(Engine::Mysql, "SELECT 1 \\d //\n, 2//", Purpose::Run).is_ok());
        assert!(check(Engine::Mysql, "SELECT 1\\g", Purpose::Run).is_ok());
        assert_eq!(check(Engine::Mysql, "use shop\nSELECT 1", Purpose::Run), Err(refusal::NOT_A_READ));
        // Elsewhere a backslash is no command.
        assert!(one_statement(Engine::Postgres, "select 1 \\W").is_ok());
    }

    /// SQL Server takes as names some words that are keywords elsewhere. An alias, a table or a
    /// cursor named as one hides no statement after it, from either check; as keywords they
    /// keep what they belong to in one statement.
    #[test]
    fn tsql_aliases_do_not_hide_a_following_statement() {
        for sql in [
            "SELECT 1 AS governor RECONFIGURE",
            "SELECT 1 governor RECONFIGURE WITH OVERRIDE",
            "SELECT 1 AS rows FETCH NEXT FROM c",
            "SELECT 1 rows FETCH NEXT FROM c",
            "SELECT 1 rows FETCH next SELECT 2",
            "SELECT 1 AS first DELETE FROM t",
            "SELECT 1 MERGE range USING (SELECT 1 AS id) AS s ON range.id = s.id WHEN MATCHED THEN DELETE;",
        ] {
            for purpose in [Purpose::Run, Purpose::Explain] {
                assert_eq!(check(Engine::Mssql, sql, purpose), Err(refusal::NOT_A_READ), "{sql}");
            }
            assert_eq!(one_statement(Engine::Mssql, sql), Err(refusal::ONE_STATEMENT), "{sql}");
        }
        for name in ["apply", "first", "next", "offset", "ties", "using"] {
            for first in ["SELECT 1 AS @", "SELECT 1 @", "SELECT a.@", "SELECT 1 AS /* c */ @ -- c\n", "SELECT * FROM @", "SELECT * FROM a @"] {
                let sql = format!("{} SELECT 2", first.replace('@', name));
                assert_eq!(check(Engine::Mssql, &sql, Purpose::Explain), Err(refusal::ONE_STATEMENT), "{sql}");
                assert_eq!(one_statement(Engine::Mssql, &sql), Err(refusal::ONE_STATEMENT), "{sql}");
                // Two reads run, in the one batch they are written in.
                assert_eq!(check(Engine::Mssql, &sql, Purpose::Run).map(|batches| batches.len()), Ok(1), "{sql}");
            }
            let sql = format!("SELECT 1 {name} (SELECT 2)");
            assert_eq!(check(Engine::Mssql, &sql, Purpose::Explain), Err(refusal::ONE_STATEMENT), "{sql}");
        }
        for sql in [
            "SELECT 1 AS dump SELECT 2",
            "SELECT 1 AS load SELECT 2",
            "UPDATE STATISTICS a WITH SAMPLE 10 PERCENT DELETE FROM t",
            "BEGIN SELECT CASE WHEN 1 = 1 THEN 1 END conversation END DELETE FROM t",
        ] {
            assert_eq!(one_statement(Engine::Mssql, sql), Err(refusal::ONE_STATEMENT), "{sql}");
        }
        for sql in [
            "SELECT 1 ORDER BY 1 OFFSET 0 ROWS FETCH NEXT 5 ROWS ONLY",
            "SELECT n FROM a ORDER BY n OFFSET (SELECT 1) ROWS FETCH NEXT (SELECT 5) ROWS ONLY",
            "SELECT * FROM a CROSS APPLY (SELECT 1 AS x) b",
            "SELECT TOP 5 WITH TIES (SELECT 1) FROM a ORDER BY 1",
            "SELECT first, next FROM ties ORDER BY offset",
            "SELECT CAST((SELECT max(n) FROM a) AS int)",
        ] {
            assert!(check(Engine::Mssql, sql, Purpose::Explain).is_ok(), "{sql}");
        }
        for sql in [
            "ALTER RESOURCE GOVERNOR RECONFIGURE",
            "ALTER PARTITION FUNCTION pf() MERGE RANGE (10)",
            "MERGE t USING (SELECT 1 AS id) AS s ON t.id = s.id WHEN MATCHED THEN DELETE;",
        ] {
            assert!(one_statement(Engine::Mssql, sql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn check_sql_takes_one_statement_of_any_kind() {
        let sql = "  update t set a = 1  ";
        assert_eq!(&sql[one_statement(Engine::Postgres, sql).unwrap().sql], "update t set a = 1");
        assert_eq!(one_statement(Engine::Postgres, "select 1; select 2"), Err(refusal::ONE_STATEMENT));
        assert_eq!(one_statement(Engine::Postgres, " ; "), Err(refusal::EMPTY));
        assert_eq!(one_statement(Engine::Mysql, "SHOW GRANTS"), Err(refusal::SHOW));
        assert_eq!(one_statement(Engine::Sqlite, "PRAGMA locking_mode = EXCLUSIVE"), Err(refusal::PRAGMA));
        // Preparing these changes the setting as well.
        assert_eq!(one_statement(Engine::Sqlite, "EXPLAIN PRAGMA query_only = ON"), Err(refusal::PRAGMA));
        assert_eq!(one_statement(Engine::Sqlite, "explain query plan pragma busy_timeout = 0"), Err(refusal::PRAGMA));
        assert_eq!(one_statement(Engine::Sqlite, "/* x */ EXPLAIN -- y\n PRAGMA busy_timeout = 0;"), Err(refusal::PRAGMA));
        assert!(one_statement(Engine::Sqlite, "EXPLAIN QUERY PLAN SELECT * FROM pragma_table_info('t')").is_ok());
        assert!(one_statement(Engine::Sqlite, "EXPLAIN SELECT 1").is_ok());
        assert!(one_statement(Engine::Postgres, "EXPLAIN SELECT 1").is_ok());
        // T-SQL statements need no `;` between them: two are two, and an `IF` with its block
        // is one, the `;` in it included.
        assert_eq!(one_statement(Engine::Mssql, "SELECT 1 SELECT 2"), Err(refusal::ONE_STATEMENT));
        let sql = "IF @x = 1 BEGIN SELECT 1; SELECT 2; END";
        assert_eq!(one_statement(Engine::Mssql, sql), Ok(Batch::whole(0..sql.len())));
        assert_eq!(one_statement(Engine::Postgres, "SELECT 1 --\rx"), Err(refusal::CONTROL_CHARACTERS));
        assert_eq!(plain_text("DELETE FROM t WHERE id = 1 /*\u{202E} */"), Err(refusal::CONTROL_CHARACTERS));
        assert_eq!(plain_text("why\rDROP TABLE t"), Err(refusal::CONTROL_CHARACTERS));
        assert_eq!(plain_text("Open orders\nof this week"), Ok(()));
    }
}
