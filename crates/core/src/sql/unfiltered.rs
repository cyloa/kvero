//! A `DELETE` or `UPDATE` without a `WHERE`: the slip that changes a whole table at once, which
//! the app asks about on every connection before it runs ([`unfiltered`]).
//!
//! Only a statement that this run carries out counts, and only a `WHERE` of its own is one: the
//! `WHERE` of a subquery or of a common table expression stands in parentheses, at another
//! level. So these are looked into: what a `WITH` leads to, and in PostgreSQL its expressions
//! that change rows themselves; the statements of a T-SQL `IF`, `WHILE` or block, and the
//! `FROM (DELETE … OUTPUT …)` of an `INSERT`; the body of PostgreSQL's `DO`; MariaDB's
//! `ANALYZE`, `SET STATEMENT … FOR` and blocks outside a routine; what an `EXPLAIN ANALYZE` runs.
//! And these are not: an `EXPLAIN` that only plans, the body of a trigger, routine, event or
//! rule, and the words in `FOR UPDATE`, `ON DELETE CASCADE`, `ON CONFLICT DO UPDATE`, a `MERGE` or
//! T-SQL's `UPDATE STATISTICS`.
//!
//! A server runs the content of a MySQL version comment (`/*!80000 … */`, MariaDB's `/*M!… */`) or
//! skips it, by its own version, which is not known here. So a statement with such comments is
//! read both ways ([`other_readings`]), and one that any server would run without a `WHERE` counts.
//!
//! Known gap, as Protect's ([`super::protect`]): SQL the server is handed in a string (T-SQL's
//! `EXEC ('…')`, a prepared statement) and what a routine it calls does are not seen.

use std::ops::Range;

use super::code::{Code, CodeBuf};
use super::complete::{name_part, table_refs};
use super::decode::{ident_text, string_text};
use super::head::Head;
use super::keywords::is_reserved;
use super::lexer::{Quoting, TokenKind};
use super::script::{Script, Stmt};
use super::{Dialect, Token};

/// A `DELETE` or `UPDATE` that runs without a `WHERE` ([`unfiltered`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unfiltered {
    /// `DELETE` or `UPDATE`.
    pub verb: &'static str,
    /// The table it changes, the last part of its name as the server reads it; None where it
    /// names none (`UPDATE OPENQUERY(…) SET …`).
    pub table: Option<String>,
    /// Nothing else in it limits what it changes, so it changes every row of the table. Not where
    /// a join, a second table, `TOP`, `LIMIT` or the like may: then it only has no `WHERE`.
    pub every_row: bool,
    /// Where it stands in the text.
    pub range: Range<usize>,
}

/// Each `DELETE` and `UPDATE` without a `WHERE` that running `script` carries out, in the order
/// of the text.
pub(crate) fn unfiltered(script: &Script) -> Vec<Unfiltered> {
    let mut out = Vec::new();
    // A stack rather than recursion, as in [`super::tally`]: an `IF` may hold another `IF` as
    // deep as the text goes.
    let mut open: Vec<Stmt> = script.statements().collect();
    while let Some(s) = open.pop() {
        let held = s.held();
        if held.is_empty() {
            let mut found = Vec::new();
            statement(script.dialect(), s.code(), &mut found);
            let readings = other_readings(&s);
            for toks in &readings {
                statement(script.dialect(), CodeBuf::new(script.src(), toks).code(), &mut found);
            }
            if !readings.is_empty() {
                // One found in several readings is told once, and as every row where one says so.
                found.sort_by_key(|u| (u.range.start, !u.every_row));
                found.dedup_by_key(|u| u.range.start);
            }
            out.append(&mut found);
        } else {
            open.extend(held);
        }
    }
    // `SET ROWCOUNT 500` stops the statements after it at that many rows, how T-SQL deletes in
    // steps.
    if script.dialect() == Dialect::Mssql && caps_rows(script.src(), script.code()) {
        out.iter_mut().for_each(|u| u.every_row = false);
    }
    out.sort_by_key(|u| u.range.start);
    out
}

/// The tokens of a MySQL statement as the servers read it that skip the content of some of its
/// version comments: of all of them, then of all but those that ask for the oldest server, and so
/// on; [`Stmt::code`] has the content of all. MariaDB's own comments, which MySQL skips whatever
/// they ask for, count as the newest. None for a statement without such comments, or without a
/// `DELETE` or `UPDATE`.
fn other_readings(s: &Stmt) -> Vec<Vec<Token>> {
    /// More versions than a statement asks for, so that a made-up one is not read without end.
    const MOST: usize = 8;
    let src = s.script().src();
    if s.script().dialect() != Dialect::Mysql || !s.tokens().iter().any(|t| t.is_word(src, &["DELETE", "UPDATE"])) {
        return Vec::new();
    }
    // Each token of the code, with what the version comment it stands in asks for.
    let mut inside = None;
    let mut toks = Vec::new();
    let mut asked = Vec::new();
    for t in s.all_tokens() {
        if t.kind == TokenKind::BlockComment {
            let text = t.text(src);
            let opens = text.strip_prefix("/*!").map(|v| (false, v)).or_else(|| text.strip_prefix("/*M!").map(|v| (true, v)));
            if inside.is_some() && text == "*/" {
                inside = None;
            } else if let (None, Some((mariadb, version))) = (inside, opens) {
                inside = Some((mariadb, version.parse().unwrap_or(0u64)));
                asked.extend(inside);
            }
        } else if !t.kind.is_trivia() {
            toks.push((inside, *t));
        }
    }
    asked.sort_unstable();
    asked.dedup();
    asked.truncate(MOST);
    asked.into_iter().map(|skipped| toks.iter().filter(|(c, _)| c.is_none_or(|c| c < skipped)).map(|(_, t)| *t).collect()).collect()
}

