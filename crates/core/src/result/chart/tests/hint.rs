//! Which comment lines a SQL statement's chart hint stands on, and where writing one puts it.

use std::ops::Range;

use super::*;
use crate::sql::{Dialect, PieceKind, Script, TokenKind, split};

/// The visualization each statement of `text` reads from its hint, as a run reads it: the
/// statements as the splitter cuts them.
fn hints_read(engine: Engine, text: &str) -> Vec<Option<String>> {
    split(engine.sql_dialect().expect("a SQL engine"), text)
        .iter()
        .filter(|p| p.kind == PieceKind::Statement && !text[p.sql.clone()].trim().is_empty())
        .map(|p| Render::for_statement(engine, text, p.sql.clone()).map(|r| r.visualization))
        .collect()
}

/// `text` with a hint for `visualization` written for its statement `n`, as "Write the chart
/// into the query" writes it.
fn write_hint(engine: Engine, text: &str, n: usize, visualization: &str) -> String {
    let pieces: Vec<_> = split(engine.sql_dialect().expect("a SQL engine"), text).into_iter().filter(|p| p.kind == PieceKind::Statement).collect();
    let render = Render { visualization: visualization.into(), ..Render::default() };
    let (place, insert) = render.write_into(engine, text, pieces[n].sql.clone()).expect("a SQL engine");
    format!("{}{insert}{}", &text[..place.start], &text[place.end..])
}

fn bar() -> Option<String> {
    Some("barchart".into())
}

/// A hint comment on the line between two statements is the first one's (it stands right after
/// it), not the second's too, though the splitter gives the second its leading comments; after a
/// blank line, a `GO` or on the line of the next statement, it is the next one's. "Write the chart
/// into the query" puts a statement's hint where only that statement reads it.
#[test]
fn a_hint_between_two_statements_is_read_by_one() {
    let pg = Engine::Postgres;
    assert_eq!(hints_read(pg, "select region, n from a;\n-- render barchart\nselect ts, v from b;"), [bar(), None]);
    assert_eq!(hints_read(pg, "select region, n from a;\n\n-- render barchart\nselect ts, v from b;"), [None, bar()]);
    assert_eq!(hints_read(pg, "select region, n from a; -- note\n-- render barchart\nselect ts, v from b;"), [bar(), None]);
    assert_eq!(hints_read(pg, "select region, n from a; select ts, v from b;\n-- render barchart"), [None, bar()]);
    assert_eq!(hints_read(pg, "-- render barchart\nselect region, n from a;\n\nselect ts, v from b;"), [bar(), None]);
    assert_eq!(hints_read(Engine::Mssql, "select region, n from a\nGO\n-- render barchart\nselect ts, v from b"), [None, bar()]);

    // Written for the first, then the second: each reads its own.
    let text = "select region, n from a;\nselect ts, v from b;";
    let one = write_hint(pg, text, 0, "barchart");
    assert_eq!(one, "select region, n from a;\n-- render barchart\nselect ts, v from b;");
    assert_eq!(hints_read(pg, &one), [bar(), None]);
    let both = write_hint(pg, &one, 1, "piechart");
    assert_eq!(both, "select region, n from a;\n-- render barchart\nselect ts, v from b;\n-- render piechart");
    assert_eq!(hints_read(pg, &both), [bar(), Some("piechart".into())]);
    // Written again, each replaces its own.
    let again = write_hint(pg, &both, 1, "linechart");
    assert_eq!(hints_read(pg, &again), [bar(), Some("linechart".into())]);
    let again = write_hint(pg, &again, 0, "columnchart");
    assert_eq!(hints_read(pg, &again), [Some("columnchart".into()), Some("linechart".into())]);

    // The next statement goes on on the same line: the line is broken after this one's `;`.
    let shared = write_hint(pg, "select region, n from a; select ts, v from b;", 0, "barchart");
    assert_eq!(shared, "select region, n from a;\n-- render barchart\nselect ts, v from b;");
    assert_eq!(hints_read(pg, &shared), [bar(), None]);
    // KQL asks with `| render`, which the service reads.
    let kql = Render { visualization: "barchart".into(), ..Render::default() };
    assert_eq!(kql.write_into(Engine::AzureLogs, "T | take 5", 0..10), None);
    assert_eq!(Render::for_statement(Engine::AzureLogs, "T\n// render barchart", 0..1), None);
}

