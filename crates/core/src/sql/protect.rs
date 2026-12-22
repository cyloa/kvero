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
//! functions, also in a plain EXPLAIN, whose planning may call one.

use std::borrow::Cow;
use std::cell::LazyCell;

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

/// The same in T-SQL, which has no `CALL`, `COPY`, `LOCK` and `UPSERT` and takes them as names
/// (`SELECT 1 AS copy`); for the ODBC escape `{call p}` see [`odbc_call`]. A `MERGE` is a join's
/// hint too (`a INNER MERGE JOIN b`): where it is a statement is asked with all the others
/// ([`tsql::holds_other_statement`]).
const MSSQL_WRITE_WORDS: &[&str] = &["ALTER", "CREATE", "DELETE", "DROP", "EXEC", "EXECUTE", "GRANT", "INSERT", "INTO", "REVOKE", "TRUNCATE", "UPDATE"];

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
///   `ts_stat`, `connectby`, MariaDB's `spider_direct_sql`. That SQL is a string here, so a
///   function of this very list called in it, such as `dblink_exec`, goes unseen.
/// - What they change is no part of the transaction, so that not even the rollback of a
///   read-only one takes it back: locks, an index's or a table's pages, caches, the server's
///   log, counters and settings, its replication.
///
/// The last goes for a session's own state too, which the rollback leaves to the statements that
/// follow, over MCP those of any client of the connection. The rule: refused is what takes a
/// lock, reaches another connection or the outside, or changes how a later statement is checked,
/// limited or resolved (`set_config`); allowed is a number that only a later call of the same kind
/// computes with, as PostgreSQL's `setseed(0.5)`, MySQL's `LAST_INSERT_ID(5)` and SQL Server's
/// `RAND(5)` leave one. A function that only reads what it names is allowed as well
/// (`table_to_xml`).
///
/// A name counts wherever it stands, so a column called just that is no plain read either: a
/// call need not have a parenthesis after the name ([`calls_in_postgres`]). The names that are
/// ordinary words are judged by their place instead ([`is_postgres_call`], [`sets_off_effects`]).
///
/// Each group says where its functions come from, who may call them unless granted otherwise,
/// and how what they do is known: *seen* on PostgreSQL 13, 16, 17 or 18 or MySQL 8.4 in a
/// container, or *by the manual* alone. Of a group that says neither no record was kept.
const WRITE_FUNCTIONS: &[&str] = &[
    // PostgreSQL.
    //
    // Large objects, sequences and settings. `setval` and `nextval` are MariaDB's too.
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
    "NEXTVAL",
    "SETVAL",
    "SET_CONFIG",
    // Other sessions, the server, its backups, its WAL and its replication.
    "PG_BACKUP_START",
    "PG_BACKUP_STOP",
    "PG_CANCEL_BACKEND",
    "PG_COPY_LOGICAL_REPLICATION_SLOT",
    "PG_COPY_PHYSICAL_REPLICATION_SLOT",
    "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_CREATE_PHYSICAL_REPLICATION_SLOT",
    "PG_CREATE_RESTORE_POINT",
    "PG_DROP_REPLICATION_SLOT",
    "PG_IMPORT_SYSTEM_COLLATIONS",
    "PG_LOGICAL_EMIT_MESSAGE",
    "PG_LOGICAL_SLOT_GET_BINARY_CHANGES",
    "PG_LOGICAL_SLOT_GET_CHANGES",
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
    "PG_ROTATE_LOGFILE",
    "PG_START_BACKUP",
    "PG_STOP_BACKUP",
    "PG_SWITCH_WAL",
    "PG_TERMINATE_BACKEND",
    "PG_WAL_REPLAY_PAUSE",
    "PG_WAL_REPLAY_RESUME",
    // SQL given as text, in every version, for any login. Seen: a `dblink_exec` in it wrote, and
    // the rollback left that; `query_to_xmlschema` only prepared it. The cursor ones by the manual.
    // `ts_rewrite` also has a form with three queries, which runs no SQL. Both are refused: telling
    // them apart takes counting arguments, and a miscount would let the SQL through.
    "CURSOR_TO_XML",
    "CURSOR_TO_XMLSCHEMA",
    "QUERY_TO_XML",
    "QUERY_TO_XMLSCHEMA",
    "QUERY_TO_XML_AND_XMLSCHEMA",
    "TS_REWRITE",
    "TS_STAT",
    // Pages of an index, for its owner. Seen to outlast the rollback.
    "BRIN_DESUMMARIZE_RANGE",
    "BRIN_SUMMARIZE_NEW_VALUES",
    "BRIN_SUMMARIZE_RANGE",
    "GIN_CLEAN_PENDING_LIST",
    // The server's log, WAL and statistics; in 16 to 18, not in 13. For a superuser, but for
    // `pg_stat_force_next_flush`, which any login may call. Seen to outlast the rollback.
    "PG_LOG_BACKEND_MEMORY_CONTEXTS",
    "PG_LOG_STANDBY_SNAPSHOT",
    "PG_STAT_FORCE_NEXT_FLUSH",
    // From 17, for a login that may use replication slots. A primary refuses it (seen); by the
    // manual it moves a standby's slots on.
    "PG_SYNC_REPLICATION_SLOTS",
    // The planner's statistics, from 18, for who may maintain the table. Seen: a rollback undoes
    // them, but a production tab has none.
    "PG_CLEAR_ATTRIBUTE_STATS",
    "PG_CLEAR_RELATION_STATS",
    "PG_RESTORE_ATTRIBUTE_STATS",
    "PG_RESTORE_RELATION_STATS",
    // adminpack, up to PostgreSQL 16 (17 removed it): files of the server.
    "PG_FILE_RENAME",
    "PG_FILE_SYNC",
    "PG_FILE_UNLINK",
    "PG_FILE_WRITE",
    // Legacy names of log rotation, for a superuser: `pg_logfile_rotate` in adminpack 1.0 and 1.1
    // only, `pg_rotate_logfile_old` in the server's own catalog for adminpack to call. SQL can call
    // them in 13 and 16 (seen in the catalogs, not run), and in 17 and 18 neither.
    "PG_LOGFILE_ROTATE",
    "PG_ROTATE_LOGFILE_OLD",
    // tablefunc and xml2, for any login: a query put together from text. Seen, as the ones above.
    "CONNECTBY",
    "XPATH_TABLE",
    // pg_surgery (in 16 to 18, not in 13) and pg_visibility, for a superuser: a table's pages. Seen
    // to outlast the rollback; `heap_force_kill` removes the row.
    "HEAP_FORCE_FREEZE",
    "HEAP_FORCE_KILL",
    "PG_TRUNCATE_VISIBILITY_MAP",
    // pg_prewarm, for any login: a file of the server's, a process in it. Seen.
    "AUTOPREWARM_DUMP_NOW",
    "AUTOPREWARM_START_WORKER",
    // pg_stat_statements, for a superuser: all it has counted. Seen.
    "PG_STAT_STATEMENTS_RESET",
    // postgres_fdw (in 16 to 18, not in 13), for any login: the session's connections to other
    // servers. Seen for all of them; for one by the manual.
    "POSTGRES_FDW_DISCONNECT",
    "POSTGRES_FDW_DISCONNECT_ALL",
    // MySQL.
    //
    // Named locks, and an expression run many times over.
    "BENCHMARK",
    "GET_LOCK",
    "RELEASE_ALL_LOCKS",
    "RELEASE_LOCK",
    // The server's own in 8.4, for `INNODB_REDO_LOG_ARCHIVE` (archive), `BACKUP_ADMIN` (consumer,
    // checkpoint) or `SYSTEM_VARIABLES_ADMIN` (files). Seen: an archive started, the limit of open
    // files; the others by the manual of the server's source.
    "INNODB_REDO_LOG_ARCHIVE_FLUSH",
    "INNODB_REDO_LOG_ARCHIVE_START",
    "INNODB_REDO_LOG_ARCHIVE_STOP",
    "INNODB_REDO_LOG_CONSUMER_ADVANCE",
    "INNODB_REDO_LOG_CONSUMER_REGISTER",
    "INNODB_REDO_LOG_CONSUMER_UNREGISTER",
    "INNODB_REDO_LOG_SHARP_CHECKPOINT",
    "INNODB_SET_OPEN_FILES_LIMIT",
    // Plugin locking_service, for any login: locks of the session. Seen.
    "SERVICE_GET_READ_LOCKS",
    "SERVICE_GET_WRITE_LOCKS",
    "SERVICE_RELEASE_LOCKS",
    // Plugin version_tokens, for `VERSION_TOKEN_ADMIN`: the server's tokens, and locks on them that
    // the session keeps. Seen.
    "VERSION_TOKENS_DELETE",
    "VERSION_TOKENS_EDIT",
    "VERSION_TOKENS_LOCK_EXCLUSIVE",
    "VERSION_TOKENS_LOCK_SHARED",
    "VERSION_TOKENS_SET",
    "VERSION_TOKENS_UNLOCK",
    // Plugin rewriter, for any login: the rules it rewrites statements by. Seen.
    "LOAD_REWRITE_RULES",
    // Plugin group_replication, for `GROUP_REPLICATION_ADMIN`: the group's members and settings.
    // Seen: a member action disabled, all of them reset; the others, most of which need a group, by
    // the manual.
    "GROUP_REPLICATION_DISABLE_MEMBER_ACTION",
    "GROUP_REPLICATION_ENABLE_MEMBER_ACTION",
    "GROUP_REPLICATION_RESET_MEMBER_ACTIONS",
    "GROUP_REPLICATION_SET_AS_PRIMARY",
    "GROUP_REPLICATION_SET_COMMUNICATION_PROTOCOL",
    "GROUP_REPLICATION_SET_WRITE_CONCURRENCY",
    "GROUP_REPLICATION_SWITCH_TO_MULTI_PRIMARY_MODE",
    "GROUP_REPLICATION_SWITCH_TO_SINGLE_PRIMARY_MODE",
    // Component mysqlbackup, for `BACKUP_ADMIN`: files that track changed pages. Seen for the one
    // that starts them; the other by the manual of the server's source.
    "MYSQLBACKUP_PAGE_TRACK_PURGE_UP_TO",
    "MYSQLBACKUP_PAGE_TRACK_SET",
    // Plugin keyring_udf, for the global `EXECUTE`: the server's keys. By the manual: the test
    // server has no keyring to change.
    "KEYRING_KEY_GENERATE",
    "KEYRING_KEY_REMOVE",
    "KEYRING_KEY_STORE",
    // Plugins keyring_aws (for `SUPER`) and keyring_hashicorp (for `SYSTEM_VARIABLES_ADMIN`): keys,
    // and the settings to reach them. Not in the community edition's image, by the manual.
    "KEYRING_AWS_ROTATE_CMK",
    "KEYRING_AWS_ROTATE_KEYS",
    "KEYRING_HASHICORP_UPDATE_CONFIG",
    // MySQL Enterprise Audit, for `AUDIT_ADMIN`: what is logged, and the log's password and files.
    // By the manual. The first is a component's, for any login, which sends its text to the audit
    // log (seen without a plugin that keeps one).
    "AUDIT_API_MESSAGE_EMIT_UDF",
    "AUDIT_LOG_ENCRYPTION_PASSWORD_SET",
    "AUDIT_LOG_FILTER_FLUSH",
    "AUDIT_LOG_FILTER_REMOVE_FILTER",
    "AUDIT_LOG_FILTER_REMOVE_USER",
    "AUDIT_LOG_FILTER_SET_FILTER",
    "AUDIT_LOG_FILTER_SET_USER",
    "AUDIT_LOG_ROTATE",
    // MySQL Enterprise Firewall, for `FIREWALL_ADMIN`: its profiles, and the caches it decides by,
    // which the `read_…` ones fill. By the manual, which has the account profiles (`…_users`,
    // `…_whitelist`, `set_firewall_mode`) as deprecated.
    "FIREWALL_GROUP_DELIST",
    "FIREWALL_GROUP_ENLIST",
    "MYSQL_FIREWALL_FLUSH_STATUS",
    "READ_FIREWALL_GROUPS",
    "READ_FIREWALL_GROUP_ALLOWLIST",
    "READ_FIREWALL_USERS",
    "READ_FIREWALL_WHITELIST",
    "SET_FIREWALL_GROUP_MODE",
    "SET_FIREWALL_MODE",
    // MySQL Enterprise Data Masking, as a plugin (`gen_…`, for `SUPER`) and as a component (for
    // `MASKING_DICTIONARIES_ADMIN`): its dictionaries. By the manual.
    "GEN_DICTIONARY_DROP",
    "GEN_DICTIONARY_LOAD",
    "MASKING_DICTIONARIES_FLUSH",
    "MASKING_DICTIONARY_REMOVE",
    "MASKING_DICTIONARY_TERM_ADD",
    "MASKING_DICTIONARY_TERM_REMOVE",
    // MariaDB.
    //
    // Storage engines, in plugins that the image lacks: Spider (SQL given as text, for another
    // server), CONNECT (files of the server) and Mroonga (any command of Groonga's, past the
    // server's privileges). By the manual, which names no privilege they need.
    "JFILE_BJSON",
    "JFILE_CONVERT",
    "JFILE_MAKE",
    "MROONGA_COMMAND",
    "SPIDER_BG_DIRECT_SQL",
    "SPIDER_COPY_TABLES",
    "SPIDER_DIRECT_SQL",
    "SPIDER_FLUSH_TABLE_MON_CACHE",
    // SQL Server.
    //
    // Another server, and SQL given to it as text.
    "OPENDATASOURCE",
    "OPENQUERY",
    "OPENROWSET",
];

