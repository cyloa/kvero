//! "Protect" for production connections (PLAN section 8): is a text nothing but plain reads?
//! Anything else asks for confirmation first, so every doubt answers "not a plain read".
//!
//! The text is cut into statements by the [`Script`], as every other pass cuts it, and each is
//! judged by its [`Head`]. In T-SQL, which needs no separator between statements, those are the
//! statements Ctrl+Enter cuts at (`SELECT 1 KILL 52` is two), and as a backstop a statement other
//! than a query inside one (`SELECT 1 RECEIVE * FROM q`) is looked for at every token by the same
//! rule ([`super::tsql`]).
//!
//! Known gap: a function with side effects that the server lets a `SELECT` call is invisible
//! here unless it is one of the well-known ones listed below. That includes user-defined
//! functions.

use super::Dialect;
use super::code::Code;
use super::decode::{ident_text, string_text};
use super::head::Head;
use super::lexer::{Quoting, Token, TokenKind};
use super::script::{Script, Stmt};
use super::tsql;

/// Words that change data, schema, rights or session state wherever they appear in a statement,
/// including inside a `WITH` (PostgreSQL's data-modifying CTEs) or as `SELECT … INTO`.
const WRITE_WORDS: &[&str] = &[
    "ALTER", "CALL", "COPY", "CREATE", "DELETE", "DROP", "EXEC", "EXECUTE", "GRANT", "INSERT", "INTO", "LOCK", "MERGE", "REVOKE", "TRUNCATE", "UPDATE",
    "UPSERT",
];

/// MSSQL table hints that take or keep locks a plain read does not (`WITH (UPDLOCK, HOLDLOCK)`).
const MSSQL_LOCK_HINTS: &[&str] = &["HOLDLOCK", "REPEATABLEREAD", "SERIALIZABLE", "TABLOCK", "TABLOCKX", "UPDLOCK", "XLOCK"];

