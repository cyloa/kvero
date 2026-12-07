//! Comparisons in a Local statement between columns whose text rules differ (PLAN section 9,
//! known limits). SQLite compares two values by one collation: the one the query names with
//! `COLLATE`, else the left operand's when it is a column, else the right one's; a computed value
//! (a function's result, a `CASE`, a subquery's result) has none of its own. A pinned
//! case-insensitive SQL Server key joined with an exact PostgreSQL one thus matches or not
//! depending on which side of `=` it is written, and `lower(a.code) = b.code` goes by `b.code`'s
//! rule. The rows of a `UNION`, `INTERSECT` or `EXCEPT` are compared, to drop duplicates and to
//! sort them, by the collation of the first arm's column that has one, and so are those of a
//! `UNION ALL` in a subquery for a `DISTINCT`, `GROUP BY` or `ORDER BY`. Scalar `min`, `max` and
//! `nullif` compare their arguments by the first one's collation that has one. The user is told
//! which rule a statement used, before its rows come.
//!
//! The statement is not parsed here: SQLite's own program for it (`EXPLAIN`) shows each
//! comparison it makes, with the collation it makes it by, and where its operands come from
//! ([`program`]). A comparison of two registers (`Eq`, `Lt`, …) names its collation; a search of
//! an index (`SeekGE`, `IdxGT`, `Found`, …) compares key registers with the index's columns by
//! the index's collations, and so does a sort or a table SQLite builds with a key (for an `IN`
//! list, a `DISTINCT`, a `UNION`) with the records inserted into it; `Compare` compares two rows
//! of a `UNION`'s arms by its key's; `CollSeq` names the collation of the `min`, `max` or
//! `nullif` after it. Each operand is traced back to the table columns it was read or computed
//! from ([`catalog`]); in a `RETURNING` clause, a value of the row just written is that row's
//! column.
//!
//! The statement waits for its notices, so reading them takes its work from one budget of a few
//! milliseconds ([`budget`]), which the run's cancel ends too; a program too large for it gets no
//! notice.
//!
//! A `COLLATE` the user wrote decides the comparison it stands in, and that one alone: the
//! program is read for the statement with each collation it names replaced by one of its own
//! (`kvero_user_0`, …, registered on every Local connection as binary), so a comparison by one of
//! those is the user's choice, and every other one is still told.
//!
//! Where an operand cannot be traced (an aggregate's result, a value the walk cannot follow), or
//! where what the program shows is not what SQLite's rules give for the operands found (then
//! they were not found right), nothing is said: a notice that is missing costs less than a wrong
//! one.

use std::borrow::Cow;
use std::sync::atomic::AtomicBool;

use rusqlite::Connection;

use kvero_core::driver::{Engine, Message};
use kvero_core::sql::{Dialect, TokenKind, tokenize};

use budget::Budget;
use catalog::{Catalog, TableColumn};
use instructions::{compared_arguments, compared_fields, key_collations};
use program::{Cursor, Program, Source, Val};

mod budget;
mod catalog;
mod flow;
mod instructions;
mod program;

/// The start of the names that stand for the collations a statement names when its program is
/// read for the notices.
const MARK: &str = "kvero_user_";

/// Whether `name` is a collation that stands for one the statement named ([`MARK`]). Each Local
/// connection registers such a name as binary when SQLite first meets it.
pub(crate) fn is_mark(name: &str) -> bool {
    name.len() > MARK.len() && name[..MARK.len()].eq_ignore_ascii_case(MARK) && name[MARK.len()..].bytes().all(|b| b.is_ascii_digit())
}

/// The notices for the statement `sql` on `conn`, each naming two columns of different text
/// rules that it compares and the rule it compares them by. None for a statement that is no
/// query or change of rows, none when SQLite cannot explain it, and none when reading its program
/// takes more than a few milliseconds' work ([`budget::WORK`]) or the run is cancelled
/// (`cancel` set) meanwhile: the statement waits for them.
pub(crate) fn notices(conn: &Connection, sql: &str, cancel: &AtomicBool) -> Vec<Message> {
    within(conn, sql, &Budget::new(budget::WORK, cancel)).unwrap_or_default()
}

/// The notices for `sql` read within `budget`: None once it is spent.
fn within(conn: &Connection, sql: &str, budget: &Budget<'_>) -> Option<Vec<Message>> {
    let Some(text) = explained(conn, sql) else { return Some(Vec::new()) };
    let program = Program::of(conn, &text, budget);
    let mut told: Vec<Notice> = Vec::new();
    if let Some(program) = &program {
        let mut catalog = Catalog::new(conn, budget);
        for c in comparisons(program, budget) {
            if budget.spent() {
                break;
            }
            if is_mark(&c.applied) {
                continue;
            }
            let (Some(a), Some(b)) = (operand(&mut catalog, program, &c.a), operand(&mut catalog, program, &c.b)) else { continue };
            if let Some(n) = Notice::new(a, b, &c.applied, c.kind)
                && !told.contains(&n)
            {
                told.push(n);
            }
        }
    }
    (!budget.spent()).then(|| told.iter().map(|n| Message::info(n.text())).collect())
}