/// A line is a comment line as the dialect's lexer reads it, not by how it starts: `#` starts a
/// comment in MySQL only, so in SQL Server a line `#report 2026` (a call of a temporary
/// procedure) and in PostgreSQL a line `# …` (an operator) start the next statement, and the
/// hint after them is that one's. They were taken as comment lines, which gave the hint to the
/// statement before.
#[test]
fn a_hash_line_is_a_comment_in_mysql_only() {
    assert_eq!(hints_read(Engine::Mssql, "SELECT region, n FROM a;\n#report 2026\n-- render barchart"), [None, bar()]);
    assert_eq!(hints_read(Engine::Postgres, "select region, n from a;\n# from the nightly job\n-- render barchart"), [None, bar()]);
    assert_eq!(hints_read(Engine::Sqlite, "select region, n from a;\n# from the nightly job\n-- render barchart"), [None, bar()]);
    // In MySQL both lines are comments, and the first statement's.
    assert_eq!(hints_read(Engine::Mysql, "select region, n from a;\n# from the nightly job\n-- render barchart"), [bar()]);
    // Written for the first statement, the hint goes right after it, before the next one's line.
    let text = "SELECT region, n FROM a;\n#report 2026";
    let written = write_hint(Engine::Mssql, text, 0, "barchart");
    assert_eq!(written, "SELECT region, n FROM a;\n-- render barchart\n#report 2026");
    assert_eq!(hints_read(Engine::Mssql, &written), [bar(), None]);
}

/// Where else the lexer reads the lines after a statement otherwise than their first
/// characters did: MySQL's `--` wants a blank after it (`--x` is code); a `/* */` over several
/// lines is comment lines, as a hint it may be; an executable comment (`/*!40101 SET … */`) is a
/// statement; and a comment beside the next statement's code on the statement's last line does
/// not hide that code.
#[test]
fn comment_lines_are_the_lexers() {
    assert_eq!(hints_read(Engine::Mysql, "select region, n from a;\n--x\n-- render barchart"), [None, bar()]);
    assert_eq!(hints_read(Engine::Postgres, "select region, n from a;\n--x\n-- render barchart"), [bar()]);
    let spanning = "select region, n from a;\n/* render barchart\n   with (title='Regions') */\nselect ts, v from b;";
    assert_eq!(hints_read(Engine::Postgres, spanning), [bar(), None]);
    assert_eq!(hints_read(Engine::Mysql, "select region, n from a;\n/*!40101 SET NAMES utf8 */\n-- render barchart"), [None, bar()]);
    assert_eq!(hints_read(Engine::Postgres, "select region, n from a; /* note */ select ts, v from b\n-- render barchart"), [None, bar()]);

    // A hint over several lines is replaced whole.
    let written = write_hint(Engine::Postgres, spanning, 0, "piechart");
    assert_eq!(written, "select region, n from a;\n-- render piechart\nselect ts, v from b;");
    // A `-- render` line inside a string is no hint, and is not where a hint is written.
    let text = "select region, n, '\n-- render piechart\n' as note from a;";
    assert_eq!(hints_read(Engine::Postgres, text), [None]);
    let written = write_hint(Engine::Postgres, text, 0, "barchart");
    assert_eq!(written, format!("{text}\n-- render barchart"));
    assert_eq!(hints_read(Engine::Postgres, &written), [bar()]);
}

