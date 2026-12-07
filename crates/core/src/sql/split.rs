//! Splitting editor text into statements and batches, and finding the statement under the cursor
//! for Ctrl+Enter. Where a statement begins and ends is the [`Script`]'s to say.

use std::borrow::Cow;
use std::ops::Range;

use super::Dialect;
use super::command::ClientCommand;
use super::script::{Command, Piece, PieceKind, Script};

/// Splits `text` into pieces at terminators, `GO` lines and `DELIMITER` lines; see [`Script`]
/// for what holds a terminator.
pub fn split(dialect: Dialect, text: &str) -> Vec<Piece> {
    Script::new(dialect, text).into_pieces()
}

/// A unit sent to the server in one round trip, or a mysql client command the app carries out
/// in the client's place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    /// Where it is in the text: what the editor marks, and what errors point into.
    pub sql: Range<usize>,
    /// From `GO n`; 1 otherwise.
    pub repeat: u32,
    /// The mysql client's commands inside `sql` ([`super::Stmt::left_out`]), in order: the
    /// client takes them out of what it sends, and so does [`Batch::text`]. Each lies within
    /// one line.
    pub left_out: Vec<Range<usize>>,
    /// A mysql client command at `sql` instead of SQL: `\u db` sends `USE` for it, the others
    /// send nothing ([`ClientCommand::sql`]), and `\q` ends the run.
    pub command: Option<ClientCommand>,
}

impl Batch {
    /// The batch at `sql` with nothing left out.
    pub fn whole(sql: Range<usize>) -> Batch {
        Batch { sql, repeat: 1, left_out: Vec::new(), command: None }
    }

    /// What is sent of it, `src` being the text its ranges are in, or `None` for a client
    /// command that sends nothing (its [`ClientCommand::message`] says so instead).
    pub fn sent<'a>(&self, src: &'a str) -> Option<Cow<'a, str>> {
        match &self.command {
            Some(c) => c.sql().map(Cow::Owned),
            None => Some(self.text(src)),
        }
    }

    /// What is sent of it: `sql` without what is left out (`SELECT 1 \u db; SELECT 2` sends
    /// `SELECT 1  SELECT 2`, as the mysql client does), and for `\u db` the `USE` sent in its
    /// place. Callers that may meet a command which sends nothing ask [`Batch::sent`].
    pub fn text<'a>(&self, src: &'a str) -> Cow<'a, str> {
        if let Some(sql) = self.command.as_ref().and_then(ClientCommand::sql) {
            return Cow::Owned(sql);
        }
        if self.left_out.is_empty() {
            return Cow::Borrowed(&src[self.sql.clone()]);
        }
        let mut out = String::with_capacity(self.sql.len());
        let mut at = self.sql.start;
        for r in &self.left_out {
            out.push_str(&src[at..r.start]);
            at = r.end;
        }
        out.push_str(&src[at..self.sql.end]);
        Cow::Owned(out)
    }

    /// The offset in the text of byte `at` of [`Batch::text`]: an error's position in what was
    /// sent, mapped back to what the user wrote. A line number needs no mapping, since nothing
    /// left out holds a line break. What is sent for a client command maps to its start.
    pub fn original(&self, at: usize) -> usize {
        if self.command.is_some() {
            return self.sql.start;
        }
        let mut original = self.sql.start + at;
        for r in &self.left_out {
            if r.start <= original {
                original += r.len();
            }
        }
        original
    }

    /// The batch with its ranges counted from `start` of the text they were in: what
    /// Ctrl+Enter found in the editor's text, sent as a run of its own that starts there.
    pub fn from(&self, start: usize) -> Batch {
        let shift = |r: &Range<usize>| r.start - start..r.end - start;
        Batch { sql: shift(&self.sql), left_out: self.left_out.iter().map(shift).collect(), ..self.clone() }
    }
}

/// The batches to run for "run all" or a selection: for MSSQL everything between `GO` lines (so
/// variables and temp tables of a batch stay together), elsewhere one statement each. An MSSQL
/// batch ends with the `;` of its last statement: a `MERGE` must have it, also at the end. In
/// MySQL each client command is a batch of its own where the client acts on it: a line of its
/// own in its place, one inside a statement before that statement, since the client acts on it
/// as it reads it (`SELECT 1 \u db` + `, DATABASE()` reads `db`).
pub fn batches(dialect: Dialect, text: &str) -> Vec<Batch> {
    batches_of(&Script::new(dialect, text))
}

/// [`batches`] of a script already cut.
pub(crate) fn batches_of(script: &Script) -> Vec<Batch> {
    if script.dialect() != Dialect::Mssql {
        return units(script).into_iter().flat_map(|u| u.batches).collect();
    }
    let mut out = Vec::new();
    let mut current: Option<Range<usize>> = None;
    for p in script.pieces() {
        match p.kind {
            PieceKind::Statement => {
                current = Some(match current {
                    Some(r) => r.start..p.reach(),
                    None => p.sql.start..p.reach(),
                });
            }
            PieceKind::BatchSeparator { repeat } => {
                if let Some(sql) = current.take() {
                    out.push(Batch { repeat, ..Batch::whole(sql) });
                }
            }
            _ => {}
        }
    }
    if let Some(sql) = current {
        out.push(Batch::whole(sql));
    }
    out
}

/// What Ctrl+Enter chooses among and Run all runs one after the other: a statement, with the
/// client commands inside it run before it, or a client command line.
struct Unit {
    range: Range<usize>,
    reach: usize,
    /// What it runs, in order; the statement or command line itself last.
    batches: Vec<Batch>,
}

