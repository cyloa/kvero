//! A text that only begins a transaction, marks a savepoint in it or rolls it back: the steps
//! around a careful change on production, which change nothing themselves
//! ([`begins_or_rolls_back`]).

use super::Dialect;
use super::code::Code;
use super::lexer::TokenKind;
use super::script::Script;

/// Whether `sql` is nothing but statements that begin a transaction, mark a savepoint or roll
/// back, so that running it changes no data. `open`: a transaction is open where it runs, or may
/// be: MySQL and MariaDB commit it when another begins.
///
/// Everything else answers no, and so does every doubt: a `COMMIT` and its other names (`END`),
/// `RELEASE` (which commits in SQLite where the savepoint began the transaction), PostgreSQL's
/// `ROLLBACK PREPARED` (it ends a transaction another session prepared), `XA` and T-SQL's
/// distributed or marked transactions, and a text with nothing to run.
pub fn begins_or_rolls_back(dialect: Dialect, sql: &str, open: bool) -> bool {
    let script = Script::new(dialect, sql);
    let mut statements = script.statements().peekable();
    !script.unterminated()
        && script.commands().is_empty()
        && statements.peek().is_some()
        && statements.all(|s| match step(dialect, s.code()) {
            Some(Step::Begin) => !(open && dialect == Dialect::Mysql),
            Some(Step::Mark | Step::RollBack) => true,
            None => false,
        })
}

/// What a statement does to the session's transaction, other than commit it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Begin,
    Mark,
    RollBack,
}

/// The step the statement `c` is, when it is one of these to its last word.
fn step(d: Dialect, c: Code) -> Option<Step> {
    const TRANSACTION: &[&str] = &["TRAN", "TRANSACTION"];
    // How a transaction may be begun: what it may read and whether it may write, which say
    // nothing of a change made.
    const MODES: &[&str] = &[
        "COMMITTED", "CONSISTENT", "DEFERRABLE", "ISOLATION", "LEVEL", "NOT", "ONLY", "READ", "REPEATABLE", "SERIALIZABLE", "SNAPSHOT", "UNCOMMITTED", "WITH",
        "WRITE",
    ];
    let mut at = 0;
    // Each takes the next word, if it is one of these.
    let mut takes = |words: &[&str]| {
        let is = c.word(at, words);
        at += usize::from(is);
        is
    };
    let mssql = d == Dialect::Mssql;
    let (step, name) = if takes(&["START"]) {
        if mssql || d == Dialect::Sqlite || !takes(&["TRANSACTION"]) {
            return None;
        }
        (Step::Begin, Name::No)
    } else if takes(&["BEGIN"]) {
        match d {
            // `BEGIN` alone opens a block there.
            Dialect::Mssql if !takes(TRANSACTION) => return None,
            Dialect::Mssql => {}
            Dialect::Postgres => _ = takes(&["WORK", "TRANSACTION"]),
            Dialect::Mysql => _ = takes(&["WORK"]),
            Dialect::Sqlite => {
                takes(&["DEFERRED", "IMMEDIATE", "EXCLUSIVE"]);
                takes(&["TRANSACTION"]);
            }
        }
        (Step::Begin, if mssql { Name::MayHave } else { Name::No })
    } else if (mssql && takes(&["SAVE"]) && takes(TRANSACTION)) || (!mssql && takes(&["SAVEPOINT"])) {
        (Step::Mark, Name::Needs)
    } else if takes(&["ROLLBACK"]) || (d == Dialect::Postgres && takes(&["ABORT"])) {
        let transaction = takes(TRANSACTION);
        if !transaction {
            takes(&["WORK"]);
        }
        let name = if mssql {
            if transaction { Name::MayHave } else { Name::No }
        } else if takes(&["TO"]) {
            takes(&["SAVEPOINT"]);
            Name::Needs
        } else {
            // `AND CHAIN` begins the next one like the one rolled back.
            if takes(&["AND"]) {
                takes(&["NO"]);
                if !takes(&["CHAIN"]) {
                    return None;
                }
            }
            Name::No
        };
        (Step::RollBack, name)
    } else {
        return None;
    };
    if step == Step::Begin && matches!(d, Dialect::Postgres | Dialect::Mysql) {
        while c.word(at, MODES) || c.kind(at) == Some(TokenKind::Comma) {
            at += 1;
        }
    }
    let named = matches!(c.kind(at), Some(TokenKind::Word | TokenKind::QuotedIdent));
    at += usize::from(named && name != Name::No);
    (at == c.toks.len() && (named || name != Name::Needs)).then_some(step)
}