/// Whether a `SET ROWCOUNT` of anything but 0, which lifts the limit, is among `toks`.
fn caps_rows(src: &str, toks: &[Token]) -> bool {
    toks.windows(3).any(|t| t[0].is_word(src, &["SET"]) && t[1].is_word(src, &["ROWCOUNT"]) && t[2].text(src) != "0")
}

/// Adds what the statement of the tokens `c` runs without a `WHERE`.
fn statement(d: Dialect, c: Code, out: &mut Vec<Unfiltered>) {
    let head = Head::parse(d, c.src, c.toks);
    if head.explain().is_some_and(|e| !e.analyzes) {
        return;
    }
    let Some(mut at) = head.verb_at() else { return };
    if d == Dialect::Mysql {
        at = past_mariadb_prefix(c, at).min(c.toks.len());
    }
    let c = c.from(at);
    out.extend(leads_to(d, c));
    match d {
        // A body made now runs later, but for the query a table is made from.
        Dialect::Postgres if c.word(0, &["DO"]) => do_body(c, out),
        Dialect::Postgres if c.word(0, &["ALTER", "PREPARE"]) || (c.word(0, &["CREATE"]) && !head.object_is(&["TABLE", "UNLOGGED"])) => {}
        Dialect::Postgres => expressions(c, out),
        // `INSERT INTO log SELECT * FROM (DELETE FROM t OUTPUT deleted.*) AS d`.
        Dialect::Mssql if !c.word(0, &["CREATE", "ALTER"]) => groups_after(d, c, &["FROM"], out),
        // MariaDB runs a block outside a routine too.
        Dialect::Mysql if (c.word(0, &["BEGIN"]) && c.word(1, &["NOT"])) || c.word(0, &["IF", "CASE", "WHILE", "LOOP", "REPEAT", "FOR"]) => block(d, c, out),
        Dialect::Mssql | Dialect::Mysql | Dialect::Sqlite => {}
    }
}

/// Where the statement starts that MariaDB's `ANALYZE [FORMAT = JSON]` or `SET STATEMENT … FOR`
/// at token `at` runs; `at` itself without one.
fn past_mariadb_prefix(c: Code, at: usize) -> usize {
    if c.word(at, &["ANALYZE"]) {
        return if c.word(at + 1, &["FORMAT"]) && c.op(at + 2, "=") { at + 4 } else { at + 1 };
    }
    if c.word(at, &["SET"]) && c.word(at + 1, &["STATEMENT"]) {
        return level(c.from(at)).0.into_iter().find(|&i| c.word(at + i, &["FOR"])).map_or(at, |i| at + i + 1);
    }
    at
}

/// The `DELETE` or `UPDATE` without a `WHERE` that `c` is, or that the `WITH` it starts with leads
/// to.
fn leads_to(d: Dialect, c: Code) -> Option<Unfiltered> {
    if !c.word(0, &["WITH"]) {
        return change(d, c, None);
    }
    // The first statement word past the expressions, whose names may be such words.
    const LEADS_TO: &[&str] = &["DELETE", "INSERT", "MERGE", "REPLACE", "SELECT", "TABLE", "UPDATE", "VALUES"];
    let names = |i: usize| c.word(i - 1, &["WITH", "RECURSIVE"]) || c.kind(i - 1) == Some(TokenKind::Comma);
    let at = level(c).0.into_iter().find(|&i| i > 0 && c.word(i, LEADS_TO) && !names(i))?;
    change(d, c.from(at), Some(c.slice(..at)))
}

/// PostgreSQL's data-modifying expressions (`WITH gone AS (DELETE FROM t RETURNING *) SELECT …`),
/// and the statement whose rows a `COPY (…)` writes out.
fn expressions(c: Code, out: &mut Vec<Unfiltered>) {
    groups_after(Dialect::Postgres, c, &["AS", "MATERIALIZED", "COPY"], out);
}

/// Adds the statements in the parentheses right after one of `words`, at any depth.
fn groups_after(d: Dialect, c: Code, words: &[&str], out: &mut Vec<Unfiltered>) {
    for i in 1..c.toks.len() {
        if c.kind(i) == Some(TokenKind::OpenParen) && c.word(i - 1, words) {
            out.extend(leads_to(d, c.from(i + 1)));
        }
    }
}