/// Review finding 2: a `/* */` over several lines that ends beside the next statement's code is
/// that statement's, not comment lines of the statement before. It was taken as such up to its
/// line break, so the second statement read its hint from the middle of the comment, where
/// `'t */` opened a string that swallowed the hint after it.
#[test]
fn a_block_comment_that_ends_beside_code_is_the_next_statements() {
    let pg = Engine::Postgres;
    let text = "select region, n from a;\n    /* don\n    't */ select ts, v from b;\n-- render piechart";
    assert_eq!(hints_read(pg, text), [None, Some("piechart".into())]);
    let written = write_hint(pg, text, 0, "barchart");
    assert_eq!(written, "select region, n from a;\n-- render barchart\n    /* don\n    't */ select ts, v from b;\n-- render piechart");
    assert_eq!(hints_read(pg, &written), [bar(), Some("piechart".into())]);

    // One that opens on the statement's last line: the next statement goes on on that line, so
    // the line is broken after the `;`. The hint went inside the comment.
    let text = "select region, n from a; /* about\n the next */ select ts, v from b;";
    let written = write_hint(pg, text, 0, "barchart");
    assert_eq!(written, "select region, n from a;\n-- render barchart\n/* about\n the next */ select ts, v from b;");
    assert_eq!(hints_read(pg, &written), [bar(), None]);
    // One that opens there and closes on a line of its own is the statement's: the hint goes
    // after it, not inside it.
    let text = "select region, n from a; /* about\n this one */\nselect ts, v from b;";
    let written = write_hint(pg, text, 0, "barchart");
    assert_eq!(written, "select region, n from a; /* about\n this one */\n-- render barchart\nselect ts, v from b;");
    assert_eq!(hints_read(pg, &written), [bar(), None]);
}

/// Review finding 3: a hint is read and written from the same tokens. `GO -- render barchart`
/// is a comment beside the separator, no line of its own: no hint, for "Write the chart into
/// the query" as for a run. A run read it (the statement after it, cut out, started with it),
/// and writing added a second one.
#[test]
fn a_comment_beside_go_is_no_hint() {
    let ms = Engine::Mssql;
    let text = "select 1\nGO -- render barchart\nselect 2";
    assert_eq!(hints_read(ms, text), [None, None]);
    let written = write_hint(ms, text, 1, "piechart");
    assert_eq!(written, "select 1\nGO -- render barchart\nselect 2\n-- render piechart");
    assert_eq!(hints_read(ms, &written), [None, Some("piechart".into())]);

    // A comment the statement ends with, beside the next statement: no line of its own either.
    // It was read as one where the statement was cut out, and writing put a `--` comment in its
    // place, which took the `;` and the next statement into it.
    let pg = Engine::Postgres;
    let text = "select region, n from a\n/* render barchart */; select ts, v from b";
    assert_eq!(hints_read(pg, text), [None, None]);
    let written = write_hint(pg, text, 0, "piechart");
    assert_eq!(written, "select region, n from a\n/* render barchart */;\n-- render piechart\nselect ts, v from b");
    assert_eq!(hints_read(pg, &written), [Some("piechart".into()), None]);
}

/// Review finding 4: the mysql client's `\g` and `\G` end a statement as `;` does. They were
/// read as code, so the hint after the first statement was nobody's, and writing one for it
/// broke the line before the `\g`, which then ended nothing.
#[test]
fn backslash_g_ends_a_statement_as_a_semicolon_does() {
    let my = Engine::Mysql;
    assert_eq!(hints_read(my, "SELECT region, n FROM a\\g\n-- render barchart\nSELECT ts, v FROM b\\g"), [bar(), None]);
    assert_eq!(hints_read(my, "SELECT region, n FROM a\\G\n-- render barchart\nSELECT ts, v FROM b\\G"), [bar(), None]);
    let written = write_hint(my, "SELECT region, n FROM a\\g SELECT ts, v FROM b\\g", 0, "barchart");
    assert_eq!(written, "SELECT region, n FROM a\\g\n-- render barchart\nSELECT ts, v FROM b\\g");
    assert_eq!(hints_read(my, &written), [bar(), None]);
    // A client command inside the statement's line is no code either (`\W` switches warnings).
    assert_eq!(hints_read(my, "SELECT region, n FROM a \\W;\n-- render barchart\nSELECT ts, v FROM b;"), [bar(), None]);
    // A delimiter that `DELIMITER` set stays with its statement too.
    let text = "DELIMITER //\nSELECT region, n FROM a// SELECT ts, v FROM b//";
    let written = write_hint(my, text, 0, "barchart");
    assert_eq!(written, "DELIMITER //\nSELECT region, n FROM a//\n-- render barchart\nSELECT ts, v FROM b//");
    assert_eq!(hints_read(my, &written), [bar(), None]);
}

