//! The temporary tables a MySQL or MariaDB session may hold, as far as the statements it ran
//! tell. A temporary table hides a base table of the same name in its own session only, and
//! the result's metadata names either one alike (the database, `org_table`, `org_name`), so
//! the schema session, which reads `information_schema.COLUMNS` and sees only the base table,
//! would give a column of the temporary table the base table's enum order and collation (B96).
//! No other session can see a session's temporary tables: MySQL 8.4 lists them nowhere a plain
//! user may read (`INNODB_TEMP_TABLE_INFO` needs `PROCESS` and names them `#sql…`,
//! `performance_schema` needs a grant), and MariaDB 11 lists them in `information_schema.TABLES`
//! to their own session only. So the session itself keeps the names it made them under, and a
//! result column of such a name gets no source: it keeps what the result says, as an
//! expression's does, rather than what the base table says.

use std::collections::HashSet;

use kvero_core::sql::{Dialect, Head, Script, TokenKind};

/// The names a session's temporary tables may have.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Temporaries {
    /// The database and name of each temporary table a `CREATE TEMPORARY TABLE` made and no
    /// `DROP` dropped since, lower-cased: MySQL compares table names by case or not depending
    /// on `lower_case_table_names`, and taking two names for one only drops a source more.
    names: HashSet<(String, String)>,
    /// A statement ran that may have made a temporary table under a name its text does not
    /// tell: a procedure (`CALL`), a prepared statement (`EXECUTE`), one of MariaDB's compound
    /// statements ([`COMPOUND`]), a temporary table renamed. From then on every table may be
    /// one, for as long as the session lives: nothing sets it back, and a new session starts
    /// with a new value.
    unknown: bool,
}

/// The words a compound statement starts with, which MariaDB runs outside a procedure too (a
/// `DELIMITER` keeps the `;` of the statements in it in the text sent), and no other statement
/// does. Its block is `BEGIN NOT ATOMIC`, since a plain `BEGIN` starts a transaction; behind a
/// label (`lbl: LOOP`) any of them is one.
const COMPOUND: &[&str] = &["IF", "CASE", "LOOP", "WHILE", "REPEAT", "FOR"];

impl Temporaries {
    /// Whether the table `table` of the database `schema`, as a result names it, may be a
    /// temporary table of the session's.
    pub(super) fn may_hold(&self, schema: &str, table: &str) -> bool {
        self.unknown || self.names.contains(&(schema.to_lowercase(), table.to_lowercase()))
    }

    /// Takes in what `sql`, run with `database` as the current one, did to the session's
    /// temporary tables; `ok` when it ran without an error. A statement that failed made and
    /// dropped nothing, except a procedure, a prepared statement or a compound statement, which
    /// may have done either before it failed. What a compound statement holds is not followed:
    /// which of its statements ran is the server's to decide.
    pub(super) fn after(&mut self, sql: &str, database: Option<&str>, ok: bool) {
        // Once every table may be one, no statement makes any table less so: there is nothing
        // left to read.
        if self.unknown {
            return;
        }
        let script = Script::new(Dialect::Mysql, sql);
        let mut database = database.map(str::to_lowercase);
        for stmt in script.statements() {
            if self.unknown {
                return;
            }
            let head = stmt.head();
            if head.explain().is_some() {
                continue;
            }
            let Some(v) = head.verb_at() else { continue };
            let toks = head.tokens();
            let word = |i: usize, words: &[&str]| toks.get(i).is_some_and(|t| t.is_word(sql, words));
            let labelled = toks.get(v).is_some_and(|t| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent))
                && toks.get(v + 1).is_some_and(|t| t.kind == TokenKind::Operator && t.text(sql) == ":");
            let compound = labelled || word(v, COMPOUND) || (word(v, &["BEGIN"]) && word(v + 1, &["NOT"]));
            if compound || word(v, &["CALL", "EXECUTE"]) {
                self.unknown = true;
                continue;
            }
            if !ok {
                continue;
            }
            if word(v, &["USE"]) {
                // A database not read here (`USE "other"` under `ANSI_QUOTES`) is not known, and a
                // table then named without one is placed nowhere: every table may be one.
                database = head.name_at(v + 1).and_then(|(parts, _)| parts.into_iter().next()).map(|p| p.to_lowercase());
            } else if word(v, &["CREATE"]) {
                let mut j = v + 1;
                if word(j, &["OR"]) && word(j + 1, &["REPLACE"]) {
                    j += 2;
                }
                if !(word(j, &["TEMPORARY"]) && word(j + 1, &["TABLE"])) {
                    continue;
                }
                j += 2;
                if word(j, &["IF"]) && word(j + 1, &["NOT"]) && word(j + 2, &["EXISTS"]) {
                    j += 3;
                }
                match table_name(&head, j, database.as_deref()) {
                    Some((name, _)) => {
                        self.names.insert(name);
                    }
                    None => self.unknown = true,
                }
            } else if word(v, &["DROP"]) {
                let mut j = v + 1;
                if word(j, &["TEMPORARY"]) {
                    j += 1;
                }
                if !word(j, &["TABLE", "TABLES"]) {
                    continue;
                }
                j += 1;
                if word(j, &["IF"]) && word(j + 1, &["EXISTS"]) {
                    j += 2;
                }
                // `DROP TABLE t` drops the temporary `t` where there is one, the base table only
                // where there is none: either way no temporary `t` is left.
                while let Some((name, next)) = table_name(&head, j, database.as_deref()) {
                    self.names.remove(&name);
                    if toks.get(next).is_none_or(|t| t.kind != TokenKind::Comma) {
                        break;
                    }
                    j = next + 1;
                }
            } else if word(v, &["ALTER", "RENAME"]) && !self.names.is_empty() {
                // A temporary table renamed is one under another name.
                self.unknown = true;
            }
        }
    }
}

