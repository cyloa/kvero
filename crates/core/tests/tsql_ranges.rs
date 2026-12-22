//! What Ctrl+Enter sends in SQL Server (`statement_at`), checked with SQL Server 2022 itself.
//!
//! Each script is a list of T-SQL statements written one after another without `;` between
//! them. For every caret position the range must be exactly one of those statements: never two
//! of them, never a part of one, and the one the rule every dialect follows takes ([`chosen`]),
//! also for a caret between two. SQL Server then parses (`SET PARSEONLY ON`) every range alone
//! and every script whole, which shows that each range is a statement the server accepts.
//!
//! Needs Docker, so it is ignored: `cargo test -p kvero-core --test tsql_ranges -- --ignored`.
//! The container is named `kvero-test-tsql-ranges-…`, publishes no port, and is removed at
//! the end (`kvero_testkit::Container`). The `sa` password is made up for the run and never
//! printed: the checks inside the container take it from the container's own environment, and
//! the messages of a failed Docker command leave it out.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Output;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kvero_core::sql::{Dialect, Lexer, TokenKind, statement_at};
use kvero_testkit::{Container, MSSQL_IMAGE, docker_output};

/// The scripts, each as its statements.
const SCRIPTS: &[&[&str]] = &[
    &["UPDATE a SET n = 1", "SELECT * FROM a"],
    &["IF @x = 1 INSERT INTO a VALUES (1)", "SELECT * FROM a;"],
    &["DECLARE @i int = 0", "WHILE @i < 3 SET @i += 1", "PRINT @i"],
    &["IF @x = 1 SELECT 1 ELSE SELECT 2", "SELECT 3"],
    &["IF @x = 1 IF @y = 2 SELECT 1 ELSE SELECT 2", "SELECT 3"],
    &["IF EXISTS (SELECT 1 FROM a WHERE n = 1) UPDATE a SET n = 2 WHERE n = 1", "SELECT 3"],
    &["IF (SELECT COUNT(*) FROM a) > 0 DELETE FROM a", "SELECT 3"],
    &["INSERT INTO a (n)\nSELECT n FROM b\nUNION ALL\nSELECT n FROM c", "SELECT 1"],
    &["INSERT INTO a WITH (TABLOCK)\nEXEC dbo.p 1, 'x'", "EXEC dbo.p 2, 'y'"],
    &["SELECT 0;", "WITH c AS (SELECT 1 AS n), d (n) AS (SELECT n FROM c)\nINSERT INTO a\nSELECT n FROM d", "UPDATE a SET n = 2"],
    &["UPDATE a WITH (ROWLOCK)\nSET n = 1\nWHERE n IN (SELECT n FROM b)", "SET @x = 2"],
    &[
        "ALTER TABLE a WITH CHECK\nADD CONSTRAINT fk FOREIGN KEY (n) REFERENCES b (n) ON DELETE SET NULL ON UPDATE CASCADE",
        "ALTER TABLE a DROP CONSTRAINT fk",
        "ALTER TABLE a ALTER COLUMN n bigint NULL",
        "ALTER TABLE a ADD m int NULL, k int NULL",
    ],
    &["DECLARE c CURSOR LOCAL FOR\nSELECT n FROM a FOR UPDATE OF n", "OPEN c", "FETCH NEXT FROM c INTO @x", "CLOSE c", "DEALLOCATE c"],
    &["DECLARE c CURSOR FOR SELECT n FROM a FOR UPDATE", "OPEN c"],
    &["GRANT SELECT, INSERT, UPDATE ON a TO public WITH GRANT OPTION", "DENY DELETE ON a TO public", "REVOKE SELECT ON a FROM public"],
    &[
        "MERGE a USING b ON a.n = b.n\nWHEN MATCHED THEN UPDATE SET n = b.n\nWHEN NOT MATCHED THEN INSERT (n) VALUES (b.n)\nWHEN NOT MATCHED BY SOURCE THEN DELETE;",
        "SELECT 1",
    ],
    &["SELECT n FROM a ORDER BY n OFFSET 1 ROWS FETCH NEXT 1 ROWS ONLY", "SELECT 2"],
    &["SELECT n FROM a ORDER BY n OFFSET (SELECT 1) ROWS FETCH FIRST (SELECT 1) ROWS ONLY", "SELECT 2"],
    &["EXEC dbo.p @a = 1,\n  @b = DEFAULT,\n  @c = @c OUTPUT", "SELECT 2"],
    &["SELECT TOP (1) WITH TIES n FROM a ORDER BY n", "PRINT 'x'"],
    &["SELECT TOP 10 PERCENT (SELECT 1) AS m FROM a", "SELECT DISTINCT (SELECT 2) FROM a"],
    &["SET NOCOUNT ON", "DELETE FROM a", "INSERT INTO a DEFAULT VALUES", "SELECT 2", "INSERT INTO a SELECT 3", "SELECT 4"],
    &["retry:", "SELECT 5 UNION ALL SELECT 6", "PRINT 'x'"],
    &["DROP TABLE IF EXISTS x", "SELECT 7"],
    &["BEGIN TRAN", "UPDATE a SET n = 1", "COMMIT"],
    &["BEGIN TRY\n SELECT 1/0\nEND TRY\nBEGIN CATCH\n THROW\nEND CATCH", "SELECT 2"],
    &["IF @x = 1\nBEGIN\n UPDATE a SET n = 1\n SELECT 1\nEND\nELSE\n DELETE FROM a", "PRINT 'done'"],
    &["WHILE 1 = 1\nBEGIN\n BREAK\nEND", "SELECT 1"],
    &["SELECT CASE WHEN n = 1 THEN 'a' ELSE 'b' END FROM a", "UPDATE a SET n = CASE n WHEN 1 THEN 2 END", "SELECT 3"],
    &["BACKUP DATABASE d TO DISK = 'x.bak' WITH INIT, COMPRESSION", "RESTORE DATABASE d FROM DISK = 'x.bak' WITH MOVE 'd' TO 'y.mdf', REPLACE"],
    &["ALTER DATABASE CURRENT SET RECOVERY SIMPLE WITH NO_WAIT", "ALTER LOGIN sa ENABLE", "ALTER INDEX ALL ON a DISABLE", "SELECT 1"],
    &[
        "CREATE TABLE z (n int NOT NULL PRIMARY KEY, m int REFERENCES b (n) ON DELETE CASCADE) WITH (DATA_COMPRESSION = PAGE)",
        "CREATE INDEX i ON z (m) WITH (ONLINE = ON)",
        "DROP TABLE z",
    ],
    &["RAISERROR('x', 1, 1) WITH NOWAIT", "WAITFOR DELAY '00:00:00'", "SELECT 1"],
    &["EXECUTE AS USER = 'dbo'", "REVERT", "SELECT 1"],
    &["SELECT 1 AS n INTO #t", "TRUNCATE TABLE #t", "DBCC CHECKIDENT ('a', NORESEED)"],
    &["DECLARE @t TABLE (n int)", "INSERT @t SELECT n FROM a", "SELECT * FROM @t"],
    &["UPDATE STATISTICS a WITH FULLSCAN", "SELECT 1"],
    &["SELECT a.* FROM a", "SELECT b.n FROM b"],
    &["USE master", "SELECT DB_NAME()"],
    &["SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED", "SELECT 1"],
    &["BULK INSERT a FROM '/tmp/x.csv' WITH (FIELDTERMINATOR = ',')", "SELECT 1"],
    &["DECLARE @h uniqueidentifier", "END CONVERSATION @h", "SELECT 1"],
    &["SELECT 1\nUNION\nSELECT 2\nEXCEPT\nSELECT 3", "SELECT 4"],
    &["SELECT n FROM a WHERE n IN (1, 2)\nORDER BY n", "SELECT 2"],
    &["CREATE STATISTICS s ON a (n) WITH FULLSCAN", "DROP STATISTICS a.s"],
    &["SAVE TRAN sp", "ROLLBACK TRAN sp", "CHECKPOINT", "SELECT 1"],
    &["SELECT n FROM a FOR XML PATH('r')", "SELECT 1"],
    &["SELECT * FROM OPENJSON(@j) WITH (n int '$.n')", "SELECT 1"],
    &["THROW 50001, 'x', 1", "SELECT 1"],
    &["EXEC ('SELECT 1')", "EXEC sp_executesql N'SELECT @n', N'@n int', @n = 1", "SELECT 2"],
    &["SELECT @x = n FROM a WHERE n = 1", "SET @y = @x + 1", "PRINT @y"],
    &["DELETE TOP (1) FROM a OUTPUT deleted.n WHERE n = 1", "INSERT INTO a (n) OUTPUT inserted.n VALUES (2)", "SELECT 3"],
    // A query in parentheses starts a statement of its own.
    &["SELECT 1", "(SELECT 2)", "DELETE FROM a WHERE n = 1", "((SELECT 1))", "EXEC dbo.p", "(SELECT 3) UNION (SELECT 4)"],
    &["SELECT n FROM a WHERE n > ALL (SELECT n FROM b) AND n = ANY (SELECT n FROM c)", "SELECT 2"],
    &["IF @x = 1 (SELECT 1)", "SELECT 2"],
    &["SET @x = (SELECT MAX(n) FROM a)", "SELECT @x"],
    // A query in parentheses that stays in its statement: a join's condition, a column after a
    // `TOP`, a function's argument, the query of an `INSERT` or of a common table expression.
    &["SELECT * FROM a JOIN b ON (SELECT 1) = b.n", "UPDATE a SET n = 1 FROM a JOIN b WITH (NOLOCK) ON (SELECT 1) = b.n", "SELECT 2"],
    &["MERGE a USING b ON (SELECT 1) = b.n WHEN MATCHED THEN DELETE;", "SELECT 2"],
    &["SELECT TOP (5) (SELECT 1) AS x FROM a", "SELECT TOP 5 (SELECT 2) AS y FROM a", "SELECT TOP (1) WITH TIES (SELECT 3) AS z FROM a ORDER BY z"],
    &[
        "SELECT COALESCE((SELECT 1), 0)",
        "SELECT ISNULL ((SELECT MAX(n) FROM a), 0) AS m",
        "IF ISNULL((SELECT 1), 0) > 0 PRINT 1",
        "SELECT * FROM a CROSS APPLY dbo.f((SELECT 1)) x",
    ],
    &["WITH c AS (SELECT 1 AS n) (SELECT n FROM c)", "INSERT INTO a (n) (SELECT 1)", "INSERT INTO a (n) ((SELECT 2))", "SELECT 3"],
    // A table function after the `FROM` of a query, an `UPDATE` or a `DELETE`, a `JOIN`, an
    // `APPLY` and the `USING` of a `MERGE`.
    &[
        "SELECT * FROM dbo.f((SELECT 1)) x",
        "SELECT * FROM a JOIN dbo.f((SELECT 1)) x ON 1 = 1",
        "UPDATE a SET n = 1 FROM dbo.f((SELECT 1)) x",
        "DELETE a FROM dbo.f((SELECT 1)) x WHERE a.n = 0",
        "SELECT n INTO #t FROM dbo.f(((SELECT 1))) x",
        "SELECT 2",
    ],
    &[
        "MERGE a USING dbo.f((SELECT 1)) x ON a.n = x.n WHEN MATCHED THEN UPDATE SET n = 1;",
        // After the `;`: after an alias, SQL Server reads a parenthesis as the alias's columns.
        "(SELECT n FROM a) UNION SELECT n FROM dbo.f((SELECT 1)) x",
        "SELECT * FROM a OUTER APPLY dbo.f((SELECT 1)) x",
        "INSERT INTO a (n) SELECT n FROM dbo.f((SELECT 1)) x",
        "IF @x = 1 SELECT * FROM dbo.f((SELECT 1)) x",
        "DECLARE c CURSOR LOCAL FOR SELECT n FROM dbo.f((SELECT 1)) x",
        "OPEN c",
    ],
    // And one that starts the next statement: after an alias, a `SET` option, a cursor, a
    // principal, a table hint, a procedure, an `INSERT` that has its values, and an `ON` that
    // ends a statement.
    &["SELECT 1 AS x", "((SELECT 2))", "SELECT NULL", "(SELECT 3)", "SET NOCOUNT ON", "(SELECT 4)"],
    &["DECLARE c CURSOR FOR SELECT 1", "FETCH NEXT FROM c", "((SELECT 1))", "EXEC dbo.p", "(SELECT 2)", "INSERT INTO a VALUES (1)", "(SELECT 3)"],
    &["REVOKE SELECT ON a FROM public", "((SELECT 1))", "SELECT * FROM a WITH (NOLOCK)", "((SELECT 2))", "SELECT 3"],
    &["SELECT * FROM a JOIN b ON a.n = b.n", "CREATE DATABASE d WITH DB_CHAINING ON", "(SELECT 1)"],
    // And after an `=` or a `,` where no expression stands: a procedure's return status and
    // arguments, an option's value, a list of objects or principals (B77).
    &["DROP TABLE dbo.ta, dbo.tb", "(SELECT 1 AS one)", "GRANT SELECT ON a TO u, v", "(SELECT 2)"],
    &["EXEC @rc = dbo.p", "(SELECT 1 AS one)", "EXEC dbo.p @a = x", "(SELECT 2)", "INSERT INTO a EXEC dbo.p @a = x", "(SELECT 3)"],
    &["ALTER LOGIN rv WITH DEFAULT_DATABASE = master", "(SELECT 1 AS one)", "DENY SELECT ON a TO u, v", "(SELECT 2)"],
    &["SET @x = dbo.f((SELECT 1))", "DECLARE @y int = dbo.f((SELECT 1)), @z int = dbo.g((SELECT 2))", "UPDATE a SET n = dbo.f((SELECT 1)), m = 1"],
    // Words that are keywords somewhere and names elsewhere: a statement ends with one as with
    // any name, and a query in parentheses after it is the next statement.
    &["SELECT 1 AS apply", "SELECT 1 first", "SELECT 1 AS next", "(SELECT 2 AS offset)", "SELECT 1 offset", "(SELECT 2)", "SELECT 1 ties", "SELECT a.using"],
    &[
        "SELECT 1 AS dump", "SELECT 1 AS load", "DELETE FROM first", "UPDATE next SET apply = 1", "DROP TABLE ties, using", "(SELECT 1)", "EXEC next",
        "EXEC first",
    ],
    &["DECLARE next CURSOR FOR SELECT 1", "OPEN next", "FETCH next", "(SELECT 2)", "FETCH NEXT FROM next", "CLOSE next", "DEALLOCATE next"],
    // A cursor's `FETCH` after a name `rows`, and the `FETCH` of a query after its `OFFSET`.
    &[
        "SELECT 1 AS rows", "FETCH NEXT FROM c", "SELECT 1 rows", "FETCH next", "(SELECT 2)", "SELECT 1 row", "FETCH c", "SELECT 1 AS n ORDER BY rows",
        "FETCH FIRST FROM c",
    ],
    &[
        "SELECT offset - 1 rows",
        "FETCH NEXT FROM c",
        "SELECT 2 * offset - 1 rows",
        "FETCH next",
        "SELECT * FROM a offset CROSS JOIN b rows",
        "FETCH NEXT FROM c",
    ],
    &["GRANT SELECT ON offset TO rows", "FETCH NEXT FROM c", "ALTER PARTITION SCHEME offset NEXT USED rows", "FETCH NEXT FROM c"],
    &[
        "SELECT n FROM a ORDER BY next OFFSET (@x - 1) * 5 ROWS FETCH NEXT @x + 1 ROWS ONLY",
        "SELECT offset FROM a ORDER BY offset DESC OFFSET (SELECT 1) * 2 ROW FETCH FIRST CASE WHEN @x > 1 THEN 1 ELSE 2 END ROW ONLY",
        "SELECT rows FROM a ORDER BY rows OFFSET CASE WHEN @x > 1 THEN ISNULL(@x, 1) ELSE 0 END ROWS",
        "SELECT load FROM a ORDER BY load OFFSET -@x ROWS FETCH NEXT ISNULL((SELECT @x), 1) ROWS ONLY",
        "FETCH NEXT FROM c",
    ],
    &[
        "SELECT * FROM a CROSS APPLY (SELECT 1 AS x) apply",
        "SELECT * FROM a OUTER APPLY ((SELECT 1 AS x) UNION (SELECT 2)) b",
        "SELECT * FROM a CROSS APPLY apply((SELECT 1)) x",
        "SELECT TOP 5 WITH TIES (SELECT 1) ties FROM ties ORDER BY ties",
        "SELECT TOP 10 PERCENT WITH TIES n FROM a ORDER BY n",
        "SELECT 2",
    ],
    &[
        "MERGE TOP (5) INTO a WITH (HOLDLOCK) AS t USING ((SELECT 1 AS n) UNION ALL (SELECT 2)) AS s ON t.n = s.n WHEN MATCHED THEN DELETE;",
        "WITH c AS (SELECT 1 AS n) MERGE a USING (SELECT n FROM c) AS s ON a.n = s.n WHEN MATCHED THEN DELETE;",
        "SELECT 1",
        "MERGE range USING (SELECT 1 AS n) AS s ON range.n = s.n WHEN MATCHED THEN DELETE;",
        "ALTER PARTITION FUNCTION pf () MERGE RANGE (1)",
        "DROP TABLE t",
    ],
    &["SELECT 1 AS governor", "RECONFIGURE", "SELECT 1 governor", "RECONFIGURE WITH OVERRIDE", "ALTER RESOURCE GOVERNOR RECONFIGURE", "DROP TABLE t"],
    &["ALTER RESOURCE GOVERNOR WITH (CLASSIFIER_FUNCTION = NULL)", "RECONFIGURE"],
    // The `PERCENT` of a sample ends its statement, the one of a `TOP` does not.
    &["UPDATE STATISTICS a WITH SAMPLE 10 PERCENT", "SELECT 1", "CREATE STATISTICS s ON a (n) WITH SAMPLE 10 PERCENT", "DROP STATISTICS a.s"],
    // A column named `conversation` after the `END` of a `CASE`, which is no `END CONVERSATION`.
    &["BEGIN SELECT CASE WHEN 1 = 1 THEN 1 END conversation END", "SELECT 2"],
    &["SELECT CAST((SELECT 1) AS int)", "SELECT TRY_CAST((SELECT 1) AS int) AS n", "SELECT 2"],
    // Several actions in one `ALTER`: the events of an event session take a `,` between them.
    &[
        "ALTER EVENT SESSION s ON SERVER ADD EVENT sqlserver.error_reported (ACTION (sqlserver.sql_text) WHERE severity > 10), ADD EVENT sqlserver.lock_acquired",
        "ALTER EVENT SESSION s ON SERVER ADD TARGET package0.ring_buffer, ADD TARGET package0.event_file (SET filename = N'x.xel')",
        "ALTER EVENT SESSION s ON SERVER DROP EVENT sqlserver.lock_acquired",
        "CREATE EVENT SESSION s ON SERVER ADD EVENT sqlserver.lock_acquired, ADD EVENT sqlserver.error_reported ADD TARGET package0.ring_buffer WITH (MAX_MEMORY = 4 MB)",
        "SELECT 1",
    ],
    &["ALTER ASSEMBLY a DROP FILE ALL ADD FILE FROM 0x00 AS 'x'", "DROP TABLE t", "ALTER ASSEMBLY a ADD FILE FROM 0x00 AS 'y'", "DROP TABLE t"],
    // What an `ALTER` does, and what may come after it.
    // SQL Server wants a `;` before `ENABLE` and `DISABLE`, which it does not reserve.
    &["ALTER LOGIN sa ENABLE;", "ENABLE TRIGGER ALL ON a", "ALTER LOGIN sa DISABLE", "SELECT 1"],
    &["ALTER TABLE a ENABLE TRIGGER ALL;", "DISABLE TRIGGER ALL ON a"],
    &["ALTER TABLE a NOCHECK CONSTRAINT ALL", "UPDATE a SET n = 1"],
    &["ALTER INDEX ALL ON a REBUILD WITH (ONLINE = ON)", "ALTER INDEX ALL ON a REORGANIZE", "SELECT 1"],
    &["ALTER PARTITION FUNCTION pf () MERGE RANGE (1)", "SELECT 1"],
    &["ALTER ROLE r ADD MEMBER u", "ALTER ROLE r DROP MEMBER u"],
    &["ALTER SCHEMA s TRANSFER dbo.a", "ALTER TABLE a SWITCH TO b", "SELECT 1"],
    &["ALTER RESOURCE GOVERNOR RECONFIGURE", "SELECT 1"],
    // Statement words that are no statement there.
    &["SELECT n AS throw FROM a", "SELECT 1 AS [select]", "SELECT n FROM a\nWHERE n = 1\nAND n IN (SELECT n FROM b)"],
    &["SELECT {fn NOW()}", "SELECT 1"],
    &["WITH XMLNAMESPACES ('urn:x' AS x) SELECT 1 AS n", "SELECT 2"],
    &["DECLARE @i int = 0;", "WHILE @i < 2 BEGIN SET @i += 1 END", "PRINT @i"],
    &["IF @x = 1 PRINT 'a' ELSE IF @x = 2 PRINT 'b' ELSE PRINT 'c'", "PRINT 'd'"],
    &["BEGIN DISTRIBUTED TRANSACTION", "COMMIT", "BEGIN TRANSACTION t WITH MARK 'm'", "ROLLBACK TRANSACTION t"],
    &["SELECT 1 WHERE 1 = 1 OPTION (RECOMPILE)", "SELECT 2"],
    &[
        "MERGE a WITH (HOLDLOCK) AS t USING (SELECT 1 AS n) AS s ON t.n = s.n WHEN NOT MATCHED THEN INSERT (n) VALUES (s.n) OUTPUT $action, inserted.n;",
        "SELECT 2",
    ],
    &["CREATE TYPE tt AS TABLE (n int)", "DROP TYPE tt"],
    &["CREATE SEQUENCE s START WITH 1 INCREMENT BY 1", "SELECT NEXT VALUE FOR s", "DROP SEQUENCE s"],
    &["CREATE USER u WITHOUT LOGIN", "DROP USER u"],
    &["OPEN SYMMETRIC KEY k DECRYPTION BY CERTIFICATE c", "CLOSE SYMMETRIC KEY k"],
    &["DBCC CHECKDB WITH NO_INFOMSGS", "PRINT 1", "RETURN", "SELECT 1"],
];

