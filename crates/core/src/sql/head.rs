//! How a statement begins: its first words, read in one place for every pass that asks what
//! kind of statement it has (Protect, the MCP check, redaction, the splitter's SQLite triggers,
//! Ctrl+Enter's T-SQL routines and the drivers).

use super::Dialect;
use super::code::Code;
use super::decode::ident_text;
use super::lexer::{Token, TokenKind};

/// The statements EXPLAIN wraps in PostgreSQL and MySQL: what comes before the first of these
/// words are EXPLAIN's options (SQLite explains any statement and has no options).
const EXPLAINABLE: &[&str] = &["CREATE", "DECLARE", "DELETE", "EXECUTE", "INSERT", "MERGE", "REPLACE", "SELECT", "TABLE", "UPDATE", "VALUES", "WITH"];

/// The start of a statement, from its significant tokens (no whitespace, no comments).
///
/// Opening parentheses before the first word are skipped (`(SELECT 1) UNION …`). An EXPLAIN,
/// and MySQL's `DESCRIBE` and `DESC`, which are the same statement there, stand before the
/// statement they explain: [`Head::first`] is the EXPLAIN, [`Head::verb`] the word of the
/// statement that runs. T-SQL has no EXPLAIN (SQL Server calls a procedure of that name and
/// runs the rest of the batch), so there it is a verb like any other.
#[derive(Clone, Copy, Debug)]
pub struct Head<'a> {
    src: &'a str,
    tokens: &'a [Token],
    first_at: usize,
    verb_at: Option<usize>,
    explain: Option<Explain>,
}

/// An EXPLAIN at the start of a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Explain {
    /// SQLite's `EXPLAIN QUERY PLAN`.
    pub query_plan: bool,
    /// Its options turn on ANALYZE, which runs the statement, or may: PostgreSQL also takes an
    /// option as a quoted name, so there any quoted name among them counts (`("analyze")`,
    /// `(U&"\0061nalyze")`). In MySQL a quoted name there is the table of `EXPLAIN t`.
    pub analyzes: bool,
}

