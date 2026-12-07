//! Number literals that SQLite would round, written as strings for Local (PLAN section 9).
//!
//! SQLite reads `12345678901234567.5` in a statement as a double, so `total = 12345678901234567.5`
//! never matches the exact value of a pinned column that holds it. As the string
//! `'12345678901234567.5'` it does: compared with an exact column it is compared exactly, and
//! with other columns and in arithmetic SQLite turns it into the same number it would have read.
//! Compared with an expression that has no column type (`x + 0 = '…'`) it stays text, which
//! SQLite orders after every number; PLAN section 9 lists that limit. Integers that fit 64 bits
//! are left as written, as SQLite reads them exactly.

use super::Dialect;
use crate::driver::ColumnKind;
use crate::local::{LocalValue, local_value};
use crate::sql::{Token, TokenKind, tokenize};
use crate::value::Cell;

/// A statement with its literals quoted, and where its characters came from, to map positions
/// back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quoted {
    pub text: String,
    /// Where each run of `text` begins, ascending, and the offset in the original statement its
    /// first character came from: the characters of a run follow one another there too. An
    /// added quote is a run of its own, and so is a sign moved next to its number (see
    /// [`quote_inexact_numbers`]).
    runs: Vec<(usize, usize)>,
}

impl Quoted {
    /// The offset in the original statement of `at` in [`Quoted::text`]. An opening quote that
    /// was added counts as the start of its literal, sign included, and a closing one as the
    /// character after the literal.
    pub fn original(&self, at: usize) -> usize {
        let (text, original) = self.runs[self.runs.partition_point(|&(t, _)| t <= at).saturating_sub(1)];
        original + at.saturating_sub(text)
    }
}

/// `sql` (SQLite) with its plain decimal literals that neither SQLite's integers nor a double hold
/// exactly (more than 15 significant digits, or beyond a double's range, and not an integer that
/// fits 64 bits) written as strings, with the minus before one when it is the number's sign
/// rather than a subtraction (`operand_begins_after`). None when there are none.
///
/// A sign apart from its number (`- 123…`, `-/* c */123…`) goes into the quotes next to it, and
/// the spaces and comments between them go before the opening quote. So the text keeps its
/// length up to the closing quote, and each character outside the literal keeps its place
/// relative to the others: the positions of SQLite's errors map back ([`Quoted::original`]).
pub fn quote_inexact_numbers(sql: &str) -> Option<Quoted> {
    let tokens: Vec<_> = tokenize(Dialect::Sqlite, sql).into_iter().filter(|t| !t.kind.is_trivia()).collect();
    let mut spans = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        let text = t.text(sql);
        if t.kind != TokenKind::Number || !text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            continue;
        }
        // A minus sign that belongs to the number: the token before it, where an operand begins,
        // also with spaces or comments between them.
        let sign = (i >= 1 && tokens[i - 1].is_op(sql, "-") && operand_begins_after(sql, &tokens[..i - 1])).then(|| tokens[i - 1].start);
        // With its sign, as SQLite reads `-9223372036854775808` as its smallest integer.
        let literal = if sign.is_some() { format!("-{text}") } else { text.to_string() };
        let exact = match local_value(ColumnKind::Decimal, Cell::Text(&literal), false) {
            LocalValue::Text(_) => false,
            // SQLite reads a literal with a point as a double, which holds integers up to 2^53.
            LocalValue::Integer(n) if literal.contains('.') => n.unsigned_abs() <= 1 << 53,
            _ => true,
        };
        if exact {
            continue;
        }
        spans.push((sign, t.start, t.end));
    }
    if spans.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(sql.len() + 2 * spans.len());
    let mut runs = vec![(0, 0)];
    let mut at = 0;
    for (sign, start, end) in spans {
        let begin = sign.unwrap_or(start);
        text.push_str(&sql[at..begin]);
        // What stands between the sign and its number, before the opening quote.
        if begin + 1 < start {
            runs.push((text.len(), begin + 1));
            text.push_str(&sql[begin + 1..start]);
        }
        runs.push((text.len(), begin));
        text.push('\'');
        if sign.is_some() {
            runs.push((text.len(), begin));
            text.push('-');
        }
        runs.push((text.len(), start));
        text.push_str(&sql[start..end]);
        runs.push((text.len(), end));
        text.push('\'');
        runs.push((text.len(), end));
        at = end;
    }
    text.push_str(&sql[at..]);
    Some(Quoted { text, runs })
}

