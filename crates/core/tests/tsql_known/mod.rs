// Texts whose statements and writes are known, for the tests of the T-SQL rule in the crate and for
// those that ask SQL Server (`tests/tsql_ranges.rs`): a text is here only as the server reads it.
// Both take this file in, so nothing is expected of the rule that the server was not asked.

/// A text of T-SQL statements written one after another without a `;` between them.
pub struct Known {
    /// Its statements, each as SQL Server reads it: none can be cut into two that it takes.
    pub statements: Vec<String>,
    /// How many of the statements that run are no plain reads, at least one with an `IF`.
    pub writes: usize,
}

impl Known {
    /// `marked` with a `|` between two statements, and how many of them are no plain reads.
    fn new(marked: &str, writes: usize) -> Known {
        Known { statements: marked.split(" | ").map(str::to_string).collect(), writes: writes.max(usize::from(marked.starts_with("IF "))) }
    }

    /// The text, with `sep` between its statements.
    pub fn text(&self, sep: &str) -> String {
        self.statements.join(sep)
    }

    /// How many statements it runs: an `IF` counts as those on both sides of its `ELSE`.
    pub fn runs(&self) -> usize {
        self.statements.iter().map(|s| 1 + usize::from(s.contains(" ELSE ") && s.starts_with("IF "))).sum()
    }
}

/// Every known text, with some words in place of the names of [`NAMED`].
pub fn known() -> Vec<Known> {
    let mut out: Vec<Known> = KNOWN.iter().map(|&(marked, writes)| Known::new(marked, writes)).collect();
    out.extend(NAMES.iter().flat_map(|name| named(name)));
    // What an `ALTER` or an `UPDATE STATISTICS` does is part of it, and whatever comes next is
    // the next statement, also a word that can stand in one.
    for a in ALTERS {
        out.push(Known::new(a, 1));
        // The parentheses after a type or a table's name there are the length or the columns.
        let list = a.ends_with(" int") || *a == "UPDATE STATISTICS dbo.t";
        for (next, writes) in NEXT.iter().filter(|(next, _)| !(list && next.starts_with('('))) {
            out.push(Known::new(&format!("{a} | {next}"), 1 + writes));
        }
    }
    // The count of an `OFFSET` keeps the `FETCH` after it with its query, whatever it is.
    for count in COUNTS {
        let writes = usize::from(count.contains("NEXT VALUE"));
        for text in [
            format!("SELECT n FROM a ORDER BY n OFFSET {count} ROWS FETCH NEXT 5 ROWS ONLY"),
            format!("SELECT n FROM a ORDER BY offset DESC OFFSET {count} ROW FETCH FIRST {count} ROW ONLY"),
            format!("SELECT * FROM (SELECT n FROM a ORDER BY n OFFSET {count} ROWS FETCH NEXT 5 ROWS ONLY) x"),
        ] {
            out.push(Known::new(&format!("{text} | SELECT 2"), writes));
            out.push(Known::new(&format!("{text} | FETCH NEXT FROM c"), writes + 1));
        }
    }
    out
}

/// The texts of [`NAMED`] with `name` as the name in them.
pub fn named(name: &str) -> impl Iterator<Item = Known> {
    NAMED.iter().map(move |&(marked, writes)| Known::new(&marked.replace('@', name), writes))
}

/// Words that are keywords somewhere, and names wherever a name stands.
pub const NAMES: &[&str] = &[
    "conversation", "disable", "disk", "dump", "enable", "get", "limit", "load", "move", "next", "offset", "output", "receive", "rows", "send", "split",
    "throw", "using",
];

/// The statements put behind each of [`ALTERS`], and whether each is a write.
const NEXT: &[(&str, usize)] =
    &[("DROP TABLE t", 1), ("SET NOCOUNT ON", 1), ("ALTER TABLE t DROP COLUMN c", 1), ("ADD SIGNATURE TO p BY CERTIFICATE c", 1), ("(SELECT 2)", 0)];

/// What only later versions of SQL Server parse, with the major version that was the first to
/// (16 is SQL Server 2022): it had the permission before, but not on Linux, where the tests run.
/// All else here is the same from 2017 to 2025.
#[allow(dead_code, reason = "only the tests that ask a server need it")]
pub const SINCE: &[(&str, u32)] = &[("IS DISTINCT FROM", 16), ("ADMINISTER BULK OPERATIONS", 16)];

