//! Keyword lists per dialect: what the editor highlights and completes, and the smaller set of
//! reserved words that must be quoted as identifiers and can never be a table alias. The reserved
//! words of each server are its own keyword table, as the tests below have them.

use std::sync::OnceLock;

use super::Dialect;

/// Reserved in every dialect we speak, or close enough that quoting them is the safe choice.
const COMMON_RESERVED: &[&str] = &[
    "ADD", "ALL", "ALTER", "AND", "ANY", "AS", "ASC", "BETWEEN", "BY", "CASE", "CAST", "CHECK", "COLUMN", "CONSTRAINT", "CREATE", "CROSS", "CURRENT_DATE",
    "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "DEFAULT", "DELETE", "DESC", "DISTINCT", "DROP", "ELSE", "END", "EXCEPT", "EXISTS", "FALSE", "FETCH",
    "FOR", "FOREIGN", "FROM", "FULL", "GRANT", "GROUP", "HAVING", "IN", "INNER", "INSERT", "INTERSECT", "INTO", "IS", "JOIN", "KEY", "LEFT", "LIKE", "LIMIT",
    "NATURAL", "NOT", "NULL", "OFFSET", "ON", "OR", "ORDER", "OUTER", "PRIMARY", "REFERENCES", "RIGHT", "SELECT", "SET", "SOME", "TABLE", "THEN", "TO", "TRUE",
    "UNION", "UNIQUE", "UPDATE", "USING", "VALUES", "WHEN", "WHERE", "WITH",
];

/// PostgreSQL's reserved words: `SELECT upper(word) FROM pg_get_keywords() WHERE catcode IN ('R',
/// 'T')` on PostgreSQL 17. Category T words (`BINARY`, `COLLATION`, `CURRENT_SCHEMA`) may name a
/// function or a type but not a table or a column, so they need quotes as much as the R ones.
/// Some of them, such as `USER`, are functions that need no parentheses: `SELECT user FROM t`
/// reads the login name, not the column.
const POSTGRES_RESERVED: &[&str] = &[
    "ALL", "ANALYSE", "ANALYZE", "AND", "ANY", "ARRAY", "AS", "ASC", "ASYMMETRIC", "AUTHORIZATION", "BINARY", "BOTH", "CASE", "CAST", "CHECK", "COLLATE",
    "COLLATION", "COLUMN", "CONCURRENTLY", "CONSTRAINT", "CREATE", "CROSS", "CURRENT_CATALOG", "CURRENT_DATE", "CURRENT_ROLE", "CURRENT_SCHEMA",
    "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "DEFAULT", "DEFERRABLE", "DESC", "DISTINCT", "DO", "ELSE", "END", "EXCEPT", "FALSE", "FETCH", "FOR",
    "FOREIGN", "FREEZE", "FROM", "FULL", "GRANT", "GROUP", "HAVING", "ILIKE", "IN", "INITIALLY", "INNER", "INTERSECT", "INTO", "IS", "ISNULL", "JOIN",
    "LATERAL", "LEADING", "LEFT", "LIKE", "LIMIT", "LOCALTIME", "LOCALTIMESTAMP", "NATURAL", "NOT", "NOTNULL", "NULL", "OFFSET", "ON", "ONLY", "OR", "ORDER",
    "OUTER", "OVERLAPS", "PLACING", "PRIMARY", "REFERENCES", "RETURNING", "RIGHT", "SELECT", "SESSION_USER", "SIMILAR", "SOME", "SYMMETRIC", "SYSTEM_USER",
    "TABLE", "TABLESAMPLE", "THEN", "TO", "TRAILING", "TRUE", "UNION", "UNIQUE", "USER", "USING", "VARIADIC", "VERBOSE", "WHEN", "WHERE", "WINDOW", "WITH",
];

