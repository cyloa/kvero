//! The four SQL dialects this module reads, and what sets their texts apart: one row of facts
//! per dialect ([`Facts`]), which the lexer, the literal decoder and the passes above them read,
//! so that a dialect's fact is written down once and a new one is one place to change.
//!
//! A connection's text is in the dialect [`Engine::sql_dialect`] gives, and only a SQL engine
//! has one: Azure Monitor Logs reads KQL, which [`crate::query`] hands to [`crate::kql`]. So no
//! pass here has to say what it would do with KQL.
//!
//! Not to be confused with [`crate::upload::Dialect`], which is a session's settings for the
//! literals an upload writes (its engine, and how its server reads a backslash).

use crate::driver::Engine;

/// The SQL family a text is lexed, cut and judged as: each SQL server reads its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dialect {
    Postgres,
    Mssql,
    Mysql,
    Sqlite,
}

impl Dialect {
    pub const ALL: [Dialect; 4] = [Dialect::Postgres, Dialect::Mssql, Dialect::Mysql, Dialect::Sqlite];

    /// The engine whose SQL this is.
    pub fn engine(self) -> Engine {
        match self {
            Dialect::Postgres => Engine::Postgres,
            Dialect::Mssql => Engine::Mssql,
            Dialect::Mysql => Engine::Mysql,
            Dialect::Sqlite => Engine::Sqlite,
        }
    }

    /// A `SELECT` of `columns` from `from` (what follows `FROM`: the table and any clauses
    /// after it) that returns only its first `n` rows: SQL Server's `TOP n` before the columns,
    /// the other dialects' `LIMIT n` after the last clause. `sep` goes between the `SELECT`,
    /// `FROM` and `LIMIT` clauses: a space for a statement on one line, a line break for one laid
    /// out a clause to a line. A statement written for whichever SQL server the connection has
    /// takes its first rows from here; one written for a single dialect (a driver's own catalog
    /// query) spells its own.
    pub fn select_first(self, n: usize, columns: &str, from: &str, sep: &str) -> String {
        match self {
            Dialect::Mssql => format!("SELECT TOP {n} {columns}{sep}FROM {from}"),
            Dialect::Postgres | Dialect::Mysql | Dialect::Sqlite => format!("SELECT {columns}{sep}FROM {from}{sep}LIMIT {n}"),
        }
    }

    /// What its texts are made of.
    pub(crate) fn facts(self) -> &'static Facts {
        match self {
            Dialect::Postgres => &POSTGRES,
            Dialect::Mssql => &MSSQL,
            Dialect::Mysql => &MYSQL,
            Dialect::Sqlite => &SQLITE,
        }
    }
}

/// What sets a dialect's text apart from the others': the forms its comments, strings, names,
/// variables and client commands take, as its server's scanner (and for MySQL its client) reads
/// them, and the few facts about statements that the passes above the lexer read.
#[derive(Debug)]
pub(crate) struct Facts {
    /// `/* … */` nests, as PostgreSQL's and SQL Server's scanners read it.
    pub(crate) nested_comments: bool,
    /// A carriage return ends a `--` comment as a line feed does: PostgreSQL's scanner has
    /// `non_newline` as `[^\n\r]`, and SQL Server ends `--` at a lone CR too, so what follows is
    /// code.
    pub(crate) cr_ends_dash_comment: bool,
    /// `--` starts a comment only before a blank, a control character or the end (MySQL):
    /// `1--1` is a subtraction there.
    pub(crate) dash_comment_needs_blank: bool,
    /// `#` starts a comment to the end of the line (MySQL).
    pub(crate) hash_comments: bool,
    /// `/*! … */` and MariaDB's `/*M! … */` hold code the server runs (MySQL): only their
    /// opening and their `*/` are comment.
    pub(crate) executable_comments: bool,
    /// Plain strings take backslash escapes, as MySQL reads them by default.
    pub(crate) backslash_strings: bool,
    /// `"…"` is a string, not a name (MySQL without `ANSI_QUOTES`).
    pub(crate) double_quoted_strings: bool,
    /// `` `…` `` quotes a name (MySQL, SQLite).
    pub(crate) backtick_names: bool,
    /// `[…]` quotes a name (SQL Server, SQLite).
    pub(crate) bracket_names: bool,
    /// A `$` opens a dollar-quoted string (`$tag$…$tag$`) or a parameter (`$1`) (PostgreSQL).
    pub(crate) dollar_quotes: bool,
    /// The letters that make a prefixed string of a `'…'` right after them (`E'…'`, `N'…'`,
    /// `X'…'`, `B'…'`), in upper case, each with whether that string takes backslash escapes.
    pub(crate) string_prefixes: &'static [(u8, bool)],
    /// `U&'…'` is a string and `U&"…"` a name, with Unicode escapes (PostgreSQL).
    pub(crate) unicode_escapes: bool,
    /// A `$` inside a word is part of it (all but SQLite, where it starts a parameter).
    pub(crate) dollar_in_words: bool,
    /// `@` and `#` inside a word are part of it, and a `#` starts one: T-SQL's `#temp` and
    /// `##global` tables.
    pub(crate) at_and_hash_in_words: bool,
    /// The characters that start a variable or parameter when a word follows them: `@x`,
    /// `:x`, `$x`.
    pub(crate) variable_prefixes: &'static [u8],
    /// `@@x` is a system variable (SQL Server, MySQL).
    pub(crate) system_variables: bool,
    /// A variable goes on past a `.` and a word: MySQL's `@@global.wait_timeout`.
    pub(crate) dotted_variables: bool,
    /// `?` and `?1` are parameters.
    pub(crate) question_parameters: bool,
    /// A line of `GO` (with a count) ends a batch: SQL Server's clients read it, the server
    /// never sees it.
    pub(crate) go_lines: bool,
    /// The mysql client reads the text before the server: its `DELIMITER` lines, the lines it
    /// runs as its own commands (`USE db`, `source f`) and its backslash commands (`\u db`).
    pub(crate) client_commands: bool,
    /// The words that put an EXPLAIN before the statement it explains. T-SQL has none: SQL
    /// Server calls a procedure named `EXPLAIN` and runs the rest of the batch.
    pub(crate) explain_words: &'static [&'static str],
    /// The server runs SQL it is handed in a string outside a prepared statement: PL/pgSQL's
    /// `EXECUTE`, T-SQL's `EXEC (…)` and `sp_executesql`.
    pub(crate) runs_literals: bool,
}