/// The text whose program is read for the notices: `sql`, with each collation it names replaced
/// by a [`MARK`] of its own. None when `sql` compares nothing: when it is no query or change of
/// rows (a PRAGMA, which SQLite may carry out as it prepares it), or when it has no comparison in
/// its words (no `IN`, `BETWEEN`, `CASE`, `IS`, join by `USING` or `NATURAL`, `UNION`,
/// `INTERSECT`, `EXCEPT`, `min`, `max` or `nullif`) and `conn`'s files have no view, which could
/// compare where the statement only names it. Asking for the views costs less than reading a
/// program.
fn explained<'s>(conn: &Connection, sql: &'s str) -> Option<Cow<'s, str>> {
    let tokens: Vec<_> = tokenize(Dialect::Sqlite, sql).into_iter().filter(|t| !t.kind.is_trivia()).collect();
    if !tokens.first()?.is_word(sql, &["SELECT", "WITH", "VALUES", "INSERT", "UPDATE", "DELETE", "REPLACE"]) {
        return None;
    }
    let compares = tokens.iter().any(|t| match t.kind {
        TokenKind::Operator => ["=", "==", "<", ">", "<=", ">=", "!=", "<>"].iter().any(|op| t.is_op(sql, op)),
        TokenKind::Word => t.is_word(sql, &["IN", "BETWEEN", "CASE", "USING", "NATURAL", "IS", "UNION", "INTERSECT", "EXCEPT", "MIN", "MAX", "NULLIF"]),
        _ => false,
    });
    if !compares && !has_views(conn) {
        return None;
    }
    let mut out = String::new();
    let mut done = 0;
    let collates = tokens.iter().enumerate().filter(|(_, t)| t.is_word(sql, &["COLLATE"]));
    for (k, (i, _)) in collates.enumerate() {
        let name = tokens.get(i + 1)?;
        if !matches!(name.kind, TokenKind::Word | TokenKind::QuotedIdent | TokenKind::String) {
            return None;
        }
        out.push_str(&sql[done..name.start]);
        out.push_str(&format!("{MARK}{k}"));
        done = name.end;
    }
    if done == 0 {
        return Some(Cow::Borrowed(sql));
    }
    out.push_str(&sql[done..]);
    Some(Cow::Owned(out))
}

/// Whether a file of `conn` (the main one, the temporary one, an attached one) holds a view.
fn has_views(conn: &Connection) -> bool {
    let Ok(mut files) = conn.prepare("SELECT name FROM pragma_database_list") else { return true };
    let Ok(names) = files.query_map([], |r| r.get::<_, String>(0)).and_then(|r| r.collect::<Result<Vec<_>, _>>()) else { return true };
    names.iter().any(|name| {
        let q = Engine::Sqlite.quote_ident(name);
        conn.query_row(&format!("SELECT EXISTS (SELECT 1 FROM {q}.sqlite_schema WHERE type = 'view')"), [], |r| r.get::<_, bool>(0)).unwrap_or(true)
    })
}

/// How two values come to be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// As the two operands of a comparison (`=`, `<`, `IN`, a join).
    Operands,
    /// As the same column of two arms of a `UNION`, `INTERSECT` or `EXCEPT`.
    Arms,
    /// As two arguments of a scalar `min`, `max` or `nullif`.
    Arguments,
}

/// A comparison the program makes: of `a` and `b` by the collation `applied`.
struct Compared {
    a: Val,
    b: Val,
    applied: String,
    kind: Kind,
}

