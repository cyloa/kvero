//! Where a condition on a column of a SELECT's result goes in that SELECT: what the grid's
//! "Add WHERE …" writes into the statement a result came from ([`crate::query::refine`]).
//!
//! The condition goes into the main SELECT's WHERE, ANDed with what is there (in parentheses
//! when that has an OR of its own), or into a WHERE of its own before the clauses that follow
//! it (GROUP BY, ORDER BY, LIMIT, …); a column an aggregate computes goes into HAVING the same
//! way. The column is compared as the statement computes it: WHERE cannot name a column by its
//! alias, so an aliased column's expression stands in its place. Which of the statement's
//! columns the result's is follows their order: with one `*`, the columns before it and after
//! it are the result's first and last ones, and those between are the star's, named by its
//! table where it says one (`t.*` gives `t.id`, as a JOIN may hold `id` twice). With several
//! `*`s only the select list's named columns are known, by their names.
//!
//! Read from the statement's tokens, as every pass of this module reads SQL: words inside a
//! string, a comment or parentheses are not the statement's clauses, and nothing is pasted on
//! its end, where a comment would swallow it. What it cannot place for certain it refuses,
//! saying why ([`Refusal`]): another statement than one SELECT, a SELECT combined with another
//! (UNION, …) or writing INTO something, a column a window function computes.

use std::fmt;
use std::ops::Range;

use super::code::Code;
use super::lexer::TokenKind;
use super::{Dialect, Script, ident_text, is_keyword, is_reserved};

/// Why a condition cannot go into a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The text holds no statement, or several.
    NotOne,
    /// Its statement is no SELECT: an INSERT, a procedure's EXEC, a SHOW, VALUES.
    NotSelect,
    /// It combines SELECTs: UNION, INTERSECT, EXCEPT.
    Combined,
    /// It writes its rows INTO a table or variables.
    Into,
    /// The column is computed by a window function (OVER), after WHERE and HAVING.
    Window(String),
    /// None of the statement's columns is the result's.
    NotFound(String),
    /// More than one of them could be.
    Ambiguous(String),
    /// The select list has several `*`s, and the column is none of its named ones: which
    /// table's it is is not known.
    Stars(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotOne => f.write_str("the result came from a batch of several statements"),
            Refusal::NotSelect => f.write_str("its statement is no SELECT"),
            Refusal::Combined => f.write_str("its statement combines SELECTs (UNION, INTERSECT or EXCEPT)"),
            Refusal::Into => f.write_str("its statement writes its rows INTO something"),
            Refusal::Window(c) => write!(f, "{c} is computed by a window function, after WHERE and HAVING"),
            Refusal::NotFound(c) => write!(f, "{c} is none of the columns its SELECT names"),
            Refusal::Ambiguous(c) => write!(f, "more than one of its SELECT's columns could be {c}"),
            Refusal::Stars(c) => write!(f, "{c} comes from one of its SELECT's several *s, and which table's it is is not known"),
        }
    }
}

/// The clause a condition goes into: WHERE, or HAVING for a column an aggregate computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clause {
    Where,
    Having,
}

/// A statement with a condition in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filtered {
    /// The statement with the condition.
    pub sql: String,
    /// What was written, as a menu shows it: `WHERE x = 1`, `AND x = 1` or `HAVING …`.
    pub written: String,
}

/// `sql` (one SELECT) with a condition on its result's column `col`, the result's columns
/// named `names`: `condition` is given the column as the statement computes it (its name, or
/// its expression in the place of an alias, in parentheses unless it is one term) and says what
/// the condition is.
pub fn add_filter(dialect: Dialect, sql: &str, names: &[&str], col: usize, condition: impl FnOnce(&str) -> String) -> Result<Filtered, Refusal> {
    let script = Script::new(dialect, sql);
    let mut statements = script.statements();
    let (Some(stmt), None) = (statements.next(), statements.next()) else { return Err(Refusal::NotOne) };
    let select = Select::read(dialect, stmt.code())?;
    let Some(&name) = names.get(col) else { return Err(Refusal::NotFound(String::new())) };
    let (expr, clause) = select.column(names, col, name)?;
    let cond = condition(&expr);
    Ok(select.with(clause, &cond))
}