/// The reserved keywords of T-SQL as Microsoft documents them. SQL Server has no table of its
/// keywords; SQL Server 2022 refuses every one of these as a bare column name but `DISK`,
/// `DUMP`, `LOAD`, `PRECISION` and `SECURITYAUDIT`, which the list keeps for older servers.
pub(super) const MSSQL_RESERVED: &[&str] = &[
    "ADD", "ALL", "ALTER", "AND", "ANY", "AS", "ASC", "AUTHORIZATION", "BACKUP", "BEGIN", "BETWEEN", "BREAK", "BROWSE", "BULK", "BY", "CASCADE", "CASE",
    "CHECK", "CHECKPOINT", "CLOSE", "CLUSTERED", "COALESCE", "COLLATE", "COLUMN", "COMMIT", "COMPUTE", "CONSTRAINT", "CONTAINS", "CONTAINSTABLE", "CONTINUE",
    "CONVERT", "CREATE", "CROSS", "CURRENT", "CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "CURSOR", "DATABASE", "DBCC", "DEALLOCATE",
    "DECLARE", "DEFAULT", "DELETE", "DENY", "DESC", "DISK", "DISTINCT", "DISTRIBUTED", "DOUBLE", "DROP", "DUMP", "ELSE", "END", "ERRLVL", "ESCAPE", "EXCEPT",
    "EXEC", "EXECUTE", "EXISTS", "EXIT", "EXTERNAL", "FETCH", "FILE", "FILLFACTOR", "FOR", "FOREIGN", "FREETEXT", "FREETEXTTABLE", "FROM", "FULL", "FUNCTION",
    "GOTO", "GRANT", "GROUP", "HAVING", "HOLDLOCK", "IDENTITY", "IDENTITYCOL", "IDENTITY_INSERT", "IF", "IN", "INDEX", "INNER", "INSERT", "INTERSECT", "INTO",
    "IS", "JOIN", "KEY", "KILL", "LEFT", "LIKE", "LINENO", "LOAD", "MERGE", "NATIONAL", "NOCHECK", "NONCLUSTERED", "NOT", "NULL", "NULLIF", "OF", "OFF",
    "OFFSETS", "ON", "OPEN", "OPENDATASOURCE", "OPENQUERY", "OPENROWSET", "OPENXML", "OPTION", "OR", "ORDER", "OUTER", "OVER", "PERCENT", "PIVOT", "PLAN",
    "PRECISION", "PRIMARY", "PRINT", "PROC", "PROCEDURE", "PUBLIC", "RAISERROR", "READ", "READTEXT", "RECONFIGURE", "REFERENCES", "REPLICATION", "RESTORE",
    "RESTRICT", "RETURN", "REVERT", "REVOKE", "RIGHT", "ROLLBACK", "ROWCOUNT", "ROWGUIDCOL", "RULE", "SAVE", "SCHEMA", "SECURITYAUDIT", "SELECT",
    "SEMANTICKEYPHRASETABLE", "SEMANTICSIMILARITYDETAILSTABLE", "SEMANTICSIMILARITYTABLE", "SESSION_USER", "SET", "SETUSER", "SHUTDOWN", "SOME", "STATISTICS",
    "SYSTEM_USER", "TABLE", "TABLESAMPLE", "TEXTSIZE", "THEN", "TO", "TOP", "TRAN", "TRANSACTION", "TRIGGER", "TRUNCATE", "TRY_CONVERT", "TSEQUAL", "UNION",
    "UNIQUE", "UNPIVOT", "UPDATE", "UPDATETEXT", "USE", "USER", "VALUES", "VARYING", "VIEW", "WAITFOR", "WHEN", "WHERE", "WHILE", "WITH", "WRITETEXT",
    // Not reserved, but it follows the table name in `DELETE … OUTPUT deleted.*`, where it must
    // not read as an alias.
    "OUTPUT",
];