/// The [`Unit`]s of a script, in order.
fn units(script: &Script) -> Vec<Unit> {
    let mssql = script.dialect() == Dialect::Mssql;
    let command = |c: &Command| Batch { command: Some(c.what.clone()), ..Batch::whole(c.sql.clone()) };
    let line = |c: &Command| Unit { range: c.sql.clone(), reach: c.reach, batches: vec![command(c)] };
    let mut commands = script.commands().iter().peekable();
    // Where each statement's piece ends: a command up to there, after its last token too
    // (`SELECT 1 \W` + `;`), is inside it. Outside SQL Server a statement is a piece.
    let ends: Vec<usize> = script.pieces().iter().filter(|p| p.kind == PieceKind::Statement).map(|p| p.range.end).collect();
    let mut out = Vec::new();
    for (i, s) in script.statements().enumerate() {
        let r = s.range();
        let end = if mssql { s.reach() } else { ends.get(i).copied().unwrap_or(s.reach()) };
        let mut batches = Vec::new();
        // One before the statement's start is a line of its own, or stands before the statement
        // on its line (`\W SELECT 1`), or in what a `\c` dropped: it runs in its place.
        while let Some(c) = commands.next_if(|c| c.sql.start < end) {
            if c.line || c.sql.start < r.start {
                out.push(line(c));
            } else {
                batches.push(command(c));
            }
        }
        let sql = if mssql { r.start..s.reach() } else { r.clone() };
        batches.push(Batch { left_out: s.left_out(), ..Batch::whole(sql) });
        out.push(Unit { range: r, reach: s.reach(), batches });
    }
    out.extend(commands.map(line));
    out
}

/// The statement Ctrl+Enter runs for a cursor at byte `cursor`, chosen among the
/// [`Script::statements`] alike in every dialect: the one the cursor is in or right after on
/// its line, else the one that starts later on the cursor's line, else the nearest one before
/// it, else the first one after it. So a cursor in the indentation before a statement runs that
/// one, and a cursor on a blank line between two runs the one before. In MySQL a client command
/// line is chosen among them as a statement is.
///
/// In SQL Server, which needs no `;` between statements, those are T-SQL's statements, so one
/// piece cut at `;` may hold several, and the rule chooses among them as it chooses between
/// pieces elsewhere. A batch that creates or alters a procedure, function, trigger or view is
/// one statement up to its `GO`: T-SQL ends the routine's body only there, so its `;` must not
/// cut it short. For the same reason a statement in a T-SQL `BEGIN … END` block runs as the
/// `IF`, `WHILE` or block around it, and an `IF` with its `ELSE`. In SQL Server the range ends
/// with its `;`, which a `MERGE` must have.
pub fn statement_at(dialect: Dialect, text: &str, cursor: usize) -> Option<Range<usize>> {
    run_at(dialect, text, cursor).pop().map(|b| b.sql)
}

/// What Ctrl+Enter runs for the statement [`statement_at`] finds, in order: the mysql client's
/// commands inside it (`\u db` switches the database before it), then the statement as the batch
/// it sends, with the commands left out; or the command line it found. They are found with the
/// whole text in view: the delimiter a `DELIMITER` line above set decides how far `\u db` takes
/// its argument. Empty when the text holds nothing to run.
pub fn run_at(dialect: Dialect, text: &str, cursor: usize) -> Vec<Batch> {
    let cursor = cursor.min(text.len());
    let script = Script::new(dialect, text);
    let mut units = units(&script);
    let same_line = |a: usize, b: usize| !text.get(a..b).unwrap_or("").contains('\n');
    let within = units.iter().position(|u| u.range.start <= cursor && cursor <= u.reach);
    let chosen = within.or_else(|| {
        let prev = units.iter().rposition(|u| u.reach <= cursor);
        let next = units.iter().position(|u| u.range.start >= cursor);
        let on_line = |i: usize, a: usize, b: usize| same_line(a, b).then_some(i);
        prev.and_then(|p| on_line(p, units[p].reach, cursor)).or_else(|| next.and_then(|n| on_line(n, cursor, units[n].range.start))).or(prev).or(next)
    });
    chosen.map(|i| units.swap_remove(i).batches).unwrap_or_default()
}