/// The clauses of a SELECT, as far as a condition's place needs them, in the order they come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kw {
    From,
    Where,
    Group,
    Having,
    Window,
    Order,
    /// LIMIT, OFFSET and FETCH, which come in either order after ORDER BY.
    Limit,
    /// What ends a SELECT: FOR UPDATE, FOR XML, OPTION (…), LOCK IN SHARE MODE.
    Tail,
}

/// Aggregate functions: a column one computes is compared in HAVING. Of all four dialects;
/// a name that is no aggregate in one is a function call there, as rare as harmless.
const AGGREGATES: &[&str] = &[
    "ANY_VALUE", "APPROX_COUNT_DISTINCT", "ARRAY_AGG", "AVG", "BIT_AND", "BIT_OR", "BIT_XOR", "BOOL_AND", "BOOL_OR", "CHECKSUM_AGG", "COUNT", "COUNT_BIG",
    "EVERY", "GROUPING", "GROUP_CONCAT", "JSONB_AGG", "JSONB_OBJECT_AGG", "JSON_AGG", "JSON_ARRAYAGG", "JSON_GROUP_ARRAY", "JSON_GROUP_OBJECT",
    "JSON_OBJECTAGG", "JSON_OBJECT_AGG", "MAX", "MIN", "MODE", "PERCENTILE_CONT", "PERCENTILE_DISC", "STDDEV", "STDDEV_POP", "STDDEV_SAMP", "STDEV", "STDEVP",
    "STRING_AGG", "SUM", "TOTAL", "VARIANCE", "VAR", "VARP", "VAR_POP", "VAR_SAMP", "XMLAGG",
];

/// MySQL's words between SELECT and its columns.
const MYSQL_MODIFIERS: &[&str] = &[
    "DISTINCTROW", "HIGH_PRIORITY", "STRAIGHT_JOIN", "SQL_SMALL_RESULT", "SQL_BIG_RESULT", "SQL_BUFFER_RESULT", "SQL_NO_CACHE", "SQL_CACHE",
    "SQL_CALC_FOUND_ROWS",
];

/// One column of a select list: the tokens of its expression, the name it gives the result's
/// column if it says (an alias, or a column's own name), and whether it is a `*`.
struct Item {
    expr: Range<usize>,
    /// The name and whether it was quoted (a quoted name is compared exactly, a word as SQL
    /// compares words, its case ignored).
    name: Option<(String, bool)>,
    star: bool,
}

impl Item {
    fn named(&self, name: &str) -> bool {
        self.name.as_ref().is_some_and(|(n, quoted)| if *quoted { n == name } else { n.eq_ignore_ascii_case(name) })
    }
}

/// The main SELECT of a statement: the first at the statement's own level, after a WITH's
/// tables.
struct Select<'a> {
    dialect: Dialect,
    code: Code<'a>,
    /// The tokens at the statement's own level, outside every group.
    level: Vec<usize>,
    /// Its clauses after its columns, each with the index of its first word.
    clauses: Vec<(Kw, usize)>,
    /// Its select list's columns.
    items: Vec<Item>,
    /// Whether its words are written in lower case, which what it adds follows.
    lower: bool,
}