/// What the body of PostgreSQL's `DO` (`DO $$ BEGIN DELETE FROM t; END $$`) runs, which it does at
/// once.
fn do_body(c: Code, out: &mut Vec<Unfiltered>) {
    // The language may be a string too: `DO LANGUAGE 'plpgsql' $$ … $$`.
    let is_body = |i: usize| c.kind(i) == Some(TokenKind::String) && !c.word(i - 1, &["LANGUAGE"]);
    let Some(literal) = (1..c.toks.len()).find(|&i| is_body(i)).map(|i| &c.toks[i]) else { return };
    let body = string_text(c.src, literal);
    let script = Script::new(Dialect::Postgres, &body);
    let buf = CodeBuf::new(&body, script.code());
    let mut found = Vec::new();
    block(Dialect::Postgres, buf.code(), &mut found);
    expressions(buf.code(), &mut found);
    // Between dollar tags the body is as written, so what is found has its place in the text;
    // in another string it has the string's.
    let written = literal.text(c.src);
    let tag = written.get(1..).and_then(|s| s.find('$')).filter(|_| literal.quoting == Quoting::Dollar);
    for mut u in found {
        u.range = match tag {
            Some(tag) => literal.start + tag + 2 + u.range.start..literal.start + tag + 2 + u.range.end,
            None => literal.start..literal.end,
        };
        out.push(u);
    }
}

/// The statements of a procedural block: each after a `;` or a word that statements follow, the
/// `IN` of PostgreSQL's `FOR r IN DELETE FROM t RETURNING * LOOP` among them.
fn block(d: Dialect, c: Code, out: &mut Vec<Unfiltered>) {
    const BEFORE: &[&str] = &["ATOMIC", "BEGIN", "DO", "ELSE", "IN", "LOOP", "REPEAT", "THEN"];
    // `<<label>>` ends in `>`.
    let starts = |i: usize| i == 0 || c.word(i - 1, BEFORE) || ends(c, i - 1) || c.op(i - 1, ">");
    for i in (0..c.toks.len()).filter(|&i| c.word(i, &["DELETE", "UPDATE", "WITH"]) && starts(i)) {
        out.extend(leads_to(d, c.from(i)));
    }
}

/// Whether token `i` ends a statement: a terminator, or the `;` of a block that MySQL's
/// `DELIMITER` keeps whole.
fn ends(c: Code, i: usize) -> bool {
    c.kind(i) == Some(TokenKind::Delimiter) || c.op(i, ";")
}

/// The tokens of `c` at the level where it starts, a group's opening parenthesis among them but
/// nothing it holds, up to where the statement ends: at a terminator, at the parenthesis that
/// closes around it, or with `c`. And the index of that end.
fn level(c: Code) -> (Vec<usize>, usize) {
    let (mut at, mut i) = (Vec::new(), 0);
    while i < c.toks.len() && c.kind(i) != Some(TokenKind::CloseParen) && !ends(c, i) {
        at.push(i);
        i = c.past(i);
    }
    (at, i.min(c.toks.len()))
}