/// The table name at token `j` of `head`'s, `name` or `database.name`, lower-cased, with the
/// current `database` where it names none, and the index of the token after it. None when there
/// is no name there, no database to take it in, or a name no MySQL table has (more parts, or a
/// `.` after it), which only a statement MySQL refused can hold.
fn table_name(head: &Head, j: usize, database: Option<&str>) -> Option<((String, String), usize)> {
    let (parts, next) = head.name_at(j)?;
    if head.tokens().get(next).is_some_and(|t| t.kind == TokenKind::Dot) {
        return None;
    }
    let mut parts = parts.into_iter().map(|p| p.to_lowercase());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(table), None, _) => Some(((database?.to_string(), table), next)),
        (Some(schema), Some(table), None) => Some(((schema, table), next)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(t: &mut Temporaries, sql: &str) {
        t.after(sql, Some("app"), true);
    }

    #[test]
    fn temporary_tables_by_the_statements_that_make_and_drop_them() {
        let mut t = Temporaries::default();
        after(&mut t, "SELECT 1");
        assert!(!t.may_hold("app", "moods"));
        after(&mut t, "CREATE TEMPORARY TABLE moods (v enum('happy', 'sad'))");
        assert!(t.may_hold("app", "moods") && t.may_hold("APP", "Moods"));
        assert!(!t.may_hold("other", "moods") && !t.may_hold("app", "other"));
        // In another database, quoted, after IF NOT EXISTS, MariaDB's OR REPLACE.
        after(&mut t, "create temporary table if not exists `other`.`a b` like app.moods");
        after(&mut t, "CREATE OR REPLACE TEMPORARY TABLE c AS SELECT 1");
        assert!(t.may_hold("other", "a b") && t.may_hold("app", "c"));
        // A base table is none, nor is EXPLAIN of anything.
        after(&mut t, "CREATE TABLE base (x int)");
        after(&mut t, "EXPLAIN SELECT * FROM base");
        assert!(!t.may_hold("app", "base"));
        // A failed statement made nothing.
        t.after("CREATE TEMPORARY TABLE failed (x int)", Some("app"), false);
        assert!(!t.may_hold("app", "failed"));
        // Dropped, with or without TEMPORARY, several at once.
        after(&mut t, "DROP TEMPORARY TABLE IF EXISTS moods");
        assert!(!t.may_hold("app", "moods"));
        after(&mut t, "DROP TABLE other.`a b`, c");
        assert_eq!(t, Temporaries::default());
        // The current database a statement before in the same text chose.
        after(&mut t, "USE other; CREATE TEMPORARY TABLE d (x int)");
        assert!(t.may_hold("other", "d") && !t.may_hold("app", "d"));
        // A table the session cannot place, not knowing its current database, may be any.
        let mut none = Temporaries::default();
        none.after("CREATE TEMPORARY TABLE x (y int)", None, true);
        assert!(none.may_hold("any", "table"));
    }

    /// A name of three parts names no MySQL table, so a statement with one places no table it
    /// made: every table may be one. Only a statement MySQL refused holds such a name.
    #[test]
    fn a_name_no_table_has() {
        let mut t = Temporaries::default();
        after(&mut t, "CREATE TEMPORARY TABLE a.b.c (x int)");
        assert!(t.may_hold("app", "anything"));
    }

    #[test]
    fn statements_that_may_make_one_of_any_name() {
        for sql in ["CALL make_tables()", "EXECUTE s", "EXECUTE IMMEDIATE 'CREATE TEMPORARY TABLE t (x int)'", "BEGIN NOT ATOMIC SELECT 1; END"] {
            for ok in [true, false] {
                let mut t = Temporaries::default();
                t.after(sql, Some("app"), ok);
                assert!(t.may_hold("app", "anything"), "{sql} {ok}");
            }
        }
        // A rename while there is a temporary table may make it one of another name.
        let mut t = Temporaries::default();
        after(&mut t, "ALTER TABLE base ADD COLUMN y int");
        after(&mut t, "BEGIN");
        assert!(!t.may_hold("app", "base"));
        after(&mut t, "CREATE TEMPORARY TABLE tmp (x int)");
        after(&mut t, "ALTER TABLE tmp RENAME TO base");
        assert!(t.may_hold("app", "base"));
        // From then on nothing is read: no statement can make any table less possibly one.
        let unknown = t.clone();
        after(&mut t, "CREATE TEMPORARY TABLE more (x int); DROP TABLE tmp");
        assert_eq!(t, unknown);
    }

    /// MariaDB runs a compound statement outside a procedure too (a `DELIMITER` keeps its `;`
    /// in the text sent): a block, `IF`, `CASE`, a loop, any of them behind a label. Which of
    /// its statements run is the server's to decide, so whatever it holds, every table may be
    /// one, also after it failed part way.
    #[test]
    fn compound_statements_may_make_one_of_any_name() {
        let compound = [
            "lbl: BEGIN NOT ATOMIC CREATE TEMPORARY TABLE t (x int); END lbl",
            "`my block`:begin not atomic CREATE TEMPORARY TABLE t (x int); END",
            "IF @a THEN CREATE TEMPORARY TABLE t (x int); END IF",
            "CASE @a WHEN 1 THEN CREATE TEMPORARY TABLE t (x int); END CASE",
            "lbl: LOOP CREATE TEMPORARY TABLE t (x int); LEAVE lbl; END LOOP lbl",
            "WHILE @a DO CREATE TEMPORARY TABLE t (x int); END WHILE",
            "REPEAT CREATE TEMPORARY TABLE t (x int); UNTIL 1 END REPEAT",
            "FOR i IN 1..2 DO CREATE TEMPORARY TABLE t (x int); END FOR",
        ];
        for sql in compound {
            for ok in [true, false] {
                let mut t = Temporaries::default();
                t.after(sql, Some("app"), ok);
                assert!(t.may_hold("app", "anything"), "{sql} {ok}");
            }
        }
        // The same words inside a statement, a transaction's BEGIN and an assignment are none.
        let mut t = Temporaries::default();
        after(&mut t, "SELECT IF(1, 2, 3), CASE WHEN 1 THEN 2 END; BEGIN; BEGIN WORK; SET @a := 1");
        assert_eq!(t, Temporaries::default());
    }

    /// A `USE` whose database is not read here (`"other"` under `ANSI_QUOTES`) leaves the current
    /// database unknown, not the one before: a table named without one is then not placed.
    #[test]
    fn a_database_not_read() {
        let mut t = Temporaries::default();
        after(&mut t, "USE \"other\"; CREATE TEMPORARY TABLE d (x int)");
        assert!(t.may_hold("other", "d"));
    }
}