impl<'a> Select<'a> {
    fn read(dialect: Dialect, code: Code<'a>) -> Result<Select<'a>, Refusal> {
        let level: Vec<usize> = code.depths().filter(|&(_, d)| d == 0).map(|(i, _)| i).collect();
        let first = *level.first().ok_or(Refusal::NotOne)?;
        let select = if code.word(first, &["SELECT"]) {
            first
        } else if code.word(first, &["WITH"]) {
            // A WITH's tables are in parentheses: its main statement is the first of these
            // at the statement's level.
            let main = level.iter().copied().find(|&i| code.word(i, &["SELECT", "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"]));
            main.filter(|&i| code.word(i, &["SELECT"])).ok_or(Refusal::NotSelect)?
        } else {
            return Err(Refusal::NotSelect);
        };
        let mut clauses = Vec::new();
        let mut last = None;
        for (n, &i) in level.iter().enumerate().filter(|&(_, &i)| i > select) {
            if code.word(i, &["UNION", "INTERSECT", "EXCEPT", "MINUS"]) {
                return Err(Refusal::Combined);
            }
            if code.word(i, &["INTO"]) {
                return Err(Refusal::Into);
            }
            // A column or an alias that happens to be such a word is no clause.
            if i > 0 && (code.kind(i - 1) == Some(TokenKind::Dot) || code.word(i - 1, &["AS"])) {
                continue;
            }
            let next = |k: usize| level.get(n + k).copied().unwrap_or(usize::MAX);
            let kw = if code.word(i, &["FROM"]) && !code.word(i.wrapping_sub(1), &["DISTINCT"]) {
                Kw::From
            } else if code.word(i, &["WHERE"]) {
                Kw::Where
            } else if code.word(i, &["GROUP"]) && code.word(next(1), &["BY"]) {
                Kw::Group
            } else if code.word(i, &["HAVING"]) {
                Kw::Having
            } else if code.word(i, &["WINDOW"]) && code.word(next(2), &["AS"]) {
                Kw::Window
            } else if code.word(i, &["ORDER"]) && code.word(next(1), &["BY"]) {
                Kw::Order
            } else if code.word(i, &["LIMIT", "OFFSET", "FETCH"]) {
                Kw::Limit
            } else if (code.word(i, &["FOR"]) && !code.word(next(1), &["SYSTEM_TIME"]))
                || (code.word(i, &["OPTION"]) && code.kind(next(1)) == Some(TokenKind::OpenParen))
                || (code.word(i, &["LOCK"]) && code.word(next(1), &["IN"]))
            {
                Kw::Tail
            } else {
                continue;
            };
            // The clauses come in their order: a word out of it is part of the clause before
            // (`IS DISTINCT FROM` in a WHERE, `FETCH` of a cursor in none of these).
            if last.is_some_and(|l| kw < l || (kw == l && kw != Kw::Limit)) {
                continue;
            }
            last = Some(kw);
            clauses.push((kw, i));
        }
        let end = clauses.first().map_or(code.toks.len(), |&(_, i)| i);
        let start = Select::columns_start(dialect, code, select + 1);
        let items = Select::items(dialect, code, &level, start..end);
        let lower = code.toks[select].text(code.src).starts_with('s');
        Ok(Select { dialect, code, level, clauses, items, lower })
    }

    /// Where the columns start, past what may stand between SELECT and them: ALL, DISTINCT
    /// (PostgreSQL's with its ON (…)), SQL Server's TOP, MySQL's modifiers.
    fn columns_start(dialect: Dialect, code: Code<'a>, mut i: usize) -> usize {
        loop {
            if code.word(i, &["ALL"]) || (dialect == Dialect::Mysql && code.word(i, MYSQL_MODIFIERS)) {
                i += 1;
            } else if code.word(i, &["DISTINCT"]) {
                i += 1;
                if code.word(i, &["ON"]) && code.kind(i + 1) == Some(TokenKind::OpenParen) {
                    i = code.past(i + 1);
                }
            } else if dialect == Dialect::Mssql && code.word(i, &["TOP"]) {
                i = code.past(i + 1);
                if code.word(i, &["PERCENT"]) {
                    i += 1;
                }
                if code.word(i, &["WITH"]) && code.word(i + 1, &["TIES"]) {
                    i += 2;
                }
            } else {
                return i;
            }
        }
    }

    /// The select list's columns in `range`: cut at the commas at the statement's level.
    fn items(dialect: Dialect, code: Code<'a>, level: &[usize], range: Range<usize>) -> Vec<Item> {
        let mut items = Vec::new();
        let mut start = range.start;
        let commas = level.iter().copied().filter(|&i| range.contains(&i) && code.kind(i) == Some(TokenKind::Comma));
        for end in commas.chain([range.end]) {
            if end > start {
                items.push(Select::item(dialect, code, start..end));
            }
            start = end + 1;
        }
        items
    }

    fn item(dialect: Dialect, code: Code<'a>, r: Range<usize>) -> Item {
        let (a, b) = (r.start, r.end);
        let part = |i: usize| matches!(code.kind(i), Some(TokenKind::Word | TokenKind::QuotedIdent));
        let name = |i: usize| {
            let t = &code.toks[i];
            let text = if t.kind == TokenKind::String { super::string_text(code.src, t) } else { ident_text(code.src, t) };
            Some((text, t.kind != TokenKind::Word))
        };
        if code.op(b - 1, "*") && (b - a == 1 || code.kind(b - 2) == Some(TokenKind::Dot)) {
            return Item { expr: r, name: None, star: true };
        }
        // SQL Server's `total = a + b`.
        if dialect == Dialect::Mssql && b - a >= 3 && part(a) && code.op(a + 1, "=") && !code.op(a + 2, "=") {
            return Item { expr: a + 2..b, name: name(a), star: false };
        }
        // `expr AS alias`; MySQL and SQL Server also take a string for the alias.
        let alias = |i: usize| part(i) || (code.kind(i) == Some(TokenKind::String) && dialect != Dialect::Postgres);
        if b - a >= 3 && code.word(b - 2, &["AS"]) && alias(b - 1) {
            return Item { expr: a..b - 2, name: name(b - 1), star: false };
        }
        // A column by its own name, `t.c`: the result's column is named `c`.
        if code.name_at(a).is_some_and(|n| n.next == b) {
            return Item { expr: r, name: name(b - 1), star: false };
        }
        // `expr alias`, after what can end an expression: a group, a literal, a name, or a word
        // that ends one (`CASE … END`, `IS NULL`, `CURRENT_DATE`).
        let last_alias = code.kind(b - 1) == Some(TokenKind::QuotedIdent)
            || (code.kind(b - 1) == Some(TokenKind::Word) && !is_reserved(dialect, code.toks[b - 1].text(code.src)));
        let ends_expr = match code.kind(b.wrapping_sub(2)) {
            Some(TokenKind::CloseParen | TokenKind::Number | TokenKind::String | TokenKind::QuotedIdent) => true,
            Some(TokenKind::Word) => !is_keyword(dialect, code.toks[b - 2].text(code.src)) || code.word(b - 2, ENDS_EXPR),
            _ => false,
        };
        if b - a >= 2 && last_alias && ends_expr {
            return Item { expr: a..b - 1, name: name(b - 1), star: false };
        }
        Item { expr: r, name: None, star: false }
    }

    /// The result's column `col`, named `name`, as the statement computes it, and the clause it
    /// is compared in.
    fn column(&self, names: &[&str], col: usize, name: &str) -> Result<(String, Clause), Refusal> {
        let stars: Vec<usize> = self.items.iter().enumerate().filter(|(_, it)| it.star).map(|(i, _)| i).collect();
        let item = match *stars.as_slice() {
            [] if self.items.len() == names.len() => &self.items[col],
            // The columns before the star and after it are the select list's others, in order;
            // those between are the star's.
            [s] if names.len() + 1 >= self.items.len() => {
                let tail = names.len() + 1 - self.items.len() + s;
                if col < s {
                    &self.items[col]
                } else if col >= tail {
                    &self.items[s + 1 + col - tail]
                } else {
                    return self.star_column(&self.items[s], &names[s..tail], name);
                }
            }
            [] | [_] => self.named(names, name)?,
            _ => match self.named(names, name) {
                Err(Refusal::NotFound(_)) => return Err(Refusal::Stars(name.to_string())),
                found => found?,
            },
        };
        let (aggregate, window) = self.computed(item.expr.clone());
        if window {
            return Err(Refusal::Window(name.to_string()));
        }
        let clause = if aggregate { Clause::Having } else { Clause::Where };
        Ok((self.expression(item.expr.clone()), clause))
    }

    /// The select list's column named `name`, which the result names once.
    fn named(&self, names: &[&str], name: &str) -> Result<&Item, Refusal> {
        if names.iter().filter(|n| self.same(n, name)).count() > 1 {
            return Err(Refusal::Ambiguous(name.to_string()));
        }
        match self.items.iter().filter(|it| it.named(name)).collect::<Vec<_>>().as_slice() {
            [one] => Ok(one),
            [] => Err(Refusal::NotFound(name.to_string())),
            _ => Err(Refusal::Ambiguous(name.to_string())),
        }
    }

    /// The column `name` that `star` gives, the star's columns named `names`: by its table's
    /// name where the star says it (`t.*`); by its own where the star is every table's, unless it
    /// gives the name twice (two tables of a JOIN have it).
    fn star_column(&self, star: &Item, names: &[&str], name: &str) -> Result<(String, Clause), Refusal> {
        let (code, r) = (self.code, &star.expr);
        let ident = self.dialect.engine().quote_ident(name);
        if r.len() > 1 {
            let table = &code.src[code.toks[r.start].start..code.toks[r.end - 2].end];
            return Ok((format!("{table}{ident}"), Clause::Where));
        }
        if names.iter().filter(|n| self.same(n, name)).count() > 1 {
            return Err(Refusal::Ambiguous(name.to_string()));
        }
        Ok((ident.into_owned(), Clause::Where))
    }

    /// Whether two of the result's column names name the same column: PostgreSQL's names are
    /// as the server keeps them, the others' ignore their case.
    fn same(&self, a: &str, b: &str) -> bool {
        if self.dialect == Dialect::Postgres { a == b } else { a.eq_ignore_ascii_case(b) }
    }

    /// Whether the expression in `r` calls an aggregate, and a window function, outside the
    /// subqueries it holds. `min` and `max` of several values are SQLite's scalar functions.
    fn computed(&self, r: Range<usize>) -> (bool, bool) {
        let code = self.code;
        let (mut aggregate, mut window) = (false, false);
        let mut i = r.start;
        while i < r.end {
            if code.kind(i) == Some(TokenKind::OpenParen) && code.word(i + 1, &["SELECT", "WITH"]) {
                i = code.past(i);
                continue;
            }
            window |= code.word(i, &["OVER"]);
            let called = code.kind(i + 1) == Some(TokenKind::OpenParen) && code.kind(i.wrapping_sub(1)) != Some(TokenKind::Dot);
            let scalar = called && code.word(i, &["MIN", "MAX"]) && self.arguments(i + 1) > 1;
            aggregate |= called && code.word(i, AGGREGATES) && !scalar;
            i += 1;
        }
        (aggregate, window)
    }

    /// How many arguments the call whose parentheses open at `open` passes: its commas outside
    /// the groups inside it, and one.
    fn arguments(&self, open: usize) -> usize {
        let code = self.code;
        let end = code.past(open).saturating_sub(1);
        let (mut i, mut n) = (open + 1, 1);
        while i < end {
            if code.kind(i) == Some(TokenKind::OpenParen) {
                i = code.past(i);
                continue;
            }
            n += usize::from(code.kind(i) == Some(TokenKind::Comma));
            i += 1;
        }
        n
    }

    /// The text of the expression in `r`, in parentheses unless it is one term: a name, a
    /// literal, a function's call, a group.
    fn expression(&self, r: Range<usize>) -> String {
        let code = self.code;
        let text = &code.src[code.toks[r.start].start..code.toks[r.end - 1].end];
        let name = code.name_at(r.start).map(|n| n.next);
        let one = r.len() == 1
            || name == Some(r.end)
            || name.is_some_and(|n| code.kind(n) == Some(TokenKind::OpenParen) && code.past(n) == r.end)
            || (code.kind(r.start) == Some(TokenKind::OpenParen) && code.past(r.start) == r.end);
        if one { text.to_string() } else { format!("({text})") }
    }

    /// A word of SQL, in the case the statement writes its own.
    fn word(&self, w: &str) -> String {
        if self.lower { w.to_lowercase() } else { w.to_string() }
    }

    /// The statement with `cond` in `clause`.
    fn with(&self, clause: Clause, cond: &str) -> Filtered {
        let (code, src) = (self.code, self.code.src);
        let (own, before): (Kw, &[Kw]) = match clause {
            Clause::Where => (Kw::Where, &[Kw::Group, Kw::Having, Kw::Window, Kw::Order, Kw::Limit, Kw::Tail]),
            Clause::Having => (Kw::Having, &[Kw::Window, Kw::Order, Kw::Limit, Kw::Tail]),
        };
        let at = |k: usize| code.toks[k].start;
        let end_of = |k: usize| code.toks[k].end;
        let mut out = String::with_capacity(src.len() + cond.len() + 16);
        if let Some(n) = self.clauses.iter().position(|&(kw, _)| kw == own) {
            // ANDed with the clause's own condition: in parentheses when that has an OR at its
            // own level, which AND would bind closer than; MySQL's `||` and XOR are ORs too.
            let first = self.clauses[n].1 + 1;
            let end = self.clauses.get(n + 1).map_or(code.toks.len(), |&(_, i)| i);
            if end <= first {
                let w = end_of(self.clauses[n].1);
                out.push_str(&src[..w]);
                out.push(' ');
                out.push_str(cond);
                out.push_str(&src[w..]);
                return Filtered { sql: out, written: format!("{} {cond}", self.word(if own == Kw::Where { "WHERE" } else { "HAVING" })) };
            }
            let mysql = self.dialect == Dialect::Mysql;
            let or =
                self.level.iter().any(|&i| (first..end).contains(&i) && (code.word(i, &["OR"]) || (mysql && (code.word(i, &["XOR"]) || code.ops(i, "||")))));
            let (a, b) = (at(first), end_of(end - 1));
            let and = self.word("AND");
            let joiner = if src[a..b].contains('\n') { format!("\n{}{and} ", indent_of(src, b)) } else { format!(" {and} ") };
            out.push_str(&src[..a]);
            if or {
                out.push('(');
            }
            out.push_str(&src[a..b]);
            if or {
                out.push(')');
            }
            out.push_str(&joiner);
            out.push_str(cond);
            out.push_str(&src[b..]);
            return Filtered { sql: out, written: format!("{and} {cond}") };
        }
        // A clause of its own, before the first of those that follow it, or at the end.
        let next = self.clauses.iter().find(|(kw, _)| before.contains(kw)).map(|&(_, i)| i);
        let p = match next {
            Some(i) => end_of(i - 1),
            None => end_of(code.toks.len() - 1),
        };
        let sep = if src[..p].contains('\n') { "\n" } else { " " };
        let kw = self.word(if own == Kw::Where { "WHERE" } else { "HAVING" });
        out.push_str(&src[..p]);
        out.push_str(sep);
        out.push_str(&kw);
        out.push(' ');
        out.push_str(cond);
        out.push_str(&src[p..]);
        Filtered { sql: out, written: format!("{kw} {cond}") }
    }
}

/// The blanks a line of `src` starts with: the line that holds byte `at`.
fn indent_of(src: &str, at: usize) -> &str {
    let start = src[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = &src[start..at];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// Keywords an expression can end with, so a word after one is its alias.
const ENDS_EXPR: &[&str] = &[
    "END", "NULL", "TRUE", "FALSE", "CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "SESSION_USER", "SYSTEM_USER", "LOCALTIME",
    "LOCALTIMESTAMP",
];

#[cfg(test)]
mod tests;