/// Functions with side effects that a plain-looking `SELECT` can call, of the servers and of the
/// extensions, plugins and components that come with them. They are here for one of three
/// reasons:
///
/// - They write, as a statement would: large objects, sequences, statistics, files, replication
///   slots. A read-only transaction stops or undoes some of these, a production tab's session
///   does neither.
/// - They run SQL handed to them as text, or put into a statement as it is: `query_to_xml`,
///   `ts_stat`, `crosstab`, `connectby`, MariaDB's `spider_direct_sql`. That SQL is a string
///   here, so a function of this very list called in it, such as `dblink_exec`, goes unseen.
/// - What they change is no part of the transaction, so that not even the rollback of a
///   read-only one takes it back: locks held until the session ends, an index's or a table's
///   pages (`heap_force_kill` removes rows), caches, the server's log, counters and settings,
///   its replication.
///
/// A function that only reads what it names is not here (`table_to_xml`), nor one that sets no
/// more than how its own session computes (`setseed`).
const WRITE_FUNCTIONS: &[&str] = &[
    "AUDIT_API_MESSAGE_EMIT_UDF",
    "AUDIT_LOG_ENCRYPTION_PASSWORD_SET",
    "AUDIT_LOG_FILTER_FLUSH",
    "AUDIT_LOG_FILTER_REMOVE_FILTER",
    "AUDIT_LOG_FILTER_REMOVE_USER",
    "AUDIT_LOG_FILTER_SET_FILTER",
    "AUDIT_LOG_FILTER_SET_USER",
    "AUDIT_LOG_ROTATE",
    "AUTOPREWARM_DUMP_NOW",
    "AUTOPREWARM_START_WORKER",
    "BENCHMARK",
    "BRIN_DESUMMARIZE_RANGE",
    "BRIN_SUMMARIZE_NEW_VALUES",
    "BRIN_SUMMARIZE_RANGE",
    "CONNECTBY",
    "CURSOR_TO_XML",
    "CURSOR_TO_XMLSCHEMA",
    "FIREWALL_GROUP_DELIST",
    "FIREWALL_GROUP_ENLIST",
    "GEN_DICTIONARY_DROP",
    "GEN_DICTIONARY_LOAD",
    "GET_LOCK",
    "GIN_CLEAN_PENDING_LIST",
    "GROUP_REPLICATION_DISABLE_MEMBER_ACTION",
    "GROUP_REPLICATION_ENABLE_MEMBER_ACTION",
    "GROUP_REPLICATION_RESET_MEMBER_ACTIONS",
    "GROUP_REPLICATION_SET_AS_PRIMARY",
    "GROUP_REPLICATION_SET_COMMUNICATION_PROTOCOL",
    "GROUP_REPLICATION_SET_WRITE_CONCURRENCY",
    "GROUP_REPLICATION_SWITCH_TO_MULTI_PRIMARY_MODE",
    "GROUP_REPLICATION_SWITCH_TO_SINGLE_PRIMARY_MODE",
    "HEAP_FORCE_FREEZE",
    "HEAP_FORCE_KILL",
    "INNODB_REDO_LOG_ARCHIVE_FLUSH",
    "INNODB_REDO_LOG_ARCHIVE_START",
    "INNODB_REDO_LOG_ARCHIVE_STOP",
    "INNODB_REDO_LOG_CONSUMER_ADVANCE",
    "INNODB_REDO_LOG_CONSUMER_REGISTER",
    "INNODB_REDO_LOG_CONSUMER_UNREGISTER",
    "INNODB_REDO_LOG_SHARP_CHECKPOINT",
    "INNODB_SET_OPEN_FILES_LIMIT",
    "JFILE_BJSON",
    "JFILE_CONVERT",
    "JFILE_MAKE",
    "KEYRING_AWS_ROTATE_CMK",
    "KEYRING_AWS_ROTATE_KEYS",
    "KEYRING_HASHICORP_UPDATE_CONFIG",
    "KEYRING_KEY_GENERATE",
    "KEYRING_KEY_REMOVE",
    "KEYRING_KEY_STORE",
    "LOAD_REWRITE_RULES",
    "LOWRITE",
    "LO_CREAT",
    "LO_CREATE",
    "LO_EXPORT",
    "LO_FROM_BYTEA",
    "LO_IMPORT",
    "LO_OPEN",
    "LO_PUT",
    "LO_TRUNCATE",
    "LO_TRUNCATE64",
    "LO_UNLINK",
    "MASKING_DICTIONARIES_FLUSH",
    "MASKING_DICTIONARY_REMOVE",
    "MASKING_DICTIONARY_TERM_ADD",
    "MASKING_DICTIONARY_TERM_REMOVE",
    "MROONGA_COMMAND",
    "MYSQLBACKUP_PAGE_TRACK_PURGE_UP_TO",
    "MYSQLBACKUP_PAGE_TRACK_SET",
    "MYSQL_FIREWALL_FLUSH_STATUS",
    "NEXTVAL",
    "OPENDATASOURCE",
    "OPENQUERY",
    "OPENROWSET",
    "PG_BACKUP_START",
    "PG_BACKUP_STOP",
    "PG_CANCEL_BACKEND",
    "PG_CLEAR_ATTRIBUTE_STATS",
    "PG_CLEAR_RELATION_STATS",
    "PG_COPY_LOGICAL_REPLICATION_SLOT",
    "PG_COPY_PHYSICAL_REPLICATION_SLOT",
    "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_CREATE_PHYSICAL_REPLICATION_SLOT",
    "PG_CREATE_RESTORE_POINT",
    "PG_DROP_REPLICATION_SLOT",
    "PG_FILE_RENAME",
    "PG_FILE_SYNC",
    "PG_FILE_UNLINK",
    "PG_FILE_WRITE",
    "PG_IMPORT_SYSTEM_COLLATIONS",
    "PG_LOGFILE_ROTATE",
    "PG_LOGICAL_EMIT_MESSAGE",
    "PG_LOGICAL_SLOT_GET_BINARY_CHANGES",
    "PG_LOGICAL_SLOT_GET_CHANGES",
    "PG_LOG_BACKEND_MEMORY_CONTEXTS",
    "PG_LOG_STANDBY_SNAPSHOT",
    "PG_NOTIFY",
    "PG_PROMOTE",
    "PG_RELOAD_CONF",
    "PG_REPLICATION_ORIGIN_ADVANCE",
    "PG_REPLICATION_ORIGIN_CREATE",
    "PG_REPLICATION_ORIGIN_DROP",
    "PG_REPLICATION_ORIGIN_SESSION_RESET",
    "PG_REPLICATION_ORIGIN_SESSION_SETUP",
    "PG_REPLICATION_ORIGIN_XACT_RESET",
    "PG_REPLICATION_ORIGIN_XACT_SETUP",
    "PG_REPLICATION_SLOT_ADVANCE",
    "PG_RESTORE_ATTRIBUTE_STATS",
    "PG_RESTORE_RELATION_STATS",
    "PG_ROTATE_LOGFILE",
    "PG_ROTATE_LOGFILE_OLD",
    "PG_START_BACKUP",
    "PG_STAT_FORCE_NEXT_FLUSH",
    "PG_STAT_STATEMENTS_RESET",
    "PG_STOP_BACKUP",
    "PG_SWITCH_WAL",
    "PG_SYNC_REPLICATION_SLOTS",
    "PG_TERMINATE_BACKEND",
    "PG_TRUNCATE_VISIBILITY_MAP",
    "PG_WAL_REPLAY_PAUSE",
    "PG_WAL_REPLAY_RESUME",
    "POSTGRES_FDW_DISCONNECT",
    "POSTGRES_FDW_DISCONNECT_ALL",
    "PRAGMA_OPTIMIZE",
    "QUERY_TO_XML",
    "QUERY_TO_XMLSCHEMA",
    "QUERY_TO_XML_AND_XMLSCHEMA",
    "READ_FIREWALL_GROUPS",
    "READ_FIREWALL_GROUP_ALLOWLIST",
    "READ_FIREWALL_USERS",
    "READ_FIREWALL_WHITELIST",
    "RELEASE_ALL_LOCKS",
    "RELEASE_LOCK",
    "SERVICE_GET_READ_LOCKS",
    "SERVICE_GET_WRITE_LOCKS",
    "SERVICE_RELEASE_LOCKS",
    "SETVAL",
    "SET_CONFIG",
    "SET_FIREWALL_GROUP_MODE",
    "SET_FIREWALL_MODE",
    "SPIDER_BG_DIRECT_SQL",
    "SPIDER_COPY_TABLES",
    "SPIDER_DIRECT_SQL",
    "SPIDER_FLUSH_TABLE_MON_CACHE",
    "TS_REWRITE",
    "TS_STAT",
    "VERSION_TOKENS_DELETE",
    "VERSION_TOKENS_EDIT",
    "VERSION_TOKENS_LOCK_EXCLUSIVE",
    "VERSION_TOKENS_LOCK_SHARED",
    "VERSION_TOKENS_SET",
    "VERSION_TOKENS_UNLOCK",
    "XPATH_TABLE",
];

/// Families of functions that all have side effects: every `dblink` function can run any SQL
/// on another connection, every `crosstab` runs the SQL it is given (`crosstab2`, and those one
/// makes for more columns), the advisory-lock functions take or drop locks, the
/// `pg_stat_reset` functions throw statistics away, the `pg_buffercache_evict` ones throw
/// cached pages out, and MySQL's `asynchronous_connection_failover_…` change which sources a
/// replica may turn to.
const WRITE_FUNCTION_PREFIXES: &[&str] =
    &["ASYNCHRONOUS_CONNECTION_FAILOVER_", "CROSSTAB", "DBLINK", "PG_ADVISORY_", "PG_BUFFERCACHE_EVICT", "PG_STAT_RESET", "PG_TRY_ADVISORY_"];