/// The SQLite keywords after which an operand has to begin and that SQLite never reads as a name,
/// so a minus right after one is a sign.
///
/// Every other word may end an operand, and a minus after it may subtract: `END` closes a CASE,
/// `NULL`, `TRUE` and `CURRENT_DATE` are values, `ISNULL` is a postfix operator, and SQLite takes
/// most of its keywords (`key`, `desc`, `left`, `end`) as a column name where one fits. Taking a
/// subtraction for a sign would put the minus into the quotes, and the quoted number would
/// become a column alias: the subtraction would be gone without an error. Taking a sign for a
/// subtraction leaves the minus outside, where SQLite negates the quoted number as it would have
/// read it; only the exact comparison is lost. So a word counts as the start of an operand only
/// when it is listed here, or when it is one of [`NAME_KEYWORDS`] and its place shows it is
/// the keyword ([`keyword_before_operand`]).
const OPERAND_FOLLOWS: &[&str] = &[
    "ALL", "AND", "BETWEEN", "CASE", "DEFAULT", "DISTINCT", "ELSE", "ESCAPE", "FROM", "HAVING", "IS", "LIMIT", "NOT", "ON", "OR", "RETURNING", "SELECT",
    "THEN", "WHEN", "WHERE",
];

/// The keywords of SQLite 3.54 that it also reads as a column where an operand begins: those its
/// grammar falls back to a name for (`%fallback ID` in its `parse.y`), the join words (`LEFT`,
/// `NATURAL`, …), `INDEXED`, and `FILTER`, `OVER` and `WINDOW`, which its tokenizer takes as names
/// unless the tokens around them make them keywords. The keywords that are values
/// ([`OPERAND_KEYWORDS`]) are among them. Every other keyword is reserved: never a column.
/// Local's tests try each keyword of the bundled SQLite as a column, which shows when this list
/// and SQLite part.
///
/// Such a word ends an operand as a column, unless it is the keyword there. Of these keywords,
/// only those [`keyword_before_operand`] knows have an operand after them in SQLite's grammar:
/// `BY`, `OFFSET`, the operators `LIKE`, `GLOB`, `REGEXP` and `MATCH`, the frame words `ROWS`,
/// `RANGE` and `GROUPS` (`ROWS 2 PRECEDING`), and `ATTACH` and `DETACH` with their `DATABASE`
/// (`ATTACH 'file' AS x`). `OVER` has a window's name or definition after it. Every other one
/// is followed by another keyword, a name that no operand follows (`WITH name AS`, `INDEXED BY
/// name`), `(`, or nothing, so where a minus or an operator comes after it, it is a column.
const NAME_KEYWORDS: &[&str] = &[
    "ABORT", "ACTION", "AFTER", "ALWAYS", "ANALYZE", "ASC", "ATTACH", "BEFORE", "BEGIN", "BY", "CASCADE", "COLUMN", "CONFLICT", "CROSS", "CURRENT",
    "CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "DATABASE", "DEFERRED", "DESC", "DETACH", "DO", "EACH", "END", "EXCLUDE", "EXCLUSIVE", "EXPLAIN",
    "FAIL", "FILTER", "FIRST", "FOLLOWING", "FOR", "FULL", "GENERATED", "GLOB", "GROUPS", "IF", "IGNORE", "IMMEDIATE", "INDEXED", "INITIALLY", "INNER",
    "INSTEAD", "KEY", "LAST", "LEFT", "LIKE", "MATCH", "MATERIALIZED", "NATURAL", "NO", "NULL", "NULLS", "OF", "OFFSET", "OTHERS", "OUTER", "OVER",
    "PARTITION", "PLAN", "PRAGMA", "PRECEDING", "QUERY", "RANGE", "RECURSIVE", "REGEXP", "REINDEX", "RELEASE", "RENAME", "REPLACE", "RESTRICT", "RIGHT",
    "ROLLBACK", "ROW", "ROWS", "SAVEPOINT", "TEMP", "TEMPORARY", "TIES", "TRIGGER", "UNBOUNDED", "VACUUM", "VIEW", "VIRTUAL", "WINDOW", "WITH", "WITHOUT",
];