/// MySQL's reserved words, `SELECT word FROM information_schema.KEYWORDS WHERE RESERVED = 1` on
/// MySQL 8.4, and then the words MariaDB 11.8 refuses as a bare column name that MySQL does not
/// reserve (`CURRENT_ROLE`, `OFFSET`, `RETURNING` …). The MySQL dialect speaks to both servers.
const MYSQL_RESERVED: &[&str] = &[
    "ACCESSIBLE", "ADD", "ALL", "ALTER", "ANALYZE", "AND", "AS", "ASC", "ASENSITIVE", "BEFORE", "BETWEEN", "BIGINT", "BINARY", "BLOB", "BOTH", "BY", "CALL",
    "CASCADE", "CASE", "CHANGE", "CHAR", "CHARACTER", "CHECK", "COLLATE", "COLUMN", "CONDITION", "CONSTRAINT", "CONTINUE", "CONVERT", "CREATE", "CROSS",
    "CUBE", "CUME_DIST", "CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "CURSOR", "DATABASE", "DATABASES", "DAY_HOUR", "DAY_MICROSECOND",
    "DAY_MINUTE", "DAY_SECOND", "DEC", "DECIMAL", "DECLARE", "DEFAULT", "DELAYED", "DELETE", "DENSE_RANK", "DESC", "DESCRIBE", "DETERMINISTIC", "DISTINCT",
    "DISTINCTROW", "DIV", "DOUBLE", "DROP", "DUAL", "EACH", "ELSE", "ELSEIF", "EMPTY", "ENCLOSED", "ESCAPED", "EXCEPT", "EXISTS", "EXIT", "EXPLAIN", "FALSE",
    "FETCH", "FIRST_VALUE", "FLOAT", "FLOAT4", "FLOAT8", "FOR", "FORCE", "FOREIGN", "FROM", "FULLTEXT", "FUNCTION", "GENERATED", "GET", "GRANT", "GROUP",
    "GROUPING", "GROUPS", "HAVING", "HIGH_PRIORITY", "HOUR_MICROSECOND", "HOUR_MINUTE", "HOUR_SECOND", "IF", "IGNORE", "IN", "INDEX", "INFILE", "INNER",
    "INOUT", "INSENSITIVE", "INSERT", "INT", "INT1", "INT2", "INT3", "INT4", "INT8", "INTEGER", "INTERSECT", "INTERVAL", "INTO", "IO_AFTER_GTIDS",
    "IO_BEFORE_GTIDS", "IS", "ITERATE", "JOIN", "JSON_TABLE", "KEY", "KEYS", "KILL", "LAG", "LAST_VALUE", "LATERAL", "LEAD", "LEADING", "LEAVE", "LEFT",
    "LIKE", "LIMIT", "LINEAR", "LINES", "LOAD", "LOCALTIME", "LOCALTIMESTAMP", "LOCK", "LONG", "LONGBLOB", "LONGTEXT", "LOOP", "LOW_PRIORITY", "MATCH",
    "MAXVALUE", "MEDIUMBLOB", "MEDIUMINT", "MEDIUMTEXT", "MIDDLEINT", "MINUTE_MICROSECOND", "MINUTE_SECOND", "MOD", "MODIFIES", "NATURAL", "NOT",
    "NO_WRITE_TO_BINLOG", "NTH_VALUE", "NTILE", "NULL", "NUMERIC", "OF", "ON", "OPTIMIZE", "OPTIMIZER_COSTS", "OPTION", "OPTIONALLY", "OR", "ORDER", "OUT",
    "OUTER", "OUTFILE", "OVER", "PARTITION", "PERCENT_RANK", "PRECISION", "PRIMARY", "PROCEDURE", "PURGE", "QUALIFY", "RANGE", "RANK", "READ", "READS",
    "READ_WRITE", "REAL", "RECURSIVE", "REFERENCES", "REGEXP", "RELEASE", "RENAME", "REPEAT", "REPLACE", "REQUIRE", "RESIGNAL", "RESTRICT", "RETURN", "REVOKE",
    "RIGHT", "RLIKE", "ROW", "ROW_NUMBER", "ROWS", "SCHEMA", "SCHEMAS", "SECOND_MICROSECOND", "SELECT", "SENSITIVE", "SEPARATOR", "SET", "SHOW", "SIGNAL",
    "SMALLINT", "SPATIAL", "SPECIFIC", "SQL", "SQL_BIG_RESULT", "SQL_CALC_FOUND_ROWS", "SQLEXCEPTION", "SQL_SMALL_RESULT", "SQLSTATE", "SQLWARNING", "SSL",
    "STARTING", "STORED", "STRAIGHT_JOIN", "SYSTEM", "TABLE", "TABLESAMPLE", "TERMINATED", "THEN", "TINYBLOB", "TINYINT", "TINYTEXT", "TO", "TRAILING",
    "TRIGGER", "TRUE", "UNDO", "UNION", "UNIQUE", "UNLOCK", "UNSIGNED", "UPDATE", "USAGE", "USE", "USING", "UTC_DATE", "UTC_TIME", "UTC_TIMESTAMP", "VALUES",
    "VARBINARY", "VARCHAR", "VARCHARACTER", "VARYING", "VIRTUAL", "WHEN", "WHERE", "WHILE", "WINDOW", "WITH", "WRITE", "XOR", "YEAR_MONTH", "ZEROFILL",
    // MariaDB's own.
    "CURRENT_ROLE", "DELETE_DOMAIN_ID", "DO_DOMAIN_IDS", "IGNORE_DOMAIN_IDS", "MASTER_DEMOTE_TO_REPLICA", "MASTER_DEMOTE_TO_SLAVE", "OFFSET", "PAGE_CHECKSUM",
    "PARSE_VCOL_EXPR", "PORTION", "REF_SYSTEM_ID", "RETURNING", "SQL_AFTER_GTIDS", "SQL_BEFORE_GTIDS", "STATS_AUTO_RECALC", "STATS_PERSISTENT",
    "STATS_SAMPLE_PAGES", "VECTOR",
];

