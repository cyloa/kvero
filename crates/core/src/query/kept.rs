//! What of a tab's text the history holds ([`Kept`]), so that closing an untitled tab asks only
//! when something of its text would be lost.
//!
//! What the tab knows of its own runs is a hint, not proof: the history is capped by age and
//! size, and any handle that opens the file prunes it, so a run the engine recorded may be gone
//! by the time the tab closes. Each run is therefore kept under the hash the history file holds
//! its text by, and the close asks the file for those hashes together with the text's own
//! ([`Kept::with_found`]): only the runs the file still holds count.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::{kept_hashes, redact};
use crate::driver::Engine;
use crate::kql;
use crate::sql::{Piece, PieceKind, Script, kept_parts, kept_ranges, text_hash};

/// What of a tab's text the history holds: the SQL of the runs it recorded, and what the
/// history file was found to hold. Closing an untitled tab asks unless this holds all of the
/// text as it is now.
#[derive(Clone, Debug, Default)]
pub struct Kept {
    /// The hashes ([`text_hash`]) of the texts held: of each recorded run, each of its pieces
    /// (the statements, and the comments between them) and each of its parts ([`kept_parts`]),
    /// and those the history file was found to hold. A piece or part of the editor's text found
    /// here is in the history however the text around it changed since, and in whichever run it
    /// went.
    texts: HashSet<u64>,
    /// The recorded runs by the hash the history file holds each one's text by, which is the
    /// text with its passwords masked ([`redact`]).
    runs: HashMap<u64, Run>,
    /// The editor's text version and the ranges of the text then that recorded runs sent, each
    /// once and with its run's key in `runs`: a selection need not start or end where a
    /// statement or a comment does.
    ranges: (u64, Vec<(Range<usize>, u64)>),
    /// The engines the recorded runs were cut for. A tab that moved to a connection of another
    /// engine cuts its text in that one's way, so the text is read in these ways too.
    engines: Vec<Engine>,
}

/// A recorded run: the hashes it added to [`Kept`]'s texts, and the engines whose cut of its
/// text gave them. The same text run on another engine adds that one's cut.
#[derive(Clone, Debug, Default)]
struct Run {
    hashes: Vec<u64>,
    engines: Vec<Engine>,
}

impl Kept {
    /// A run of `sql` on `engine` is in the history, the engine says. `from`: where in the
    /// editor's text the run's text was sent from, and the version of that text, which must be
    /// the text as it is now; None for a run sent from an older text or by the application
    /// itself, which says nothing about where things are in this one.
    pub fn add(&mut self, engine: Engine, sql: &str, from: Option<(usize, u64)>) {
        // The engine masks the passwords of a run before it writes it, and the file holds the
        // run's text by the hash of that. The text as typed counts as kept all the same
        // (a known limit, docs/dev/open.md).
        let key = text_hash(&redact(engine, sql).text);
        let run = self.runs.entry(key).or_default();
        if !run.engines.contains(&engine) {
            run.engines.push(engine);
            run.hashes.extend(kept_hashes(engine, sql));
            run.hashes.sort_unstable();
            run.hashes.dedup();
        }
        self.texts.extend(run.hashes.iter().copied());
        if !self.engines.contains(&engine) {
            self.engines.push(engine);
        }
        // A place whose end no offset can count is no place in any text.
        if let Some((offset, version)) = from
            && let Some(end) = offset.checked_add(sql.len())
        {
            if self.ranges.0 != version {
                self.ranges = (version, Vec::new());
            }
            let range = (offset..end, key);
            if !self.ranges.1.contains(&range) {
                self.ranges.1.push(range);
            }
        }
    }

    /// `sql` is an entry the history file holds, without the hashes of its texts; `engine`'s
    /// language and dialect cut it into its pieces and parts.
    pub fn add_text(&mut self, engine: Engine, sql: &str) {
        self.texts.extend(kept_hashes(engine, sql));
        if !self.engines.contains(&engine) {
            self.engines.push(engine);
        }
    }

