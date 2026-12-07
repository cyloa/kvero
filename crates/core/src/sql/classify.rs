//! What the statements of a text read and change, read from their tokens and heads: the
//! questions asked of a text around its run, which [`crate::query`] routes here for SQL and
//! answers itself for KQL. The table that names a result, the tables a safety question names,
//! whether a run changes the session or the schema or may drop a temporary table, and the
//! statements of a batch when each only reads.

use std::ops::Range;

use super::{Dialect, Script, Stmt, Token, TokenKind, ident_text, table_refs};

/// The first table the outermost query of `src` reads from (not one inside a CTE or a
/// subquery), as written: the last part of a dotted name, without its quotes. The statements
/// are taken in turn, each from its own top level; the first with a `FROM` there answers.
pub(crate) fn first_table(dialect: Dialect, src: &str) -> Option<String> {
    let script = Script::new(dialect, src);
    let (code, from) = script.statements().find_map(|s| {
        let code = s.code();
        let (from, _) = code.depths().find(|&(i, depth)| depth == 0 && code.word(i, &["FROM"]))?;
        Some((code, from))
    })?;
    let last = code.name_at(from + 1)?.parts().next_back()?;
    Some(ident_text(src, &code.toks[last]))
}

/// The tables the statements of `script` name ([`table_refs`]), each once, its case ignored as
/// SQL ignores it, in the order they first come.
pub(crate) fn named_tables(script: &Script) -> Vec<String> {
    let mut tables: Vec<String> = Vec::new();
    for s in script.statements() {
        for t in table_refs(script.dialect(), script.src(), s.tokens()) {
            let name = t.table();
            if !name.is_empty() && !tables.iter().any(|x| x.eq_ignore_ascii_case(name)) {
                tables.push(name.to_string());
            }
        }
    }
    tables
}

/// Whether running `src` gives the session something a fresh one would not have: a setting (a
/// statement that starts with `SET`, apart from SQL Server's `SET NOCOUNT`, also one that an
/// `IF` or a block runs) or a temporary table. `USE` does not count: a full export follows the
/// session's database itself. A guess from the words that errs towards yes.
pub(crate) fn changes_session(dialect: Dialect, src: &str) -> bool {
    let script = Script::new(dialect, src);
    let mssql = dialect == Dialect::Mssql;
    let setting = |s: &Stmt| {
        let h = s.head();
        h.first_is(&["SET"]) && !(mssql && h.words().nth(1).is_some_and(|w| w.eq_ignore_ascii_case("NOCOUNT")))
    };
    // `#orders` and `##orders` are SQL Server's temporary tables.
    let temporary = |t: &Token| t.is_word(src, &["TEMP", "TEMPORARY"]) || (mssql && t.kind == TokenKind::Word && t.text(src).starts_with('#'));
    any_statement(&script, setting) || script.code().iter().any(temporary)
}

/// Whether running `src` may add, drop or reshape tables: a statement that creates, drops,
/// alters, renames, attaches or detaches (behind an EXPLAIN too), also one that an `IF` or a
/// block runs in T-SQL. A guess: what it is for costs little when it errs.
pub(crate) fn changes_schema(dialect: Dialect, src: &str) -> bool {
    any_statement(&Script::new(dialect, src), |s| s.head().verb_is(&["CREATE", "DROP", "ALTER", "RENAME", "ATTACH", "DETACH"]))
}

/// Whether running `src` may have dropped a temporary table: a `DROP`, or PostgreSQL's
/// `DISCARD`, also one that an `IF` or a block runs in T-SQL (`IF OBJECT_ID('tempdb..#t') IS
/// NOT NULL DROP TABLE #t`, how SQL Server 2012 and 2014 drop one).
pub(crate) fn may_drop_tables(dialect: Dialect, src: &str) -> bool {
    any_statement(&Script::new(dialect, src), |s| s.head().verb_is(&["DROP", "DISCARD"]))
}

/// Whether `f` holds for a statement of `script`, or for one that a statement holds at any
/// depth ([`Stmt::held`]: in T-SQL what an `IF`, a `WHILE` or a block runs). A stack rather
/// than recursion, as in [`super::tally`]: an `IF` may hold another `IF` as deep as the text
/// goes.
fn any_statement(script: &Script, f: impl Fn(&Stmt) -> bool) -> bool {
    let mut open: Vec<Stmt> = script.statements().collect();
    while let Some(s) = open.pop() {
        if f(&s) {
            return true;
        }
        open.extend(s.held());
    }
    false
}

/// Where the statements of `src` are, in order, when every one of them is a plain read
/// ([`Stmt::reads`]); None when one is not.
pub(crate) fn statements_if_all_read(dialect: Dialect, src: &str) -> Option<Vec<Range<usize>>> {
    let script = Script::new(dialect, src);
    script.statements().all(|s| s.reads()).then(|| script.statements().map(|s| s.range()).collect())
}