/// What goes between the statements of a script. An indented line puts a caret before the next
/// statement on its line, which then runs.
const SEPARATORS: &[&str] = &["\n", " ", "\n\n", "\n-- note\n", " /* c */ ", "\n    "];

/// The comments a range may start with: those on the lines above its statement.
const LEADS: &[&str] = &["-- note\n", "/* c */ "];

/// Where the range of each statement starts when they are joined by `sep`: at the statement,
/// or at the comment on a line of its own above it ([`LEADS`]), which goes with it.
fn range_starts(spans: &[std::ops::Range<usize>], sep: &str) -> Vec<usize> {
    let lead = LEADS.iter().find(|l| sep.strip_suffix(**l).is_some_and(|before| before.ends_with('\n'))).map_or(0, |l| l.len());
    spans.iter().enumerate().map(|(i, s)| if i == 0 { s.start } else { s.start - lead }).collect()
}

/// The statement Ctrl+Enter must take for a caret at `caret`, by the rule every dialect follows:
/// the one the caret is in or right after on its line, else the one that starts later on its
/// line, else the nearest one before, else the first one after. `starts` and `spans` say where
/// each statement's range starts ([`range_starts`]) and where its text lies.
fn chosen(text: &str, starts: &[usize], spans: &[std::ops::Range<usize>], caret: usize) -> usize {
    let n = spans.len();
    if let Some(i) = (0..n).find(|&i| starts[i] <= caret && caret <= spans[i].end) {
        return i;
    }
    let same_line = |a: usize, b: usize| !text[a..b].contains('\n');
    let prev = (0..n).rev().find(|&i| spans[i].end <= caret);
    let next = (0..n).find(|&i| starts[i] >= caret);
    match (prev, next) {
        (Some(p), _) if same_line(spans[p].end, caret) => p,
        (_, Some(x)) if same_line(caret, starts[x]) => x,
        (Some(p), _) => p,
        (None, x) => x.expect("a statement"),
    }
}