    /// The hashes the history file holds the tab's own runs by.
    pub fn runs(&self) -> Vec<u64> {
        self.runs.keys().copied().collect()
    }

    /// The hashes the history file is asked about at a close: those of every text of `text`
    /// that [`Kept::holds`] may look for, as each engine cuts it, and those of the tab's own
    /// runs, each once.
    pub fn wanted(&self, text: &str) -> Vec<u64> {
        let mut out = self.runs();
        for e in Engine::ALL {
            let ranges = match e.sql_dialect() {
                Some(dialect) => kept_ranges(&Script::new(dialect, text)),
                None => kql::kept_ranges(text),
            };
            out.extend(ranges.into_iter().filter(|r| !text[r.clone()].trim().is_empty()).map(|r| text_hash(&text[r])));
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// What is kept as the history file has it now, `found` being the hashes of
    /// [`Kept::wanted`] it holds a text by: the texts found, and of the tab's own runs those
    /// the file still holds, which a prune may have removed since they were recorded. The runs
    /// in the file may have been cut for any engine, so the text is read as each one cuts it: a
    /// text found in any of them is in the file as it is.
    pub fn with_found(&self, found: impl IntoIterator<Item = u64>) -> Kept {
        let found: HashSet<u64> = found.into_iter().collect();
        let runs: HashMap<u64, Run> = self.runs.iter().filter(|(k, _)| found.contains(k)).map(|(k, v)| (*k, v.clone())).collect();
        let mut texts = found;
        for run in runs.values() {
            texts.extend(run.hashes.iter().copied());
        }
        let ranges = (self.ranges.0, self.ranges.1.iter().filter(|(_, k)| runs.contains_key(k)).cloned().collect());
        Kept { texts, runs, ranges, engines: Engine::ALL.to_vec() }
    }

    /// Whether the history holds all of `text`, the editor's at `version`: the whole of it, or
    /// each of its statements and comments as `engine`, the tab's, cuts it (each block, in
    /// KQL). Where the runs were cut for another engine, the text is also read as that one cuts
    /// it. Every character but white space must be held in at least one of the readings,
    /// whatever it is to that dialect: a `GO` or `DELIMITER` line alone only says where the
    /// tab's dialect cuts the text, so it need not be there, but anything more on it must.
    pub fn holds(&self, engine: Engine, text: &str, version: u64) -> bool {
        let whole = text.trim();
        if whole.is_empty() || self.texts.contains(&text_hash(whole)) {
            return true;
        }
        let ranges: Vec<Range<usize>> = if self.ranges.0 == version { self.ranges.1.iter().map(|(r, _)| r.clone()).collect() } else { Vec::new() };
        let others = self.engines.iter().copied().filter(|e| *e != engine);
        std::iter::once(engine).chain(others).any(|e| match e.sql_dialect() {
            Some(dialect) => self.holds_cut(&Script::new(dialect, text), &ranges, e == engine),
            None => self.holds_blocks(text, &ranges),
        })
    }

    /// Whether the history holds each KQL block of `text` (comment blocks too): as it is, or
    /// through the ranges recorded runs sent. Only white space lies between blocks, and a run
    /// of KQL sends whole blocks, so a block is never held in parts.
    fn holds_blocks(&self, text: &str, ranges: &[Range<usize>]) -> bool {
        kql::blocks(text).into_iter().all(|b| self.has(text, b, ranges))
    }

    /// Whether the history holds each piece of `script`'s text: as it is, through the ranges
    /// recorded runs sent, or part by part. `own`: the text is cut in its tab's dialect, whose
    /// separator lines alone need not be there.
    fn holds_cut(&self, script: &Script, ranges: &[Range<usize>], own: bool) -> bool {
        let text = script.src();
        let parts = kept_parts(script);
        script.pieces().iter().all(|p| match p.kind {
            PieceKind::BatchSeparator { .. } | PieceKind::DelimiterCommand if own && separator_alone(p.kind, &text[p.sql.clone()]) => true,
            PieceKind::BatchSeparator { .. } | PieceKind::DelimiterCommand => self.has(text, p.sql.clone(), ranges),
            // A mysql client command line is kept with the run's text as a statement is.
            PieceKind::Statement | PieceKind::Empty | PieceKind::ClientCommand => {
                // What lies in the piece outside what it sends (a client command after the
                // statement's last word, `SELECT 1 \! notes`) is text like any other: held as
                // part of the piece whole, or where a run sent it from this text.
                self.has(text, span(p), ranges)
                    || ((self.has(text, p.sql.clone(), ranges) || self.has_parts(text, p.sql.clone(), &parts, ranges))
                        && outside(p).into_iter().all(|r| self.has(text, r, ranges)))
            }
        })
    }

    /// Whether the history holds `text[r]` as it is, or recorded runs sent all of it from this
    /// text. A byte order mark at the start of the text, outside the first piece's statement,
    /// is nothing to lose.
    fn has(&self, text: &str, r: Range<usize>, ranges: &[Range<usize>]) -> bool {
        let s = text[r.clone()].trim();
        s.trim_start_matches('\u{feff}').trim().is_empty() || self.texts.contains(&text_hash(s)) || covered(text, r, ranges)
    }

    /// Whether the history holds each of the `parts` within `text[r]`, with nothing but white
    /// space between and around them.
    fn has_parts(&self, text: &str, r: Range<usize>, parts: &[Range<usize>], ranges: &[Range<usize>]) -> bool {
        let mut at = r.start;
        for k in parts.iter().filter(|k| r.start <= k.start && k.end <= r.end) {
            if !text[at..k.start].trim().is_empty() || !self.has(text, k.clone(), ranges) {
                return false;
            }
            at = k.end;
        }
        text[at..r.end].trim().is_empty()
    }
}

/// A piece without its terminator: what it sends, and what lies around that in it.
fn span(p: &Piece) -> Range<usize> {
    p.range.start..p.terminator.as_ref().map_or(p.range.end, |t| t.start)
}

/// What of piece `p` lies outside what it sends and its terminator: white space, and in MySQL
/// the client commands after the statement's last word.
fn outside(p: &Piece) -> [Range<usize>; 2] {
    let end = span(p).end;
    [p.range.start..p.sql.start.max(p.range.start), p.sql.end.min(end)..end]
}

/// Whether a `GO` or `DELIMITER` line is the separator alone: `GO`, or `DELIMITER` and the
/// delimiter. A count after `GO` runs the batch again, and words after the delimiter are text
/// the user wrote; neither is a mere cut.
fn separator_alone(kind: PieceKind, line: &str) -> bool {
    let words = line.split_whitespace().count();
    if matches!(kind, PieceKind::BatchSeparator { .. }) { words == 1 } else { words <= 2 }
}

/// Whether `ranges` cover all of `text[r]` but its whitespace. A range that does not fit the
/// text (past its end, or starting or ending inside a character) was recorded for another
/// text, whatever its version says: then the answer is no.
fn covered(text: &str, r: Range<usize>, ranges: &[Range<usize>]) -> bool {
    let mut parts: Vec<&Range<usize>> = ranges.iter().filter(|k| k.start < r.end && k.end > r.start).collect();
    if parts.iter().any(|k| text.get((*k).clone()).is_none()) {
        return false;
    }
    parts.sort_by_key(|k| k.start);
    let blank = |gap: Range<usize>| text.get(gap).is_some_and(|s| s.trim().is_empty());
    let mut at = r.start;
    for k in parts {
        if k.start > at && !blank(at..k.start) {
            return false;
        }
        at = at.max(k.end);
    }
    at >= r.end || blank(at..r.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run of `sql` sent from the editor's text at `version`, `offset` bytes in, as the tab
    /// adds it once the engine says the history holds it.
    fn ran(k: &mut Kept, engine: Engine, sql: &str, offset: usize, version: u64) {
        k.add(engine, sql, Some((offset, version)));
    }

    /// What the history holds of a tab's text: statements that ran as they are now, wherever
    /// they moved since; T-SQL statements without `;` only while the text is still the one they
    /// ran from; comments only when they ran too.
    #[test]
    fn kept_text() {
        let mut k = Kept::default();
        let text = "SELECT 1;\nSELECT 2; -- the second";
        assert!(!k.holds(Engine::Sqlite, text, 1));
        assert!(k.holds(Engine::Sqlite, "  \n", 1), "nothing to lose");
        ran(&mut k, Engine::Sqlite, "SELECT 1", 0, 1);
        ran(&mut k, Engine::Sqlite, "SELECT 2", 10, 1);
        assert!(!k.holds(Engine::Sqlite, text, 1), "the comment never ran");
        assert!(k.holds(Engine::Sqlite, "SELECT 2;\n\nSELECT 1;", 7), "moved, as they ran");
        assert!(k.holds(Engine::Sqlite, "\u{feff}SELECT 1;", 7), "a byte order mark is no text to lose");
        assert!(!k.holds(Engine::Sqlite, "SELECT 2;\nSELECT 10;", 7));
        ran(&mut k, Engine::Sqlite, text, 0, 1);
        assert!(k.holds(Engine::Sqlite, text, 1));

        // T-SQL: two statements without `;` are one piece, which no run sent whole.
        let mut k = Kept::default();
        let text = "SELECT a FROM t\nSELECT b FROM u\nGO";
        ran(&mut k, Engine::Mssql, "SELECT a FROM t", 0, 4);
        assert!(!k.holds(Engine::Mssql, text, 4));
        ran(&mut k, Engine::Mssql, "SELECT b FROM u", 16, 4);
        assert!(k.holds(Engine::Mssql, text, 4), "both ran from this text");
        // A run sent from an older text, or by the application itself, places nothing.
        k.add(Engine::Mssql, "COMMIT", None);
        assert!(k.holds(Engine::Mssql, text, 4));
    }

    /// B72: T-SQL statements without `;` that ran one at a time are in the history statement by
    /// statement, so their piece is held after an edit elsewhere too, wherever they moved; one
    /// that never ran is still missing. It asked once the text had changed.
    #[test]
    fn kept_tsql_statements_after_an_edit() {
        let mut k = Kept::default();
        let text = "SELECT a FROM t\nSELECT b FROM u\nGO";
        ran(&mut k, Engine::Mssql, "SELECT a FROM t", 0, 4);
        ran(&mut k, Engine::Mssql, "SELECT b FROM u", 16, 4);
        assert!(k.holds(Engine::Mssql, text, 5), "edited and edited back");
        assert!(!k.holds(Engine::Mssql, "-- typed later\n\nSELECT b FROM u\n  SELECT a FROM t\nGO", 6), "the comment never ran");
        assert!(k.holds(Engine::Mssql, "SELECT b FROM u\n  SELECT a FROM t\nGO", 6), "moved");
        assert!(!k.holds(Engine::Mssql, "SELECT a FROM t\nSELECT c FROM v\nGO", 6), "SELECT c never ran");
    }

    /// B72: a piece that a selection cut: the comment after `SELECT 1;` belongs to the statement
    /// on the next line, and the two lines ran as selections of their own. Each part of the
    /// piece is in the history, so it is held after an edit elsewhere too. It asked once the
    /// text had changed, as neither run held the piece whole.
    #[test]
    fn kept_parts_of_a_piece_a_selection_cut() {
        let mut k = Kept::default();
        let text = "SELECT 1; -- the next one\nSELECT 2;";
        ran(&mut k, Engine::Sqlite, "SELECT 1; -- the next one", 0, 1);
        ran(&mut k, Engine::Sqlite, "SELECT 2;", 26, 1);
        assert!(k.holds(Engine::Sqlite, text, 1), "as they ran");
        assert!(k.holds(Engine::Sqlite, &format!("{text}\n"), 2), "after an edit elsewhere");
        assert!(!k.holds(Engine::Sqlite, "SELECT 1; -- another one\nSELECT 2;\n", 2), "a comment that never ran");
        assert!(!k.holds(Engine::Sqlite, "SELECT 1; -- the next one\nSELECT 2 + 2;\n", 2), "a statement that never ran");
    }

    /// B72: a tab that moved to a connection of another engine reads its text in that one,
    /// which may cut it otherwise: T-SQL statements without `;` that ran one at a time on SQL
    /// Server are one statement to SQLite. The text is also read as SQL Server cut it, so the
    /// history still holds it; a `GO` line, which only SQL Server reads as a separator, must
    /// then be there too.
    #[test]
    fn kept_text_of_a_tab_whose_dialect_changed() {
        let mut k = Kept::default();
        ran(&mut k, Engine::Mssql, "SELECT a FROM t", 0, 4);
        ran(&mut k, Engine::Mssql, "SELECT b FROM u", 16, 4);
        assert!(k.holds(Engine::Sqlite, "SELECT a FROM t\nSELECT b FROM u\n", 5), "read as SQL Server cut it");
        assert!(!k.holds(Engine::Sqlite, "SELECT a FROM t\nSELECT c FROM v\n", 5));
        assert!(!k.holds(Engine::Sqlite, "SELECT a FROM t\nGO\nSELECT b FROM u\n", 5), "a GO line is text to SQLite, and it never ran");
        assert!(k.holds(Engine::Mssql, "SELECT a FROM t\nGO\nSELECT b FROM u\n", 5), "but only says where the text is cut to SQL Server");
    }

    /// What the history file holds of a tab's text when it holds `runs`, recorded on `engine`:
    /// the hashes of [`Kept::wanted`] it finds, as the close asks it.
    fn found_in_file(kept: &Kept, text: &str, engine: Engine, runs: &[&str]) -> Vec<u64> {
        let file: HashSet<u64> = runs.iter().flat_map(|r| kept_hashes(engine, &redact(engine, r).text)).collect();
        kept.wanted(text).into_iter().filter(|h| file.contains(h)).collect()
    }

    /// A KQL tab's text is kept block by block: a run of one block keeps that one, the comment
    /// block between them only a run that sent it, and the history file is asked for each
    /// block.
    #[test]
    fn kept_kql_text_goes_by_blocks() {
        let text = "AppRequests\n| take 5\n\n// notes\n\nAppTraces | count";
        let second = text.find("AppTraces").unwrap();
        let mut k = Kept::default();
        ran(&mut k, Engine::AzureLogs, "AppRequests\n| take 5", 0, 1);
        ran(&mut k, Engine::AzureLogs, "AppTraces | count", second, 1);
        assert!(!k.holds(Engine::AzureLogs, text, 1), "the comment block never ran");
        ran(&mut k, Engine::AzureLogs, text, 0, 1);
        assert!(k.holds(Engine::AzureLogs, text, 1));
        // After a restart: the file holds both blocks and the comment block, from a run of all.
        let found = found_in_file(&Kept::default(), text, Engine::AzureLogs, &[text]);
        assert!(Kept::default().with_found(found).holds(Engine::AzureLogs, text, 2));
        let found = found_in_file(&Kept::default(), text, Engine::AzureLogs, &["AppRequests\n| take 5"]);
        assert!(!Kept::default().with_found(found).holds(Engine::AzureLogs, text, 2));
    }

    /// B79: a mysql client command after a statement's last word lies outside what the
    /// statement sends, and the close read past it: with only `SELECT 1` in the history, the
    /// text after `\!` counted as kept in every dialect, since the close also reads the text as
    /// MySQL cuts it. A client command's text is kept only where a run sent it: as part of a
    /// run's text, or from this text.
    #[test]
    fn kept_text_holds_a_client_command_only_where_a_run_sent_it() {
        let texts = [
            "SELECT 1 \\! TODO: these notes never ran anywhere",
            "SELECT 1 \\u shop -- and a comment",
            "SELECT 1 \\T /home/me/a_file_name",
            "SELECT 1 \\P less -S",
            "SELECT 1 \\W;",
        ];
        for on in Engine::ALL {
            for tab in Engine::ALL {
                for text in texts {
                    let found = found_in_file(&Kept::default(), text, on, &["SELECT 1"]);
                    assert!(!Kept::default().with_found(found).holds(tab, text, 1), "{text:?} in a {tab:?} tab, SELECT 1 ran on {on:?}");
                }
            }
        }

        // A MySQL tab ran only the statement of the line: the command after it is not kept.
        let text = "SELECT 1 \\u shop -- and a comment";
        let mut k = Kept::default();
        ran(&mut k, Engine::Mysql, "SELECT 1", 0, 1);
        assert!(!k.holds(Engine::Mysql, text, 1));
        // A run of the line sent the command too; the history holds it with the statement after
        // a restart as well, the line among others.
        ran(&mut k, Engine::Mysql, text, 0, 1);
        assert!(k.holds(Engine::Mysql, text, 1));
        let text = "SELECT 2;\nSELECT 1 \\u shop -- and a comment";
        let found = found_in_file(&Kept::default(), text, Engine::Mysql, &["SELECT 2", "SELECT 1 \\u shop -- and a comment"]);
        assert!(Kept::default().with_found(found).holds(Engine::Mysql, text, 2));
        let found = found_in_file(&Kept::default(), text, Engine::Mysql, &["SELECT 2", "SELECT 1"]);
        assert!(!Kept::default().with_found(found).holds(Engine::Mysql, text, 2));
    }

    /// B89: a `GO` or `DELIMITER` line is kept only as far as it is the separator alone. More on
    /// a `DELIMITER` line (the lexer takes the whole line as the command) counted as kept with
    /// nothing run, and so did the count of a `GO 3` once the batch before it ran. `GO` alone,
    /// and a `DELIMITER` line with its delimiter alone, still only say where the text is cut.
    #[test]
    fn kept_separator_lines_only_alone() {
        for text in ["DELIMITER // UPDATE accounts SET balance = 0 WHERE id = 7", "DELIMITER // -- TODO: drop the old procedure first"] {
            assert!(!Kept::default().holds(Engine::Mysql, text, 1), "{text:?}");
        }
        let mut k = Kept::default();
        ran(&mut k, Engine::Mysql, "SELECT 1", 13, 1);
        assert!(k.holds(Engine::Mysql, "DELIMITER //\nSELECT 1//\nDELIMITER ;", 1));

        let mut k = Kept::default();
        ran(&mut k, Engine::Mssql, "SELECT 1", 0, 1);
        assert!(!k.holds(Engine::Mssql, "SELECT 1\nGO 3", 1), "the count never ran");
        assert!(k.holds(Engine::Mssql, "SELECT 1\nGO", 1));
        ran(&mut k, Engine::Mssql, "SELECT 1\nGO 3", 0, 1);
        assert!(k.holds(Engine::Mssql, "SELECT 1\nGO 3", 2), "ran with its count");
    }

    /// A range recorded for a version answers nothing about a text it does not fit (a caller
    /// that used the version for another text): one past the text's end, or one that starts or
    /// ends inside a character, holds nothing of it. They panicked, or held a text of which
    /// the range said nothing. A place too far to count is not recorded.
    #[test]
    fn kept_ranges_that_do_not_fit_the_text_hold_nothing() {
        let mut k = Kept::default();
        k.add(Engine::Sqlite, "SELECT 1", Some((usize::MAX, 1)));
        assert!(!k.holds(Engine::Sqlite, "SELECT 2", 1));
        assert!(k.holds(Engine::Sqlite, "SELECT 1", 1), "the run counts all the same");

        let mut k = Kept::default();
        ran(&mut k, Engine::Sqlite, "x", 1, 1);
        assert!(!k.holds(Engine::Sqlite, "é", 1), "starts inside a character");
        let mut k = Kept::default();
        ran(&mut k, Engine::Sqlite, "xy", 0, 1);
        assert!(!k.holds(Engine::Sqlite, "aé", 1), "ends inside a character");
        let mut k = Kept::default();
        ran(&mut k, Engine::Sqlite, "SELECT 1 -- a long comment", 0, 1);
        assert!(!k.holds(Engine::Sqlite, "SELECT 2", 1), "past the end");
    }

    /// The same run again, from the same place of the same text, records its range once.
    #[test]
    fn kept_a_range_once() {
        let mut k = Kept::default();
        ran(&mut k, Engine::Sqlite, "SELECT 1", 0, 1);
        ran(&mut k, Engine::Sqlite, "SELECT 1", 0, 1);
        assert_eq!(k.ranges.1.len(), 1);
    }

    /// The same text run on a second engine is kept as that one cuts it too: T-SQL statements
    /// without `;` that ran on SQLite (one statement there) and then on SQL Server are each in
    /// the history, so they are held after they moved. The second run's cut was dropped, as a
    /// run of that text was already known.
    #[test]
    fn kept_a_run_on_a_second_engine_as_that_one_cuts_it() {
        let text = "SELECT a FROM t\nSELECT b FROM u";
        let moved = "SELECT b FROM u\n  SELECT a FROM t";
        let mut only_mssql = Kept::default();
        ran(&mut only_mssql, Engine::Mssql, text, 0, 1);
        assert!(only_mssql.holds(Engine::Mssql, moved, 2), "as SQL Server cut it");

        let mut k = Kept::default();
        ran(&mut k, Engine::Sqlite, text, 0, 1);
        assert!(!k.holds(Engine::Mssql, moved, 2), "SQLite's cut holds no statement alone");
        ran(&mut k, Engine::Mssql, text, 0, 1);
        assert!(k.holds(Engine::Mssql, moved, 2), "SQL Server's cut too");
    }

    /// B80: what the tab ran counts only while the history file still holds it. A run the file
    /// pruned since (by age or size, as any handle that opens it does) counted as kept for the
    /// tab's lifetime. The file is asked by the hash it holds each run's text by, which for a
    /// run whose password the history masked is the masked text's: such a run still counts (a
    /// known limit, docs/dev/open.md).
    #[test]
    fn kept_runs_count_only_while_the_history_file_holds_them() {
        let mut k = Kept::default();
        let text = "SELECT 'my untitled work'";
        ran(&mut k, Engine::Sqlite, text, 0, 1);
        assert!(k.holds(Engine::Sqlite, text, 1), "what the tab knows");
        assert!(!k.with_found(found_in_file(&k, text, Engine::Sqlite, &[])).holds(Engine::Sqlite, text, 1), "pruned");
        assert!(k.with_found(found_in_file(&k, text, Engine::Sqlite, &[text])).holds(Engine::Sqlite, text, 1));

        // Two selections that cut a comment: held by the ranges they sent, of both runs.
        let mut k = Kept::default();
        let text = "SELECT 1 -- the next one";
        ran(&mut k, Engine::Sqlite, "SELECT 1 -- the ne", 0, 1);
        ran(&mut k, Engine::Sqlite, "xt one", 18, 1);
        assert!(k.holds(Engine::Sqlite, text, 1));
        assert!(k.with_found(found_in_file(&k, text, Engine::Sqlite, &["SELECT 1 -- the ne", "xt one"])).holds(Engine::Sqlite, text, 1));
        assert!(!k.with_found(found_in_file(&k, text, Engine::Sqlite, &["SELECT 1 -- the ne"])).holds(Engine::Sqlite, text, 1), "one of them pruned");

        let mut k = Kept::default();
        let text = "ALTER USER bob PASSWORD 'hunter2'";
        ran(&mut k, Engine::Postgres, text, 0, 1);
        assert!(k.with_found(found_in_file(&k, text, Engine::Postgres, &[text])).holds(Engine::Postgres, text, 1), "masked in the file");
    }
}