/// Review finding 5: a MySQL executable comment over several lines is code, its opening line
/// too, so the comment lines inside it are the statement's it is. The opening, a comment token
/// alone on its line, counted as a comment line of the statement before.
#[test]
fn an_executable_comment_over_lines_is_code() {
    let text = "select region, n from a;\n    /*!40101\n    -- render barchart\nSET NAMES utf8 */";
    assert_eq!(hints_read(Engine::Mysql, text), [None, bar()]);
    // Elsewhere `/*!` opens a plain comment.
    let text = "select region, n from a;\n/*!40101\n-- render barchart */\nselect ts, v from b;";
    assert_eq!(hints_read(Engine::Postgres, text), [None, None]);
    let text = "select region, n from a;\n/*!40101 */\n-- render barchart\nselect ts, v from b;";
    assert_eq!(hints_read(Engine::Postgres, text), [bar(), None]);
}

/// The hint of the statement Ctrl+Enter runs at `cursor` (its range as the run gives it).
fn hint_at(engine: Engine, text: &str, cursor: usize) -> Option<String> {
    let range = crate::sql::statement_at(engine.sql_dialect().expect("a SQL engine"), text, cursor).expect("a statement");
    Render::for_statement(engine, text, range).map(|r| r.visualization)
}

/// A batch separator is read from the lexer's tokens, in the dialect that has it: the comment
/// lines after `GO` (with a count or a comment), `DELIMITER` and `\d` are the next statement's.
/// The words were matched on the line before the statement: `GO -- note` and `\d //` were no
/// separators, so the hint after them was nobody's, and `delimiter ;` was one in every dialect,
/// so both statements read the hint after it.
#[test]
fn separators_are_the_lexers() {
    let ms = Engine::Mssql;
    for go in ["GO", "GO 2", "GO -- note", "GO 2 -- note", "go\t3"] {
        let text = format!("select region, n from a\n{go}\n-- render barchart\nselect ts, v from b");
        assert_eq!(hints_read(ms, &text), [None, bar()], "{text:?}");
        // Ctrl+Enter's statement leaves out the comment on the `GO` line.
        assert_eq!(hint_at(ms, &text, text.len()), bar(), "{text:?}");
    }
    let my = Engine::Mysql;
    assert_eq!(hints_read(my, "select region, n from a;\nDELIMITER //\n-- render barchart\nselect ts, v from b//"), [None, bar()]);
    assert_eq!(hints_read(my, "select region, n from a;\n\\d //\n-- render barchart\nselect ts, v from b//"), [None, bar()]);
    // Elsewhere they are words of the statement.
    assert_eq!(hints_read(Engine::Postgres, "select 1 as\ndelimiter ;\n-- render barchart\nselect 2;"), [bar(), None]);
    assert_eq!(hints_read(Engine::Mssql, "select 1 as\ndelimiter ;\n-- render barchart\nselect 2;"), [bar(), None]);
}

/// Where T-SQL statements without `;` go on on one line, the line is broken between them, with
/// no blank left at the end of the first.
#[test]
fn a_tsql_line_is_broken_without_a_trailing_blank() {
    let render = Render { visualization: "barchart".into(), ..Render::default() };
    let text = "SELECT 1 SELECT 2";
    let (place, insert) = render.write_into(Engine::Mssql, text, 0..8).expect("a SQL engine");
    assert_eq!(format!("{}{insert}{}", &text[..place.start], &text[place.end..]), "SELECT 1\n-- render barchart\nSELECT 2");
}