/// Texts with a name in place of the `@`.
const NAMED: &[(&str, usize)] = &[
    ("SELECT 1 @ | SELECT 2", 0),
    ("SELECT 1 AS @ | SELECT 2", 0),
    ("SELECT 1 AS [@] | SELECT 2", 0),
    ("SELECT 1 @ | (SELECT 2)", 0),
    ("SELECT 1 @", 0),
    ("SELECT n @ FROM a | SELECT 2", 0),
    ("SELECT n @, m FROM a | SELECT 2", 0),
    ("SELECT 2 * @ FROM a | SELECT 2", 0),
    ("SELECT @ FROM a WHERE @ = 1 | SELECT 2", 0),
    ("SELECT n FROM a @ | SELECT 2", 0),
    ("SELECT * FROM a @ WHERE n = 1 | SELECT 2", 0),
    ("SELECT * FROM a @ JOIN b ON 1 = 1 | SELECT 2", 0),
    ("SELECT * FROM a JOIN b @ ON @.n = 1 | SELECT 2", 0),
    ("SELECT * FROM a JOIN b @ ON conversation.n = 1 | SELECT 2", 0),
    ("SELECT * FROM a JOIN @ ON (SELECT 1) = 1 | SELECT 2", 0),
    ("SELECT n FROM a ORDER BY @ | SELECT 2", 0),
    ("SELECT n FROM a ORDER BY @ OFFSET 1 ROWS FETCH NEXT 5 ROWS ONLY | SELECT 2", 0),
    ("SELECT dbo.@((SELECT 1)) | SELECT 2", 0),
    ("WITH @ AS (SELECT 1 AS n) SELECT n FROM @ | SELECT 2", 0),
    ("IF 1 = 1 SELECT 1 @ ELSE SELECT 2 @ | SELECT 3", 0),
    ("DELETE FROM @ | DELETE FROM t", 2),
    ("DROP TABLE @ | DROP TABLE t", 2),
    ("TRUNCATE TABLE @ | SELECT 2", 1),
    ("UPDATE @ SET @ = 1 | SET NOCOUNT ON", 2),
    ("INSERT INTO @ (n) SELECT 1 | SELECT 2", 1),
    ("CREATE TABLE @ (@ int) | SELECT 2", 1),
    ("GRANT SELECT ON @ TO @ | SELECT 2", 1),
    ("EXEC p @ | EXEC @", 2),
    ("ALTER TABLE @ ADD @ int | DROP TABLE @", 2),
    ("ALTER TABLE t DROP COLUMN @ | DROP TABLE @", 2),
    ("ALTER ROLE @ DROP MEMBER @ | SELECT 2", 1),
    ("UPDATE STATISTICS @ | SET NOCOUNT ON", 2),
    ("DECLARE @ CURSOR FOR SELECT 1 | OPEN @ | FETCH @ | CLOSE @", 4),
];