/// The SQL Server 2022 container, removed when dropped.
struct Server {
    container: Container,
}

impl Server {
    fn start() -> Server {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let name = format!("kvero-test-tsql-ranges-{}", std::process::id());
        // Made up for this run; only the container's environment holds it.
        let password = format!("Ts{:x}!a{:x}", nanos, nanos.rotate_left(17) ^ 0x5eed);
        kvero_testkit::hide(&password);
        let env = format!("MSSQL_SA_PASSWORD={password}");
        let container = Container::run(name, &["--rm", "-e", "ACCEPT_EULA=Y", "-e", &env], MSSQL_IMAGE, &[]);
        let server = Server { container };
        let deadline = Instant::now() + Duration::from_secs(180);
        while !server.sqlcmd("-Q", "SELECT 1").status.success() {
            assert!(Instant::now() < deadline, "SQL Server did not come up");
            std::thread::sleep(Duration::from_secs(2));
        }
        server
    }

    /// Runs sqlcmd in the container with `flag` (`-Q` text or `-i` files), as `sa`, the
    /// password taken from the container's environment there.
    fn sqlcmd(&self, flag: &str, arg: &str) -> Output {
        let script = format!("SQLCMDPASSWORD=\"$MSSQL_SA_PASSWORD\" exec /opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa -b {flag} \"$1\"");
        docker_output(&["exec", self.container.name(), "bash", "-c", &script, "sqlcmd", arg])
    }