fn is_write_function(name: &str) -> bool {
    let starts = |p: &str| name.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
    WRITE_FUNCTIONS.iter().any(|f| name.eq_ignore_ascii_case(f)) || WRITE_FUNCTION_PREFIXES.iter().any(|p| starts(p))
}

/// Whether every statement in `sql` is a plain read: `SELECT`, a `WITH` that only reads, `SHOW`,
/// `DESCRIBE`/`DESC` (MySQL) of a table, or `EXPLAIN` that does not execute a write. Text with
/// nothing to run is a plain read; unterminated strings or comments and MySQL executable
/// comments are not.
pub fn is_plain_read(dialect: Dialect, sql: &str) -> bool {
    script_reads(&Script::new(dialect, sql))
}

/// [`is_plain_read`] of a script already cut.
pub(crate) fn script_reads(script: &Script) -> bool {
    let (dialect, src) = (script.dialect(), script.src());
    !script.unterminated() && tokens_read(dialect, src, script.tokens()) && script.statements().all(|s| statement_is_read(dialect, src, &s.head()))
}

/// What a text runs, as a safety question tells it before it runs ([`tally`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// The statements that run.
    pub statements: usize,
    /// How many of them are not plain reads ([`Stmt::reads`]); at least one when the text as a
    /// whole is not a plain read ([`is_plain_read`]), as an `IF` around reads, an unterminated
    /// string or a MySQL executable comment make it.
    pub writes: usize,
    /// Their verbs, upper-cased, each once, in the order they first come (`UPDATE`, `DELETE`).
    pub verbs: Vec<String>,
}

/// What `script` runs, statement by statement: the one count behind the production question's
/// title ("Run 2 writes on …?") and the verdict on it and on an MCP client's request card
/// ("UPDATE, DELETE, 2 statements"), so that none of them counts on its own.
///
/// In T-SQL an `IF`, a `WHILE` and a block run the statements they hold ([`Stmt::held`]), so
/// they are looked through to those, at every depth: `IF @x = 1 BEGIN UPDATE …; DELETE … END`
/// runs an UPDATE and a DELETE. A batch that creates a procedure, function, trigger or view is
/// one statement up to its `GO` and holds none: creating it runs none of its body. Elsewhere no
/// statement holds another, and the statements are the script's.
pub fn tally(script: &Script) -> Tally {
    let mut tally = Tally::default();
    // The statements still to look at, the next one last; a stack rather than recursion, as an
    // `IF` may hold another `IF` as deep as the text goes.
    let mut open: Vec<Stmt> = script.statements().collect();
    open.reverse();
    while let Some(s) = open.pop() {
        let held = s.held();
        if !held.is_empty() {
            open.extend(held.into_iter().rev());
            continue;
        }
        tally.statements += 1;
        if !s.reads() {
            tally.writes += 1;
        }
        if let Some(v) = s.head().verb().map(str::to_uppercase)
            && !tally.verbs.contains(&v)
        {
            tally.verbs.push(v);
        }
    }
    if tally.writes == 0 && !script_reads(script) {
        tally.writes = 1;
    }
    tally
}

/// [`Stmt::reads`]: [`is_plain_read`] of a text that holds only `st`.
pub(super) fn statement_reads(st: &Stmt) -> bool {
    let (dialect, src) = (st.script().dialect(), st.script().src());
    !st.open() && tokens_read(dialect, src, st.all_tokens()) && statement_is_read(dialect, src, &st.head())
}

/// Whether none of `toks` (whitespace and comments included) makes the text more than its
/// statements show.
fn tokens_read(dialect: Dialect, src: &str, toks: &[Token]) -> bool {
    let facts = dialect.facts();
    toks.iter().all(|t| match t.kind {
        // `/*! … */` and `/*M! … */` run their content on MySQL and MariaDB.
        TokenKind::BlockComment if facts.executable_comments => {
            let text = t.text(src);
            !(text.starts_with("/*!") || text.starts_with("/*M!"))
        }
        // A MySQL server running with `NO_BACKSLASH_ESCAPES` ends this string at the backslash,
        // and the rest of the text is then code this check never saw: `'a\'; DELETE …; -- '`.
        // Any backslash counts, also in the forms without escapes (`X'…'`, `B'…'`, where it is
        // an error either way) and in a client command's argument: this check would rather ask
        // once too often than tell those apart.
        TokenKind::String | TokenKind::CommandArgument if facts.backslash_strings => !t.text(src).contains('\\'),
        // A PostgreSQL server with `standard_conforming_strings = off` reads `\'` as an escaped
        // quote in every `'…'` string, `N'…'` included (the `N` only makes it a `nchar`), so
        // `'a\''; DELETE …; -- '` would break out. `E'…'` strings take escapes whatever the
        // setting, as the lexer reads them, and dollar-quoted ones never do.
        TokenKind::String if dialect == Dialect::Postgres && !matches!(t.quoting, Quoting::Escapes { .. } | Quoting::Dollar) => !t.text(src).contains("\\'"),
        _ => true,
    })
}