/// Every keyword of SQLite 3.54, as `sqlite3_keyword_name` lists them. A word that is none of
/// them is a name, and a name ends an operand. Local's tests put each keyword of the bundled
/// SQLite before a `LIKE`, which shows when one is missing here.
const SQLITE_KEYWORDS: &[&str] = &[
    "ABORT", "ACTION", "ADD", "AFTER", "ALL", "ALTER", "ALWAYS", "ANALYZE", "AND", "AS", "ASC", "ATTACH", "AUTOINCREMENT", "BEFORE", "BEGIN", "BETWEEN", "BY",
    "CASCADE", "CASE", "CAST", "CHECK", "COLLATE", "COLUMN", "COMMIT", "CONFLICT", "CONSTRAINT", "CREATE", "CROSS", "CURRENT", "CURRENT_DATE", "CURRENT_TIME",
    "CURRENT_TIMESTAMP", "DATABASE", "DEFAULT", "DEFERRABLE", "DEFERRED", "DELETE", "DESC", "DETACH", "DISTINCT", "DO", "DROP", "EACH", "ELSE", "END",
    "ESCAPE", "EXCEPT", "EXCLUDE", "EXCLUSIVE", "EXISTS", "EXPLAIN", "FAIL", "FILTER", "FIRST", "FOLLOWING", "FOR", "FOREIGN", "FROM", "FULL", "GENERATED",
    "GLOB", "GROUP", "GROUPS", "HAVING", "IF", "IGNORE", "IMMEDIATE", "IN", "INDEX", "INDEXED", "INITIALLY", "INNER", "INSERT", "INSTEAD", "INTERSECT", "INTO",
    "IS", "ISNULL", "JOIN", "KEY", "LAST", "LEFT", "LIKE", "LIMIT", "MATCH", "MATERIALIZED", "NATURAL", "NO", "NOT", "NOTHING", "NOTNULL", "NULL", "NULLS",
    "OF", "OFFSET", "ON", "OR", "ORDER", "OTHERS", "OUTER", "OVER", "PARTITION", "PLAN", "PRAGMA", "PRECEDING", "PRIMARY", "QUERY", "RAISE", "RANGE",
    "RECURSIVE", "REFERENCES", "REGEXP", "REINDEX", "RELEASE", "RENAME", "REPLACE", "RESTRICT", "RETURNING", "RIGHT", "ROLLBACK", "ROW", "ROWS", "SAVEPOINT",
    "SELECT", "SET", "TABLE", "TEMP", "TEMPORARY", "THEN", "TIES", "TO", "TRANSACTION", "TRIGGER", "UNBOUNDED", "UNION", "UNIQUE", "UPDATE", "USING", "VACUUM",
    "VALUES", "VIEW", "VIRTUAL", "WHEN", "WHERE", "WINDOW", "WITH", "WITHOUT",
];