#[cfg(test)]
mod mysql_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn sqls(d: Dialect, text: &str) -> Vec<&str> {
        Script::new(d, text).statements().map(|s| &text[s.range()]).collect()
    }

    #[test]
    fn splits_per_dialect() {
        let cases: &[(Dialect, &str, &[&str])] = &[
            (Dialect::Postgres, "select 1; select 2", &["select 1", "select 2"]),
            (Dialect::Postgres, "select ';' ; select \"a;b\";;", &["select ';'", "select \"a;b\""]),
            (Dialect::Postgres, "-- one; two\nselect 1 /* ; */;", &["-- one; two\nselect 1 /* ; */"]),
            (
                Dialect::Postgres,
                "create function f() returns int as $$ select 1; $$ language sql; select 2",
                &["create function f() returns int as $$ select 1; $$ language sql", "select 2"],
            ),
            (Dialect::Postgres, "select $tag$ ; $tag$;", &["select $tag$ ; $tag$"]),
            (Dialect::Postgres, "-- only a comment\n", &[]),
            (Dialect::Mysql, "select 'a\\';b'; select 2", &["select 'a\\';b'", "select 2"]),
            (
                Dialect::Mysql,
                "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nCALL p();",
                &["CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END", "CALL p()"],
            ),
            (Dialect::Mssql, "select 1\ngo\nselect [a;b]; select 2\nGO 2", &["select 1", "select [a;b]", "select 2"]),
            (Dialect::Sqlite, "select 1;\nselect [x;y], `z;`;", &["select 1", "select [x;y], `z;`"]),
            (Dialect::Postgres, "select 'unterminated; select 2", &["select 'unterminated; select 2"]),
            (Dialect::Postgres, "\u{feff}select 1", &["select 1"]),
        ];
        for (d, text, want) in cases {
            assert_eq!(&sqls(*d, text), want, "{d:?}: {text}");
        }
    }

    /// mysqldump writes settings, views and triggers inside executable comments; they are
    /// statements, not comments.
    #[test]
    fn mysql_executable_comments_are_statements() {
        let text = "/*!40103 SET TIME_ZONE='+00:00' */;\n/*!40014 SET FOREIGN_KEY_CHECKS=0 */;\nSELECT 1;\n/* plain */;";
        assert_eq!(sqls(Dialect::Mysql, text), ["/*!40103 SET TIME_ZONE='+00:00' */", "/*!40014 SET FOREIGN_KEY_CHECKS=0 */", "SELECT 1"]);
        assert_eq!(batches(Dialect::Mysql, text).len(), 3);
        let dump = "DELIMITER ;;\n/*!50003 CREATE*/ /*!50003 TRIGGER t BEFORE INSERT ON x FOR EACH ROW BEGIN\n  SET NEW.a = 1;\nEND */;;\nDELIMITER ;\n/*M!100100 SET @a = 1 */;";
        let got = sqls(Dialect::Mysql, dump);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("/*!50003 CREATE*/") && got[0].ends_with("END */"), "{got:?}");
    }

    /// Trigger bodies and `BEGIN ATOMIC` hold their `;`, and so do PostgreSQL parentheses; a
    /// transaction's `BEGIN` holds nothing.
    #[test]
    fn bodies_hold_their_terminators() {
        let cases: &[(Dialect, &str, &[&str])] = &[
            (
                Dialect::Sqlite,
                "CREATE TRIGGER t AFTER INSERT ON a BEGIN INSERT INTO b VALUES (new.id); UPDATE c SET n = CASE WHEN 1 THEN 2 END; END; SELECT 1",
                &["CREATE TRIGGER t AFTER INSERT ON a BEGIN INSERT INTO b VALUES (new.id); UPDATE c SET n = CASE WHEN 1 THEN 2 END; END", "SELECT 1"],
            ),
            (
                Dialect::Sqlite,
                "create temp trigger t before delete on a when old.x = case when 1 then 1 end begin select 1; end;",
                &["create temp trigger t before delete on a when old.x = case when 1 then 1 end begin select 1; end"],
            ),
            (Dialect::Sqlite, "BEGIN; INSERT INTO t VALUES (1); END;", &["BEGIN", "INSERT INTO t VALUES (1)", "END"]),
            // `begin` and `end` as names, which SQLite allows, open and close nothing.
            (
                Dialect::Sqlite,
                "CREATE TRIGGER tr AFTER INSERT ON begin\nBEGIN\n    INSERT INTO audit VALUES (new.v);\nEND;\nINSERT INTO begin VALUES (42);",
                &["CREATE TRIGGER tr AFTER INSERT ON begin\nBEGIN\n    INSERT INTO audit VALUES (new.v);\nEND", "INSERT INTO begin VALUES (42)"],
            ),
            (
                Dialect::Sqlite,
                "CREATE TRIGGER begin AFTER UPDATE OF begin, end ON t WHEN new.begin > 0 BEGIN UPDATE t SET end = 1; SELECT end FROM t; END; SELECT 2",
                &["CREATE TRIGGER begin AFTER UPDATE OF begin, end ON t WHEN new.begin > 0 BEGIN UPDATE t SET end = 1; SELECT end FROM t; END", "SELECT 2"],
            ),
            (
                Dialect::Sqlite,
                "create trigger t after insert on a begin select case when 1 then 2 end; select 3 /* ; end */; end -- done\n; select 4",
                &["create trigger t after insert on a begin select case when 1 then 2 end; select 3 /* ; end */; end -- done", "select 4"],
            ),
            (
                Dialect::Postgres,
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT CASE WHEN true THEN 2 END; END; SELECT 3",
                &["CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT CASE WHEN true THEN 2 END; END", "SELECT 3"],
            ),
            (Dialect::Postgres, "BEGIN; SELECT 1; END;", &["BEGIN", "SELECT 1", "END"]),
            (Dialect::Postgres, "begin transaction; commit", &["begin transaction", "commit"]),
            (
                Dialect::Postgres,
                "CREATE RULE r AS ON INSERT TO t DO ALSO (INSERT INTO a VALUES (1); INSERT INTO b VALUES (2)); SELECT 1",
                &["CREATE RULE r AS ON INSERT TO t DO ALSO (INSERT INTO a VALUES (1); INSERT INTO b VALUES (2))", "SELECT 1"],
            ),
            (Dialect::Mysql, "select (1; select 2)", &["select (1", "select 2)"]),
        ];
        for (d, text, want) in cases {
            assert_eq!(&sqls(*d, text), want, "{d:?}: {text}");
        }
    }

    /// Ctrl+Enter in an MSSQL routine sends the routine up to its `GO`.
    #[test]
    fn mssql_routines_run_to_their_go() {
        let text = "CREATE PROCEDURE dbo.archive AS\nINSERT INTO a SELECT * FROM b WHERE done=1;\nDELETE FROM b WHERE done=1;\nGO\nSELECT 1; SELECT 2\nGO\ncreate or alter view v as select 1;\n";
        let at = |c: usize| statement_at(Dialect::Mssql, text, c).map(|r| &text[r]);
        let whole = "CREATE PROCEDURE dbo.archive AS\nINSERT INTO a SELECT * FROM b WHERE done=1;\nDELETE FROM b WHERE done=1;";
        assert_eq!(at(0), Some(whole));
        assert_eq!(at(text.find("DELETE").unwrap()), Some(whole));
        assert_eq!(at(text.find("SELECT 1").unwrap()), Some("SELECT 1;"));
        assert_eq!(at(text.find("SELECT 2").unwrap()), Some("SELECT 2"));
        assert_eq!(at(text.len()), Some("create or alter view v as select 1;"));
        // Elsewhere a statement is still one statement.
        assert_eq!(statement_at(Dialect::Postgres, "create view v as select 1; select 2", 0).map(|r| r.end), Some(25));
    }

    /// B35: Ctrl+Enter in a T-SQL `BEGIN … END` block sends the whole `IF` or `WHILE`.
    #[test]
    fn mssql_blocks_run_whole() {
        let text = "SELECT 0;\nIF @x = 1\nBEGIN\n UPDATE a SET n = 1;\n UPDATE b SET n = 2;\nEND\nELSE BEGIN TRY\n UPDATE c SET n = 3;\nEND TRY\nBEGIN CATCH\n SELECT CASE WHEN 1 = 1 THEN 1 END;\nEND CATCH;\nBEGIN TRAN;\nUPDATE d SET n = 4;\nCOMMIT;\nGO\nWHILE 1 = 1\nBEGIN\n BREAK;\n";
        let at = |w: &str| statement_at(Dialect::Mssql, text, text.find(w).unwrap()).map(|r| &text[r]);
        let whole = &text[text.find("IF @x").unwrap()..text.find("\nBEGIN TRAN").unwrap()];
        for w in ["IF @x", "UPDATE a", "UPDATE b", "UPDATE c", "SELECT CASE", "END CATCH"] {
            assert_eq!(at(w), Some(whole), "cursor on {w}");
        }
        // Outside the block a statement is one statement, a transaction's BEGIN opens nothing.
        assert_eq!(at("SELECT 0"), Some("SELECT 0;"));
        assert_eq!(at("BEGIN TRAN"), Some("BEGIN TRAN;"));
        assert_eq!(at("UPDATE d"), Some("UPDATE d SET n = 4;"));
        // A block still being typed reaches to the end of its batch.
        assert_eq!(at("BREAK"), Some("WHILE 1 = 1\nBEGIN\n BREAK;"));
        // The report's input.
        let text = "IF @x = 1\nBEGIN\n UPDATE a SET n = 1;\n UPDATE b SET n = 2;\nEND";
        assert_eq!(statement_at(Dialect::Mssql, text, 0).map(|r| &text[r]), Some(text));
    }

    /// R2: a statement next to a block, in the same piece because it has no `;`, is not sent
    /// with the block, and the block is not sent with it.
    #[test]
    fn mssql_block_range_stops_at_the_block() {
        let check = |text: &str, cases: &[(&str, &str)]| {
            for (on, want) in cases {
                let got = statement_at(Dialect::Mssql, text, text.find(on).unwrap()).map(|r| &text[r]);
                assert_eq!(got, Some(*want), "cursor on {on:?} in {text:?}");
            }
        };
        // The report's input, and the same with the SELECT before the block.
        let block = "IF @x = 1\nBEGIN\n UPDATE a SET n = 1;\nEND";
        let text = "IF @x = 1\nBEGIN\n UPDATE a SET n = 1;\nEND\nSELECT * FROM a;";
        check(text, &[("IF", block), ("BEGIN", block), ("UPDATE", block), ("END", block), ("SELECT", "SELECT * FROM a;")]);
        assert_eq!(statement_at(Dialect::Mssql, text, text.len()).map(|r| &text[r]), Some("SELECT * FROM a;"));
        assert_eq!(statement_at(Dialect::Mssql, text, text.find("\nSELECT").unwrap()).map(|r| &text[r]), Some(block));
        let text = "SELECT * FROM a\nIF @x = 1\nBEGIN\n UPDATE a SET n = 1;\nEND;\n";
        let block = "IF @x = 1\nBEGIN\n UPDATE a SET n = 1;\nEND;";
        check(text, &[("SELECT", "SELECT * FROM a"), ("IF", block), ("UPDATE", block), ("END", block)]);
        assert_eq!(statement_at(Dialect::Mssql, text, text.len()).map(|r| &text[r]), Some(block));
        // Both sides at once, with TRY … CATCH and an ELSE.
        let text = "SELECT 0\nIF @x = 1 BEGIN TRY\n UPDATE a SET n = 1;\nEND TRY\nBEGIN CATCH\n SELECT 1;\nEND CATCH\nELSE\n UPDATE b SET n = 2;\nSELECT 9;";
        let block = &text[text.find("IF").unwrap()..text.find("\nSELECT 9").unwrap()];
        check(
            text,
            &[
                ("SELECT 0", "SELECT 0"),
                ("IF", block),
                ("UPDATE a", block),
                ("BEGIN CATCH", block),
                ("SELECT 1", block),
                ("ELSE", block),
                ("UPDATE b", block),
                ("SELECT 9", "SELECT 9;"),
            ],
        );
        // `IF EXISTS` of a DROP opens nothing, and the DROP is a statement of its own.
        let text = "DROP TABLE IF EXISTS t\nSELECT 1;";
        check(text, &[("SELECT", "SELECT 1;"), ("EXISTS", "DROP TABLE IF EXISTS t")]);
    }

    /// R2: T-SQL statements without `;` between them are sent one at a time, an `IF` or `WHILE`
    /// without `BEGIN` takes one statement as its body, and what goes on in a statement
    /// (`INSERT … SELECT`, `UNION SELECT`, a CTE, `UPDATE … SET`, `ALTER TABLE … ADD`, a
    /// cursor's `FOR SELECT`, `GRANT SELECT`, `MERGE … THEN UPDATE`) stays in it. Every range
    /// was checked with SQL Server 2022 (see `tests/tsql_ranges.rs`).
    #[test]
    fn mssql_statements_without_semicolons_run_one_at_a_time() {
        let check = |text: &str, cases: &[(&str, &str)]| {
            for (on, want) in cases {
                let got = statement_at(Dialect::Mssql, text, text.find(on).unwrap()).map(|r| &text[r]);
                assert_eq!(got, Some(*want), "cursor on {on:?} in {text:?}");
            }
        };
        // The report's inputs.
        let text = "UPDATE a SET n = 1\nSELECT * FROM a";
        check(text, &[("UPDATE", "UPDATE a SET n = 1"), ("SET", "UPDATE a SET n = 1"), ("SELECT", "SELECT * FROM a")]);
        let text = "IF @x=1 INSERT INTO a VALUES (1)\nSELECT * FROM a;";
        check(text, &[("IF", "IF @x=1 INSERT INTO a VALUES (1)"), ("INSERT", "IF @x=1 INSERT INTO a VALUES (1)"), ("SELECT", "SELECT * FROM a;")]);
        let text = "WHILE @i < 3 SET @i += 1\nPRINT @i";
        check(text, &[("WHILE", "WHILE @i < 3 SET @i += 1"), ("PRINT", "PRINT @i")]);
        let text = "IF @x = 1 SELECT 1 ELSE SELECT 2\nSELECT 3";
        check(text, &[("ELSE", "IF @x = 1 SELECT 1 ELSE SELECT 2"), ("SELECT 3", "SELECT 3")]);
        // What goes on in one statement.
        for text in [
            "INSERT INTO a (n)\nSELECT n FROM b\nUNION ALL\nSELECT n FROM c",
            "INSERT INTO a WITH (TABLOCK)\nEXEC dbo.p 1, 'x'",
            "WITH c AS (SELECT 1 AS n), d (n) AS (SELECT n FROM c)\nINSERT INTO a\nSELECT n FROM d",
            "UPDATE a WITH (ROWLOCK)\nSET n = 1\nWHERE n IN (SELECT n FROM b)",
            "ALTER TABLE a WITH CHECK\nADD CONSTRAINT fk FOREIGN KEY (n) REFERENCES b (n) ON DELETE SET NULL ON UPDATE CASCADE",
            "DECLARE c CURSOR LOCAL FOR\nSELECT n FROM a FOR UPDATE OF n",
            "GRANT SELECT, INSERT, UPDATE ON a TO public WITH GRANT OPTION",
            "MERGE a USING b ON a.n = b.n\nWHEN MATCHED THEN UPDATE SET n = b.n\nWHEN NOT MATCHED THEN INSERT (n) VALUES (b.n)\nWHEN NOT MATCHED BY SOURCE THEN DELETE;",
            "SELECT n FROM a ORDER BY n OFFSET 1 ROWS FETCH NEXT 1 ROWS ONLY",
            "EXEC dbo.p @a = 1,\n  @b = DEFAULT,\n  @c = @c OUTPUT",
            "SELECT TOP (1) WITH TIES n FROM a ORDER BY n",
            "ALTER DATABASE CURRENT SET RECOVERY SIMPLE WITH NO_WAIT",
        ] {
            assert_eq!(statement_at(Dialect::Mssql, text, text.len()).map(|r| &text[r]), Some(text), "{text:?}");
            assert_eq!(statement_at(Dialect::Mssql, text, 0).map(|r| &text[r]), Some(text), "{text:?}");
        }
        // And where the next one starts.
        let text = "INSERT INTO a VALUES (1)\nSELECT 1\nINSERT INTO a DEFAULT VALUES\nSELECT 2\nINSERT INTO a SELECT 3\nSELECT 4\nSET NOCOUNT ON\nDELETE FROM a\nDECLARE c CURSOR FOR SELECT n FROM a FOR UPDATE\nOPEN c\nALTER TABLE a ADD m int NULL\nALTER TABLE a DROP COLUMN m\nMERGE a USING b ON a.n = b.n WHEN MATCHED THEN DELETE\nretry:\nSELECT 5 UNION ALL SELECT 6\nDROP TABLE IF EXISTS x\nWITH c AS (SELECT 7 AS n) SELECT n FROM c\nEND CONVERSATION @h\nBEGIN TRAN\nCOMMIT\nALTER LOGIN sa ENABLE\n(SELECT 8)\nMERGE a USING (SELECT 1 AS n) AS s ON a.n = s.n WHEN MATCHED THEN DELETE;";
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let at = text.find(line).unwrap() + 1;
            assert_eq!(statement_at(Dialect::Mssql, text, at).map(|r| &text[r]), Some(*line), "line {i}");
        }
        // A cursor after a statement, on its line, runs it; a comment above one goes with it.
        let text = "SELECT 1 -- one\n-- two\nSELECT 2";
        assert_eq!(statement_at(Dialect::Mssql, text, "SELECT 1 -- one".len()).map(|r| &text[r]), Some("SELECT 1"));
        assert_eq!(statement_at(Dialect::Mssql, text, text.find("two").unwrap()).map(|r| &text[r]), Some("-- two\nSELECT 2"));
        // Also on the text's first line, and after a `GO`; not on the `GO` line.
        let text = "-- one\nSELECT 1\nGO -- two\n-- three\nSELECT 2";
        assert_eq!(statement_at(Dialect::Mssql, text, text.find("SELECT 1").unwrap()).map(|r| &text[r]), Some("-- one\nSELECT 1"));
        assert_eq!(statement_at(Dialect::Mssql, text, text.len()).map(|r| &text[r]), Some("-- three\nSELECT 2"));
        // Run all and the MCP check still send the batch as one.
        let text = "UPDATE a SET n = 1\nSELECT * FROM a";
        assert_eq!(batches(Dialect::Mssql, text), [Batch::whole(0..text.len())]);
    }

    /// R2, the rest: a query in parentheses is a statement of its own only where SQL Server
    /// reads it as one. A function's argument, a join's condition, a column after a `TOP`, and
    /// the query of an `INSERT` or of a common table expression stay in their statement; after
    /// an alias, a cursor, a principal, a procedure or a `SET` option the query starts the next.
    /// A table function takes one after the `FROM` of a statement that reads a table source
    /// (a query, `UPDATE`, `DELETE`), not after that of `FETCH` or `REVOKE`. Checked with SQL
    /// Server 2022 (see `tests/tsql_ranges.rs`).
    #[test]
    fn mssql_queries_in_parentheses_stay_where_they_belong() {
        for text in [
            "SELECT * FROM a JOIN b ON (SELECT 1) = b.n",
            "UPDATE a SET n = 1 FROM a JOIN b WITH (NOLOCK) ON (SELECT 1) = b.n",
            "MERGE a USING b ON (SELECT 1) = b.n WHEN MATCHED THEN DELETE;",
            "SELECT TOP (5) (SELECT 1) AS x FROM a",
            "SELECT TOP 5 (SELECT 1) AS x FROM a",
            "SELECT TOP (1) WITH TIES (SELECT 1) AS x FROM a ORDER BY x",
            "SELECT COALESCE((SELECT 1), 0)",
            "SELECT ISNULL ((SELECT MAX(n) FROM a), 0) AS m",
            "IF ISNULL((SELECT 1), 0) > 0 PRINT 1",
            "SELECT * FROM a CROSS APPLY dbo.f((SELECT 1)) x",
            "SELECT * FROM a OUTER APPLY dbo.f((SELECT 1)) x",
            // A table function after the `FROM` of a query, an `UPDATE` or a `DELETE`, the
            // `USING` of a `MERGE`, and a `JOIN` (2026-11-29).
            "SELECT * FROM dbo.f((SELECT 1)) x",
            "SELECT * FROM dbo.f(((SELECT 1)))",
            "SELECT * FROM STRING_SPLIT((SELECT 'a,b'), ',')",
            "SELECT * FROM a JOIN dbo.f((SELECT 1)) x ON 1 = 1",
            "SELECT * FROM a, dbo.f((SELECT 1)) x",
            "WITH c AS (SELECT 1 AS n) SELECT * FROM c, dbo.f((SELECT 1)) x",
            "(SELECT n FROM a) UNION SELECT n FROM dbo.f((SELECT 1)) x",
            "SELECT n INTO #t FROM dbo.f((SELECT 1)) x",
            "INSERT INTO a (n) SELECT n FROM dbo.f((SELECT 1)) x",
            "UPDATE a SET n = 1 FROM dbo.f((SELECT 1)) x",
            "DELETE a FROM dbo.f((SELECT 1)) x WHERE a.n = 0",
            "DELETE FROM a FROM dbo.f((SELECT 1)) x WHERE a.n = 0",
            "MERGE a USING dbo.f((SELECT 1)) x ON a.n = x.n WHEN MATCHED THEN UPDATE SET n = 1;",
            "IF @x = 1 SELECT * FROM dbo.f((SELECT 1)) x",
            "DECLARE c CURSOR LOCAL FOR SELECT n FROM dbo.f((SELECT 1)) x FOR UPDATE",
            "INSERT INTO a (n) (SELECT 1)",
            "WITH c AS (SELECT 1 AS n) (SELECT n FROM c)",
            "ALTER ASSEMBLY a DROP FILE ALL ADD FILE FROM 0x00 AS 'x'",
            // SQL Server takes several actions of one kind with a `,` between them; `ADD EVENT a
            // ADD EVENT b` without one is no `ALTER EVENT SESSION` it parses.
            "ALTER EVENT SESSION s ON SERVER ADD EVENT sqlserver.error_reported (ACTION (sqlserver.sql_text) WHERE severity > 10), ADD EVENT sqlserver.lock_acquired",
            "CREATE EVENT SESSION s ON SERVER ADD EVENT sqlserver.lock_acquired, ADD EVENT sqlserver.error_reported ADD TARGET package0.ring_buffer",
        ] {
            for at in [0, text.len()] {
                assert_eq!(statement_at(Dialect::Mssql, text, at).map(|r| &text[r]), Some(text), "{text:?}");
            }
        }
        let text = "SET NOCOUNT ON\n(SELECT 1)\nSELECT 1 AS x\n((SELECT 2))\nSELECT NULL\n(SELECT 3)\nFETCH NEXT FROM c\n((SELECT 4))\nREVOKE SELECT ON a FROM public\n((SELECT 8))\nSELECT * FROM a WITH (NOLOCK)\n((SELECT 9))\nEXEC dbo.p\n(SELECT 5)\nINSERT INTO a VALUES (1)\n(SELECT 6)\nSELECT * FROM a JOIN b ON a.n = b.n\nCREATE DATABASE d WITH DB_CHAINING ON\n(SELECT 7)\nALTER ASSEMBLY a ADD FILE FROM 0x00 AS 'y'\nDROP TABLE t";
        for line in text.lines() {
            let at = text.find(line).unwrap() + 1;
            assert_eq!(statement_at(Dialect::Mssql, text, at).map(|r| &text[r]), Some(line), "{line:?}");
        }
    }

    /// B77: after an `=` or a `,` where no expression stands, a name and a query in parentheses
    /// are no function's call, and SQL Server starts a statement at the parenthesis: a
    /// procedure's return status and arguments, an option's value, a list of objects or
    /// principals, an `INSERT … EXEC`'s arguments. Where expressions stand they still are one
    /// (`SET`, `DECLARE`, a query's columns and table sources, an `UPDATE`'s `SET`). Checked
    /// with SQL Server 2022 (see `tests/tsql_ranges.rs`).
    #[test]
    fn mssql_queries_in_parentheses_after_names_that_take_no_arguments() {
        let text = "DROP TABLE dbo.ta, dbo.tb\n(SELECT 1 AS one)\nDECLARE @rc int\nEXEC @rc = dbo.p\n(SELECT 2 AS two)\nEXEC dbo.p @a = x\n(SELECT 3)\nALTER LOGIN rv WITH DEFAULT_DATABASE = master\n(SELECT 4)\nGRANT SELECT ON a TO u, v\n(SELECT 5)\nDENY SELECT ON a TO u, v\n(SELECT 6)\nINSERT INTO a EXEC dbo.p @a = x\n(SELECT 7)\nIF @x = 1 EXEC dbo.p @a = x\n(SELECT 8)";
        for line in text.lines() {
            let at = text.find(line).unwrap() + 1;
            assert_eq!(statement_at(Dialect::Mssql, text, at).map(|r| &text[r]), Some(line), "{line:?}");
        }
        for text in [
            "SET @x = dbo.f((SELECT 1))",
            "DECLARE @x int = dbo.f((SELECT 1)), @y int = dbo.g((SELECT 2))",
            "SELECT n, dbo.f((SELECT 1)) FROM a",
            "SELECT * FROM a, dbo.f((SELECT 1)) x",
            "UPDATE a SET n = dbo.f((SELECT 1)), m = 1",
            "INSERT INTO a (n) SELECT dbo.f((SELECT 1))",
            "PRINT 'a' + dbo.f((SELECT 1))",
        ] {
            assert_eq!(statement_at(Dialect::Mssql, text, text.len()).map(|r| &text[r]), Some(text), "{text:?}");
        }
    }

    /// R8: `IF … ; ELSE …` is one statement, with or without `BEGIN … END` on either side.
    #[test]
    fn mssql_if_else_is_one_unit() {
        for text in [
            "IF @x = 1 UPDATE a SET n = 1; ELSE BEGIN UPDATE b SET n = 2; END",
            "IF @x = 1 UPDATE a SET n = 1; ELSE UPDATE b SET n = 2;",
            "IF @x = 1 BEGIN UPDATE a SET n = 1; END; ELSE UPDATE b SET n = 2;",
            "IF @x = 1 UPDATE a SET n = 1\nELSE UPDATE b SET n = 2;",
            "IF @x = 1 UPDATE a SET n = 1;\nELSE IF @x = 2 UPDATE b SET n = 2;\nELSE UPDATE c SET n = CASE WHEN 1 = 1 THEN 3 ELSE 4 END;",
        ] {
            for on in ["IF", "UPDATE a", "ELSE", "UPDATE b", "n = 2"] {
                let got = statement_at(Dialect::Mssql, text, text.find(on).unwrap()).map(|r| &text[r]);
                assert_eq!(got, Some(text), "cursor on {on:?} in {text:?}");
            }
        }
        let text = "IF @x = 1 BEGIN UPDATE a SET n = 1; END ELSE UPDATE b SET n = 2;\nSELECT 3;";
        let at = |w: &str| statement_at(Dialect::Mssql, text, text.find(w).unwrap()).map(|r| &text[r]);
        assert_eq!(at("UPDATE b"), Some(&text[..text.find("\nSELECT").unwrap()]));
        assert_eq!(at("SELECT 3"), Some("SELECT 3;"));
    }

    /// A T-SQL `MERGE` must end in `;`, also as the last statement sent: batches and what
    /// Ctrl+Enter runs keep the terminator of their last statement.
    #[test]
    fn mssql_ranges_keep_the_last_terminator() {
        let merge = "MERGE t USING s ON t.id = s.id WHEN MATCHED THEN DELETE;";
        let text = format!("SELECT 1;\n{merge}\nGO\nSELECT 2");
        let b = batches(Dialect::Mssql, &text);
        assert_eq!(b.iter().map(|b| &text[b.sql.clone()]).collect::<Vec<_>>(), [&format!("SELECT 1;\n{merge}"), "SELECT 2"]);
        assert_eq!(statement_at(Dialect::Mssql, &text, text.find("MERGE").unwrap()).map(|r| &text[r]), Some(merge));
        let routine = format!("CREATE PROCEDURE p AS\n{merge}\nGO\n");
        assert_eq!(statement_at(Dialect::Mssql, &routine, 0).map(|r| &routine[r]), Some(&routine[..routine.find("\nGO").unwrap()]));
        let block = format!("IF @x = 1 {merge}");
        assert_eq!(statement_at(Dialect::Mssql, &block, 0).map(|r| &block[r]), Some(block.as_str()));
        // Elsewhere a batch is one statement, without its terminator.
        assert_eq!(batches(Dialect::Postgres, "select 1;"), [Batch::whole(0..8)]);
    }

    /// B34: SQLite splits `EXPLAIN [QUERY PLAN] CREATE TRIGGER` as the trigger it explains.
    #[test]
    fn sqlite_explain_of_a_trigger_is_one_statement() {
        for text in [
            "EXPLAIN CREATE TRIGGER tr AFTER INSERT ON a BEGIN SELECT 1; END; SELECT 2",
            "explain query plan create temp trigger tr after insert on a begin select 1; end; SELECT 2",
        ] {
            let got = sqls(Dialect::Sqlite, text);
            assert_eq!(got.len(), 2, "{got:?}");
            assert!(got[0].to_ascii_uppercase().ends_with("SELECT 1; END") && got[1] == "SELECT 2", "{got:?}");
        }
    }

    /// B21: a column named `delimiter` at the start of a line inside a MySQL statement.
    #[test]
    fn mysql_delimiter_column_is_not_a_command() {
        let text = "UPDATE import_settings SET\n  delimiter = ';';\nDELETE FROM jobs WHERE done = 1 AND id = 5;";
        assert_eq!(statement_at(Dialect::Mysql, text, text.find("DELETE").unwrap()).map(|r| &text[r]), Some("DELETE FROM jobs WHERE done = 1 AND id = 5"));
        assert_eq!(sqls(Dialect::Mysql, text), ["UPDATE import_settings SET\n  delimiter = ';'", "DELETE FROM jobs WHERE done = 1 AND id = 5"]);
    }

    #[test]
    fn pieces_cover_the_text() {
        let text = "  select 1 ; \n-- c\nselect 2\ngo 3\n\nselect 3";
        let pieces = split(Dialect::Mssql, text);
        let joined: String = pieces.iter().map(|p| &text[p.range.clone()]).collect();
        assert_eq!(joined, text);
        assert!(pieces.iter().any(|p| p.kind == PieceKind::BatchSeparator { repeat: 3 }));
    }

    #[test]
    fn mssql_batches_group_until_go() {
        let text = "declare @x int = 1;\nselect @x\nGO 5\nselect 2;\nselect 3";
        let b = batches(Dialect::Mssql, text);
        assert_eq!(b.len(), 2);
        assert_eq!(&text[b[0].sql.clone()], "declare @x int = 1;\nselect @x");
        assert_eq!(b[0].repeat, 5);
        assert_eq!(&text[b[1].sql.clone()], "select 2;\nselect 3");
        assert_eq!(b[1].repeat, 1);
        assert_eq!(batches(Dialect::Postgres, "select 1; select 2").len(), 2);
    }

    /// Ctrl+Enter takes the same statement in every dialect. In SQL Server two statements
    /// written without `;` between them are one piece, and a cursor between them chose the one
    /// before; elsewhere, with the `;`, the rule between pieces chose. Now both follow that rule:
    /// the statement the cursor is in or right after on its line, else the one that starts later
    /// on its line, else the nearest one before, else the first one after. `|` is the cursor, and
    /// `;` stands where the other dialects need one; SQL Server runs each text without it too.
    #[test]
    fn every_dialect_chooses_alike_between_statements() {
        let (update, delete) = ("UPDATE a SET x = 1", "DELETE FROM b");
        let cases: &[(&str, &str)] = &[
            // In the indentation before a statement, and at the start of its line.
            ("UPDATE a SET x = 1;\n  |  DELETE FROM b", delete),
            ("UPDATE a SET x = 1;\n|    DELETE FROM b", delete),
            ("UPDATE a SET x = 1;\n\n  |  DELETE FROM b", delete),
            ("UPDATE a SET x = 1;\n  |  -- then\n  DELETE FROM b", delete),
            // Right after a statement, and later on its line.
            ("UPDATE a SET x = 1;|\n    DELETE FROM b", update),
            ("UPDATE a SET x = 1;  |\n    DELETE FROM b", update),
            ("UPDATE a SET x = 1; |  DELETE FROM b", update),
            // On a blank line between two: the one before.
            ("UPDATE a SET x = 1;\n|\n    DELETE FROM b", update),
            ("UPDATE a SET x = 1;\n  |\n    DELETE FROM b", update),
            // Before the first and after the last.
            ("  |  UPDATE a SET x = 1;\nDELETE FROM b", update),
            ("|\n\nUPDATE a SET x = 1;\nDELETE FROM b", update),
            ("UPDATE a SET x = 1;\nDELETE FROM b;\n\n  |", delete),
        ];
        for (marked, want) in cases {
            let dialects = [(Dialect::Postgres, true), (Dialect::Mysql, true), (Dialect::Sqlite, true), (Dialect::Mssql, true), (Dialect::Mssql, false)];
            for (d, semicolons) in dialects {
                let marked = if semicolons { marked.to_string() } else { marked.replace(';', "") };
                let (text, cursor) = (marked.replace('|', ""), marked.find('|').unwrap());
                let got = statement_at(d, &text, cursor).map(|r| text[r].trim_end_matches(';').to_string());
                assert!(got.as_deref().is_some_and(|g| g.ends_with(want)), "{d:?}, cursor at | in {marked:?}: {got:?}, not {want:?}");
            }
        }
    }

    #[test]
    fn statement_under_the_cursor() {
        let text = "select 1;\nselect 2;  \n\n\nselect 3\n  from t;";
        let at = |c: usize| statement_at(Dialect::Postgres, text, c).map(|r| &text[r]);
        let cases: &[(usize, &str)] = &[
            (0, "select 1"),
            (9, "select 1"),
            (10, "select 2"),
            (21, "select 2"),
            (22, "select 2"),
            (23, "select 2"),
            (24, "select 3\n  from t"),
            (25, "select 3\n  from t"),
            (text.len(), "select 3\n  from t"),
        ];
        for (c, want) in cases {
            assert_eq!(at(*c), Some(*want), "cursor {c}");
        }
        assert_eq!(statement_at(Dialect::Postgres, "  -- nothing", 3), None);
        assert_eq!(statement_at(Dialect::Postgres, "\n\nselect 1", 0).map(|r| r.start), Some(2));
    }
}