/// A small xorshift generator, so the check needs no dependency and is reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// What random texts are made of: what makes lines, comments and statements hard to tell.
const PIECES: &[&str] = &[
    "select a",
    " from t",
    " ",
    "\t",
    "\n",
    "\n\n",
    "\r\n",
    "\r",
    ";",
    "'",
    "\"",
    "`",
    "[",
    "]",
    "(",
    "--",
    "-- ",
    "--x",
    "#",
    "/*",
    "*/",
    "/*!40101",
    "/*M!1",
    "$$",
    "$a$",
    "//",
    "\\",
    "\\g",
    "\\G",
    "\\W",
    "\\u db",
    "\\d //",
    "GO",
    "\nGO\n",
    "\ngo 2 -- x\n",
    "\nDELIMITER //\n",
    "\nDELIMITER ;\n",
    "-- render barchart",
    "\n-- render piechart\n",
    "/* render linechart */",
    "# render areachart",
    "\n/* render timechart\n with (title='x') */\n",
    "N'",
    "E'",
    "ä",
    "€",
    "😀",
    "\u{feff}",
    "\u{a0}",
    "+",
    ";;",
    "\\c",
    "status;",
    "source x.sql",
    "\nuse db",
    "\nDELIMITER ;;\n",
];

fn random_text(rng: &mut Rng) -> String {
    (0..rng.below(30)).map(|_| PIECES[rng.below(PIECES.len())]).collect()
}

/// What of `text` runs: the kinds of its pieces but the empty ones, and its code, token by
/// token (SQL Server's statements are cut from it, and a mysql client command is its words).
fn what_runs(dialect: Dialect, text: &str) -> (Vec<PieceKind>, Vec<(TokenKind, &str)>) {
    let script = Script::new(dialect, text);
    let kinds = script.pieces().iter().map(|p| p.kind).filter(|k| *k != PieceKind::Empty).collect();
    (kinds, script.code().iter().map(|t| (t.kind, t.text(text))).collect())
}

/// The ranges the app reads a hint with and writes one for in `text`: each batch "run all"
/// sends (a statement, or in SQL Server what lies between `GO` lines), each statement of a
/// batch of reads (in SQL Server the app tells their results apart), and the statement
/// Ctrl+Enter runs from the start of each (in SQL Server with its `;`).
fn caller_ranges(engine: Engine, text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for b in crate::query::batches(engine, text).into_iter().filter(|b| b.command.is_none()) {
        let parts = crate::query::statements_if_all_read(engine, &text[b.sql.clone()]).unwrap_or_default();
        out.extend(parts.into_iter().map(|p| b.sql.start + p.start..b.sql.start + p.end));
        out.push(b.sql);
    }
    for s in Script::new(engine.sql_dialect().expect("a SQL engine"), text).statements() {
        out.extend(crate::query::statement_at(engine, text, s.range().start));
    }
    out.sort_by_key(|r| (r.start, r.end));
    out.dedup();
    out
}

/// `text` with `place` replaced by `insert`, which writing `render` gave: what it replaces lies in
/// the text, the comment it writes is a comment of its own (in no string or comment), and what
/// runs is what ran (no word moved to a line's start is read as the client's now).
fn written_cleanly(engine: Engine, text: &str, place: &Range<usize>, insert: &str, render: &Render) -> String {
    let dialect = engine.sql_dialect().expect("a SQL engine");
    assert!(place.start <= place.end && text.get(place.clone()).is_some(), "{engine:?} {text:?}: {place:?}");
    let written = format!("{}{insert}{}", &text[..place.start], &text[place.end..]);
    let comment = render.to_comment();
    let at = place.start + insert.find(&comment).expect("the comment is written");
    let own = crate::sql::tokenize(dialect, &written).iter().any(|t| t.kind == TokenKind::LineComment && t.start == at && t.end == at + comment.len());
    assert!(own, "{engine:?} {text:?}: the comment is no comment of its own in {written:?}");
    assert_eq!(what_runs(dialect, &written), what_runs(dialect, text), "{engine:?} {text:?}: {written:?}");
    written
}