const SQLITE_RESERVED: &[&str] = &[
    "AUTOINCREMENT", "COLLATE", "COMMIT", "DEFERRABLE", "ESCAPE", "GLOB", "IF", "INDEX", "INDEXED", "ISNULL", "MATCH",
    // `ON CONFLICT DO NOTHING`, which SQLite refuses as a name. The Local tests try every
    // keyword of the bundled SQLite as a table and a column name.
    "NOTHING", "NOTNULL", "PRAGMA", "RAISE", "REGEXP", "RETURNING", "ROLLBACK", "TRANSACTION", "TRIGGER", "VACUUM", "VIEW",
];

/// Non-reserved words worth highlighting and completing everywhere, including the common types.
const COMMON_WORDS: &[&str] = &[
    "ACTION", "AFTER", "ALWAYS", "ANALYZE", "AVG", "BEGIN", "BIGINT", "BINARY", "BIT", "BLOB", "BOOLEAN", "CASCADE", "CHAR", "CHARACTER", "COALESCE",
    "COMMENT", "COMMIT", "COUNT", "CURRENT", "DATABASE", "DATE", "DATETIME", "DECIMAL", "DECLARE", "DESCRIBE", "DOUBLE", "EXCLUDE", "EXPLAIN", "FIRST",
    "FLOAT", "FOLLOWING", "FUNCTION", "IF", "INDEX", "INT", "INTEGER", "INTERVAL", "LAST", "MAX", "MERGE", "MIN", "NULLIF", "NULLS", "NUMERIC", "OVER",
    "PARTITION", "PRECEDING", "PRECISION", "PROCEDURE", "RANGE", "REAL", "RECURSIVE", "RELEASE", "RENAME", "REPLACE", "RESTRICT", "ROLLBACK", "ROW", "ROWS",
    "SAVEPOINT", "SCHEMA", "SEQUENCE", "SMALLINT", "SUM", "TEMP", "TEMPORARY", "TEXT", "TIME", "TIMESTAMP", "TRANSACTION", "TRIGGER", "TRUNCATE", "UNBOUNDED",
    "VARCHAR", "VIEW", "ZONE",
];

const POSTGRES_WORDS: &[&str] = &[
    "BYTEA", "CONFLICT", "COPY", "DISCARD", "EXTENSION", "FORMAT", "INHERITS", "JSON", "JSONB", "LANGUAGE", "LISTEN", "MATERIALIZED", "NOTHING", "NOTIFY",
    "OWNER", "REFRESH", "REINDEX", "RESET", "RETURNS", "ROLE", "SEARCH_PATH", "SERIAL", "SHOW", "TIMESTAMPTZ", "UNLOGGED", "UUID", "VACUUM", "VARYING",
    "WITHOUT",
];

const MSSQL_WORDS: &[&str] = &[
    "APPLY", "CATCH", "DATETIME2", "DATETIMEOFFSET", "GO", "IMAGE", "MONEY", "NCHAR", "NOCOUNT", "NOLOCK", "NTEXT", "NVARCHAR", "READONLY", "SMALLDATETIME",
    "SMALLMONEY", "SYSNAME", "THROW", "TINYINT", "TRY", "UNIQUEIDENTIFIER", "VARBINARY", "XML",
];

const MYSQL_WORDS: &[&str] = &[
    "AUTO_INCREMENT", "CHARSET", "DELIMITER", "DUPLICATE", "ENGINE", "ENUM", "HANDLER", "JSON", "LONGTEXT", "MEDIUMINT", "MEDIUMTEXT", "PROCESSLIST", "STATUS",
    "TABLES", "TINYINT", "TINYTEXT", "VARBINARY", "VARIABLES",
];

const SQLITE_WORDS: &[&str] = &["ABORT", "ATTACH", "CONFLICT", "DETACH", "FAIL", "IGNORE", "PLAN", "QUERY", "REINDEX", "ROWID", "STRICT", "VIRTUAL", "WITHOUT"];