fn statement_is_read(dialect: Dialect, src: &str, head: &Head) -> bool {
    let toks = head.tokens();
    let Some(explain) = head.explain() else { return body_is_read(dialect, src, &toks[head.first_at()..]) };
    // `EXPLAIN` alone only plans. With `ANALYZE` it runs the statement, which then must be a read.
    if explain.analyzes {
        return head.verb_at().is_some_and(|v| body_is_read(dialect, src, &toks[v..]));
    }
    match dialect {
        // SQLite carries out some pragmas while it prepares them, EXPLAIN or not.
        Dialect::Sqlite => !head.verb_is(&["PRAGMA"]),
        // MySQL runs uncacheable subqueries while it plans, so planning alone can have effects.
        Dialect::Mysql => !sets_off_effects(dialect, src, &toks[head.first_at()..]),
        Dialect::Postgres | Dialect::Mssql => true,
    }
}

/// Whether the statement in `toks` (from its first word) reads only: a `SELECT`, a `WITH` that
/// ends in one, or `SHOW` outside T-SQL. Nothing at all reads only too.
fn body_is_read(dialect: Dialect, src: &str, toks: &[Token]) -> bool {
    let Some(first) = toks.first() else { return true };
    if first.is_word(src, &["SELECT"]) {
        reads_only(dialect, src, toks)
    } else if first.is_word(src, &["WITH"]) {
        reads_only(dialect, src, toks) && toks.iter().any(|t| t.is_word(src, &["SELECT"]))
    } else if first.is_word(src, &["SHOW"]) {
        dialect != Dialect::Mssql
    } else {
        false
    }
}

/// No write word, no locking clause, no side-effect function anywhere in the statement, and in
/// MSSQL no statement other than a query inside it and no locking hint.
fn reads_only(dialect: Dialect, src: &str, toks: &[Token]) -> bool {
    if toks.iter().any(|t| t.is_word(src, WRITE_WORDS)) {
        return false;
    }
    if dialect == Dialect::Mssql && tsql::holds_other_statement(src, toks) {
        return false;
    }
    !sets_off_effects(dialect, src, toks)
}