/// Every comparison of two values in `program` that a collation decides; none once `budget` is
/// spent.
fn comparisons(program: &Program, budget: &Budget) -> Vec<Compared> {
    let mut out = Vec::new();
    for (at, op) in program.ops.iter().enumerate() {
        if !budget.spend(1) {
            return Vec::new();
        }
        match op.code.as_str() {
            "Eq" | "Ne" | "Lt" | "Le" | "Gt" | "Ge" => {
                // `EXPLAIN` writes the collation as `ci-8` (its name, at most 18 bytes of it, and
                // the text encoding); none is BINARY.
                let applied = op.p4.as_deref().map_or("BINARY", |p| p.rsplit_once('-').map_or(p, |(name, _)| name));
                out.push(Compared { a: program.operand(at, op.p3), b: program.operand(at, op.p1), applied: applied.to_string(), kind: Kind::Operands });
            }
            // The arguments of a scalar `min`, `max` or `nullif`, which compares them by the
            // collation this names: the first argument's that has one.
            "CollSeq" => {
                let Some(n) = compared_arguments(&program.ops, at + 1) else { continue };
                let applied = op.p4.as_deref().map_or("BINARY", |p| p.rsplit_once('-').map_or(p, |(name, _)| name));
                let first = program.ops[at + 1].p2;
                for i in 0..n {
                    for j in i + 1..n {
                        let (a, b) = (program.operand(at + 1, first + i), program.operand(at + 1, first + j));
                        out.push(Compared { a, b, applied: applied.to_string(), kind: Kind::Arguments });
                    }
                }
            }
            // Two rows of registers by a key: the arms of a compound select merged in order,
            // the columns in the order of the key (a permuted one, for an `ORDER BY` of other
            // columns, says which). A register that holds the rows of several arms (the previous
            // row, or the rows of a compound select that is itself an arm) is compared as each.
            "Compare" => {
                let (Some(keys), Some(fields)) = (op.p4.as_deref().and_then(key_collations), compared_fields(&program.ops, at)) else { continue };
                for (applied, k) in keys.iter().zip(fields) {
                    let (ours, theirs) = (program.choices(at, op.p1 + k), program.choices(at, op.p2 + k));
                    if !budget.spend((ours.len() * theirs.len()) as u64) {
                        return Vec::new();
                    }
                    for a in &ours {
                        for b in &theirs {
                            out.push(Compared { a: a.clone(), b: b.clone(), applied: applied.clone(), kind: Kind::Arms });
                        }
                    }
                }
            }
            "SeekGE" | "SeekGT" | "SeekLE" | "SeekLT" | "IdxGE" | "IdxGT" | "IdxLE" | "IdxLT" | "Found" | "NotFound" | "NoConflict" | "IfNoHope" => {
                let Some(keys) = program.key_collations(op.p1) else { continue };
                // The key is in registers (`P4` of them), or a record in one when `P4` is 0.
                let n = op.p4.as_deref().and_then(|p| p.parse::<i64>().ok()).unwrap_or(0);
                for (k, applied) in keys.iter().enumerate().take(if n > 0 { n as usize } else { keys.len() }) {
                    let k = k as i64;
                    let probe = if n > 0 { program.val(at, op.p3 + k) } else { program.field(at, op.p3, k) };
                    let held = match program.cursor(op.p1) {
                        Some(Cursor::Stored { .. }) => vec![Val::Column(Source { cursor: op.p1, column: k })],
                        _ => program.inserted(op.p1, k),
                    };
                    for h in held {
                        out.push(Compared { a: probe.clone(), b: h, applied: applied.clone(), kind: Kind::Operands });
                    }
                }
            }
            // A sort or a table SQLite builds with a key compares the records inserted into it
            // with each other: those of different places of the program are a compound select's
            // arms (an `IN` list's, a subquery's in `FROM`).
            "OpenEphemeral" | "OpenAutoindex" | "SorterOpen" => {
                let Some(keys) = op.p4.as_deref().and_then(key_collations) else { continue };
                for (k, applied) in keys.iter().enumerate() {
                    let held = program.inserted_choices(op.p1, k as i64);
                    for (i, a) in held.iter().enumerate() {
                        if !budget.spend(held.len() as u64) {
                            return Vec::new();
                        }
                        for b in &held[i + 1..] {
                            out.push(Compared { a: a.clone(), b: b.clone(), applied: applied.clone(), kind: Kind::Arms });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A value compared, as the user knows it: a column, or a value computed from columns that share
/// one rule.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Operand {
    /// The columns, each once.
    columns: Vec<TableColumn>,
    /// Whether it is the column itself, which carries its collation; a computed value carries
    /// none.
    column: bool,
    /// The rule of its columns.
    collation: String,
    /// Whether its columns hold numbers.
    numeric: bool,
}

impl Operand {
    /// How the notice names it: `o.code`, or `a value computed from o.code`.
    fn name(&self) -> String {
        let names: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
        if self.column { names.join(" and ") } else { format!("a value computed from {}", names.join(" and ")) }
    }

    /// The collation SQLite takes from it for a comparison.
    fn carried(&self) -> Option<&str> {
        self.column.then_some(self.collation.as_str())
    }
}

/// `v` as the user knows it. None for what is no column or not computed from columns, for a
/// column the file does not name, and for a value computed from columns of different rules
/// (which of them it would be compared by is not one of theirs).
fn operand(catalog: &mut Catalog, program: &Program, v: &Val) -> Option<Operand> {
    let (sources, column) = match v {
        Val::Column(s) => (vec![*s], true),
        Val::Computed(s) => (s.iter().copied().collect(), false),
        _ => return None,
    };
    let mut columns: Vec<TableColumn> = Vec::new();
    for s in sources {
        let c = catalog.column(program, s)?;
        if !columns.contains(&c) {
            columns.push(c);
        }
    }
    let first = columns.first()?;
    if columns.iter().any(|c| !c.collation.eq_ignore_ascii_case(&first.collation)) {
        return None;
    }
    let (collation, numeric) = (first.collation.clone(), columns.iter().all(|c| c.numeric));
    Some(Operand { columns, column, collation, numeric })
}

/// Whether the collation `applied`, as the program names it, is `name`: `EXPLAIN` writes at most
/// 18 bytes of a comparison's collation.
fn applies(applied: &str, name: &str) -> bool {
    applied.eq_ignore_ascii_case(name) || (applied.len() == 18 && name.get(..18).is_some_and(|n| n.eq_ignore_ascii_case(applied)))
}

/// Two values of different text rules compared by one of them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    /// The value whose rule the comparison used (when it is one of theirs), and the other.
    first: Operand,
    second: Operand,
    /// The collation it used, by its full name.
    applied: String,
    kind: Kind,
}

impl Notice {
    /// For `a` and `b` compared by the collation `applied`: None when their rules are the same,
    /// when one of them holds numbers and compares exactly (its rule says nothing about text),
    /// and when `applied` is not what SQLite's rules give for them (then they were not traced
    /// right) or could be either's.
    fn new(a: Operand, b: Operand, applied: &str, kind: Kind) -> Option<Notice> {
        if a.collation.eq_ignore_ascii_case(&b.collation) || [&a, &b].iter().any(|o| o.numeric && o.collation.eq_ignore_ascii_case("BINARY")) {
            return None;
        }
        let carried: Vec<&str> = [a.carried(), b.carried()].into_iter().flatten().collect();
        let rule = if carried.is_empty() { vec!["BINARY"] } else { carried };
        if !rule.iter().any(|r| applies(applied, r)) {
            return None;
        }
        let (by_a, by_b) = (applies(applied, &a.collation), applies(applied, &b.collation));
        let (first, second) = match (by_a, by_b) {
            (true, true) => return None,
            (false, true) => (b, a),
            _ => (a, b),
        };
        let applied = if by_a || by_b { first.collation.clone() } else { "BINARY".to_string() };
        Some(Notice { first, second, applied, kind })
    }

    fn text(&self) -> String {
        let (a, b, by) = (&self.first, &self.second, &self.applied);
        let (an, ac, bn, bc) = (a.name(), &a.collation, b.name(), &b.collation);
        // The rules of the two that the comparison did not use.
        let others: Vec<String> = [ac, bc].into_iter().filter(|c| !c.eq_ignore_ascii_case(by)).map(|c| format!("COLLATE {c}")).collect();
        let others = others.join(" or ");
        match (self.kind, a.column, b.column) {
            (Kind::Operands, true, true) => format!(
                "{an} (COLLATE {ac}) is compared with {bn} (COLLATE {bc}) by {by}: SQLite compares two columns by the collation of the one on the \
                 left. Write {others} after either column to compare by the other's."
            ),
            (Kind::Operands, true, false) | (Kind::Operands, false, true) => format!(
                "{an} (COLLATE {ac}) is compared with {bn} (COLLATE {bc}) by {by}: a computed value (a function's result, a CASE, a subquery's \
                 result) has no collation of its own, so SQLite compares by the column's. Write {others} after either side to compare by the other's."
            ),
            (Kind::Operands, false, false) => format!(
                "{an} (COLLATE {ac}) is compared with {bn} (COLLATE {bc}) by BINARY: a computed value (a function's result, a CASE, a subquery's \
                 result) has no collation of its own, and neither side is a column. Write {others} after either side to compare by that rule."
            ),
            (Kind::Arguments, ..) => format!(
                "{an} (COLLATE {ac}) is compared with {bn} (COLLATE {bc}) by {by}: min, max and nullif compare their arguments by the \
                 collation of the first one that has one (a computed value has none). Write {others} after the first argument to compare by \
                 that rule."
            ),
            (Kind::Arms, ..) => format!(
                "{an} (COLLATE {ac}) and {bn} (COLLATE {bc}) are compared by {by}: SQLite compares the rows of a UNION, INTERSECT or EXCEPT, to \
                 drop duplicates and to sort them (and those of a UNION ALL for a DISTINCT, GROUP BY or ORDER BY), by the collation of the first \
                 arm's column that has one (a computed value, also a CASE, has none). Write {others} after the first arm's column to compare by \
                 that rule."
            ),
        }
    }
}

#[cfg(test)]
mod tests;