/// Families of functions that all have side effects: every `dblink` function can run any SQL
/// on another connection, the advisory-lock functions take or drop locks, the `pg_stat_reset`
/// functions throw statistics away, the `pg_buffercache_evict` ones (from PostgreSQL 17, for a
/// superuser; seen) throw cached pages out, and MySQL's `asynchronous_connection_failover_…` (the
/// server's own in 8.4, for `REPLICATION_SLAVE_ADMIN`; seen for adding and deleting a source)
/// change which sources a replica may turn to.
const WRITE_FUNCTION_PREFIXES: &[&str] =
    &["ASYNCHRONOUS_CONNECTION_FAILOVER_", "DBLINK", "PG_ADVISORY_", "PG_BUFFERCACHE_EVICT", "PG_STAT_RESET", "PG_TRY_ADVISORY_"];

fn starts_with(name: &str, prefix: &str) -> bool {
    name.get(..prefix.len()).is_some_and(|h| h.eq_ignore_ascii_case(prefix))
}

fn is_write_function(name: &str) -> bool {
    WRITE_FUNCTIONS.iter().any(|f| name.eq_ignore_ascii_case(f)) || WRITE_FUNCTION_PREFIXES.iter().any(|p| starts_with(name, p))
}

/// PostgreSQL's side-effect functions whose names are ordinary words too, so that a table, a
/// column or an alias of the name is none and only a call counts ([`calls_in_postgres`]):
/// `crosstab` (tablefunc) runs the SQL it is given, as do `crosstab2` to `crosstab4` and those
/// its manual has one make for more columns; `set_limit` (pg_trgm) and `isn_weak` (isn) set
/// what later statements find alike and what they accept.
fn is_postgres_call(name: &str) -> bool {
    starts_with(name, "CROSSTAB") || ["SET_LIMIT", "ISN_WEAK"].iter().any(|f| name.eq_ignore_ascii_case(f))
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
        // PostgreSQL's planner calls functions too, but only IMMUTABLE ones, and STABLE ones for
        // its estimates, and of neither one that returns a set. The functions listed here are
        // VOLATILE or return a set (`crosstab`, `connectby`, `xpath_table`), so they do not run,
        // but for `isn_weak`, which was IMMUTABLE until PostgreSQL 18. What a prepared statement
        // is given is no part of its plan: EXPLAIN evaluates it whatever it calls, also in a
        // `CREATE TABLE … AS EXECUTE p(pg_advisory_lock(1))`.
        Dialect::Postgres => {
            let evaluates = |t: &Token| {
                t.is_word(src, &["EXECUTE"])
                    || (matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) && name_text(src, t).eq_ignore_ascii_case("isn_weak"))
            };
            !(toks.iter().any(evaluates) && sets_off_effects(dialect, src, toks))
        }
        // T-SQL has no EXPLAIN, and its head none (see [`Head`]).
        Dialect::Mssql => true,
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
    let words = if dialect == Dialect::Mssql { MSSQL_WRITE_WORDS } else { WRITE_WORDS };
    if toks.iter().any(|t| t.is_word(src, words)) {
        return false;
    }
    if dialect == Dialect::Mssql && (tsql::holds_other_statement(src, toks) || odbc_call(src, toks)) {
        return false;
    }
    !sets_off_effects(dialect, src, toks)
}