const POSTGRES: Facts = Facts {
    nested_comments: true,
    cr_ends_dash_comment: true,
    dash_comment_needs_blank: false,
    hash_comments: false,
    executable_comments: false,
    backslash_strings: false,
    double_quoted_strings: false,
    backtick_names: false,
    bracket_names: false,
    dollar_quotes: true,
    string_prefixes: &[(b'E', true), (b'N', false), (b'X', false), (b'B', false)],
    unicode_escapes: true,
    dollar_in_words: true,
    at_and_hash_in_words: false,
    variable_prefixes: &[],
    system_variables: false,
    dotted_variables: false,
    question_parameters: false,
    go_lines: false,
    client_commands: false,
    explain_words: &["EXPLAIN"],
    runs_literals: true,
};

const MSSQL: Facts = Facts {
    nested_comments: true,
    cr_ends_dash_comment: true,
    dash_comment_needs_blank: false,
    hash_comments: false,
    executable_comments: false,
    backslash_strings: false,
    double_quoted_strings: false,
    backtick_names: false,
    bracket_names: true,
    dollar_quotes: false,
    string_prefixes: &[(b'N', false), (b'X', false)],
    unicode_escapes: false,
    dollar_in_words: true,
    at_and_hash_in_words: true,
    variable_prefixes: b"@",
    system_variables: true,
    dotted_variables: false,
    question_parameters: false,
    go_lines: true,
    client_commands: false,
    explain_words: &[],
    runs_literals: true,
};

const MYSQL: Facts = Facts {
    nested_comments: false,
    cr_ends_dash_comment: false,
    dash_comment_needs_blank: true,
    hash_comments: true,
    executable_comments: true,
    backslash_strings: true,
    double_quoted_strings: true,
    backtick_names: true,
    bracket_names: false,
    dollar_quotes: false,
    string_prefixes: &[(b'N', true), (b'X', false), (b'B', false)],
    unicode_escapes: false,
    dollar_in_words: true,
    at_and_hash_in_words: false,
    variable_prefixes: b"@",
    system_variables: true,
    dotted_variables: true,
    question_parameters: true,
    go_lines: false,
    client_commands: true,
    explain_words: &["EXPLAIN", "DESCRIBE", "DESC"],
    runs_literals: false,
};

const SQLITE: Facts = Facts {
    nested_comments: false,
    cr_ends_dash_comment: false,
    dash_comment_needs_blank: false,
    hash_comments: false,
    executable_comments: false,
    backslash_strings: false,
    double_quoted_strings: false,
    backtick_names: true,
    bracket_names: true,
    dollar_quotes: false,
    string_prefixes: &[(b'X', false)],
    unicode_escapes: false,
    dollar_in_words: false,
    at_and_hash_in_words: false,
    variable_prefixes: b"@$:",
    system_variables: false,
    dotted_variables: false,
    question_parameters: true,
    go_lines: false,
    client_commands: false,
    explain_words: &["EXPLAIN"],
    runs_literals: false,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Each dialect is the one of its engine, and Azure Monitor Logs, which reads KQL, has none.
    #[test]
    fn engines_and_dialects_match() {
        for d in Dialect::ALL {
            assert_eq!(d.engine().sql_dialect(), Some(d), "{d:?}");
        }
        assert_eq!(Engine::AzureLogs.sql_dialect(), None);
    }

    /// SQL Server keeps the first rows with `TOP` before the columns, the others with `LIMIT`
    /// at the end; `sep` lays the clauses out on one line or a line each.
    #[test]
    fn first_rows_take_top_or_limit() {
        let grouped = "t GROUP BY k ORDER BY count(*) DESC";
        assert_eq!(Dialect::Mssql.select_first(10, "k, count(*)", grouped, " "), "SELECT TOP 10 k, count(*) FROM t GROUP BY k ORDER BY count(*) DESC");
        for d in [Dialect::Postgres, Dialect::Mysql, Dialect::Sqlite] {
            assert_eq!(d.select_first(10, "k, count(*)", grouped, " "), "SELECT k, count(*) FROM t GROUP BY k ORDER BY count(*) DESC LIMIT 10", "{d:?}");
            assert_eq!(d.select_first(100, "*", "orders", "\n"), "SELECT *\nFROM orders\nLIMIT 100", "{d:?}");
        }
        assert_eq!(Dialect::Mssql.select_first(100, "*", "orders", "\n"), "SELECT TOP 100 *\nFROM orders");
    }
}