/// Reading and writing a hint never panics, in any engine, for any range (reversed, past the
/// end, inside a character); whatever writing does, it replaces what lies in the text, puts its
/// comment in no string or comment, and leaves what runs as it was ([`written_cleanly`]). For
/// the ranges the app reads and writes with ([`caller_ranges`]), writing replaces the hint a
/// run reads, else only blanks, and the statement reads the hint written back; it writes
/// nothing only where no hint is read. And among the statements as the splitter cuts them, the
/// batches "run all" sends and SQL Server's statements, a hint is read by one at most.
#[test]
fn reading_and_writing_hints_never_panic() {
    let engines = [Engine::Postgres, Engine::Mssql, Engine::Mysql, Engine::Sqlite, Engine::AzureLogs];
    let render = Render { visualization: "barchart".into(), ..Render::default() };
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for _ in 0..3000 {
        let text = random_text(&mut rng);
        for engine in engines {
            for _ in 0..4 {
                let range = rng.below(text.len() + 4)..rng.below(text.len() + 4);
                Render::for_statement(engine, &text, range.clone());
                if let Some((place, insert)) = render.write_into(engine, &text, range.clone()) {
                    written_cleanly(engine, &text, &place, &insert, &render);
                }
            }
            let Some(dialect) = engine.sql_dialect() else { continue };
            for r in caller_ranges(engine, &text) {
                let read = Render::for_statement(engine, &text, r.clone());
                let Some((place, insert)) = render.write_into(engine, &text, r.clone()) else {
                    assert_eq!(read, None, "{engine:?} {text:?} {r:?}: the hint read is not replaced");
                    continue;
                };
                let replaced = &text[place.clone()];
                match &read {
                    Some(_) => assert_eq!(Render::from_sql(engine, replaced), read, "{engine:?} {text:?} {r:?}"),
                    None => assert!(replaced.trim().is_empty(), "{engine:?} {text:?} {r:?}: {place:?}"),
                }
                let written = written_cleanly(engine, &text, &place, &insert, &render);
                // The statement where it is now: what was written inside it moves its end.
                let end = if r.end <= place.start {
                    r.end
                } else if r.end >= place.end {
                    r.end - place.len() + insert.len()
                } else {
                    place.start + insert.len()
                };
                let back = Render::for_statement(engine, &written, r.start..end).map(|r| r.visualization);
                assert_eq!(back, bar(), "{engine:?} {text:?} {r:?}: {written:?}");
            }
            let script = Script::new(dialect, &text);
            let pieces: Vec<_> = script.pieces().iter().filter(|p| p.kind == PieceKind::Statement).map(|p| p.sql.clone()).collect();
            let batches: Vec<_> = crate::query::batches(engine, &text).into_iter().filter(|b| b.command.is_none()).map(|b| b.sql).collect();
            let statements: Vec<_> = script.statements().map(|s| s.range()).collect();
            for family in [pieces, batches, statements] {
                let mut read: Vec<usize> = Vec::new();
                for r in family {
                    if Render::for_statement(engine, &text, r.clone()).is_some() {
                        let (place, _) = render.write_into(engine, &text, r.clone()).expect("the hint read is replaced");
                        assert!(!read.contains(&place.start), "{engine:?} {text:?} {r:?}: a hint read twice");
                        read.push(place.start);
                    }
                }
            }
        }
    }
}

/// `text` with a hint for `visualization` written at the range `at`, if writing puts one there.
fn written_at(engine: Engine, text: &str, at: Range<usize>, visualization: &str) -> Option<String> {
    let render = Render { visualization: visualization.into(), ..Render::default() };
    let (place, insert) = render.write_into(engine, text, at)?;
    Some(format!("{}{insert}{}", &text[..place.start], &text[place.end..]))
}