/// Other texts.
const KNOWN: &[(&str, usize)] = &[
    // The words as the statements they are.
    ("IF @x = 1 THROW 50001, 'x', 1 ELSE THROW 50002, 'x', 1 | SELECT 2", 2),
    ("IF @x = 1 RECEIVE n FROM q | SELECT 2", 1),
    ("IF @x = 1 SEND ON CONVERSATION @h (N'x') | SELECT 2", 1),
    // An operand and a query in parentheses after the `*` between them; the `*` of all
    // columns ends what comes before a query.
    ("SELECT 2 * (SELECT 1) | SELECT 2", 0),
    ("SELECT n * (SELECT 1), (2) * (SELECT 1) FROM a | SELECT 2", 0),
    ("SELECT n FROM a ORDER BY n OFFSET 2 * (SELECT 1) ROWS FETCH NEXT 2 * (SELECT 1) ROWS ONLY | (SELECT 2)", 0),
    // `MERGE` and `USE` as hints.
    ("SELECT * FROM a INNER MERGE JOIN b ON a.n = b.n | SELECT 2", 0),
    ("SELECT * FROM a LEFT OUTER MERGE JOIN b ON (SELECT 1) = 1 | SELECT 2", 0),
    ("SELECT 1 OPTION (MERGE JOIN, USE HINT ('DISABLE_BATCH_MODE_ADAPTIVE_JOINS')) | SELECT 2", 0),
    ("SELECT 1 UNION SELECT 2 OPTION (MERGE UNION) | SELECT 2", 0),
    ("SELECT 1 | USE master | (SELECT 2)", 1),
    // Statement words inside other statements.
    ("GRANT ADMINISTER BULK OPERATIONS TO u | BULK INSERT a FROM 'x'", 2),
    ("EXECUTE AS LOGIN = 'x' WITH NO REVERT | REVERT", 2),
    ("CREATE TABLE a (n int) | ADD SIGNATURE TO p BY CERTIFICATE c | ADD COUNTER SIGNATURE TO p BY CERTIFICATE c", 3),
    ("ALTER TABLE a ADD signature int, counter int | SELECT 2", 1),
    // A schema and what it is made with are one statement, after which nothing may follow.
    ("CREATE SCHEMA s AUTHORIZATION dbo CREATE TABLE t (n int) GRANT SELECT ON t TO u DENY INSERT ON t TO u", 1),
    ("CREATE SCHEMA s CREATE VIEW v AS SELECT 1 AS n", 1),
    // The operation a security policy's predicate stands before or after.
    ("CREATE SECURITY POLICY p ADD BLOCK PREDICATE dbo.f(c) ON dbo.t AFTER INSERT WITH (STATE = ON) | SELECT 2", 1),
    ("SELECT 1 after | INSERT INTO t VALUES (1) | SELECT 1 AS before | DELETE FROM t", 2),
    ("SELECT 1 remove WHERE (SELECT 1) = 1 | SELECT 2", 0),
    // A quoted name is a scalar function's only with its schema.
    ("SELECT 1, [n] | (SELECT 2)", 0),
    ("SELECT * FROM a JOIN [b] ON a.n = [n] | (SELECT 2)", 0),
    ("UPDATE a SET n = [m] | (SELECT 2)", 1),
    ("SELECT [dbo].[f]((SELECT 1)) | SELECT 2", 0),
    ("SELECT * FROM [f]((SELECT 1)) x, [g]((SELECT 1)) y | SELECT 2", 0),
    ("SELECT * FROM a CROSS APPLY [f]((SELECT 1)) x | SELECT 2", 0),
    // A cursor's `FETCH` after a name `rows`, whatever `offset` stands before it.
    ("SELECT 1 AS n ORDER BY offset, rows | FETCH next", 1),
    ("SELECT 1 AS n ORDER BY n, offset - rows | FETCH next", 1),
    ("SELECT 1 AS n ORDER BY 2 * offset + 1, rows | FETCH next", 1),
    ("SELECT 1 AS n ORDER BY a.offset, rows | FETCH next", 1),
    ("SELECT n FROM a rows ORDER BY n | FETCH next", 1),
    ("SELECT 1 AS n ORDER BY n OFFSET 1 ROWS OPTION (RECOMPILE) | FETCH NEXT FROM c", 1),
    ("SELECT 1 AS n ORDER BY n OFFSET 1 ROWS | GRANT SELECT ON a TO rows | FETCH NEXT FROM c", 2),
    ("SELECT 1 AS n ORDER BY n OFFSET 1 ROWS | EXEC p rows | FETCH NEXT FROM c", 2),
    ("SELECT 1 AS n ORDER BY n OFFSET 1 ROWS | SELECT 1 rows | FETCH NEXT FROM c", 1),
    // Words that other dialects write with.
    ("SELECT 1 copy | SELECT 1 AS call | SELECT lock FROM a WHERE lock IN (1, 2) | SELECT 1 upsert", 0),
    ("SELECT 1 | (SELECT 2) | SELECT * FROM a (NOLOCK) | SELECT 3", 0),
];