/// The statement `c` starts with, if it is a `DELETE` or `UPDATE` without a `WHERE`. `with`: the
/// `WITH` before it, one of whose expressions may be what it changes.
fn change(d: Dialect, c: Code, with: Option<Code>) -> Option<Unfiltered> {
    let verb = if c.word(0, &["DELETE"]) {
        "DELETE"
    } else if c.word(0, &["UPDATE"]) {
        "UPDATE"
    } else {
        return None;
    };
    let (at, end) = level(c);
    let find = |from: usize, words: &[&str]| at.iter().copied().find(|&i| i >= from && c.word(i, words));
    if find(0, &["WHERE"]).is_some() {
        return None;
    }
    let mssql = d == Dialect::Mssql;
    let name = |i: usize| {
        let word = c.kind(i) == Some(TokenKind::Word) && is_reserved(d, c.toks[i].text(c.src));
        let mut n = c.name_at(i).filter(|_| !word)?;
        // T-SQL leaves out the schema, or the database: `archive..orders`, `srv...orders`.
        while mssql && c.kind(n.next) == Some(TokenKind::Dot) {
            let part = (n.next..c.toks.len()).find(|&k| c.kind(k) != Some(TokenKind::Dot))?;
            n = c.name_at(part)?;
        }
        Some(n)
    };

    // What stands before the table: `DELETE LOW_PRIORITY FROM t`, `UPDATE OR IGNORE t`, `DELETE TOP
    // (10) FROM t`, `UPDATE ONLY t`.
    let mut i = 1;
    match d {
        Dialect::Mysql => {
            while c.word(i, &["LOW_PRIORITY", "QUICK", "IGNORE"]) {
                i += 1;
            }
        }
        Dialect::Sqlite if c.word(i, &["OR"]) => i += 2,
        Dialect::Mssql if c.word(i, &["TOP"]) => {
            i = c.past(i + 1);
            i += usize::from(c.word(i, &["PERCENT"]));
        }
        _ => {}
    }
    // The words alone are no statement: `ON DELETE CASCADE`, `THEN UPDATE SET …` of a `MERGE`,
    // `UPDATE STATISTICS` and a trigger's `UPDATE(col)`. Every dialect but T-SQL asks for the
    // `FROM` of a `DELETE`, which only MySQL lets stand after the tables (`DELETE o FROM …`).
    let from = if verb == "DELETE" { Some(i).filter(|&i| c.word(i, &["FROM"])) } else { None };
    let is_statement = match (verb, d) {
        ("DELETE", Dialect::Mssql) => from.is_some() || name(i).is_some() || c.kind(i) == Some(TokenKind::Variable),
        ("DELETE", Dialect::Mysql) => find(i, &["FROM"]).is_some(),
        ("DELETE", _) => from.is_some(),
        _ => !c.word(i, &["SET"]) && !(mssql && c.word(i, &["STATISTICS"])) && find(i, &["SET"]).is_some(),
    };
    if !is_statement {
        return None;
    }
    i = from.map_or(i, |f| f + 1);
    if d == Dialect::Postgres && c.word(i, &["ONLY"]) {
        i += 1 + usize::from(c.kind(i + 1) == Some(TokenKind::OpenParen));
    }

    // The table. A name with parentheses is a function's (`UPDATE OPENQUERY(…)`).
    let target = name(i).filter(|n| c.kind(n.next) != Some(TokenKind::OpenParen));
    let last = target.and_then(|n| n.parts().next_back());
    let single = target.filter(|n| n.first == i && n.next == i + 1).map(|n| ident_text(c.src, &c.toks[n.first]));
    let mut table = match last {
        Some(p) => Some(name_part(d, c.src, &c.toks[p])),
        // T-SQL's table variable.
        None => c.toks.get(i).filter(|t| t.kind == TokenKind::Variable).map(|t| t.text(c.src).to_string()),
    };
    let after = target.map_or(i, |n| n.next);

    // What limits it other than a `WHERE`, or may: words, a second table, or a `WITH` expression
    // in the table's place.
    const LIMITS: &[&str] = &["APPLY", "FETCH", "JOIN", "LIMIT", "PARTITION", "PORTION", "STRAIGHT_JOIN", "TABLESAMPLE", "TOP", "USING"];
    let comma = |from: usize, to: usize| at.iter().any(|&k| from <= k && k < to && c.kind(k) == Some(TokenKind::Comma));
    let mut every_row = table.is_some() && find(0, LIMITS).is_none();
    if verb == "UPDATE" {
        every_row &= !comma(after, find(after, &["SET"]).unwrap_or(end));
    }
    if let (Some(name), Some(with)) = (&single, with) {
        let is = |t: &Token| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) && ident_text(c.src, t).eq_ignore_ascii_case(name);
        every_row &= !level(with).0.into_iter().any(|k| is(&with.toks[k]));
    }
    // A `FROM` of its own (not the one of `a IS DISTINCT FROM b`): `UPDATE o SET … FROM orders AS o`
    // and `DELETE o FROM orders o` still change every row, of the table the alias stands for.
    let sources = at.iter().copied().find(|&k| k >= after && c.word(k, &["FROM"]) && !c.word(k - 1, &["DISTINCT"]));
    if let Some(f) = sources {
        let refs = table_refs(d, c.src, &c.toks[f..end]);
        let named = |alias: bool| {
            let is = |n: &str| single.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(n));
            refs.iter().find(|r| if alias { r.alias.as_deref().is_some_and(is) } else { table.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(r.table())) })
        };
        let own = named(true).or_else(|| named(false));
        every_row &= (mssql || (d == Dialect::Mysql && verb == "DELETE")) && own.is_some() && refs.len() == 1 && !comma(f, end);
        if let Some(r) = own {
            table = Some(r.table().to_string());
        }
    }
    Some(Unfiltered { verb, table, every_row, range: c.toks[0].start..c.toks[end - 1].end })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Dialect::*;

    /// What is found in `sql`, as "DELETE orders: every row" or "UPDATE orders".
    fn found(d: Dialect, sql: &str) -> Vec<String> {
        unfiltered(&Script::new(d, sql))
            .into_iter()
            .map(|u| {
                assert!(sql[u.range.clone()].to_uppercase().starts_with(u.verb) || d == Postgres, "{d:?}: {sql}: {:?}", &sql[u.range.clone()]);
                format!("{} {}{}", u.verb, u.table.as_deref().unwrap_or("?"), if u.every_row { ": every row" } else { "" })
            })
            .collect()
    }

    fn check(cases: &[(Dialect, &str, &[&str])]) {
        let wrong: Vec<String> = cases
            .iter()
            .filter(|(d, sql, want)| found(*d, sql) != *want)
            .map(|(d, sql, want)| format!("{d:?}: {sql}\n  is {:?}\n  not {want:?}", found(*d, sql)))
            .collect();
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    /// The plain slip, in every dialect: each row of the table goes.
    #[test]
    fn a_whole_table() {
        for d in Dialect::ALL {
            assert_eq!(found(d, "DELETE FROM orders"), ["DELETE orders: every row"], "{d:?}");
            assert_eq!(found(d, "delete from sales.orders;"), ["DELETE orders: every row"], "{d:?}");
            assert_eq!(found(d, "UPDATE orders SET paid = 1, total = total + 1"), ["UPDATE orders: every row"], "{d:?}");
            assert_eq!(found(d, "DELETE FROM orders WHERE id = 1"), [""; 0], "{d:?}");
            assert_eq!(found(d, "UPDATE orders SET paid = 1 WHERE id = 1;"), [""; 0], "{d:?}");
        }
    }

    /// Only a `WHERE` of the statement's own counts, and words in comments, strings and quoted
    /// names are none.
    #[test]
    fn only_its_own_where_counts() {
        check(&[
            (Postgres, "UPDATE t SET n = (SELECT max(n) FROM u WHERE u.id = 1)", &["UPDATE t: every row"]),
            (Postgres, "DELETE FROM t -- WHERE id = 1", &["DELETE t: every row"]),
            (Postgres, "DELETE FROM t /* WHERE id = 1 */", &["DELETE t: every row"]),
            (Postgres, "UPDATE t SET note = ' WHERE '", &["UPDATE t: every row"]),
            (Postgres, "UPDATE t SET \"where\" = 1", &["UPDATE t: every row"]),
            (Postgres, "DELETE FROM t RETURNING (SELECT 1 WHERE true)", &["DELETE t: every row"]),
            (Postgres, "DELETE FROM t WHERE CURRENT OF c", &[]),
            (Mssql, "DELETE FROM t WHERE CURRENT OF c", &[]),
            (Postgres, "SELECT 'DELETE FROM t'; -- DELETE FROM t", &[]),
            (Postgres, "SELECT \"delete\", \"update\" FROM t", &[]),
            (Mysql, "SELECT 1 # DELETE FROM t", &[]),
            (Mysql, "/*!50000 DELETE FROM t */", &["DELETE t: every row"]),
            (Postgres, "DELETE FROM t WHERE x = 'open", &[]),
        ]);
    }

    /// MySQL and MariaDB skip the content of a version comment that asks for a newer server, so a
    /// `WHERE` or a `LIMIT` in one may not count, and nor may one in a comment that asks for a
    /// newer server than the comment the statement is in.
    #[test]
    fn a_where_that_a_server_may_skip() {
        check(&[
            (Mysql, "DELETE FROM t /*!99999 WHERE id = 1 */", &["DELETE t: every row"]),
            (Mysql, "DELETE FROM t /*!99999 WHERE id = 1 */;", &["DELETE t: every row"]),
            (Mysql, "DELETE FROM t /*M!110000 WHERE id = 1 */", &["DELETE t: every row"]),
            (Mysql, "UPDATE t SET a = 1 /*!80000 WHERE id = 1 */ LIMIT 5", &["UPDATE t"]),
            (Mysql, "DELETE FROM t /*!80000 LIMIT 5 */", &["DELETE t: every row"]),
            (Mysql, "DELETE FROM t /*!80000 WHERE id = 1 /* the first */ AND n = 2 */", &["DELETE t: every row"]),
            (Mysql, "DELETE FROM t /*!80000 WHERE id = 1", &["DELETE t: every row"]),
            (Mysql, "/*!50000 DELETE FROM t */ /*!80000 WHERE id = 1 */", &["DELETE t: every row"]),
            (Mysql, "/*!50000 DELETE FROM t */ /*M! WHERE id = 1 */", &["DELETE t: every row"]),
            (Mysql, "SELECT 1; DELETE FROM t /*!80000 WHERE a = 1 */; DELETE FROM u /*!80000 USE INDEX (i) */ WHERE a = 1", &["DELETE t: every row"]),
            // With a `WHERE` of its own in every reading.
            (Mysql, "DELETE /*!40001 QUICK */ FROM t WHERE id = 1 /*!80000 AND n = 2 */", &[]),
            (Mysql, "DELETE FROM t /*!80000 PARTITION (p) */ WHERE id = 1", &[]),
            (Mysql, "/*!80000 DELETE FROM t WHERE id = 1 */", &[]),
            (Mysql, "/*!80000 DELETE FROM t */ /*!50000 WHERE id = 1 */", &[]),
            // What `mysqldump` writes: a trigger, whose body runs later, and settings.
            (
                Mysql,
                "DELIMITER ;;\n/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER r AFTER INSERT ON t FOR EACH ROW BEGIN\n  \
                 DELETE FROM u;\nEND */;;\nDELIMITER ;\n/*!40101 SET NAMES utf8mb4 */;",
                &[],
            ),
        ]);
        // As many versions as fit: read a few times, not once for each.
        let sql = format!("DELETE FROM t {}", (10_000..60_000).map(|v| format!("/*!{v} , a */")).collect::<String>());
        let started = std::time::Instant::now();
        assert_eq!(found(Mysql, &sql), ["DELETE t: every row"]);
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
    }

    /// Behind a `WITH`: the statement it leads to, and in PostgreSQL the expressions that change
    /// rows themselves. An expression that is the target may hold a limit of its own.
    #[test]
    fn behind_a_with() {
        check(&[
            (Postgres, "WITH x AS (SELECT 1 WHERE true) DELETE FROM t", &["DELETE t: every row"]),
            (Sqlite, "WITH x AS (SELECT 1), y(a, b) AS (SELECT 1, 2) UPDATE t SET a = 1", &["UPDATE t: every row"]),
            (Sqlite, "WITH x AS (SELECT 1) DELETE FROM t WHERE id IN x", &[]),
            (Postgres, "WITH x AS (SELECT id FROM t WHERE a) DELETE FROM t", &["DELETE t: every row"]),
            (Postgres, "WITH gone AS (DELETE FROM t RETURNING *) SELECT * FROM gone WHERE id = 1", &["DELETE t: every row"]),
            (Postgres, "WITH a AS MATERIALIZED (UPDATE t SET n = 1 RETURNING n) DELETE FROM u", &["UPDATE t: every row", "DELETE u: every row"]),
            (Postgres, "WITH gone AS (DELETE FROM t WHERE id = 1 RETURNING *) INSERT INTO log SELECT * FROM gone", &[]),
            (Postgres, "CREATE TABLE log AS WITH gone AS (DELETE FROM t RETURNING *) SELECT * FROM gone", &["DELETE t: every row"]),
            (Postgres, "COPY (DELETE FROM t RETURNING *) TO STDOUT", &["DELETE t: every row"]),
            (Postgres, "WITH update AS (SELECT 1) SELECT * FROM update", &[]),
            (Mssql, "WITH d AS (SELECT TOP 10 * FROM t ORDER BY id) DELETE FROM d", &["DELETE d"]),
            (Mssql, "WITH d AS (SELECT *, ROW_NUMBER() OVER (ORDER BY id) AS n FROM t) DELETE FROM d WHERE n > 1", &[]),
            (Mssql, "WITH d AS (SELECT id FROM t WHERE a = 1) DELETE FROM t", &["DELETE t: every row"]),
            (Mysql, "WITH d AS (SELECT 1) UPDATE t JOIN d SET t.a = 1", &["UPDATE t"]),
        ]);
    }

    /// Limited in another way, it still has no `WHERE`, but it is not said to change every row.
    #[test]
    fn limited_in_another_way() {
        check(&[
            (Postgres, "DELETE FROM t USING u", &["DELETE t"]),
            (Postgres, "UPDATE t SET a = u.a FROM u", &["UPDATE t"]),
            (Sqlite, "UPDATE t SET a = u.a FROM (SELECT 1 AS a WHERE true) AS u", &["UPDATE t"]),
            (Sqlite, "DELETE FROM t LIMIT 5", &["DELETE t"]),
            (Mysql, "DELETE FROM t ORDER BY id LIMIT 5", &["DELETE t"]),
            (Mysql, "UPDATE t SET a = 1 LIMIT 5", &["UPDATE t"]),
            (Mysql, "DELETE o FROM orders o JOIN lines l ON l.id = o.id", &["DELETE orders"]),
            (Mysql, "DELETE a, b FROM a JOIN b ON a.id = b.id", &["DELETE a"]),
            (Mysql, "UPDATE a, b SET a.n = b.n", &["UPDATE a"]),
            (Mysql, "UPDATE a INNER JOIN b ON a.id = b.id SET a.n = 1", &["UPDATE a"]),
            (Mysql, "DELETE FROM t PARTITION (p0)", &["DELETE t"]),
            (Mssql, "DELETE TOP (100) FROM t", &["DELETE t"]),
            (Mssql, "DELETE TOP (10) PERCENT t", &["DELETE t"]),
            (Mssql, "UPDATE TOP (5) t SET a = 1", &["UPDATE t"]),
            (Mssql, "UPDATE o SET a = 1 FROM dbo.orders AS o JOIN lines l ON l.id = o.id", &["UPDATE orders"]),
            (Mssql, "DELETE o FROM orders o, lines l", &["DELETE orders"]),
            (Mssql, "SET ROWCOUNT 500; DELETE FROM t", &["DELETE t"]),
            (Mssql, "SET ROWCOUNT 0; DELETE FROM t", &["DELETE t: every row"]),
            (Mssql, "UPDATE OPENQUERY(srv, 'SELECT a FROM t WHERE id = 1') SET a = 1", &["UPDATE ?"]),
        ]);
    }

    /// Written in the dialect's other ways, it is still every row, and the table is named, not
    /// its alias.
    #[test]
    fn every_row_however_it_is_written() {
        check(&[
            (Postgres, "DELETE FROM ONLY Orders AS o RETURNING o.id", &["DELETE orders: every row"]),
            (Postgres, "DELETE FROM ONLY (orders)", &["DELETE orders: every row"]),
            (Postgres, "UPDATE ONLY \"Orders\" * SET a = b IS DISTINCT FROM c", &["UPDATE Orders: every row"]),
            (Sqlite, "UPDATE OR IGNORE [my orders] SET a = 1", &["UPDATE my orders: every row"]),
            (Sqlite, "DELETE FROM orders AS o INDEXED BY i", &["DELETE orders: every row"]),
            (Mysql, "DELETE LOW_PRIORITY QUICK IGNORE FROM `orders`", &["DELETE orders: every row"]),
            (Mysql, "UPDATE LOW_PRIORITY orders o SET o.a = 1 ORDER BY id", &["UPDATE orders: every row"]),
            (Mysql, "DELETE o FROM orders AS o", &["DELETE orders: every row"]),
            (Mssql, "DELETE orders", &["DELETE orders: every row"]),
            (Mssql, "DELETE [dbo].[Order Lines] OPTION (MAXDOP 1)", &["DELETE Order Lines: every row"]),
            (Mssql, "DELETE FROM archive..orders", &["DELETE orders: every row"]),
            (Mssql, "DELETE FROM archive..orders WHERE id = 1", &[]),
            (Mssql, "UPDATE archive..[Order Lines] SET a = 1", &["UPDATE Order Lines: every row"]),
            (Mssql, "DELETE srv...orders", &["DELETE orders: every row"]),
            (Mssql, "DELETE FROM #work", &["DELETE #work: every row"]),
            (Mssql, "DELETE @rows", &["DELETE @rows: every row"]),
            (Mssql, "UPDATE o SET a = 1, b = 2 FROM dbo.orders AS o", &["UPDATE orders: every row"]),
            (Mssql, "DELETE o FROM orders o", &["DELETE orders: every row"]),
            (Mssql, "UPDATE t WITH (TABLOCK) SET a = 1 OUTPUT deleted.a, inserted.a INTO @log", &["UPDATE t: every row"]),
        ]);
    }

    /// T-SQL runs what an `IF`, a `WHILE` or a block holds, needs no `;` between statements, and
    /// lets an `INSERT` read the rows a `DELETE` gives.
    #[test]
    fn inside_tsql_blocks() {
        check(&[
            (Mssql, "IF @x = 1 DELETE FROM t ELSE UPDATE u SET a = 1", &["DELETE t: every row", "UPDATE u: every row"]),
            (Mssql, "WHILE @i < 3 BEGIN DELETE FROM t WHERE a = 1; UPDATE u SET a = 1; SET @i += 1 END", &["UPDATE u: every row"]),
            (Mssql, "BEGIN TRY DELETE FROM t END TRY BEGIN CATCH THROW END CATCH", &["DELETE t: every row"]),
            (Mssql, "BEGIN TRAN DELETE FROM t ROLLBACK", &["DELETE t: every row"]),
            (Mssql, "DELETE FROM t\nSELECT * FROM t WHERE id = 1", &["DELETE t: every row"]),
            (Mssql, "SELECT * FROM t\nDELETE FROM u\nGO\nUPDATE t SET a = 1", &["DELETE u: every row", "UPDATE t: every row"]),
            (Mssql, "INSERT INTO log SELECT id FROM (DELETE FROM t OUTPUT deleted.id) AS d WHERE id > 1", &["DELETE t: every row"]),
            (Mssql, "IF EXISTS (SELECT 1 FROM t WHERE a = 1) DELETE FROM t WHERE a = 1", &[]),
        ]);
    }

    /// The words of other statements.
    #[test]
    fn other_statements_with_the_words() {
        check(&[
            (Mssql, "UPDATE STATISTICS dbo.orders WITH FULLSCAN", &[]),
            (Mssql, "UPDATE STATISTICS dbo.orders\nSET NOCOUNT ON", &[]),
            (Postgres, "UPDATE statistics SET n = 1", &["UPDATE statistics: every row"]),
            (Postgres, "INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 1", &[]),
            (Sqlite, "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x WHERE 1 ON CONFLICT DO UPDATE SET a = 1", &[]),
            (Mysql, "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = 1", &[]),
            (Postgres, "SELECT * FROM t FOR UPDATE", &[]),
            (Postgres, "SELECT * FROM t FOR NO KEY UPDATE OF t", &[]),
            (Mssql, "DECLARE c CURSOR FOR SELECT a FROM t FOR UPDATE OF a", &[]),
            (Postgres, "CREATE TABLE t (id int REFERENCES u ON DELETE CASCADE ON UPDATE SET NULL)", &[]),
            (Mssql, "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES u (id) ON DELETE CASCADE ON UPDATE SET NULL", &[]),
            (Mssql, "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES u (id) ON DELETE NO ACTION ON UPDATE NO ACTION", &[]),
            (Mssql, "CREATE TABLE t (a int REFERENCES u (id) ON DELETE NO ACTION)", &[]),
            (Mysql, "CREATE TABLE t (at TIMESTAMP ON UPDATE CURRENT_TIMESTAMP, b CHAR(3) CHARACTER SET utf8mb4)", &[]),
            (Mssql, "MERGE t USING u ON t.id = u.id WHEN MATCHED THEN UPDATE SET a = 1 WHEN NOT MATCHED BY SOURCE THEN DELETE;", &[]),
            (Postgres, "MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN DO NOTHING", &[]),
            (Postgres, "GRANT DELETE, UPDATE ON t TO reader", &[]),
            (Mssql, "GRANT DELETE, UPDATE ON t TO reader", &[]),
            (Mssql, "REVOKE DELETE FROM reader", &[]),
            (Mssql, "DENY UPDATE ON t (a) TO reader", &[]),
            (Mssql, "CREATE SECURITY POLICY p ADD BLOCK PREDICATE s.f(a) ON dbo.t AFTER UPDATE, ADD BLOCK PREDICATE s.f(a) ON dbo.t BEFORE DELETE", &[]),
            (Mssql, "CREATE DATABASE AUDIT SPECIFICATION s FOR SERVER AUDIT a ADD (DELETE, UPDATE ON dbo.t BY public)", &[]),
            (Mysql, "TRUNCATE t; REPLACE INTO t VALUES (1)", &[]),
            (Mysql, "ANALYZE TABLE t UPDATE HISTOGRAM ON a", &[]),
        ]);
    }

    /// The body of a trigger, routine, event, rule or prepared statement runs later, if ever.
    #[test]
    fn bodies_that_do_not_run_now() {
        check(&[
            (Mssql, "CREATE PROCEDURE p AS\nBEGIN\n  DELETE FROM t;\n  UPDATE u SET a = 1;\nEND", &[]),
            (Mssql, "CREATE OR ALTER TRIGGER r ON t AFTER DELETE, UPDATE AS IF UPDATE(a) DELETE FROM u", &[]),
            (Mssql, "ALTER PROC p AS DELETE FROM t\nGO\nDELETE FROM u", &["DELETE u: every row"]),
            (Sqlite, "CREATE TRIGGER r AFTER DELETE ON t BEGIN DELETE FROM u; UPDATE v SET a = 1; END; DELETE FROM w", &["DELETE w: every row"]),
            (Postgres, "CREATE FUNCTION f() RETURNS void LANGUAGE sql BEGIN ATOMIC DELETE FROM t; END", &[]),
            (Postgres, "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS $$ DELETE FROM t $$", &[]),
            (Postgres, "CREATE RULE r AS ON DELETE TO t DO INSTEAD (DELETE FROM u; DELETE FROM v)", &[]),
            (Postgres, "PREPARE p AS WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d", &[]),
            (Mysql, "DELIMITER //\nCREATE PROCEDURE p() BEGIN DELETE FROM t; END//\nDELIMITER ;\nDELETE FROM u;", &["DELETE u: every row"]),
            (Mysql, "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO DELETE FROM t", &[]),
        ]);
    }

    /// An `EXPLAIN` only plans; one that analyzes runs the statement, and so does MariaDB's
    /// `ANALYZE`.
    #[test]
    fn explained_statements() {
        check(&[
            (Postgres, "EXPLAIN DELETE FROM t", &[]),
            (Postgres, "EXPLAIN (VERBOSE) WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d", &[]),
            (Postgres, "EXPLAIN ANALYZE DELETE FROM t", &["DELETE t: every row"]),
            (Postgres, "EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1", &["UPDATE t: every row"]),
            (Mysql, "EXPLAIN UPDATE t SET a = 1", &[]),
            (Mysql, "EXPLAIN ANALYZE DELETE a FROM a JOIN b ON a.id = b.id", &["DELETE a"]),
            (Sqlite, "EXPLAIN QUERY PLAN DELETE FROM t", &[]),
            (Sqlite, "EXPLAIN DELETE FROM t", &[]),
            // MariaDB.
            (Mysql, "ANALYZE DELETE FROM t", &["DELETE t: every row"]),
            (Mysql, "ANALYZE FORMAT=JSON UPDATE t SET a = 1", &["UPDATE t: every row"]),
            (Mysql, "ANALYZE FORMAT", &[]),
            (Mysql, "SET STATEMENT max_statement_time = 5 FOR DELETE FROM t", &["DELETE t: every row"]),
        ]);
    }

    /// PostgreSQL's `DO` and MariaDB's blocks outside a routine run at once.
    #[test]
    fn blocks_that_run_now() {
        let sql = "DO $x$ BEGIN\n  UPDATE t SET a = 1 WHERE id = 1;\n  IF true THEN DELETE FROM u; END IF;\nEND $x$";
        let script = Script::new(Postgres, sql);
        let u = unfiltered(&script);
        assert_eq!(u.len(), 1, "{u:?}");
        assert_eq!((&sql[u[0].range.clone()], u[0].every_row), ("DELETE FROM u", true));
        check(&[
            (Postgres, "DO 'BEGIN DELETE FROM t; END'", &["DELETE t: every row"]),
            (Postgres, "DO LANGUAGE plpgsql $$ BEGIN DELETE FROM t; END $$", &["DELETE t: every row"]),
            (Postgres, "DO LANGUAGE 'plpgsql' $$ BEGIN DELETE FROM t; END $$", &["DELETE t: every row"]),
            (Postgres, "DO $$ BEGIN DELETE FROM t; END $$ LANGUAGE 'plpgsql'", &["DELETE t: every row"]),
            (Postgres, "DO $$ DECLARE r record; BEGIN FOR r IN DELETE FROM t RETURNING * LOOP NULL; END LOOP; END $$", &["DELETE t: every row"]),
            (Postgres, "DO $$ BEGIN FOR r IN UPDATE t SET a = 1 WHERE b = 2 RETURNING * LOOP NULL; END LOOP; END $$", &[]),
            (Postgres, "DO $$ BEGIN MERGE INTO t USING u ON a = b WHEN MATCHED THEN UPDATE SET a = 1; END $$", &[]),
            (Postgres, "DO $$ BEGIN PERFORM 1; WITH x AS (DELETE FROM t RETURNING a) INSERT INTO u SELECT a FROM x; END $$", &["DELETE t: every row"]),
            (Mysql, "DELIMITER //\nBEGIN NOT ATOMIC DELETE FROM t; UPDATE u SET a = 1 WHERE b = 2; END//", &["DELETE t: every row"]),
        ]);
    }

    /// Statements that are not whole yet, and an `UPDATE` that is none, are no slip: the server
    /// refuses them.
    #[test]
    fn unfinished_statements() {
        for d in Dialect::ALL {
            for sql in ["DELETE", "UPDATE", "UPDATE orders", "DELETE FROM", "WITH", "WITH x AS (DELETE", "DO", "SET STATEMENT", "UPDATE SET a = 1", "("] {
                let _ = found(d, sql);
            }
            assert_eq!(found(d, "UPDATE orders"), [""; 0], "{d:?}");
        }
    }

    /// In the order of the text, each where it stands.
    #[test]
    fn each_has_its_place() {
        let sql = "SELECT 1;\nDELETE FROM a;\nIF 1 = 1 BEGIN UPDATE b SET n = 1; DELETE FROM c END";
        let places: Vec<&str> = unfiltered(&Script::new(Mssql, sql)).into_iter().map(|u| &sql[u.range]).collect();
        assert_eq!(places, ["DELETE FROM a", "UPDATE b SET n = 1", "DELETE FROM c"]);
    }
}