struct Lists {
    reserved: Vec<&'static str>,
    keywords: Vec<&'static str>,
}

fn build(reserved: &[&[&'static str]], words: &[&[&'static str]]) -> Lists {
    let mut r: Vec<&'static str> = reserved.iter().flat_map(|l| l.iter().copied()).collect();
    r.sort_unstable();
    r.dedup();
    let mut k: Vec<&'static str> = r.iter().copied().chain(words.iter().flat_map(|l| l.iter().copied())).collect();
    k.sort_unstable();
    k.dedup();
    Lists { reserved: r, keywords: k }
}

fn lists(dialect: Dialect) -> &'static Lists {
    static ALL: OnceLock<[Lists; 4]> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        [
            build(&[COMMON_RESERVED, POSTGRES_RESERVED], &[COMMON_WORDS, POSTGRES_WORDS]),
            build(&[COMMON_RESERVED, MSSQL_RESERVED], &[COMMON_WORDS, MSSQL_WORDS]),
            build(&[COMMON_RESERVED, MYSQL_RESERVED], &[COMMON_WORDS, MYSQL_WORDS]),
            build(&[COMMON_RESERVED, SQLITE_RESERVED], &[COMMON_WORDS, SQLITE_WORDS]),
        ]
    });
    match dialect {
        Dialect::Postgres => &all[0],
        Dialect::Mssql => &all[1],
        Dialect::Mysql => &all[2],
        Dialect::Sqlite => &all[3],
    }
}

/// Every keyword of the dialect in upper case, sorted: for highlighting and completion.
pub fn keywords(dialect: Dialect) -> &'static [&'static str] {
    &lists(dialect).keywords
}

/// The reserved words of the dialect in upper case, sorted.
pub fn reserved_words(dialect: Dialect) -> &'static [&'static str] {
    &lists(dialect).reserved
}

/// Looks `word` up case-insensitively without allocating.
fn contains(list: &[&str], word: &str) -> bool {
    let mut buf = [0u8; 32];
    if word.len() > buf.len() || !word.is_ascii() {
        return false;
    }
    let buf = &mut buf[..word.len()];
    buf.copy_from_slice(word.as_bytes());
    buf.make_ascii_uppercase();
    list.binary_search_by(|k| k.as_bytes().cmp(buf)).is_ok()
}

pub fn is_keyword(dialect: Dialect, word: &str) -> bool {
    contains(keywords(dialect), word)
}