/// Statements that alter something, and `UPDATE STATISTICS`, one of each kind and action.
const ALTERS: &[&str] = &[
    "ALTER TABLE t ADD n int",
    "ALTER TABLE t ADD n int CONSTRAINT df DEFAULT 0 WITH VALUES",
    "ALTER TABLE t WITH CHECK ADD CONSTRAINT fk FOREIGN KEY (n) REFERENCES u (n) ON DELETE SET NULL ON UPDATE CASCADE",
    "ALTER TABLE t WITH CHECK CHECK CONSTRAINT ALL",
    "ALTER TABLE t NOCHECK CONSTRAINT ck",
    "ALTER TABLE t DROP CONSTRAINT ck, COLUMN c",
    "ALTER TABLE t ALTER COLUMN c bigint NOT NULL",
    "ALTER TABLE t ALTER COLUMN c ADD ROWGUIDCOL",
    "ALTER TABLE t ALTER COLUMN c DROP ROWGUIDCOL",
    "ALTER TABLE t ENABLE TRIGGER tr",
    "ALTER TABLE dbo.t DISABLE TRIGGER ALL",
    "ALTER TABLE t ENABLE CHANGE_TRACKING",
    "ALTER TABLE t SET (LOCK_ESCALATION = AUTO)",
    "ALTER TABLE t REBUILD PARTITION = ALL WITH (DATA_COMPRESSION = PAGE)",
    "ALTER TABLE t SWITCH PARTITION 1 TO u PARTITION 2",
    "ALTER TABLE split ADD modify int",
    "ALTER TABLE db..[t] DROP COLUMN c",
    "ALTER TABLE .t DROP COLUMN c",
    "ALTER DATABASE d SET SINGLE_USER WITH ROLLBACK IMMEDIATE",
    "ALTER DATABASE CURRENT SET QUERY_STORE CLEAR ALL",
    "ALTER DATABASE d COLLATE Latin1_General_BIN",
    "ALTER DATABASE d MODIFY NAME = e",
    "ALTER DATABASE d ADD FILE (NAME = f, FILENAME = 'f') TO FILEGROUP g",
    "ALTER DATABASE d REMOVE FILE f",
    "ALTER DATABASE scoped SET RECOVERY SIMPLE",
    "ALTER DATABASE SCOPED CONFIGURATION SET MAXDOP = 1",
    "ALTER DATABASE SCOPED CONFIGURATION FOR SECONDARY SET MAXDOP = PRIMARY",
    "ALTER DATABASE SCOPED CONFIGURATION CLEAR PROCEDURE_CACHE",
    "ALTER DATABASE AUDIT SPECIFICATION s FOR SERVER AUDIT a DROP (SCHEMA_OBJECT_CHANGE_GROUP)",
    "ALTER INDEX i ON dbo.t REBUILD",
    "ALTER INDEX ALL ON t SET (ALLOW_ROW_LOCKS = ON)",
    "ALTER INDEX i ON t PAUSE",
    "ALTER INDEX i ON t RESUME WITH (MAXDOP = 1)",
    "ALTER INDEX i ON t ABORT",
    "ALTER ROLE r ADD MEMBER m",
    "ALTER ROLE r DROP MEMBER m",
    "ALTER ROLE r WITH NAME = s",
    "ALTER SERVER ROLE r DROP MEMBER m",
    "ALTER LOGIN l ENABLE",
    "ALTER LOGIN l WITH DEFAULT_DATABASE = master",
    "ALTER LOGIN l WITH PASSWORD = 'x' MUST_CHANGE UNLOCK, CHECK_POLICY = ON",
    "ALTER LOGIN l ADD CREDENTIAL c",
    "ALTER LOGIN l DROP CREDENTIAL c",
    "ALTER USER u WITH NAME = v",
    "ALTER AUTHORIZATION ON SCHEMA::s TO u",
    "ALTER SCHEMA s TRANSFER dbo.t",
    "ALTER SERVER AUDIT a WITH (STATE = ON)",
    "ALTER SERVER AUDIT a REMOVE WHERE",
    "ALTER SERVER AUDIT SPECIFICATION s DROP (LOGOUT_GROUP) WITH (STATE = ON)",
    "ALTER SERVER CONFIGURATION SET PROCESS AFFINITY CPU = 0 TO 1",
    "ALTER SERVICE MASTER KEY REGENERATE",
    "ALTER MASTER KEY DROP ENCRYPTION BY SERVICE MASTER KEY",
    "ALTER SYMMETRIC KEY k DROP ENCRYPTION BY CERTIFICATE c",
    "ALTER COLUMN ENCRYPTION KEY k DROP VALUE (COLUMN_MASTER_KEY = m)",
    "ALTER CERTIFICATE c WITH ACTIVE FOR BEGIN_DIALOG = ON",
    "ALTER CREDENTIAL c WITH IDENTITY = 'x'",
    "ALTER FULLTEXT INDEX ON t DROP (c)",
    "ALTER FULLTEXT INDEX ON t SET STOPLIST OFF",
    "ALTER FULLTEXT INDEX ON t ALTER COLUMN c ADD STATISTICAL_SEMANTICS",
    "ALTER QUEUE q WITH STATUS = ON",
    "ALTER SERVICE s ON QUEUE q (ADD CONTRACT c, DROP CONTRACT d)",
    "ALTER BROKER PRIORITY p FOR CONVERSATION SET (PRIORITY_LEVEL = 5)",
    "ALTER ENDPOINT e STATE = STARTED",
    "ALTER EXTERNAL DATA SOURCE s SET LOCATION = 'x', CREDENTIAL = c",
    "ALTER EXTERNAL LIBRARY l SET (CONTENT = 0x01) WITH (LANGUAGE = 'R')",
    "ALTER RESOURCE GOVERNOR RECONFIGURE",
    "ALTER RESOURCE GOVERNOR RESET STATISTICS",
    "ALTER WORKLOAD GROUP g USING p",
    "ALTER SEQUENCE s INCREMENT BY 2",
    "ALTER SECURITY POLICY p ALTER BLOCK PREDICATE dbo.f(c) ON dbo.t BEFORE UPDATE",
    "ALTER SECURITY POLICY p DROP BLOCK PREDICATE ON dbo.t AFTER UPDATE, DROP BLOCK PREDICATE ON t BEFORE DELETE",
    "ALTER PARTITION FUNCTION f () MERGE RANGE (1)",
    "ALTER PARTITION SCHEME s NEXT USED",
    "ALTER ASSEMBLY a WITH VISIBILITY = ON DROP FILE ALL ADD FILE FROM 0x00 AS 'x'",
    "ALTER EVENT SESSION s ON SERVER DROP EVENT sqlserver.lock_acquired",
    "ALTER EVENT SESSION s ON SERVER STATE = START",
    "ALTER AVAILABILITY GROUP ag SET (HEALTH_CHECK_TIMEOUT = 1)",
    "ALTER AVAILABILITY GROUP ag GRANT CREATE ANY DATABASE",
    "ALTER AVAILABILITY GROUP ag JOIN",
    "UPDATE STATISTICS dbo.t",
    "UPDATE STATISTICS t (s1, s2) WITH FULLSCAN, NORECOMPUTE",
    "UPDATE STATISTICS t WITH ALL",
    "UPDATE STATISTICS t WITH SAMPLE 10 PERCENT",
];