/// Under `DELIMITER ;;` (mysqldump's) the terminator is one token, and the line is broken after
/// all of it. A lexer that knew no `DELIMITER` read two `;`, and the line was broken between
/// them.
#[test]
fn a_double_semicolon_delimiter_is_not_split() {
    let written = write_hint(Engine::Mysql, "DELIMITER ;;\nSELECT 1;; SELECT 2;;", 0, "barchart");
    assert_eq!(written, "DELIMITER ;;\nSELECT 1;;\n-- render barchart\nSELECT 2;;");
    assert_eq!(hints_read(Engine::Mysql, &written), [bar(), None]);
}

/// A `GO` line inside a string or a block comment is no separator: the hint after the `;` that
/// ends the statement is that statement's only. The line before the second statement was lexed
/// on its own, where it read as `GO` with a comment, so both statements read the hint, and
/// writing for the second replaced the first one's.
#[test]
fn a_go_line_inside_a_string_is_no_separator() {
    let ms = Engine::Mssql;
    for text in ["select 1, '\nGO -- ';\n-- render barchart\nselect 2;", "select 1 /*\nGO -- */;\n-- render barchart\nselect 2;"] {
        assert_eq!(hints_read(ms, text), [bar(), None], "{text:?}");
        let written = write_hint(ms, text, 1, "piechart");
        assert_eq!(written, format!("{text}\n-- render piechart"));
        assert_eq!(hints_read(ms, &written), [bar(), Some("piechart".into())], "{text:?}");
    }
}

/// The same with a `delimiter` line inside a MySQL string.
#[test]
fn a_delimiter_line_inside_a_string_is_no_separator() {
    assert_eq!(hints_read(Engine::Mysql, "select 'a\ndelimiter ;';\n-- render barchart\nselect 2;"), [bar(), None]);
}

/// A `DELIMITER ;` line inside a MySQL statement left open is SQL to the client, whose `;` ends
/// that statement: the hint after it is the statement's, not the next one's too.
#[test]
fn a_delimiter_line_in_an_open_statement_is_sql() {
    assert_eq!(hints_read(Engine::Mysql, "SELECT region, n FROM a\nDELIMITER ;\n-- render barchart\nSELECT 2;"), [bar(), None]);
}

/// The terminator a `DELIMITER` set is the lexer's token: what follows it is the next
/// statement's. It was read as operators, and every operator glued to it was taken with it:
/// `//-1` was broken after `//-`, and MySQL's `//--x` after `//--`.
#[test]
fn operators_after_a_set_delimiter_stay_with_the_next_statement() {
    let written = write_hint(Engine::Mysql, "DELIMITER //\nSELECT 1//-1//", 0, "barchart");
    assert_eq!(written, "DELIMITER //\nSELECT 1//\n-- render barchart\n-1//");
    let written = write_hint(Engine::Mysql, "DELIMITER //\nSELECT 1//--x\nFROM t//", 0, "barchart");
    assert_eq!(written, "DELIMITER //\nSELECT 1//\n-- render barchart\n--x\nFROM t//");
    assert_eq!(hints_read(Engine::Mysql, &written), [bar(), None]);
}

/// A SQL Server batch of reads: each statement reads the hint written for it, read with its
/// own range, as the app reads each of the batch's results once it knows which statement made
/// it. The batch as a whole reads its last hint, as a batch whose results the app cannot tell
/// apart does, and writing for it replaces that one.
#[test]
fn a_tsql_batch_reads_the_hint_written_for_each_statement() {
    let ms = Engine::Mssql;
    let text = "SELECT region, n FROM a;\nSELECT ts, v FROM b;";
    let parts = |text: &str| {
        let batch = crate::query::batches(ms, text)[0].sql.clone();
        let parts = crate::query::statements_if_all_read(ms, &text[batch.clone()]).expect("two reads");
        (batch.clone(), parts.into_iter().map(|p| batch.start + p.start..batch.start + p.end).collect::<Vec<_>>())
    };
    let one = written_at(ms, text, parts(text).1[0].clone(), "piechart").expect("written");
    let two = written_at(ms, &one, parts(&one).1[1].clone(), "barchart").expect("written");
    assert_eq!(two, "SELECT region, n FROM a;\n-- render piechart\nSELECT ts, v FROM b;\n-- render barchart");
    let (batch, stmts) = parts(&two);
    let read = |r: Range<usize>| Render::for_statement(ms, &two, r).map(|r| r.visualization);
    assert_eq!(stmts.into_iter().map(read).collect::<Vec<_>>(), [Some("piechart".into()), bar()]);
    assert_eq!(read(batch), bar());
}