/// Whether an ODBC escape in `toks` runs a procedure (`{call p}`, `{? = call p}`). SQL Server
/// itself refuses it, but a driver may turn it into an `EXEC` before.
fn odbc_call(src: &str, toks: &[Token]) -> bool {
    let c = Code::new(src, toks);
    let opens = |i: usize| i > 0 && c.op(i - 1, "{");
    (0..toks.len()).any(|i| c.word(i, &["CALL"]) && (opens(i) || (i > 1 && c.op(i - 1, "=") && opens(i - 2))))
}

/// What a statement does to the server even when it is only planned: a function with side
/// effects, a sequence moved on by `NEXT VALUE FOR`, a row-locking clause, and in MSSQL a
/// locking hint. MySQL runs uncacheable subqueries while it plans a statement, so its EXPLAIN
/// without ANALYZE does all of these too.
fn sets_off_effects(dialect: Dialect, src: &str, toks: &[Token]) -> bool {
    let c = Code::new(src, toks);
    // Worked out only for a name whose place decides.
    let tables = LazyCell::new(|| Tables::of(c));
    for (i, t) in toks.iter().enumerate() {
        // FOR UPDATE / FOR SHARE / FOR NO KEY UPDATE / FOR KEY SHARE take row locks, and so does
        // MySQL's LOCK IN SHARE MODE.
        if t.is_word(src, &["FOR"]) && c.word(i + 1, &["UPDATE", "SHARE", "NO", "KEY"]) {
            return true;
        }
        if t.is_word(src, &["LOCK"]) && c.word(i + 1, &["IN"]) && c.word(i + 2, &["SHARE"]) {
            return true;
        }
        // `NEXT VALUE FOR seq` (MSSQL, MariaDB) moves the sequence on.
        if t.is_word(src, &["NEXT"]) && c.word(i + 1, &["VALUE"]) && c.word(i + 2, &["FOR"]) {
            return true;
        }
        match t.kind {
            // A quoted name calls the same function: `"pg_terminate_backend"(pid)`.
            TokenKind::Word | TokenKind::QuotedIdent if is_write_function(&name_text(src, t)) => return true,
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
            TokenKind::Word | TokenKind::QuotedIdent
                if dialect == Dialect::Postgres && is_postgres_call(&name_text(src, t)) && calls_in_postgres(c, i, &tables) =>
            {
                return true;
            }
            // SQLite runs the pragma where its name is a table's, and there it takes a string for
            // a name: `FROM 'pragma_optimize'`. Elsewhere it is a value or a name like any other.
            TokenKind::Word | TokenKind::QuotedIdent | TokenKind::String
                if dialect == Dialect::Sqlite && name_text(src, t).eq_ignore_ascii_case("pragma_optimize") && tables.named_at[i] =>
            {
                return true;
            }
            // SQLite's `optimize(ft)` merges the full-text index `ft`. The word is an ordinary
            // name too, so only its call counts.
            TokenKind::Word | TokenKind::QuotedIdent
                if dialect == Dialect::Sqlite && c.kind(i + 1) == Some(TokenKind::OpenParen) && name_text(src, t).eq_ignore_ascii_case("optimize") =>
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

/// The name a word, a quoted name, or a string in a name's place spells.
fn name_text<'a>(src: &'a str, t: &Token) -> Cow<'a, str> {
    match t.kind {
        TokenKind::Word => Cow::Borrowed(t.text(src)),
        TokenKind::String => Cow::Owned(string_text(src, t)),
        _ => Cow::Owned(ident_text(src, t)),
    }
}

/// Whether the name at token `i` calls the PostgreSQL function of that name, as far as the text
/// tells. A name with a parenthesis after it does, unless it takes a list of columns there
/// (`WITH crosstab(a) AS …`, `… AS crosstab(a)`). So does one after a dot with no parenthesis at
/// all: PostgreSQL reads `x.f` as `f(x)` where `x` has no column `f`. That goes for any value
/// (`('SELECT …').crosstab2`) and for a function in `FROM` whose rows are plain values (`SELECT
/// s.crosstab2 FROM unnest(ARRAY['SELECT …']) s`), not for a table or a subquery. So `t.crosstab`
/// is a column, unless a function stands in a `FROM` of the statement.
fn calls_in_postgres(c: Code, i: usize, tables: &Tables) -> bool {
    if c.kind(i + 1) == Some(TokenKind::OpenParen) {
        return !(i > 0 && c.word(i - 1, &["AS", "WITH", "RECURSIVE"]));
    }
    let name = |i: usize| matches!(c.kind(i), Some(TokenKind::Word | TokenKind::QuotedIdent));
    let dot = |i: usize| c.kind(i) == Some(TokenKind::Dot);
    let mut first = i;
    while first >= 2 && dot(first - 1) && name(first - 2) {
        first -= 2;
    }
    if first > 0 && dot(first - 1) {
        // A value before the first dot: `(…).crosstab2`, `(…)[1].a.crosstab2`.
        return true;
    }
    // Not `crosstab`, `public.crosstab` as a table, or the column `public.t.crosstab`.
    first + 2 == i && !tables.named_at[i] && tables.function
}

/// Where a statement of SQLite's or PostgreSQL's names its tables: after `FROM` and `JOIN`, after
/// a comma between tables, in a parenthesis around tables (`FROM (a, b)`), and in SQLite after an
/// `IN` without a parenthesis (`1 IN t`). It follows the words that end a list of tables and
/// nothing finer: what is no table may count as one (`trim(BOTH FROM a)`), but none is left out.
struct Tables {
    /// For each token, whether it is a part of such a name.
    named_at: Vec<bool>,
    /// Whether one of them is a function's, called there for its rows (`FROM unnest(a)`).
    function: bool,
}

impl Tables {
    fn of(c: Code) -> Tables {
        let mut tables = Tables { named_at: vec![false; c.toks.len()], function: false };
        // Whether a comma stands between tables, here and outside each parenthesis still open.
        let (mut list, mut outer) = (false, Vec::new());
        // Whether a table is what comes next.
        let mut next = false;
        for i in 0..c.toks.len() {
            let here = std::mem::take(&mut next);
            let opens = c.kind(i + 1) == Some(TokenKind::OpenParen);
            // PostgreSQL takes any word after a dot for a name: `FROM public.where, u`.
            let word = |words: &[&str]| c.word(i, words) && !(i > 0 && c.kind(i - 1) == Some(TokenKind::Dot));
            match c.toks[i].kind {
                TokenKind::OpenParen => {
                    outer.push(list);
                    (list, next) = (here, here);
                }
                TokenKind::CloseParen => list = outer.pop().unwrap_or(list),
                TokenKind::Comma => next = list,
                // The parts of a name stand where its first one does.
                TokenKind::Dot => next = i > 0 && tables.named_at[i - 1],
                TokenKind::Word if word(&["FROM"]) => {
                    // `a IS DISTINCT FROM b` compares.
                    let before = |n: usize, w: &str| i >= n && c.word(i - n, &[w]);
                    if !(before(1, "DISTINCT") && (before(2, "IS") || (before(2, "NOT") && before(3, "IS")))) {
                        (list, next) = (true, true);
                    }
                }
                TokenKind::Word if word(&["JOIN"]) => next = true,
                TokenKind::Word if word(&["IN"]) => next = !opens,
                TokenKind::Word if word(&["LATERAL", "ONLY"]) => next = here,
                TokenKind::Word if word(&["SELECT", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT"]) => list = false,
                // A table can be called `values` in PostgreSQL, and has no parenthesis after it.
                TokenKind::Word if word(&["VALUES"]) && opens => list = false,
                kind => {
                    tables.named_at[i] = here;
                    tables.function |= here && opens && matches!(kind, TokenKind::Word | TokenKind::QuotedIdent);
                }
            }
        }
        tables
    }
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
    /// table-valued function that changes anything; `optimize` merges a full-text index. Each
    /// of these spellings of the pragma writes them on SQLite itself
    /// (`engine/tests/mcp.rs`, `where_sqlite_runs_a_pragma_named_in_a_select`).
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
            "SELECT * FROM /* c */\n 'pragma_optimize'",
            "SELECT * FROM main . 'pragma_optimize'",
            "SELECT * FROM 'main'.'pragma_optimize'",
            "SELECT * FROM t, 'pragma_optimize'",
            "SELECT * FROM t AS a JOIN t AS b ON a.id = b.id, 'pragma_optimize'",
            "SELECT * FROM t AS a JOIN t AS b USING (id), main.'pragma_optimize'",
            "SELECT * FROM t LEFT JOIN 'pragma_optimize' ON 1",
            "SELECT * FROM t NATURAL JOIN [pragma_optimize]",
            "SELECT * FROM ('pragma_optimize')",
            "SELECT * FROM ((t AS a, 'pragma_optimize'))",
            "SELECT * FROM t, (t AS a, (t AS b, pragma_optimize))",
            // SQLite does not reserve `window`, so it can be the table before the comma.
            "SELECT * FROM window, 'pragma_optimize'",
            "SELECT 1 IN 'pragma_optimize'",
            "SELECT 1 WHERE 1 IN pragma_optimize",
            "SELECT 1 NOT IN main.'pragma_optimize'",
            "SELECT 1 IN 'pragma_optimize'(2)",
            "SELECT (SELECT count(*) FROM 'pragma_optimize')",
            "SELECT * FROM t WHERE EXISTS (SELECT 1 FROM t, 'pragma_optimize')",
            "SELECT id FROM t UNION SELECT * FROM 'pragma_optimize'",
            "WITH o AS (SELECT * FROM pragma_optimize) SELECT 1",
            "WITH o AS (SELECT * FROM 'pragma_optimize') SELECT * FROM o",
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

    /// The pragma's name as a value, an alias or a column is a word like any other: only where
    /// SQLite takes a table does it run anything.
    #[test]
    fn sqlite_reads_that_name_the_pragma() {
        for sql in [
            "SELECT * FROM t WHERE name = 'pragma_optimize'",
            "SELECT * FROM t WHERE name = \"pragma_optimize\"",
            "SELECT * FROM t WHERE name <> 'pragma_optimize' AND name LIKE 'pragma_optimize'",
            "SELECT * FROM t WHERE name IS DISTINCT FROM 'pragma_optimize'",
            "SELECT * FROM t WHERE name IS NOT DISTINCT FROM 'pragma_optimize'",
            "SELECT * FROM t WHERE name IN ('pragma_optimize')",
            "SELECT * FROM t WHERE name IN ('x', 'pragma_optimize')",
            "SELECT * FROM t WHERE name BETWEEN 'a' AND 'pragma_optimize'",
            "SELECT * FROM t WHERE (name, id) = ('pragma_optimize', 1)",
            "SELECT * FROM t WHERE (id, name) IN (VALUES (1, 'pragma_optimize'))",
            "SELECT * FROM t JOIN u ON u.name = 'pragma_optimize'",
            "SELECT * FROM t JOIN u ON (u.name = coalesce(t.name, 'pragma_optimize'))",
            "SELECT 'pragma_optimize'",
            "SELECT id, 'pragma_optimize' FROM t",
            "SELECT id, (1, 'pragma_optimize') = (id, name) FROM t",
            "SELECT CASE name WHEN 'pragma_optimize' THEN 1 END FROM t",
            "SELECT coalesce(name, 'pragma_optimize') FROM t",
            "SELECT count(*) FROM t GROUP BY id, 'pragma_optimize' ORDER BY id, 'pragma_optimize'",
            "SELECT * FROM (SELECT id, 'pragma_optimize' FROM t)",
            "SELECT * FROM json_each('pragma_optimize'), pragma_table_info('pragma_optimize')",
            "SELECT * FROM t, json_each(t.doc, 'pragma_optimize')",
            "WITH o(a) AS (VALUES (1, 'pragma_optimize')) SELECT * FROM o",
            "SELECT id AS 'pragma_optimize' FROM t AS \"pragma_optimize\"",
            "SELECT pragma_optimize, t.pragma_optimize FROM t WHERE pragma_optimize > 1",
        ] {
            assert!(is_plain_read(Dialect::Sqlite, sql), "{sql}");
        }
        // No other engine has the pragma.
        for d in [Dialect::Postgres, Dialect::Mysql, Dialect::Mssql] {
            assert!(is_plain_read(d, "SELECT pragma_optimize FROM pragma_optimize"), "{d:?}");
        }
    }

    /// `crosstab` is an ordinary word too, for a table, a column or an alias, so only a call of
    /// one counts, and only where the function comes from: PostgreSQL's tablefunc.
    #[test]
    fn crosstab_counts_where_it_is_called() {
        for sql in [
            "SELECT * FROM crosstab('SELECT 1, 2, 3') AS ct(a int, b int)",
            "SELECT * FROM t, CROSSTAB ('SELECT 1, 2, 3') AS (a int, b int)",
            "SELECT * FROM crosstab /* c */ -- d\n ('SELECT 1, 2, 3', 2)",
            "SELECT * FROM \"crosstab\"('SELECT 1, 2, 3')",
            "SELECT * FROM public.crosstab('SELECT 1, 2, 3')",
            "SELECT * FROM \"public\".\"crosstab\" ('SELECT 1, 2, 3')",
            "SELECT * FROM public . crosstab2('SELECT 1, 2, 3')",
            "SELECT * FROM crosstab3($$SELECT 1, 2, 3$$)",
            "SELECT crosstab4('SELECT 1, 2, 3')",
            // One of somebody's own over the same C function, as tablefunc's manual has it.
            "SELECT * FROM crosstab_float8_5_cols('SELECT 1, 2, 3')",
            "SELECT * FROM LATERAL crosstab(t.q) AS ct(a int)",
            "SELECT * FROM ROWS FROM (crosstab2('SELECT 1, 2, 3'))",
            "SELECT * FROM U&\"\\0063rosstab\"('SELECT 1, 2, 3')",
        ] {
            assert!(!is_plain_read(Dialect::Postgres, sql), "{sql}");
        }
        for sql in [
            "SELECT crosstab_id FROM t",
            "SELECT crosstab, t.crosstab, crosstab_2024 FROM t WHERE crosstab > 1",
            "SELECT s.crosstab, s.\"crosstab2\", public.s.crosstab, count(*) FROM shop s JOIN t ON t.id = s.crosstab_id GROUP BY 1, 2, 3",
            "SELECT * FROM crosstab",
            "SELECT * FROM t, public.crosstab_2024 AS crosstab ORDER BY crosstab.id",
            "SELECT id AS crosstab FROM dbo.crosstab WHERE crosstab IN (1, 2)",
            "WITH crosstab AS (SELECT 1 AS n) SELECT n FROM crosstab",
            "SELECT s.crosstab FROM (SELECT lower(crosstab) AS crosstab FROM t) s",
        ] {
            for d in [Dialect::Postgres, Dialect::Mysql, Dialect::Mssql, Dialect::Sqlite] {
                assert!(is_plain_read(d, sql), "{d:?}: {sql}");
            }
        }
        // Names with a list of columns, which no call can follow there.
        for sql in ["WITH crosstab(region, total) AS (SELECT 1, 2) SELECT * FROM crosstab", "SELECT * FROM t AS crosstab(a, b)"] {
            assert!(is_plain_read(Dialect::Postgres, sql), "{sql}");
        }
        for d in [Dialect::Mysql, Dialect::Mssql, Dialect::Sqlite] {
            assert!(is_plain_read(d, "SELECT crosstab(1) FROM t"), "{d:?}: somebody's own function");
        }
    }

    /// PostgreSQL calls a function without a parenthesis too: `x.f` is `f(x)` where `x` is a
    /// value and not the row of a table. Each of the refused ones ran the SQL it holds on
    /// PostgreSQL 17 (`engine/tests/mcp_servers.rs`, `postgres_functions`).
    #[test]
    fn postgres_calls_after_a_dot() {
        for sql in [
            "SELECT ('SELECT 1, 2, 3').crosstab2",
            "SELECT ('SELECT 1, 2, 3'::text).\"crosstab2\"",
            "SELECT (q).crosstab2 FROM t",
            "SELECT (t.q) . crosstab FROM t",
            "SELECT (ARRAY['SELECT 1, 2, 3'])[1].crosstab2",
            "SELECT (SELECT q FROM t LIMIT 1).crosstab2",
            "SELECT (d.x).a.crosstab2 FROM d",
            "SELECT s.crosstab2 FROM unnest(ARRAY['SELECT 1, 2, 3']) s",
            "SELECT s.crosstab2 FROM t, LATERAL unnest(ARRAY[t.q]) AS s(a)",
            "SELECT s.crosstab2 FROM t JOIN pg_catalog.unnest(ARRAY[t.q]) s ON true",
            "SELECT s.crosstab2 FROM ROWS FROM (unnest(ARRAY['SELECT 1, 2, 3'])) s",
            "SELECT unnest.crosstab2 FROM unnest(ARRAY['SELECT 1, 2, 3'])",
            // The function's name in `FROM` need not be the one the text calls it by.
            "SELECT text.crosstab2 FROM CAST('SELECT 1, 2, 3' AS text)",
            "SELECT btrim.crosstab2 FROM TRIM('SELECT 1, 2, 3')",
            "SELECT * FROM t WHERE EXISTS (SELECT s.crosstab2 FROM unnest(ARRAY[t.q]) s)",
            // Words that end a list of tables, as the name of one.
            "SELECT s.crosstab2 FROM public.where, unnest(ARRAY['SELECT 1, 2, 3']) s",
            "SELECT s.crosstab2 FROM values, unnest(ARRAY['SELECT 1, 2, 3']) s",
            "SELECT DISTINCT FROM unnest(ARRAY['SELECT 1, 2, 3']) s WHERE s.crosstab2 IS NULL",
        ] {
            assert!(!is_plain_read(Dialect::Postgres, sql), "{sql}");
        }
        // A function in `FROM` elsewhere leaves it open whose column it is, so it is refused.
        assert!(!is_plain_read(Dialect::Postgres, "SELECT t.crosstab FROM t, generate_series(1, 3) g"));
        assert!(is_plain_read(Dialect::Postgres, "SELECT t.crosstab, now() FROM t WHERE t.at IS DISTINCT FROM now()"));
    }

    /// What stays in a session after the rollback, which the next MCP client's statement then
    /// runs in: refused where that statement would be checked, limited or resolved otherwise for
    /// it, as with a setting, and where it holds a lock; allowed where it is a number that only
    /// a later call of the same kind computes with.
    #[test]
    fn effects_that_stay_in_the_session() {
        let cases: &[(Dialect, &str, bool)] = &[
            (Dialect::Postgres, "SELECT set_config('statement_timeout', '0', false)", false),
            (Dialect::Postgres, "SELECT set_limit(0.9)", false),
            (Dialect::Postgres, "SELECT (0.9::real).set_limit", false),
            (Dialect::Postgres, "SELECT public.isn_weak(true)", false),
            (Dialect::Postgres, "SELECT pg_try_advisory_lock(1)", false),
            (Dialect::Mysql, "SELECT GET_LOCK('a', 0)", false),
            (Dialect::Mssql, "SELECT NEXT VALUE FOR s", false),
            (Dialect::Postgres, "SELECT setseed(0.5), random()", true),
            (Dialect::Mysql, "SELECT LAST_INSERT_ID(42)", true),
            (Dialect::Mssql, "SELECT RAND(5)", true),
            (Dialect::Sqlite, "SELECT random(), last_insert_rowid(), changes()", true),
            // They are ordinary names too.
            (Dialect::Postgres, "SELECT set_limit, g.set_limit FROM games g WHERE isn_weak", true),
            (Dialect::Postgres, "SELECT show_limit()", true),
            (Dialect::Mysql, "SELECT set_limit(1)", true),
        ];
        for (d, sql, want) in cases {
            assert_eq!(is_plain_read(*d, sql), *want, "{d:?}: {sql}");
        }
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
            // PostgreSQL's planner calls no function of the list.
            (Dialect::Postgres, "EXPLAIN SELECT pg_advisory_lock(1)", true),
            (Dialect::Postgres, "EXPLAIN SELECT * FROM crosstab('SELECT 1, 2, 3') AS c(a int, b int)", true),
            // It evaluates what a prepared statement is given, though, before it plans.
            (Dialect::Postgres, "EXPLAIN EXECUTE p(pg_advisory_lock(1))", false),
            (Dialect::Postgres, "EXPLAIN (COSTS false) EXECUTE \"p\"(1, nextval('s'))", false),
            (Dialect::Postgres, "EXPLAIN CREATE TABLE u AS EXECUTE p(nextval('s'))", false),
            (Dialect::Postgres, "EXPLAIN EXECUTE p(5)", true),
            (Dialect::Postgres, "EXPLAIN CREATE TABLE u AS SELECT nextval('s')", true),
            (Dialect::Postgres, "EXPLAIN SELECT isn_weak(true)", false),
            (Dialect::Postgres, "EXPLAIN SELECT isn_weak FROM t", true),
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