/// The SQLite keywords that end an operand wherever they stand: values and postfix operators.
const OPERAND_KEYWORDS: &[&str] = &["CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "END", "ISNULL", "NOTNULL", "NULL"];

/// Whether an operand begins after `before`, the tokens before a minus (comments and space
/// skipped; none at the start): then the minus is a sign. After an operator, an opening
/// parenthesis, a comma, the end of a statement, or a keyword an operand follows
/// ([`keyword_before_operand`]). Anything else may end an operand (a word, a number, a string, a
/// quoted name, a parameter, a closing parenthesis), so the minus may subtract.
fn operand_begins_after(sql: &str, before: &[Token]) -> bool {
    let Some((p, before)) = before.split_last() else { return true };
    match p.kind {
        TokenKind::Operator | TokenKind::OpenParen | TokenKind::Comma | TokenKind::Delimiter => true,
        TokenKind::Word => keyword_before_operand(sql, p, before),
        _ => false,
    }
}

/// Whether the word `w`, after the tokens `before`, is a keyword that an operand follows: one of
/// [`OPERAND_FOLLOWS`], or one of [`NAME_KEYWORDS`] where the words before it show it is the
/// keyword:
///
/// - `BY` after `ORDER`, `GROUP` or `PARTITION`. The first two are reserved, and after a column
///   named `partition` a name `by` is its alias, after which no operand may come.
/// - `LIKE`, `GLOB`, `REGEXP` and `MATCH` right after an operand ([`ends_operand`]), or after an
///   operand and `NOT`. Elsewhere they start an operand and are a column (`WHERE like-1`,
///   `t.like-1`), or follow a keyword that a name comes after (`x IN like-1` names a table,
///   `x COLLATE like-1` a collation, `f() OVER like-1` a window).
/// - `OFFSET` right after an operand, as in `LIMIT 10 OFFSET -1`. A name there would be an alias,
///   after which no operand may come, so the `LIMIT` before it need not be looked for.
/// - `ROWS`, `RANGE` and `GROUPS` where a window's frame begins: right after the `(` of `OVER (`
///   or `AS (`, or after an operand (the window it is based on, an `ORDER BY` term), where a
///   column would be an alias.
/// - `ATTACH` and `DETACH` where a statement begins (also after `EXPLAIN` and `EXPLAIN QUERY
///   PLAN`), and `DATABASE` right after either keyword.
fn keyword_before_operand(sql: &str, w: &Token, before: &[Token]) -> bool {
    if w.is_word(sql, OPERAND_FOLLOWS) {
        return true;
    }
    if !w.is_word(sql, NAME_KEYWORDS) {
        return false;
    }
    if w.is_word(sql, &["BY"]) {
        before.last().is_some_and(|t| t.is_word(sql, &["ORDER", "GROUP", "PARTITION"]))
    } else if w.is_word(sql, &["OFFSET"]) {
        ends_operand(sql, before)
    } else if w.is_word(sql, &["LIKE", "GLOB", "REGEXP", "MATCH"]) {
        let before = match before.split_last() {
            Some((not, rest)) if not.is_word(sql, &["NOT"]) => rest,
            _ => before,
        };
        ends_operand(sql, before)
    } else if w.is_word(sql, &["ROWS", "RANGE", "GROUPS"]) {
        match before {
            [.., before_paren, paren] if paren.kind == TokenKind::OpenParen => before_paren.is_word(sql, &["OVER", "AS"]),
            _ => ends_operand(sql, before),
        }
    } else if w.is_word(sql, &["ATTACH", "DETACH"]) {
        statement_begins_after(sql, before)
    } else if w.is_word(sql, &["DATABASE"]) {
        matches!(before.split_last(), Some((t, rest)) if t.is_word(sql, &["ATTACH", "DETACH"]) && statement_begins_after(sql, rest))
    } else {
        false
    }
}

/// Whether a statement begins after `before`: at the start, after a `;`, or after `EXPLAIN` or
/// `EXPLAIN QUERY PLAN` there.
fn statement_begins_after(sql: &str, before: &[Token]) -> bool {
    let words = |n: usize, w: &[&str]| before.len() >= n && before[before.len() - n].is_word(sql, w);
    let begins = |at: usize| at == 0 || before[at - 1].kind == TokenKind::Delimiter;
    let n = before.len();
    begins(n) || (words(1, &["EXPLAIN"]) && begins(n - 1)) || (words(3, &["EXPLAIN"]) && words(2, &["QUERY"]) && words(1, &["PLAN"]) && begins(n - 3))
}

/// Whether the last of the tokens `before` ends an operand, so that a word after it that may be
/// an operator is one: a number, a string, a quoted name, a parameter, a closing parenthesis, a
/// name that is no SQLite keyword, a keyword of [`OPERAND_KEYWORDS`], or one of
/// [`NAME_KEYWORDS`] that is a column there: not the keyword before an operand
/// ([`keyword_before_operand`]), and `OVER` only where no `)` stands before it (after one, SQLite
/// reads it as the keyword, and a window comes after it). A reserved keyword is no operand:
/// SQLite reads a name or an operand after it.
fn ends_operand(sql: &str, before: &[Token]) -> bool {
    let Some((t, rest)) = before.split_last() else { return false };
    match t.kind {
        TokenKind::Number | TokenKind::String | TokenKind::QuotedIdent | TokenKind::Variable | TokenKind::CloseParen => true,
        TokenKind::Word if t.is_word(sql, OPERAND_KEYWORDS) || !t.is_word(sql, SQLITE_KEYWORDS) => true,
        TokenKind::Word if t.is_word(sql, &["OVER"]) => rest.last().is_none_or(|p| p.kind != TokenKind::CloseParen),
        TokenKind::Word => t.is_word(sql, NAME_KEYWORDS) && !keyword_before_operand(sql, t, rest),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_numbers_become_strings_and_positions_map_back() {
        let sql = "SELECT * FROM t WHERE total = 12345678901234567.5 AND x > -98765432109876543210 AND y = 10.5";
        let q = quote_inexact_numbers(sql).unwrap();
        assert_eq!(q.text, "SELECT * FROM t WHERE total = '12345678901234567.5' AND x > '-98765432109876543210' AND y = 10.5");
        // `AND` after the first literal, and `y` after the second.
        let and = q.text.find(" AND x").unwrap();
        assert_eq!(&sql[q.original(and)..q.original(and) + 6], " AND x");
        let y = q.text.find("y =").unwrap();
        assert_eq!(&sql[q.original(y)..q.original(y) + 3], "y =");
        // Short ones, exponents, hex, strings and comments stay; a binary minus stays outside.
        let q = quote_inexact_numbers("SELECT 1.5, 1e400, 0x12345678901234567, '12345678901234567890', a-12345678901234567890 -- 12345678901234567890");
        assert_eq!(
            q.map(|q| q.text).as_deref(),
            Some("SELECT 1.5, 1e400, 0x12345678901234567, '12345678901234567890', a-'12345678901234567890' -- 12345678901234567890")
        );
        assert_eq!(quote_inexact_numbers("SELECT 123456789012345, 0.5"), None);
        // Integers SQLite holds stay, however many digits (B66): quoted, `id + 0 = '…'` and
        // `1234567890123456 < 2000000000000000` compared a text with a number.
        assert_eq!(quote_inexact_numbers("SELECT 1234567890123456, 9223372036854775807, -9223372036854775808, 1234567890123456.000"), None);
        assert_eq!(
            quote_inexact_numbers("SELECT 9223372036854775808, 12345678901234567.0").unwrap().text,
            "SELECT '9223372036854775808', '12345678901234567.0'"
        );
        // Tiny ones too: as a double they would be 0.
        let tiny = format!("SELECT (0.{}1)", "0".repeat(400));
        assert_eq!(quote_inexact_numbers(&tiny).unwrap().text, format!("SELECT ('0.{}1')", "0".repeat(400)));
        assert_eq!(quote_inexact_numbers("SELECT -12345678901234567890").unwrap().text, "SELECT '-12345678901234567890'");
    }

    /// A sign with spaces or a comment before its number goes into the quotes too (B69), and
    /// what stood between them goes before the opening quote: every position outside the
    /// literal maps back to the same character, and the literal's quotes to its ends.
    #[test]
    fn a_sign_apart_from_its_number_goes_into_the_quotes() {
        let n = "123456789012345678901234567890";
        for (sql, want) in [
            (format!("SELECT - {n}"), format!("SELECT  '-{n}'")),
            (format!("SELECT x FROM t WHERE v = -/* c */ {n} AND w = 1"), format!("SELECT x FROM t WHERE v = /* c */ '-{n}' AND w = 1")),
            (format!("SELECT -- c\n{n}, -\n\t{n}"), format!("SELECT -- c\n'{n}', \n\t'-{n}'")),
            (format!("SELECT 1 - - {n}"), format!("SELECT 1 -  '-{n}'")),
            // A subtraction stays one, however far apart.
            (format!("SELECT a - {n}, a /* c */ - /* d */ {n}"), format!("SELECT a - '{n}', a /* c */ - /* d */ '{n}'")),
        ] {
            assert_eq!(quote_inexact_numbers(&sql).unwrap().text, want, "{sql}");
        }
        // Each character after the literal, and each of the spaces and comments before it, is
        // the same character as written.
        let sql = format!("SELECT 1; SELECT x - - /* c */ {n} + * 2");
        let q = quote_inexact_numbers(&sql).unwrap();
        assert_eq!(q.text, format!("SELECT 1; SELECT x -  /* c */ '-{n}' + * 2"));
        let star = q.text.find('*').unwrap();
        assert_eq!(q.original(star), sql.find('*').unwrap());
        let comment = q.text.find("/* c */").unwrap();
        assert_eq!(q.original(comment), sql.find("/* c */").unwrap());
        let plus = q.text.find('+').unwrap();
        assert_eq!(q.original(plus), sql.find('+').unwrap());
        let quote = q.text.find('\'').unwrap();
        assert_eq!(q.original(quote), sql.find("- /*").unwrap());
        assert_eq!(q.original(quote + 1), sql.find("- /*").unwrap());
        assert_eq!(q.original(quote + 2), sql.find(n).unwrap());
        assert_eq!(q.original(quote + 2 + n.len()), sql.find(n).unwrap() + n.len());
        // Short numbers keep their sign where it is.
        assert_eq!(quote_inexact_numbers("SELECT - 12.5, - /* c */ 3"), None);
    }

    /// A minus after something that ends an operand is a subtraction, so it stays outside the
    /// quotes (B69): after the `END` of a CASE, a keyword that is a value, a postfix operator, or
    /// a column named like a keyword, also with space or a comment between. Taken for a sign, the
    /// quoted number would become a column alias and the subtraction would be gone. After a word
    /// that an operand has to follow, the minus is the number's sign and goes into the quotes, so
    /// the number compares exactly with an exact column.
    #[test]
    fn a_minus_is_a_sign_only_where_an_operand_begins() {
        // `#` in `template` replaced by a long number, and what the rewrite makes of it.
        let rewritten = |template: &str| {
            let sql = template.replace('#', "12345678901234567.5");
            let text = quote_inexact_numbers(&sql).map_or_else(|| sql.clone(), |q| q.text);
            (sql, text)
        };
        for template in [
            "SELECT CASE WHEN 1 THEN 2 END-#",
            "SELECT CASE WHEN 1 THEN 2 END /* less */ -#",
            "SELECT CASE x WHEN 1 THEN 2 ELSE 3 end\n-#",
            "SELECT 1 + (CASE WHEN a THEN 2 END-#) * 2 FROM t WHERE CASE WHEN b THEN 1 END-# < c",
            "SELECT NULL-#, TRUE-#, false-#, CURRENT_DATE-#, CURRENT_TIME -#, CURRENT_TIMESTAMP-#",
            "SELECT a ISNULL-#, a NOTNULL-#, a COLLATE nocase-#",
            "SELECT key-#, desc-#, left-#, offset-#, by-#, like-#, rowid-#, \"end\"-#, [select]-# FROM t",
            // The words that are keywords only some of the time, where they are names: a column
            // where an operand begins, also after `ORDER BY`, `NOT` and `LIMIT`, or after a dot;
            // a table after `IN`, a collation after `COLLATE`, a window after `OVER`.
            "SELECT a FROM t GROUP BY like-#, glob-# ORDER BY by-#, regexp-#, match-#, offset-# LIMIT offset-# OFFSET by-#",
            "SELECT * FROM t WHERE NOT like-# AND a IS NOT glob-# AND (match-#) < 0 AND t.like-# < t.by-# + \"t\".offset-#",
            "SELECT 5 IN like-#, 5 NOT IN glob-#, a COLLATE match-#, a COLLATE by-#, count(*) OVER like-# FROM t WINDOW like AS ()",
            "SELECT a FROM t ORDER BY a LIKE like-#, a NOT GLOB glob-#",
            // The keywords before an operand that SQLite also takes as names, where they are
            // the keywords: a window's frame, ATTACH and DETACH.
            "SELECT sum(a) OVER (ROWS like-# PRECEDING), sum(a) OVER (w RANGE glob-# PRECEDING), sum(a) OVER (ORDER BY a GROUPS like-# PRECEDING) FROM t",
            "SELECT sum(a) OVER w FROM t WINDOW w AS (ROWS match-# PRECEDING)",
            "ATTACH like-# AS x; ATTACH DATABASE like-# AS x; EXPLAIN DETACH like-#; EXPLAIN QUERY PLAN DETACH DATABASE glob-#",
            "SELECT a FROM t LIMIT 1 OFFSET like-#",
        ] {
            let (sql, text) = rewritten(template);
            assert_eq!(text, template.replace('#', "'12345678901234567.5'"), "{sql}");
        }
        for template in [
            "SELECT -#",
            "SELECT DISTINCT -# FROM t",
            "SELECT ALL -# FROM t",
            "SELECT CASE -# WHEN a THEN -# ELSE -# END FROM t",
            "SELECT CASE WHEN -# < a THEN 1 END FROM t",
            "SELECT * FROM t WHERE -# < a AND -# < b OR NOT -# < c",
            "SELECT * FROM t WHERE a BETWEEN -# AND -#",
            "SELECT * FROM t WHERE a IS -# OR a IS NOT DISTINCT FROM -#",
            "SELECT a FROM t JOIN u ON -# < u.b GROUP BY a HAVING -# < sum(b) LIMIT -#",
            "SELECT * FROM t WHERE a LIKE 'x' ESCAPE -#",
            "CREATE TABLE t (a DECIMAL DEFAULT -#)",
            "INSERT INTO t VALUES (-#) RETURNING -#",
            "SELECT a /* c */ = /* c */ -#, (-#), x - -#",
            // The words SQLite also takes as names, where they are keywords (B69): `BY` after
            // `ORDER`, `GROUP` or `PARTITION`, an operator after an operand, `OFFSET` after
            // `LIMIT n`.
            "SELECT a FROM t GROUP BY -# ORDER BY -#, -# DESC",
            "SELECT sum(a) OVER (PARTITION BY -# ORDER BY -#), group_concat(a ORDER BY -#) FROM t",
            "SELECT * FROM t WHERE a LIKE -# OR a NOT LIKE -# OR a GLOB -# OR a NOT GLOB -# OR a REGEXP -# OR a NOT MATCH -#",
            "SELECT 'x' LIKE -#, ? LIKE -#, :p GLOB -#, (a) LIKE -#, \"a\" LIKE -#, 5 like -#, NULL LIKE -#, TRUE LIKE -#, a ISNULL LIKE -#",
            "SELECT CASE WHEN a THEN 'x' END LIKE -#, CURRENT_DATE GLOB -#, a COLLATE nocase LIKE -# FROM t",
            "SELECT a FROM t LIMIT 10 OFFSET -#",
            "SELECT a FROM t LIMIT ? OFFSET -#",
            "SELECT a FROM t LIMIT (SELECT 1) OFFSET -#",
            "SELECT a FROM t LIMIT n /* rows */ offset\n-#",
            // A column named like a keyword before such an operator: SQLite reads it as the
            // column wherever it is not the keyword before an operand (`key`, `desc`, `left`, a
            // `by` that follows no `ORDER`, an `over` after no `)`), also behind a dot (B69).
            "SELECT key LIKE -#, by GLOB -#, offset LIKE -#, desc NOT LIKE -#, left REGEXP -#, over MATCH -#, rows LIKE -#, attach LIKE -# FROM t",
            "SELECT * FROM t WHERE t.by LIKE -# AND t.offset GLOB -# AND \"t\".like LIKE -# AND database LIKE -#",
            "SELECT a FROM t ORDER BY by LIKE -#, like LIKE -# LIMIT 1 OFFSET offset LIKE -#",
            "SELECT a FROM t WHERE a LIKE like LIKE -# OR filter LIKE -# OR window GLOB -#",
            "SELECT sum(a) OVER (ORDER BY rows LIKE -# ROWS 1 PRECEDING) FROM t",
            // The frame words, ATTACH and DETACH are keywords an operand follows.
            "SELECT sum(a) OVER (ROWS -# PRECEDING), sum(a) OVER (w RANGE BETWEEN -# PRECEDING AND CURRENT ROW) FROM t",
            "ATTACH -# AS x; DETACH DATABASE -#",
        ] {
            let (sql, text) = rewritten(template);
            assert_eq!(text, template.replace("-#", "'-12345678901234567.5'"), "{sql}");
        }
    }
}