    /// Which of `batches` SQL Server cannot parse, with its messages.
    fn unparsed(&self, batches: &[String]) -> Vec<(String, String)> {
        let dir = std::env::temp_dir().join(format!("kvero-tsql-ranges-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("parseonly.sql"), "SET PARSEONLY ON\nGO\n").unwrap();
        let files: Vec<PathBuf> = batches
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let f = dir.join(format!("{i:05}.sql"));
                // Variables a statement uses but does not declare itself, declared before it.
                std::fs::write(&f, format!("{}{b}\n", declarations(b))).unwrap();
                f
            })
            .collect();
        let target = format!("{}:/tmp/ranges", self.container.name());
        let _ = docker_output(&["exec", self.container.name(), "rm", "-rf", "/tmp/ranges"]);
        assert!(docker_output(&["cp", dir.to_str().unwrap(), &target]).status.success());
        let mut bad = Vec::new();
        for (f, b) in files.iter().zip(batches) {
            let name = f.file_name().unwrap().to_str().unwrap();
            let out = self.sqlcmd("-i", &format!("/tmp/ranges/parseonly.sql,/tmp/ranges/{name}"));
            if !out.status.success() {
                bad.push((b.clone(), String::from_utf8_lossy(&out.stdout).into_owned()));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        bad
    }
}

/// `DECLARE` lines for the variables `sql` uses without declaring them: SQL Server's parser
/// wants every variable declared in the batch.
fn declarations(sql: &str) -> String {
    let toks: Vec<_> = Lexer::new(Dialect::Mssql, sql).filter(|t| !t.kind.is_trivia()).collect();
    let mut used = BTreeSet::new();
    let mut declared = BTreeSet::new();
    for (i, t) in toks.iter().enumerate() {
        if t.kind != TokenKind::Variable || t.text(sql).starts_with("@@") {
            continue;
        }
        let name = t.text(sql).to_ascii_lowercase();
        // A procedure's parameter name (`@a = 1` after EXEC), not a variable.
        // `EXEC @rc = dbo.p` stores the return status in a variable, which is no parameter.
        let status = i > 0 && toks[i - 1].is_word(sql, &["EXEC", "EXECUTE"]);
        let parameter = toks.get(i + 1).is_some_and(|n| n.text(sql) == "=") && sql[..t.start].contains("EXEC") && !status;
        if i > 0 && (toks[i - 1].text(sql).eq_ignore_ascii_case("DECLARE") || toks[i - 1].kind == TokenKind::Comma && sql.contains("DECLARE")) {
            declared.insert(name);
        } else if !parameter {
            used.insert(name);
        }
    }
    used.difference(&declared)
        .map(|v| match v.as_str() {
            "@t" => format!("DECLARE {v} TABLE (n int)\n"),
            "@h" => format!("DECLARE {v} uniqueidentifier\n"),
            "@j" => format!("DECLARE {v} nvarchar(max)\n"),
            _ => format!("DECLARE {v} int\n"),
        })
        .collect()
}

/// `range` is statement `s`, but for a comment it may start with.
fn is_statement(range: &str, s: &str) -> bool {
    range == s || LEADS.iter().any(|l| range.strip_prefix(l) == Some(s))
}

#[test]
#[ignore = "needs Docker: starts a SQL Server 2022 container"]
fn every_range_is_one_statement_sql_server_parses() {
    let mut ranges = BTreeSet::new();
    let mut whole = Vec::new();
    let mut positions = 0;
    for statements in SCRIPTS {
        for sep in SEPARATORS {
            let text = statements.join(sep);
            // Where each statement lies in the text.
            let mut spans = Vec::new();
            let mut at = 0;
            for s in statements.iter() {
                spans.push(at..at + s.len());
                at += s.len() + sep.len();
            }
            let starts = range_starts(&spans, sep);
            for caret in (0..=text.len()).filter(|&c| text.is_char_boundary(c)) {
                positions += 1;
                let range = statement_at(Dialect::Mssql, &text, caret).expect("a statement");
                let got = &text[range.clone()];
                assert!(statements.iter().any(|s| is_statement(got, s)), "caret {caret} in {text:?}: {got:?} is not one statement");
                // Exactly the one the rule takes, also between two statements.
                let i = chosen(&text, &starts, &spans, caret);
                assert_eq!(range, starts[i]..spans[i].end, "caret {caret} in {text:?}: {got:?}, not {:?}", statements[i]);
                ranges.insert(got.to_string());
            }
            whole.push(text);
        }
    }
    let server = Server::start();
    let mut batches: Vec<String> = ranges.iter().cloned().collect();
    batches.extend(whole);
    let bad = server.unparsed(&batches);
    assert!(bad.is_empty(), "SQL Server cannot parse:\n{bad:#?}");
    eprintln!("{positions} caret positions, {} distinct ranges and {} scripts parsed", ranges.len(), batches.len() - ranges.len());
}