/// The counts SQL Server parses after an `OFFSET`.
const COUNTS: &[&str] = &[
    "10",
    "@p",
    "-@p + 1",
    "(@p - 1) * 5",
    "5 * (@p - 1)",
    "2 * (SELECT 1)",
    "(SELECT COUNT(*) FROM b rows)",
    "@@ROWCOUNT",
    "NULL",
    "CONVERT(int, @p)",
    "TRY_CONVERT(int, @p)",
    "TRY_CONVERT(int, (SELECT 1))",
    "TRY_CAST(@p AS int)",
    "PARSE('1' AS int USING 'en-US')",
    "ISNULL((SELECT 1), 1)",
    "IIF(EXISTS (SELECT 1), 1, 0)",
    "LEFT('12', 1)",
    "[db].dbo.f((SELECT 1))",
    "dbo.load(1)",
    "$PARTITION.f(1)",
    "{fn ABS(1)}",
    "@doc.value('.', 'int')",
    "NEXT VALUE FOR dbo.s",
    "CASE @p WHEN 1 THEN 1 ELSE 0 END",
    "CASE WHEN @p > 1 AND NOT @p = 3 OR @p IS NOT NULL THEN 1 END",
    "CASE WHEN EXISTS (SELECT 1) THEN 1 ELSE 0 END",
    "1 + CASE WHEN NOT EXISTS (SELECT 1) THEN 1 ELSE 0 END * 2",
    "(CASE WHEN EXISTS (SELECT 1) THEN 1 ELSE 0 END)",
    "CASE WHEN 1 > ALL (SELECT 0) THEN 1 ELSE 0 END",
    "CASE WHEN 1 = ANY (SELECT 0) THEN 1 ELSE 0 END",
    "CASE WHEN 1 = SOME (SELECT 0) THEN 1 ELSE 0 END",
    "CASE WHEN @p IN (SELECT 1) THEN 1 ELSE 0 END",
    "CASE WHEN @p BETWEEN 1 AND 2 THEN 1 ELSE 0 END",
    "CASE WHEN @s COLLATE Latin1_General_BIN = 'a' THEN 1 ELSE 0 END",
    "CASE WHEN @s LIKE 'a!%' ESCAPE '!' THEN 1 ELSE 0 END",
    "CASE WHEN 1 IS DISTINCT FROM 2 THEN 1 ELSE 0 END",
    "CASE WHEN CURRENT_TIMESTAMP > '2020' THEN 1 ELSE 0 END",
    "CASE WHEN SESSION_USER = USER THEN 1 ELSE CASE WHEN 1 = 1 THEN 2 END END",
];