/// Whether a name ends the statement: a savepoint's, or in T-SQL a transaction's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Name {
    No,
    MayHave,
    Needs,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The steps around a change, in each dialect's spellings, alone or several of them.
    #[test]
    fn the_steps_around_a_change() {
        use Dialect::*;
        let steps: &[(Dialect, &str)] = &[
            (Postgres, "BEGIN"),
            (Postgres, "begin;"),
            (Postgres, "-- first\nBEGIN WORK;\n"),
            (Postgres, "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE"),
            (Postgres, "START TRANSACTION READ ONLY"),
            (Postgres, "SAVEPOINT before_fix"),
            (Postgres, "SAVEPOINT \"Before\""),
            (Postgres, "ROLLBACK"),
            (Postgres, "ROLLBACK TRANSACTION AND NO CHAIN"),
            (Postgres, "ROLLBACK TO before_fix"),
            (Postgres, "ROLLBACK WORK TO SAVEPOINT before_fix;"),
            (Postgres, "ABORT;"),
            (Postgres, "ROLLBACK; BEGIN; SAVEPOINT a"),
            (Mysql, "BEGIN"),
            (Mysql, "BEGIN WORK;"),
            (Mysql, "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ WRITE"),
            (Mysql, "SAVEPOINT `a`"),
            (Mysql, "ROLLBACK WORK TO a"),
            (Sqlite, "BEGIN"),
            (Sqlite, "BEGIN IMMEDIATE"),
            (Sqlite, "begin deferred transaction;"),
            (Sqlite, "SAVEPOINT a; ROLLBACK TRANSACTION TO SAVEPOINT a"),
            (Mssql, "BEGIN TRAN"),
            (Mssql, "BEGIN TRANSACTION fix;"),
            (Mssql, "SAVE TRAN a"),
            (Mssql, "ROLLBACK"),
            (Mssql, "ROLLBACK WORK"),
            (Mssql, "ROLLBACK TRANSACTION a"),
            (Mssql, "BEGIN TRAN SAVE TRANSACTION a"),
            (Mssql, "ROLLBACK\nGO"),
        ];
        for (d, sql) in steps {
            assert!(begins_or_rolls_back(*d, sql, false), "{d:?}: {sql}");
        }
    }

    /// What commits, what changes anything, and what only looks like one of the steps.
    #[test]
    fn everything_else_asks() {
        use Dialect::*;
        let asks: &[(Dialect, &str)] = &[
            (Postgres, "COMMIT"),
            (Postgres, "END"),
            (Postgres, "BEGIN; UPDATE t SET a = 1 WHERE b = 2"),
            (Postgres, "ROLLBACK; COMMIT"),
            // Another session's transaction, prepared to be committed.
            (Postgres, "ROLLBACK PREPARED 'nightly'"),
            (Postgres, "PREPARE TRANSACTION 'nightly'"),
            (Postgres, "RELEASE SAVEPOINT a"),
            (Postgres, "BEGIN ATOMIC DELETE FROM t"),
            (Postgres, "SAVEPOINT"),
            (Postgres, "ROLLBACK TO"),
            (Postgres, "ROLLBACK TO 5"),
            (Postgres, "ROLLBACK AND"),
            (Postgres, "START"),
            (Postgres, "BEGIN /* open"),
            (Postgres, "BEGIN TRAN"),
            (Postgres, ""),
            (Postgres, "-- BEGIN"),
            (Mysql, "BEGIN NOT ATOMIC DELETE FROM t"),
            (Mysql, "BEGIN /*! ; DELETE FROM t */"),
            (Mysql, "XA ROLLBACK 'a'"),
            (Mysql, "ROLLBACK RELEASE"),
            (Mysql, "\\. fix.sql\nBEGIN"),
            // Commits where the savepoint began the transaction.
            (Sqlite, "RELEASE a"),
            (Sqlite, "END TRANSACTION"),
            (Sqlite, "START TRANSACTION"),
            (Mssql, "BEGIN"),
            (Mssql, "BEGIN SELECT 1 END"),
            (Mssql, "BEGIN DISTRIBUTED TRAN"),
            (Mssql, "BEGIN TRAN a WITH MARK 'x'"),
            (Mssql, "BEGIN TRAN DELETE FROM t"),
            (Mssql, "BEGIN TRAN\nCOMMIT"),
            (Mssql, "IF @@TRANCOUNT > 0 ROLLBACK"),
            (Mssql, "SAVE TRAN"),
            (Mssql, "SAVEPOINT a"),
        ];
        for (d, sql) in asks {
            assert!(!begins_or_rolls_back(*d, sql, false), "{d:?}: {sql}");
        }
    }

    /// MySQL and MariaDB commit an open transaction when another begins, so there a `BEGIN` asks
    /// while one is open; a savepoint and a rollback never commit it. The others keep it.
    #[test]
    fn a_begin_that_commits() {
        for sql in ["BEGIN", "START TRANSACTION", "SAVEPOINT a; BEGIN WORK"] {
            assert!(begins_or_rolls_back(Dialect::Mysql, sql, false), "{sql}");
            assert!(!begins_or_rolls_back(Dialect::Mysql, sql, true), "{sql}");
        }
        for sql in ["SAVEPOINT a", "ROLLBACK TO a", "ROLLBACK"] {
            assert!(begins_or_rolls_back(Dialect::Mysql, sql, true), "{sql}");
        }
        for (d, sql) in [(Dialect::Postgres, "BEGIN"), (Dialect::Sqlite, "BEGIN"), (Dialect::Mssql, "BEGIN TRAN")] {
            assert!(begins_or_rolls_back(d, sql, true), "{d:?}");
        }
    }
}