/// A range that starts or ends inside a string is no statement's: nothing is written for it
/// (the statement pasted into a literal after its run, where finding it by its text found it).
/// It was taken for a statement, and the line was broken inside the string.
#[test]
fn write_into_never_writes_inside_a_string() {
    let text = "insert into q values ('select region, n from a');";
    let at = text.find("select").unwrap();
    for engine in [Engine::Postgres, Engine::Mysql, Engine::Mssql, Engine::Sqlite] {
        assert_eq!(written_at(engine, text, at..at + "select region, n from a".len(), "barchart"), None, "{engine:?}");
        assert_eq!(Render::for_statement(engine, "select '\n-- render barchart\n';", 8..12), None, "{engine:?}");
    }
}

/// What follows a statement's `;` on its line, an operator, a `,`, a no-break or a zero-width
/// space, is the next statement's code, as the splitter sends it: the comment lines after that
/// line are the next statement's, as after `select 1; select 2`, and it alone reads the hint.
/// The statement's own tail skipped any such token as part of a terminator, while the next
/// one took it for code, so both read it. (Before the rewrite the first one read it, which
/// the token's statement, sent with the hint in it, does not.)
#[test]
fn a_token_after_the_semicolon_gives_the_hint_once() {
    for glued in [" +", ",", "\u{a0}", "\u{200b}"] {
        let text = format!("select region, n from a;{glued}\n-- render barchart\nselect ts, v from b;");
        assert_eq!(hints_read(Engine::Postgres, &text), [None, bar()], "{text:?}");
        // Written for the first, it goes between the `;` and that code.
        let written = write_hint(Engine::Postgres, &text, 0, "piechart");
        assert_eq!(
            written,
            format!("select region, n from a;\n-- render piechart\n{}\n-- render barchart\nselect ts, v from b;", glued.trim_start_matches(' '))
        );
        assert_eq!(hints_read(Engine::Postgres, &written), [Some("piechart".into()), bar()], "{written:?}");
    }
}

/// Breaking a shared line must not put a word at a line's start that the client reads as its
/// own there: `source` runs a file, `use db` ends its statement at the line break, `GO` ends
/// the batch, and `source f.sql\G` without the statement after it is a command line too.
/// Nothing is written then: a comment after the whole line would be the hint of the statement
/// whose code stands last on it. Where the break changes nothing, the line is broken.
#[test]
fn a_broken_line_puts_no_command_word_at_a_line_start() {
    let declined = [
        (Engine::Mysql, "SELECT 1; source x.sql"),
        (Engine::Mysql, "SELECT 1; use db\nSELECT 2"),
        (Engine::Mysql, "SELECT 1; delimiter //\nSELECT 2"),
        (Engine::Mysql, "source f.sql\\G SELECT 2;"),
        (Engine::Mssql, "SELECT 1; GO"),
        (Engine::Mssql, "SELECT 1; go 2"),
    ];
    for (engine, text) in declined {
        assert_eq!(written_at(engine, text, 0..text.find([';', '\\']).unwrap(), "barchart"), None, "{engine:?} {text:?}");
    }
    // The client reads these the same at a line's start.
    for (engine, text, want) in [
        (Engine::Mysql, "SELECT 1; SELECT 2;", "SELECT 1;\n-- render barchart\nSELECT 2;"),
        (Engine::Mysql, "SELECT 1; \\W", "SELECT 1;\n-- render barchart\n\\W"),
        (Engine::Mssql, "SELECT 1; GOTO done", "SELECT 1;\n-- render barchart\nGOTO done"),
    ] {
        assert_eq!(written_at(engine, text, 0..8, "barchart").as_deref(), Some(want), "{engine:?} {text:?}");
    }
}