impl<'a> Head<'a> {
    /// The head of the statement whose significant tokens are `tokens`.
    pub fn parse(dialect: Dialect, src: &'a str, tokens: &'a [Token]) -> Head<'a> {
        let first_at = tokens.iter().position(|t| t.kind != TokenKind::OpenParen).unwrap_or(tokens.len());
        let c = Code::new(src, tokens);
        let at = |i: usize| (i < tokens.len()).then_some(i);
        if !c.word(first_at, dialect.facts().explain_words) {
            return Head { src, tokens, first_at, verb_at: at(first_at), explain: None };
        }
        let after = first_at + 1;
        if dialect == Dialect::Sqlite {
            let query_plan = c.word(after, &["QUERY"]) && c.word(after + 1, &["PLAN"]);
            let verb_at = at(if query_plan { after + 2 } else { after });
            return Head { src, tokens, first_at, verb_at, explain: Some(Explain { query_plan, analyzes: false }) };
        }
        let verb_at = (after..tokens.len()).find(|&i| tokens[i].is_word(src, EXPLAINABLE));
        let options = &tokens[after..verb_at.unwrap_or(tokens.len())];
        let analyzes = options.iter().any(|t| t.is_word(src, &["ANALYZE", "ANALYSE"]) || (dialect == Dialect::Postgres && t.kind == TokenKind::QuotedIdent));
        Head { src, tokens, first_at, verb_at, explain: Some(Explain { query_plan: false, analyzes }) }
    }

    /// The statement's significant tokens.
    pub fn tokens(&self) -> &'a [Token] {
        self.tokens
    }

    /// Where the statement's first word is in [`Head::tokens`], past opening parentheses.
    pub fn first_at(&self) -> usize {
        self.first_at
    }

    /// Where the statement that runs starts in [`Head::tokens`]: the first word, or past an
    /// EXPLAIN and its options. None after an EXPLAIN that takes no statement (MySQL's
    /// `EXPLAIN t`), and in a statement of nothing but parentheses.
    pub fn verb_at(&self) -> Option<usize> {
        self.verb_at
    }

    /// The EXPLAIN the statement starts with, if it does.
    pub fn explain(&self) -> Option<Explain> {
        self.explain
    }

    fn word_at(&self, i: usize) -> Option<&'a str> {
        self.tokens.get(i).filter(|t| t.kind == TokenKind::Word).map(|t| t.text(self.src))
    }

    /// The statement's first word as written, an EXPLAIN included; None when it starts with
    /// something else.
    pub fn first(&self) -> Option<&'a str> {
        self.word_at(self.first_at)
    }

    /// The first word of the statement that runs, as written: past an EXPLAIN and its options.
    pub fn verb(&self) -> Option<&'a str> {
        self.verb_at.and_then(|i| self.word_at(i))
    }

    /// Whether [`Head::first`] is one of `words` (upper case), its case ignored.
    pub fn first_is(&self, words: &[&str]) -> bool {
        self.tokens.get(self.first_at).is_some_and(|t| t.is_word(self.src, words))
    }

    /// Whether [`Head::verb`] is one of `words` (upper case), its case ignored.
    pub fn verb_is(&self, words: &[&str]) -> bool {
        self.verb_at.and_then(|i| self.tokens.get(i)).is_some_and(|t| t.is_word(self.src, words))
    }

    /// The words the statement starts with, from [`Head::first`] up to the first token that is
    /// not a word: `ROLLBACK TO SAVEPOINT …`, `START TRANSACTION …`.
    pub fn words(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let src = self.src;
        self.tokens[self.first_at.min(self.tokens.len())..].iter().take_while(|t| t.kind == TokenKind::Word).map(move |t| t.text(src))
    }

    /// What a `CREATE` or `ALTER` makes or changes: the word after it, past `OR ALTER`,
    /// `OR REPLACE`, `TEMP` and `TEMPORARY` (`PROCEDURE` in `CREATE OR ALTER PROCEDURE`, `TRIGGER`
    /// in `CREATE TEMP TRIGGER`). None for other statements.
    pub fn object(&self) -> Option<&'a str> {
        let v = self.verb_at.filter(|_| self.verb_is(&["CREATE", "ALTER"]))?;
        let c = Code::new(self.src, self.tokens);
        let mut j = v + 1;
        if c.word(j, &["OR"]) && c.word(j + 1, &["ALTER", "REPLACE"]) {
            j += 2;
        }
        if c.word(j, &["TEMP", "TEMPORARY"]) {
            j += 1;
        }
        self.word_at(j)
    }

    /// Whether [`Head::object`] is one of `words` (upper case), its case ignored.
    pub fn object_is(&self, words: &[&str]) -> bool {
        self.object().is_some_and(|o| words.iter().any(|w| o.eq_ignore_ascii_case(w)))
    }

    /// The dotted name that starts at token `i` of [`Head::tokens`] (`t`, `db.t`, `[db].[dbo].[t]`),
    /// read as every pass reads one: its parts as written, without their quotes ([`ident_text`]),
    /// and the index of the token after it. None when no word or quoted name is there; whether a
    /// reserved word may be a name is the caller's to say.
    pub fn name_at(&self, i: usize) -> Option<(Vec<String>, usize)> {
        let name = Code::new(self.src, self.tokens).name_at(i)?;
        Some((name.parts().map(|p| ident_text(self.src, &self.tokens[p])).collect(), name.next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::tokenize;

    fn head<R>(d: Dialect, sql: &str, f: impl FnOnce(&Head) -> R) -> R {
        let toks: Vec<Token> = tokenize(d, sql).into_iter().filter(|t| !t.kind.is_trivia()).collect();
        f(&Head::parse(d, sql, &toks))
    }

    #[test]
    fn first_words_and_verbs() {
        let cases: &[(Dialect, &str, Option<&str>, Option<&str>)] = &[
            (Dialect::Postgres, "  select 1", Some("select"), Some("select")),
            (Dialect::Postgres, "((select 1)) union (select 2)", Some("select"), Some("select")),
            (Dialect::Postgres, "EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1", Some("EXPLAIN"), Some("UPDATE")),
            (Dialect::Postgres, "explain analyze verbose select 1", Some("explain"), Some("select")),
            (Dialect::Mysql, "DESC ANALYZE DELETE FROM t", Some("DESC"), Some("DELETE")),
            (Dialect::Mysql, "EXPLAIN FORMAT=JSON SELECT 1", Some("EXPLAIN"), Some("SELECT")),
            (Dialect::Mysql, "EXPLAIN t", Some("EXPLAIN"), None),
            (Dialect::Mysql, "/*!40101 SET NAMES utf8 */", Some("SET"), Some("SET")),
            (Dialect::Sqlite, "EXPLAIN QUERY PLAN PRAGMA x", Some("EXPLAIN"), Some("PRAGMA")),
            (Dialect::Sqlite, "explain pragma x", Some("explain"), Some("pragma")),
            (Dialect::Sqlite, "EXPLAIN QUERY x", Some("EXPLAIN"), Some("QUERY")),
            // T-SQL has no EXPLAIN.
            (Dialect::Mssql, "EXPLAIN DELETE FROM t", Some("EXPLAIN"), Some("EXPLAIN")),
            (Dialect::Postgres, "'x'", None, None),
            (Dialect::Postgres, "((", None, None),
        ];
        for (d, sql, first, verb) in cases {
            head(*d, sql, |h| {
                assert_eq!(h.first(), *first, "{d:?}: {sql}");
                assert_eq!(h.verb(), *verb, "{d:?}: {sql}");
            });
        }
    }

    #[test]
    fn explains_that_analyze() {
        let cases: &[(Dialect, &str, Option<bool>)] = &[
            (Dialect::Postgres, "EXPLAIN SELECT \"analyze\" FROM t", Some(false)),
            (Dialect::Postgres, "EXPLAIN (\"analyze\") DELETE FROM t", Some(true)),
            (Dialect::Postgres, "explain analyse select 1", Some(true)),
            (Dialect::Mysql, "DESCRIBE ANALYZE SELECT 1", Some(true)),
            (Dialect::Mysql, "EXPLAIN `analyze`", Some(false)),
            (Dialect::Sqlite, "EXPLAIN QUERY PLAN SELECT 1", Some(false)),
            (Dialect::Postgres, "DESC t", None),
            (Dialect::Mssql, "EXPLAIN ANALYZE SELECT 1", None),
        ];
        for (d, sql, analyzes) in cases {
            head(*d, sql, |h| assert_eq!(h.explain().map(|e| e.analyzes), *analyzes, "{d:?}: {sql}"));
        }
        head(Dialect::Sqlite, "explain query plan select 1", |h| assert!(h.explain().is_some_and(|e| e.query_plan)));
    }

    #[test]
    fn what_ddl_makes() {
        let cases: &[(Dialect, &str, Option<&str>)] = &[
            (Dialect::Mssql, "CREATE OR ALTER PROCEDURE p AS SELECT 1", Some("PROCEDURE")),
            (Dialect::Mssql, "alter proc p as select 1", Some("proc")),
            (Dialect::Sqlite, "CREATE TEMP TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; END", Some("TRIGGER")),
            (Dialect::Sqlite, "EXPLAIN QUERY PLAN CREATE TEMPORARY TRIGGER t", Some("TRIGGER")),
            (Dialect::Postgres, "CREATE OR REPLACE VIEW v AS SELECT 1", Some("VIEW")),
            (Dialect::Postgres, "DROP VIEW v", None),
        ];
        for (d, sql, object) in cases {
            head(*d, sql, |h| assert_eq!(h.object(), *object, "{d:?}: {sql}"));
        }
        head(Dialect::Mysql, "rollback to savepoint s; commit", |h| {
            assert_eq!(h.words().collect::<Vec<_>>(), ["rollback", "to", "savepoint", "s"]);
        });
    }
}