/// What a statement does to the server even when it is only planned: a function with side
/// effects, a sequence moved on by `NEXT VALUE FOR`, a row-locking clause, and in MSSQL a
/// locking hint. MySQL runs uncacheable subqueries while it plans a statement, so its EXPLAIN
/// without ANALYZE does all of these too.
fn sets_off_effects(dialect: Dialect, src: &str, toks: &[Token]) -> bool {
    let c = Code::new(src, toks);
    for (i, t) in toks.iter().enumerate() {
        // FOR UPDATE / FOR SHARE / FOR NO KEY UPDATE / FOR KEY SHARE take row locks, and so does
        // MySQL's LOCK IN SHARE MODE.
        if t.is_word(src, &["FOR"]) && c.word(i + 1, &["UPDATE", "SHARE", "NO", "KEY"]) {
            return true;
        }
        if t.is_word(src, &["LOCK"]) && c.word(i + 1, &["IN"]) {
            return true;
        }
        // `NEXT VALUE FOR seq` (MSSQL, MariaDB) moves the sequence on.
        if t.is_word(src, &["NEXT"]) && c.word(i + 1, &["VALUE"]) && c.word(i + 2, &["FOR"]) {
            return true;
        }
        match t.kind {
            TokenKind::Word if is_write_function(t.text(src)) => return true,
            // A quoted name calls the same function: `"pg_terminate_backend"(pid)`.
            TokenKind::QuotedIdent if is_write_function(&ident_text(src, t)) => return true,
            // `U&"…"` escapes (default `\` or a custom `UESCAPE` character) could spell any name.
            TokenKind::QuotedIdent if t.quoting == Quoting::Unicode && (t.text(src).contains('\\') || c.word(i + 1, &["UESCAPE"])) => return true,
            // On MySQL with `ANSI_QUOTES`, `"get_lock"(…)` is a quoted function call, not a string.
            TokenKind::String if dialect.facts().double_quoted_strings && t.text(src).starts_with('"') && c.kind(i + 1) == Some(TokenKind::OpenParen) => {
                let text = t.text(src);
                let inner = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&text[1..]);
                if is_write_function(&inner.replace("\"\"", "\"")) {
                    return true;
                }
            }
            // SQLite takes a string for the name of a table, and with it of a table-valued
            // function: `FROM 'pragma_optimize'` runs the pragma.
            TokenKind::String if dialect == Dialect::Sqlite && string_text(src, t).eq_ignore_ascii_case("pragma_optimize") => return true,
            // SQLite's `optimize(ft)` merges the full-text index `ft`. The word is an ordinary
            // name too, so only its call counts.
            TokenKind::Word | TokenKind::QuotedIdent
                if dialect == Dialect::Sqlite && c.kind(i + 1) == Some(TokenKind::OpenParen) && ident_text(src, t).eq_ignore_ascii_case("optimize") =>
            {
                return true;
            }
            _ => {}
        }
        if dialect == Dialect::Mssql && t.is_word(src, MSSQL_LOCK_HINTS) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a statement of `sql` is an EXPLAIN that runs what it explains, or may: what the
    /// client's check refuses, read from each statement's head.
    fn explain_may_analyze(dialect: Dialect, sql: &str) -> bool {
        Script::new(dialect, sql).statements().any(|s| s.head().explain().is_some_and(|e| e.analyzes))
    }

    /// Where Protect cut or judged a text differently from the other passes before they shared
    /// the statement model: the statements are those the splitter finds, and T-SQL statement
    /// words are those Ctrl+Enter cuts at.
    #[test]
    fn statements_as_every_pass_cuts_them() {
        let cases: &[(Dialect, &str, bool)] = &[
            // T-SQL statements that start with a word T-SQL does not reserve (the old known gap).
            (Dialect::Mssql, "SELECT 1 RECEIVE TOP (1) * FROM q", false),
            (Dialect::Mssql, "SELECT 1 SEND ON CONVERSATION @h (N'x')", false),
            (Dialect::Mssql, "SELECT 1 THROW 50001, 'x', 1", false),
            // As names they are still names.
            (Dialect::Mssql, "SELECT receive, send, throw FROM q", true),
            (Dialect::Mssql, "SELECT n AS throw FROM a", true),
            // SQLite explains a trigger without creating it: the trigger's body is one statement
            // with it, as the splitter has it (it was cut at the body's `;`, and `END` asked).
            (Dialect::Sqlite, "EXPLAIN CREATE TRIGGER tr AFTER INSERT ON a BEGIN SELECT 1; END", true),
            // SQLite carries out some pragmas while preparing them, behind EXPLAIN too.
            (Dialect::Sqlite, "EXPLAIN PRAGMA query_only = ON", false),
            (Dialect::Sqlite, "EXPLAIN QUERY PLAN PRAGMA busy_timeout = 0", false),
            (Dialect::Sqlite, "EXPLAIN QUERY PLAN SELECT * FROM pragma_table_info('t')", true),
            // `ANALYZE` is a statement of its own in SQLite, which EXPLAIN only compiles.
            (Dialect::Sqlite, "EXPLAIN ANALYZE", true),
            // A mysql client command line ends at its line break, and is no statement: the run
            // never sends it, and `\u db` sends only a `USE`.
            (Dialect::Mysql, "status\nSELECT 1;", true),
            (Dialect::Mysql, "\\u shop\n\\! rm x\nSELECT 1;", true),
            (Dialect::Mysql, "status\nDELETE FROM t;", false),
            (Dialect::Mysql, "SELECT 1;\nSHOW TABLES", true),
            // SQL Server takes `OPENROWSET`'s arguments with `;` between them: one statement.
            (Dialect::Mssql, "SELECT * FROM OPENROWSET('SQLNCLI', 'srv';'sa';'pw', 'SELECT 1')", false),
        ];
        for (d, sql, want) in cases {
            assert_eq!(is_plain_read(*d, sql), *want, "{d:?}: {sql}");
        }
    }

    /// Q19: each T-SQL statement is judged by its own head, as the script cuts them, and a
    /// statement's verdict is what the whole check says of a text that holds it alone.
    #[test]
    fn each_statement_has_its_verdict() {
        // A `;` in a `CASE` ends the statement as it ends the piece, so `RECEIVE` heads one.
        assert!(!is_plain_read(Dialect::Mssql, "SELECT CASE WHEN 1 = 1 THEN 1; RECEIVE * FROM q; END"));
        let text = "SELECT * FROM a\nUPDATE a SET n = 1\n-- c\nSELECT 2";
        assert_eq!(Script::new(Dialect::Mssql, text).statements().map(|s| s.reads()).collect::<Vec<_>>(), [true, false, true]);
        let cases: &[(Dialect, &str)] = &[
            (Dialect::Mssql, text),
            (Dialect::Mssql, "IF @x = 1 SELECT 1 ELSE SELECT 2\nSELECT 3 KILL 52\nSELECT 4 WITH (UPDLOCK)"),
            (Dialect::Mysql, "SELECT 1; /*!40101 SET NAMES utf8 */; SELECT 'a\\'; DELETE FROM t; -- '"),
            (Dialect::Postgres, "select 1; select nextval('s'); select 'open"),
            (Dialect::Sqlite, "select 1; pragma x; explain query plan select 2"),
        ];
        for (d, text) in cases {
            for s in Script::new(*d, text).statements() {
                assert_eq!(s.reads(), is_plain_read(*d, s.sql()), "{d:?}: {:?}", s.sql());
            }
        }
    }

    /// What a text runs, as the safety question counts it: T-SQL's `IF`, `WHILE` and blocks
    /// are looked through to the statements they run, at every depth, and a batch that creates
    /// a routine is one write, as creating it runs none of its body. Elsewhere the statements
    /// are the script's. A text that is no plain read is at least one write.
    #[test]
    fn tally_looks_through_what_runs() {
        let cases: &[(Dialect, &str, (usize, usize, &str))] = &[
            (Dialect::Mssql, "IF @x = 1 BEGIN UPDATE t SET a = 1; DELETE FROM u END", (2, 2, "UPDATE, DELETE")),
            (Dialect::Mssql, "IF @x = 1 SELECT 1 ELSE DELETE FROM a\nSELECT 2", (3, 1, "SELECT, DELETE")),
            (Dialect::Mssql, "IF EXISTS (SELECT 1 FROM a) DROP TABLE a", (1, 1, "DROP")),
            (Dialect::Mssql, "WHILE @i < 3\nBEGIN\n SET @i += 1;\n IF @i = 2 BEGIN UPDATE a SET n = 1; DELETE FROM b; END\nEND", (3, 3, "SET, UPDATE, DELETE")),
            (Dialect::Mssql, "BEGIN TRY\n DROP TABLE a\nEND TRY\nBEGIN CATCH\n CREATE TABLE a (n int)\nEND CATCH", (2, 2, "DROP, CREATE")),
            (Dialect::Mssql, "UPDATE a SET n = 1\nDELETE FROM b", (2, 2, "UPDATE, DELETE")),
            (Dialect::Mssql, "BEGIN TRAN; UPDATE a SET n = 1; COMMIT", (3, 3, "BEGIN, UPDATE, COMMIT")),
            (Dialect::Mssql, "CREATE PROCEDURE p AS\nBEGIN\n UPDATE a SET n = 1;\n DELETE FROM b;\nEND\nGO\nEXEC p", (2, 2, "CREATE, EXEC")),
            // The `IF` is no plain read, though what it runs is: one write.
            (Dialect::Mssql, "IF @x = 1 SELECT 1", (1, 1, "SELECT")),
            (Dialect::Mssql, "SELECT 1\nSELECT 2", (2, 0, "SELECT")),
            (Dialect::Postgres, "select 1; delete from t; delete from u", (3, 2, "SELECT, DELETE")),
            (Dialect::Mysql, "DELIMITER //\nCREATE PROCEDURE p() BEGIN DELETE FROM a; DELETE FROM b; END//\nDELIMITER ;", (1, 1, "CREATE")),
            (Dialect::Postgres, "select 'open", (1, 1, "SELECT")),
            (Dialect::Postgres, "-- nothing", (0, 0, "")),
        ];
        for (d, sql, want) in cases {
            let t = tally(&Script::new(*d, sql));
            assert_eq!((t.statements, t.writes, t.verbs.join(", ").as_str()), *want, "{d:?}: {sql}");
        }
    }

    #[test]
    fn plain_reads_and_everything_else() {
        let cases: &[(Dialect, &str, bool)] = &[
            (Dialect::Postgres, "SELECT * FROM t", true),
            (Dialect::Postgres, "  -- note\nselect 1; select 2;", true),
            (Dialect::Postgres, "", true),
            (Dialect::Postgres, "(select 1) union (select 2)", true),
            (Dialect::Postgres, "select 'delete from t'", true),
            (Dialect::Postgres, "select \"update\" from t", true),
            (Dialect::Postgres, "with a as (select 1) select * from a", true),
            (Dialect::Postgres, "with d as (delete from t returning *) select * from d", false),
            (Dialect::Postgres, "select * from t for update", false),
            (Dialect::Postgres, "select * from t for no key update", false),
            (Dialect::Postgres, "select * from t for share", false),
            (Dialect::Postgres, "select nextval('s')", false),
            (Dialect::Postgres, "select pg_terminate_backend(42)", false),
            (Dialect::Postgres, "select 1; delete from t", false),
            (Dialect::Postgres, "update t set a = 1", false),
            (Dialect::Postgres, "show search_path", true),
            (Dialect::Postgres, "explain select 1", true),
            (Dialect::Postgres, "explain delete from t", true),
            (Dialect::Postgres, "explain analyze select 1", true),
            (Dialect::Postgres, "explain analyze delete from t", false),
            (Dialect::Postgres, "explain (analyze, buffers) update t set a = 1", false),
            (Dialect::Postgres, "select 'open", false),
            (Dialect::Postgres, "select 1 /* open", false),
            (Dialect::Postgres, "vacuum t", false),
            (Dialect::Postgres, "with a as (select 1) insert into t select * from a", false),
            (Dialect::Mysql, "SHOW TABLES", true),
            (Dialect::Mysql, "describe t", true),
            (Dialect::Mysql, "desc t", true),
            (Dialect::Mysql, "select * from t lock in share mode", false),
            (Dialect::Mysql, "select 1 /*! ; drop table t */", false),
            (Dialect::Mysql, "select 1 /*+ MAX_EXECUTION_TIME(1000) */", true),
            (Dialect::Mysql, "select * into outfile '/tmp/x' from t", false),
            (Dialect::Mysql, "DELIMITER //\nselect 1//\nDELIMITER ;", true),
            (Dialect::Mssql, "select top 10 * from dbo.t with (nolock)", true),
            (Dialect::Mssql, "select * into #tmp from t", false),
            (Dialect::Mssql, "select 1\ngo\nexec sp_who", false),
            (Dialect::Mssql, "show tables", false),
            (Dialect::Mssql, "set nocount on", false),
            (Dialect::Sqlite, "pragma table_info(t)", false),
            (Dialect::Sqlite, "select * from t", true),
            // T-SQL statements need no separator: whatever follows the SELECT runs too.
            (Dialect::Mssql, "SELECT 1 KILL 52", false),
            (Dialect::Mssql, "SELECT 1 SHUTDOWN", false),
            (Dialect::Mssql, "SELECT 1 DBCC CHECKIDENT('t', RESEED, 0)", false),
            (Dialect::Mssql, "SELECT 1 USE master", false),
            (Dialect::Mssql, "SELECT 1 BACKUP DATABASE d TO DISK = 'x'", false),
            (Dialect::Mssql, "SELECT 1 RESTORE DATABASE d FROM DISK = 'x'", false),
            (Dialect::Mssql, "SELECT 1 RECONFIGURE", false),
            (Dialect::Mssql, "select 1 set nocount on", false),
            (Dialect::Mssql, "SELECT 1 COMMIT", false),
            (Dialect::Mssql, "SELECT 1 DENY SELECT ON t TO u", false),
            (Dialect::Mssql, "SELECT 1 ENABLE TRIGGER tr ON t", false),
            (Dialect::Mssql, "SELECT 1 BEGIN TRAN", false),
            (Dialect::Mssql, "SELECT NEXT VALUE FOR dbo.seq", false),
            (Dialect::Mssql, "SELECT * FROM t WITH (UPDLOCK, HOLDLOCK)", false),
            (Dialect::Mssql, "SELECT * FROM t WITH (TABLOCKX)", false),
            // Ordinary MSSQL reads stay plain.
            (Dialect::Mssql, "SELECT id, CASE WHEN a = 1 THEN 'x' END FROM t ORDER BY id OFFSET 10 ROWS FETCH NEXT 5 ROWS ONLY", true),
            (Dialect::Mssql, "SELECT [Open], [Close], enabled FROM prices WITH (NOLOCK) SELECT 2", true),
            (Dialect::Mssql, "SELECT * FROM OPENJSON(@j)", true),
            // Write functions, also quoted, and the ones missing before.
            (Dialect::Postgres, "select \"pg_terminate_backend\"(pid) from pg_stat_activity", false),
            (Dialect::Postgres, "select pg_catalog.\"PG_CANCEL_BACKEND\"(1)", false),
            (Dialect::Postgres, "select pg_try_advisory_lock(1)", false),
            (Dialect::Postgres, "select pg_advisory_lock_shared(1)", false),
            (Dialect::Postgres, "select pg_try_advisory_xact_lock_shared(1)", false),
            (Dialect::Postgres, "select pg_notify('c', 'x')", false),
            (Dialect::Postgres, "select lo_put(1, 0, '\\x00')", false),
            (Dialect::Postgres, "select lo_from_bytea(0, 'x')", false),
            (Dialect::Postgres, "select pg_create_restore_point('r')", false),
            (Dialect::Postgres, "select pg_create_logical_replication_slot('s', 'pgoutput')", false),
            (Dialect::Postgres, "select pg_drop_replication_slot('s')", false),
            (Dialect::Postgres, "select pg_promote()", false),
            (Dialect::Postgres, "select pg_stat_reset()", false),
            (Dialect::Postgres, "select pg_stat_reset_shared('bgwriter')", false),
            (Dialect::Postgres, "select * from dblink('host=x', 'delete from t') as r(n int)", false),
            (Dialect::Postgres, "select dblink_send_query('c', 'delete from t')", false),
            (Dialect::Postgres, "select U&\"d\\0061ta\" from t", false),
            (Dialect::Postgres, "select \"Weird Name\", \"select\" from t", true),
            (Dialect::Mysql, "select `get_lock`('x', 1)", false),
            // MySQL with NO_BACKSLASH_ESCAPES ends the string at the backslash.
            (Dialect::Mysql, "SELECT 'a\\'; DELETE FROM t; -- '", false),
            (Dialect::Mysql, "SELECT \"a\\\"; DELETE FROM t; -- \"", false),
            (Dialect::Mysql, "SELECT 'it''s'", true),
            // DESC and DESCRIBE are EXPLAIN in MySQL.
            (Dialect::Mysql, "desc analyze update t set a = 1", false),
            (Dialect::Mysql, "describe analyze delete from t", false),
            (Dialect::Mysql, "describe select * from t", true),
            (Dialect::Mysql, "SELECT NEXT VALUE FOR s", false),
            // A byte order mark from an editor is whitespace.
            (Dialect::Postgres, "\u{feff}SELECT 1", true),
            // PostgreSQL and SQL Server end a `--` comment at a lone carriage return: what follows runs.
            (Dialect::Postgres, "SELECT --\rpg_terminate_backend(4242)", false),
            (Dialect::Postgres, "SELECT 1 -- note\r\nFROM t", true),
            (Dialect::Mssql, "SELECT 1 --\rDELETE FROM t", false),
            (Dialect::Mssql, "SELECT 1 -- note\r\nFROM t", true),
            // PostgreSQL `U&"..." UESCAPE` with a custom escape character.
            (Dialect::Postgres, "SELECT U&\"!0070g_terminate_backend\" UESCAPE '!' (42)", false),
            // PostgreSQL `standard_conforming_strings = off` breakout via `\'`.
            (Dialect::Postgres, "SELECT 'a\\''; DELETE FROM t; -- '", false),
            (Dialect::Postgres, "SELECT N'a\\''; DELETE FROM t; -- '", false),
            (Dialect::Postgres, "SELECT n'a\\''; DELETE FROM t; -- '", false),
            (Dialect::Postgres, "SELECT 'C:\\Users\\bob'", true),
            // An `E'…'` string ends where the server ends it either way; a dollar-quoted one has no escapes.
            (Dialect::Postgres, "SELECT E'a\\''", true),
            (Dialect::Postgres, "SELECT $$a\\'$$", true),
            // MySQL `ANSI_QUOTES` treats `"get_lock"(…)` as a quoted function call.
            (Dialect::Mysql, "SELECT \"get_lock\"('x', 1)", false),
        ];
        for (d, sql, want) in cases {
            assert_eq!(is_plain_read(*d, sql), *want, "{d:?}: {sql}");
        }
    }

    /// The backslashes this check distrusts: in MySQL any in a string or a client command's
    /// argument, whatever its form; in PostgreSQL a `\'` in every string but `E'…'` and a
    /// dollar-quoted one, as the lexer read their forms, and an escape in a `U&"…"` name.
    #[test]
    fn backslashes_by_the_literal_form() {
        let cases: &[(Dialect, &str, bool)] = &[
            (Dialect::Mysql, "SELECT N'a\\'; DELETE FROM t; -- '", false),
            (Dialect::Mysql, "SELECT X'\\'", false),
            (Dialect::Mysql, "SELECT B'\\'", false),
            (Dialect::Mysql, "\\. C:\\a.sql\nSELECT 1;", false),
            (Dialect::Mysql, "source C:\\a.sql", false),
            (Dialect::Mysql, "source /tmp/a.sql\nSELECT 1;", true),
            (Dialect::Postgres, "SELECT U&'a\\''; DELETE FROM t; -- '", false),
            (Dialect::Postgres, "SELECT B'a\\''; DELETE FROM t; -- '", false),
            (Dialect::Postgres, "SELECT x'a\\''; DELETE FROM t; -- '", false),
            (Dialect::Postgres, "SELECT e'a\\'', $t$\\'$t$", true),
            (Dialect::Postgres, "SELECT U&\"\\0061\" FROM t", false),
            (Dialect::Postgres, "SELECT \"a\\b\" FROM t", true),
        ];
        for (d, sql, want) in cases {
            assert_eq!(is_plain_read(*d, sql), *want, "{d:?}: {sql}");
        }
    }

    /// What a `SELECT` can change in a SQLite file that is open for writing, as a production
    /// tab's is: `pragma_optimize` may write statistics, and it is the only pragma with a
    /// table-valued function that changes anything; `optimize` merges a full-text index. SQLite
    /// takes a table's name as a string too.
    #[test]
    fn sqlite_selects_that_write() {
        for sql in [
            "SELECT * FROM pragma_optimize",
            "select * from Pragma_Optimize(0x10002)",
            "SELECT * FROM main.pragma_optimize",
            "SELECT * FROM \"pragma_optimize\"",
            "SELECT * FROM [pragma_optimize]",
            "SELECT * FROM `pragma_optimize`",
            "SELECT * FROM 'pragma_optimize'",
            "SELECT * FROM 'PRAGMA_optimize'(0x10002)",
            "SELECT * FROM t, 'pragma_optimize'",
            "SELECT 1 WHERE 1 IN pragma_optimize",
            "WITH o AS (SELECT * FROM pragma_optimize) SELECT 1",
            "SELECT optimize(ft) FROM ft LIMIT 1",
            "SELECT \"Optimize\" (ft) FROM ft",
        ] {
            assert!(!is_plain_read(Dialect::Sqlite, sql), "{sql}");
        }
        for sql in [
            "SELECT * FROM pragma_table_info('t')",
            "SELECT * FROM 'pragma_table_info'('t')",
            "SELECT * FROM pragma_integrity_check, pragma_foreign_key_check, pragma_quick_check",
            "SELECT * FROM pragma_journal_mode, pragma_user_version",
            "SELECT optimize, \"optimize\" FROM t WHERE step = 'optimize'",
            "SELECT 'pragma_optimize_at' FROM t",
            // Compiled, never run.
            "EXPLAIN SELECT * FROM pragma_optimize",
            "EXPLAIN QUERY PLAN SELECT * FROM 'pragma_optimize'",
        ] {
            assert!(is_plain_read(Dialect::Sqlite, sql), "{sql}");
        }
        // `optimize(…)` is SQLite's; elsewhere it is somebody's own function.
        assert!(is_plain_read(Dialect::Postgres, "SELECT optimize(1), 'pragma_optimize'"));
    }

    /// What bug review 2 found (B13, B14, B15, B23), and the reads around them that stay plain.
    #[test]
    fn explain_options_tsql_statements_and_mysql_planning() {
        let cases: &[(Dialect, &str, bool)] = &[
            // B13: PostgreSQL takes an EXPLAIN option as a quoted name.
            (Dialect::Postgres, "EXPLAIN (\"analyze\") DELETE FROM t", false),
            (Dialect::Postgres, "EXPLAIN (U&\"\\0061nalyze\") DELETE FROM t", false),
            (Dialect::Postgres, "explain (\"ANALYZE\" true, buffers) update t set a = 1", false),
            (Dialect::Postgres, "EXPLAIN (\"analyze\") SELECT 1", true),
            (Dialect::Postgres, "EXPLAIN (costs false) SELECT * FROM t", true),
            (Dialect::Postgres, "EXPLAIN (costs false) DELETE FROM t", true),
            (Dialect::Postgres, "EXPLAIN SELECT \"analyze\" FROM t", true),
            // B14: T-SQL has no EXPLAIN; the server runs what follows the failed call.
            (Dialect::Mssql, "EXPLAIN DELETE FROM t", false),
            (Dialect::Mssql, "EXPLAIN SELECT 1", false),
            // B15: T-SQL statements after a SELECT without a separator.
            (Dialect::Mssql, "SELECT 1 AS one ADD SENSITIVITY CLASSIFICATION TO dbo.t.a WITH (LABEL = 'x')", false),
            (Dialect::Mssql, "SELECT 1 ADD SIGNATURE TO dbo.p BY CERTIFICATE c", false),
            (Dialect::Mssql, "SELECT 1 END CONVERSATION @h WITH CLEANUP", false),
            (Dialect::Mssql, "SELECT 1 MOVE CONVERSATION @h TO @g", false),
            (Dialect::Mssql, "SELECT 1 GET CONVERSATION GROUP @g FROM q", false),
            (Dialect::Mssql, "SELECT DATEADD(day, 1, d), CASE WHEN a = 1 THEN 'x' END AS e FROM t", true),
            // B23: MySQL runs uncacheable subqueries while it plans.
            (Dialect::Mysql, "EXPLAIN SELECT 1 FROM dual WHERE 1 = (SELECT 1 FROM dual WHERE GET_LOCK('x', 0))", false),
            (Dialect::Mysql, "DESCRIBE SELECT 1 FROM dual WHERE 1 = (SELECT 1 FROM dual WHERE GET_LOCK('x', 0))", false),
            (Dialect::Mysql, "desc select * from t where id = (select next value for s)", false),
            (Dialect::Mysql, "explain select * from t where a = (select a from u for update)", false),
            (Dialect::Mysql, "EXPLAIN SELECT * FROM t WHERE id = 5", true),
            (Dialect::Mysql, "EXPLAIN FORMAT=JSON SELECT 1", true),
            (Dialect::Mysql, "EXPLAIN DELETE FROM t WHERE id = 5", true),
            (Dialect::Mysql, "EXPLAIN `t`", true),
            (Dialect::Mysql, "DESCRIBE `t`", true),
            // PostgreSQL only plans: a function is not called without ANALYZE.
            (Dialect::Postgres, "EXPLAIN SELECT pg_advisory_lock(1)", true),
        ];
        for (d, sql, want) in cases {
            assert_eq!(is_plain_read(*d, sql), *want, "{d:?}: {sql}");
        }
        assert!(explain_may_analyze(Dialect::Postgres, "select 1; EXPLAIN (\"analyze\") SELECT 1"));
        assert!(explain_may_analyze(Dialect::Mysql, "DESC ANALYZE SELECT 1"));
        assert!(!explain_may_analyze(Dialect::Mysql, "EXPLAIN `analyze`"));
        assert!(!explain_may_analyze(Dialect::Postgres, "EXPLAIN (costs false) SELECT \"analyze\" FROM t"));
    }
}