pub fn is_reserved(dialect: Dialect, word: &str) -> bool {
    contains(reserved_words(dialect), word)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each word of `table`, written in lower case as a schema would name it, is reserved and
    /// comes back quoted.
    fn all_quoted(dialect: Dialect, table: &str) {
        let bare: Vec<&str> = table
            .split_whitespace()
            .filter(|w| {
                let lower = w.to_ascii_lowercase();
                !is_reserved(dialect, w) || dialect.engine().quote_ident(&lower) == lower
            })
            .collect();
        assert!(bare.is_empty(), "{dialect:?} leaves these unquoted: {bare:?}");
    }

    /// PostgreSQL 17: `SELECT upper(word) FROM pg_get_keywords() WHERE catcode IN ('R', 'T')`.
    #[test]
    fn postgres_reserves_what_the_server_does() {
        all_quoted(
            Dialect::Postgres,
            "ALL ANALYSE ANALYZE AND ANY ARRAY AS ASC ASYMMETRIC AUTHORIZATION BINARY BOTH CASE CAST CHECK \
             COLLATE COLLATION COLUMN CONCURRENTLY CONSTRAINT CREATE CROSS CURRENT_CATALOG CURRENT_DATE \
             CURRENT_ROLE CURRENT_SCHEMA CURRENT_TIME CURRENT_TIMESTAMP CURRENT_USER DEFAULT DEFERRABLE DESC \
             DISTINCT DO ELSE END EXCEPT FALSE FETCH FOR FOREIGN FREEZE FROM FULL GRANT GROUP HAVING ILIKE IN \
             INITIALLY INNER INTERSECT INTO IS ISNULL JOIN LATERAL LEADING LEFT LIKE LIMIT LOCALTIME \
             LOCALTIMESTAMP NATURAL NOT NOTNULL NULL OFFSET ON ONLY OR ORDER OUTER OVERLAPS PLACING PRIMARY \
             REFERENCES RETURNING RIGHT SELECT SESSION_USER SIMILAR SOME SYMMETRIC SYSTEM_USER TABLE TABLESAMPLE \
             THEN TO TRAILING TRUE UNION UNIQUE USER USING VARIADIC VERBOSE WHEN WHERE WINDOW WITH",
        );
        // `SELECT user FROM accounts` reads the login name for each row.
        assert_eq!(Dialect::Postgres.engine().quote_ident("user"), "\"user\"");
        assert_eq!(Dialect::Postgres.engine().quote_ident("current_schema"), "\"current_schema\"");
        assert_eq!(Dialect::Postgres.engine().quote_ident("accounts"), "accounts");
    }

    /// The T-SQL reserved keywords that SQL Server 2022 refuses as a bare column name
    /// (`CREATE TABLE #t (<word> int)`), tried word by word from the documented list.
    #[test]
    fn mssql_reserves_what_the_server_does() {
        all_quoted(
            Dialect::Mssql,
            "ADD ALL ALTER AND ANY AS ASC AUTHORIZATION BACKUP BEGIN BETWEEN BREAK BROWSE BULK BY CASCADE CASE \
             CHECK CHECKPOINT CLOSE CLUSTERED COALESCE COLLATE COLUMN COMMIT COMPUTE CONSTRAINT CONTAINS \
             CONTAINSTABLE CONTINUE CONVERT CREATE CROSS CURRENT CURRENT_DATE CURRENT_TIME CURRENT_TIMESTAMP \
             CURRENT_USER CURSOR DATABASE DBCC DEALLOCATE DECLARE DEFAULT DELETE DENY DESC DISTINCT DISTRIBUTED \
             DOUBLE DROP ELSE END ERRLVL ESCAPE EXCEPT EXEC EXECUTE EXISTS EXIT EXTERNAL FETCH FILE FILLFACTOR \
             FOR FOREIGN FREETEXT FREETEXTTABLE FROM FULL FUNCTION GOTO GRANT GROUP HAVING HOLDLOCK IDENTITY \
             IDENTITYCOL IDENTITY_INSERT IF IN INDEX INNER INSERT INTERSECT INTO IS JOIN KEY KILL LEFT LIKE \
             LINENO MERGE NATIONAL NOCHECK NONCLUSTERED NOT NULL NULLIF OF OFF OFFSETS ON OPEN OPENDATASOURCE \
             OPENQUERY OPENROWSET OPENXML OPTION OR ORDER OUTER OVER PERCENT PIVOT PLAN PRIMARY PRINT PROC \
             PROCEDURE PUBLIC RAISERROR READ READTEXT RECONFIGURE REFERENCES REPLICATION RESTORE RESTRICT RETURN \
             REVERT REVOKE RIGHT ROLLBACK ROWCOUNT ROWGUIDCOL RULE SAVE SCHEMA SELECT SEMANTICKEYPHRASETABLE \
             SEMANTICSIMILARITYDETAILSTABLE SEMANTICSIMILARITYTABLE SESSION_USER SET SETUSER SHUTDOWN SOME \
             STATISTICS SYSTEM_USER TABLE TABLESAMPLE TEXTSIZE THEN TO TOP TRAN TRANSACTION TRIGGER TRUNCATE \
             TRY_CONVERT TSEQUAL UNION UNIQUE UNPIVOT UPDATE UPDATETEXT USE USER VALUES VARYING VIEW WAITFOR WHEN \
             WHERE WHILE WITH WRITETEXT",
        );
        // Documented as reserved, though SQL Server 2022 takes them as names.
        all_quoted(Dialect::Mssql, "DISK DUMP LOAD PRECISION SECURITYAUDIT");
        assert_eq!(Dialect::Mssql.engine().quote_ident("system_user"), "[system_user]");
    }

    /// MySQL 8.4: `SELECT word FROM information_schema.KEYWORDS WHERE RESERVED = 1`; then the words
    /// of MariaDB 11.8's own KEYWORDS table that it refuses as a bare column name and MySQL does
    /// not reserve.
    #[test]
    fn mysql_reserves_what_the_server_does() {
        all_quoted(
            Dialect::Mysql,
            "ACCESSIBLE ADD ALL ALTER ANALYZE AND AS ASC ASENSITIVE BEFORE BETWEEN BIGINT BINARY BLOB BOTH BY \
             CALL CASCADE CASE CHANGE CHAR CHARACTER CHECK COLLATE COLUMN CONDITION CONSTRAINT CONTINUE CONVERT \
             CREATE CROSS CUBE CUME_DIST CURRENT_DATE CURRENT_TIME CURRENT_TIMESTAMP CURRENT_USER CURSOR DATABASE \
             DATABASES DAY_HOUR DAY_MICROSECOND DAY_MINUTE DAY_SECOND DEC DECIMAL DECLARE DEFAULT DELAYED DELETE \
             DENSE_RANK DESC DESCRIBE DETERMINISTIC DISTINCT DISTINCTROW DIV DOUBLE DROP DUAL EACH ELSE ELSEIF \
             EMPTY ENCLOSED ESCAPED EXCEPT EXISTS EXIT EXPLAIN FALSE FETCH FIRST_VALUE FLOAT FLOAT4 FLOAT8 FOR \
             FORCE FOREIGN FROM FULLTEXT FUNCTION GENERATED GET GRANT GROUP GROUPING GROUPS HAVING HIGH_PRIORITY \
             HOUR_MICROSECOND HOUR_MINUTE HOUR_SECOND IF IGNORE IN INDEX INFILE INNER INOUT INSENSITIVE INSERT \
             INT INT1 INT2 INT3 INT4 INT8 INTEGER INTERSECT INTERVAL INTO IO_AFTER_GTIDS IO_BEFORE_GTIDS IS \
             ITERATE JOIN JSON_TABLE KEY KEYS KILL LAG LAST_VALUE LATERAL LEAD LEADING LEAVE LEFT LIKE LIMIT \
             LINEAR LINES LOAD LOCALTIME LOCALTIMESTAMP LOCK LONG LONGBLOB LONGTEXT LOOP LOW_PRIORITY MATCH \
             MAXVALUE MEDIUMBLOB MEDIUMINT MEDIUMTEXT MIDDLEINT MINUTE_MICROSECOND MINUTE_SECOND MOD MODIFIES \
             NATURAL NOT NO_WRITE_TO_BINLOG NTH_VALUE NTILE NULL NUMERIC OF ON OPTIMIZE OPTIMIZER_COSTS OPTION \
             OPTIONALLY OR ORDER OUT OUTER OUTFILE OVER PARTITION PERCENT_RANK PRECISION PRIMARY PROCEDURE PURGE \
             QUALIFY RANGE RANK READ READS READ_WRITE REAL RECURSIVE REFERENCES REGEXP RELEASE RENAME REPEAT \
             REPLACE REQUIRE RESIGNAL RESTRICT RETURN REVOKE RIGHT RLIKE ROW ROWS ROW_NUMBER SCHEMA SCHEMAS \
             SECOND_MICROSECOND SELECT SENSITIVE SEPARATOR SET SHOW SIGNAL SMALLINT SPATIAL SPECIFIC SQL \
             SQLEXCEPTION SQLSTATE SQLWARNING SQL_BIG_RESULT SQL_CALC_FOUND_ROWS SQL_SMALL_RESULT SSL STARTING \
             STORED STRAIGHT_JOIN SYSTEM TABLE TABLESAMPLE TERMINATED THEN TINYBLOB TINYINT TINYTEXT TO TRAILING \
             TRIGGER TRUE UNDO UNION UNIQUE UNLOCK UNSIGNED UPDATE USAGE USE USING UTC_DATE UTC_TIME \
             UTC_TIMESTAMP VALUES VARBINARY VARCHAR VARCHARACTER VARYING VIRTUAL WHEN WHERE WHILE WINDOW WITH \
             WRITE XOR YEAR_MONTH ZEROFILL",
        );
        all_quoted(
            Dialect::Mysql,
            "CURRENT_ROLE DELETE_DOMAIN_ID DO_DOMAIN_IDS IGNORE_DOMAIN_IDS MASTER_DEMOTE_TO_REPLICA \
             MASTER_DEMOTE_TO_SLAVE OFFSET PAGE_CHECKSUM PARSE_VCOL_EXPR PORTION REF_SYSTEM_ID RETURNING \
             SQL_AFTER_GTIDS SQL_BEFORE_GTIDS STATS_AUTO_RECALC STATS_PERSISTENT STATS_SAMPLE_PAGES VECTOR",
        );
        assert_eq!(Dialect::Mysql.engine().quote_ident("rank"), "`rank`");
    }
}
