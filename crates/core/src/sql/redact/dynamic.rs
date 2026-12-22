//! SQL that the server runs from a literal: PostgreSQL's `DO` blocks and function bodies, the
//! texts that PL/pgSQL's `EXECUTE` and `dblink_exec` run, SQL Server's `EXEC('…')` and the
//! statement of `sp_executesql`. Such a literal is read as the SQL it holds, in the dialect of
//! the text around it, and when that SQL holds a secret the literal is written back with the SQL
//! masked, in its own quoting, so that the history keeps readable SQL. In a PL/pgSQL body, what
//! is assigned to a variable that a secret function takes, or that a text run with `EXECUTE` is
//! built from, is masked as a T-SQL variable's is. MySQL runs SQL from a
//! literal only as a prepared statement, which the masking reads as its own form; and its
//! literals take backslash escapes, which depend on the server's mode, so they could not be
//! written back with certainty anyway.

use std::collections::HashSet;
use std::ops::Range;

use super::super::code::Code;
use super::super::decode::{ident_text, rewrite_string, string_text};
use super::super::lexer::{Token, TokenKind};
use super::super::script::{Script, Stmt};
use super::rules::may_hold_secret;
use super::values::value_len;
use super::{Carrier, Context, Redactor, Scan, scan_in};
use crate::sql::Dialect;

/// A call of `sp_executesql` whose statement is in a variable (`EXEC sp_executesql @sql, …`):
/// what the text assigns to the variable is read once every statement of the text is known.
pub(super) struct ExecuteSql {
    /// The variable, lower-cased.
    var: String,
    /// The number of the statement that calls it.
    stmt: usize,
    /// The parameters its definition declares, lower-cased, in their order.
    declared: Vec<String>,
    args: Vec<Argument>,
}

/// An argument of a procedure call, by indices into its statement's tokens.
struct Argument {
    /// The parameter's name, when it is passed by name (`@pp = …`).
    name: Option<usize>,
    /// The value.
    value: Range<usize>,
}

impl Redactor<'_> {
    /// Reads the literal at `k` (in `code`) as SQL in context `cx`. None when it holds none of
    /// the words a secret goes with ([`may_hold_secret`]).
    fn read_sql(&mut self, k: usize, cx: &Context) -> Option<Scan> {
        self.read[k] = true;
        let text = string_text(self.src, &self.code[k]);
        may_hold_secret(&text).then(|| scan_in(self.dialect, &text, cx))
    }

    /// Writes the literal at `k` back with `inner`, the SQL it holds, masked: in its own quoting,
    /// or as [`MASK`](super::MASK) where that cannot be done with certainty. The variables and
    /// settings that carry a secret in it carry it outside too, as the server keeps them for the
    /// session; the parameters it declares (`declared`) are its own, and those that carry a
    /// secret are returned.
    fn take_sql(&mut self, k: usize, inner: Scan, declared: &HashSet<String>) -> HashSet<String> {
        let mut found = HashSet::new();
        for carrier in &inner.carriers {
            match carrier {
                Carrier::Variable(v) if declared.contains(v) => {
                    found.insert(v.clone());
                }
                c @ (Carrier::Variable(_) | Carrier::Setting(_)) => {
                    self.carriers.insert(c.clone());
                }
                _ => {}
            }
        }
        if !inner.edits.is_empty() {
            let text = inner.text(&string_text(self.src, &self.code[k]));
            self.inner.extend(inner.secrets);
            match rewrite_string(self.src, &self.code[k], &text) {
                Some(text) => {
                    self.replaced.insert(k, text);
                }
                None => self.masked[k] = true,
            }
        }
        found
    }

    /// Reads each string literal of statement `st` that nothing read yet as the SQL it may hold
    /// (a `DO` block's or a function's body, the text `dblink_exec` or `EXEC('…')` runs, the
    /// text a variable is set to for `EXEC(@sql)`), and masks the secrets of that SQL in it.
    /// Returns whether one of them hands something to a secret function, a password procedure
    /// or a password keyword.
    pub(super) fn mask_sql_strings(&mut self, st: &Stmt) -> bool {
        if !self.dialect.facts().runs_literals {
            return false;
        }
        let mut secretive = false;
        for (i, t) in st.tokens().iter().enumerate() {
            let k = st.at() + i;
            if t.kind != TokenKind::String || self.masked[k] || self.read[k] {
                continue;
            }
            if let Some(inner) = self.read_sql(k, &Context::default()) {
                secretive |= inner.secretive || inner.changed();
                self.take_sql(k, inner, &HashSet::new());
            }
        }
        secretive
    }

    /// The texts statement `st` (number `n`) runs as SQL that are not a single literal: SQL
    /// Server's `EXEC (…)` built from pieces, PL/pgSQL's `EXECUTE …`, and `sp_executesql` with its
    /// arguments. A call of `sp_executesql` whose statement is in a variable goes to `executes`.
    /// Returns whether one of them hands something to a secret function, a password procedure
    /// or a password keyword.
    pub(super) fn mask_dynamic(&mut self, st: &Stmt, n: usize, executes: &mut Vec<ExecuteSql>) -> bool {
        if !self.dialect.facts().runs_literals {
            return false;
        }
        let (src, toks) = (self.src, st.tokens());
        let c = st.code();
        let mut secretive = false;
        for i in 0..toks.len() {
            let run = match self.dialect {
                // `EXEC (…)`, also with `AS USER = …` or `AT server` after it.
                Dialect::Mssql if c.word(i, &["EXEC", "EXECUTE"]) && c.kind(i + 1) == Some(TokenKind::OpenParen) => {
                    Some(i + 2..c.close(i + 1).unwrap_or(toks.len()))
                }
                // PL/pgSQL's `EXECUTE expression [INTO …] [USING …]`. The `EXECUTE p(…)` of a
                // prepared statement reads the same way: its arguments are data, not SQL.
                Dialect::Postgres if c.word(i, &["EXECUTE"]) => Some(i + 1..i + 1 + value_len(src, &toks[i + 1..])),
                _ => None,
            };
            if let Some(range) = run {
                secretive |= self.mask_pieces(st, range);
            }
            if self.dialect == Dialect::Mssql && is_execute_sql(src, &toks[i]) {
                secretive |= self.mask_execute_sql(st, n, i, executes);
            }
        }
        secretive
    }

    /// Masks the text run as SQL that is the expression at `range` of statement `st`. A single
    /// literal is left to [`Redactor::mask_sql_strings`]. A text built from pieces (`N'…' + @pp`,
    /// `'… PASSWORD ' || quote_literal(pw)`, `format('… %L', 'pw')`) cannot be read whole: when
    /// a piece hands something to a secret function or a password keyword, that piece keeps its
    /// SQL with every literal in it masked, every other literal and number of the expression is
    /// masked, and its variables carry the secret, since what fills the pieces may be it.
    /// Returns whether a piece hands something on.
    fn mask_pieces(&mut self, st: &Stmt, range: Range<usize>) -> bool {
        let toks = st.tokens();
        let range = range.start.min(toks.len())..range.end.min(toks.len());
        if range.len() == 1 && toks[range.start].kind == TokenKind::String {
            return false;
        }
        let mut pieces = Vec::new();
        let mut secretive = false;
        for j in range.clone() {
            let k = st.at() + j;
            if toks[j].kind != TokenKind::String {
                continue;
            }
            if self.masked[k] {
                secretive = true;
            } else if let Some(inner) = self.read_sql(k, &Context::default()) {
                secretive |= inner.secretive || inner.changed();
                pieces.push((k, inner));
            }
        }
        if !secretive {
            for (k, inner) in pieces {
                self.take_sql(k, inner, &HashSet::new());
            }
            return false;
        }
        let sql: HashSet<usize> = pieces.iter().filter(|(_, inner)| inner.secretive || inner.changed()).map(|(k, _)| *k).collect();
        let every = Context { every_literal: true, ..Context::default() };
        for j in range {
            let k = st.at() + j;
            match toks[j].kind {
                TokenKind::String if sql.contains(&k) => {
                    if let Some(inner) = self.read_sql(k, &every) {
                        self.take_sql(k, inner, &HashSet::new());
                    }
                }
                TokenKind::String | TokenKind::Number => self.masked[k] = true,
                TokenKind::Variable => self.carry(st, j),
                // A PL/pgSQL variable; a name followed by a parenthesis is a call.
                TokenKind::Word | TokenKind::QuotedIdent
                    if self.dialect == Dialect::Postgres && toks.get(j + 1).is_none_or(|t| t.kind != TokenKind::OpenParen) =>
                {
                    self.carriers.insert(Carrier::Local(ident_text(self.src, &toks[j]).to_ascii_lowercase()));
                }
                _ => {}
            }
        }
        true
    }

    /// Masks what a PL/pgSQL body assigns, in statement `st`, to a name among the carriers
    /// ([`Carrier::Local`]): the value of a declaration `name [CONSTANT] type [NOT NULL] {:= |
    /// = | DEFAULT} …`, of an assignment `name := …` or `name = …`, and every literal of a
    /// statement that puts its result `INTO [STRICT] name`.
    pub(super) fn mask_locals(&mut self, st: &Stmt) {
        if self.dialect != Dialect::Postgres || !self.carriers.iter().any(|c| matches!(c, Carrier::Local(_))) {
            return;
        }
        let (src, toks) = (self.src, st.tokens());
        let c = st.code();
        for i in 0..toks.len() {
            let local = matches!(toks[i].kind, TokenKind::Word | TokenKind::QuotedIdent)
                && self.carriers.contains(&Carrier::Local(ident_text(src, &toks[i]).to_ascii_lowercase()));
            if !local {
                continue;
            }
            let into = |b: usize| c.word(b, &["INTO"]) || (c.word(b, &["STRICT"]) && b >= 1 && c.word(b - 1, &["INTO"]));
            if i >= 1 && into(i - 1) {
                for (k, t) in toks.iter().enumerate() {
                    self.masked[st.at() + k] |= t.kind == TokenKind::String;
                }
                continue;
            }
            // A declaration or an assignment starts a statement, or follows the word that opens
            // the block or the branch it is in.
            let starts = i == 0 || c.word(i - 1, &["DECLARE", "BEGIN", "THEN", "ELSE", "LOOP"]);
            if !starts && !c.ops(i + 1, ":=") {
                continue;
            }
            // The type may come between the name and the value: words, dots, `%TYPE`, `(n)`.
            let after = c.from(i + 1);
            for (j, depth) in after.depths() {
                match after.toks[j].kind {
                    TokenKind::OpenParen | TokenKind::CloseParen => {}
                    _ if depth > 0 => {}
                    _ if after.ops(j, ":=") => {
                        self.mask_value(st, i + 1 + j + 2);
                        break;
                    }
                    _ if after.op(j, "=") || after.word(j, &["DEFAULT"]) => {
                        self.mask_value(st, i + 1 + j + 1);
                        break;
                    }
                    TokenKind::Word | TokenKind::QuotedIdent | TokenKind::Dot => {}
                    TokenKind::Operator if after.op(j, "%") || after.op(j, "[") || after.op(j, "]") => {}
                    _ => break,
                }
            }
        }
    }

    /// `[EXEC[UTE]] sp_executesql statement, definition, arguments…` at index `i` of statement
    /// `st` (number `n`): reads its statement as SQL with the parameters the definition declares,
    /// and masks what it passes for those of them that the statement hands to a secret function
    /// or puts after a password keyword. Returns whether the statement hands something on.
    fn mask_execute_sql(&mut self, st: &Stmt, n: usize, i: usize, executes: &mut Vec<ExecuteSql>) -> bool {
        let (src, toks) = (self.src, st.tokens());
        let args = arguments(src, toks, i + 1);
        let Some(value) = args.first().map(|a| a.value.clone()) else { return false };
        let declared = args.get(1).map(|a| self.declared_parameters(st, &a.value)).unwrap_or_default();
        let set: HashSet<String> = declared.iter().cloned().collect();
        let text = &toks[value.start];
        if value.len() == 1 && text.kind == TokenKind::String {
            let k = st.at() + value.start;
            let Some(inner) = self.read_sql(k, &Context { declared: set.clone(), ..Context::default() }) else { return false };
            let hands_on = inner.secretive || inner.changed();
            let found = self.take_sql(k, inner, &set);
            self.mask_arguments(st, &declared, &args, &found, false, hands_on);
            hands_on
        } else if value.len() == 1 && text.kind == TokenKind::Variable {
            executes.push(ExecuteSql { var: text.text(src).to_ascii_lowercase(), stmt: n, declared, args });
            false
        } else {
            // Built from pieces: every argument may be the secret.
            let hands_on = self.mask_pieces(st, value);
            self.mask_arguments(st, &declared, &args, &HashSet::new(), hands_on, hands_on);
            hands_on
        }
    }

    /// The `sp_executesql` call `execute`, whose statement is in a variable: reads what the
    /// text assigns to that variable as the statement, and masks the arguments as
    /// [`Redactor::mask_execute_sql`] does. A statement built from pieces cannot be read whole,
    /// so when one of them hands something on, every argument is masked.
    pub(super) fn mask_execute_sql_text(&mut self, statements: &[Stmt], execute: ExecuteSql) {
        let set: HashSet<String> = execute.declared.iter().cloned().collect();
        let cx = Context { declared: set.clone(), ..Context::default() };
        let (mut found, mut hands_on, mut whole) = (HashSet::new(), false, true);
        for st in statements {
            let (literals, one) = self.assigned_literals(st, &execute.var);
            whole &= one;
            for k in literals {
                if let Some(inner) = self.read_sql(k, &cx) {
                    hands_on |= inner.secretive || inner.changed();
                    found.extend(self.take_sql(k, inner, &set));
                }
            }
        }
        let Some(st) = statements.get(execute.stmt) else { return };
        self.mask_arguments(st, &execute.declared, &execute.args, &found, !whole && hands_on, hands_on);
    }

    /// Masks the values `sp_executesql` passes (`args`, after its statement and definition) for
    /// the parameters in `found`, by name or by their place in `declared`; for every parameter
    /// when `every`. A value whose parameter is not known (no definition, or more values than
    /// it declares) is masked when the statement `hands_on` anything.
    fn mask_arguments(&mut self, st: &Stmt, declared: &[String], args: &[Argument], found: &HashSet<String>, every: bool, hands_on: bool) {
        let (src, toks) = (self.src, st.tokens());
        for (p, arg) in args.iter().enumerate().skip(2) {
            let name = match arg.name {
                Some(j) => Some(toks[j].text(src).to_ascii_lowercase()),
                None => declared.get(p - 2).cloned(),
            };
            if every || name.map_or(hands_on, |n| found.contains(&n)) {
                self.mask_value(st, arg.value.start);
            }
        }
    }

    /// The parameters that `sp_executesql`'s definition at `value` of statement `st` declares
    /// (`N'@pp nvarchar(100), @n decimal(10, 2) OUTPUT'`), lower-cased, in their order. None are
    /// known unless it is a single literal.
    fn declared_parameters(&self, st: &Stmt, value: &Range<usize>) -> Vec<String> {
        let toks = st.tokens();
        if value.len() != 1 || toks[value.start].kind != TokenKind::String {
            return Vec::new();
        }
        let text = string_text(self.src, &toks[value.start]);
        let script = Script::new(Dialect::Mssql, &text);
        let code = script.paired();
        let (mut out, mut first) = (Vec::new(), true);
        for (j, depth) in code.depths() {
            let t = &code.toks[j];
            match t.kind {
                TokenKind::OpenParen | TokenKind::CloseParen => {}
                TokenKind::Comma if depth == 0 => first = true,
                TokenKind::Variable if first && depth == 0 => {
                    out.push(t.text(&text).to_ascii_lowercase());
                    first = false;
                }
                _ => first = false,
            }
        }
        out
    }
}

/// Whether `t` names SQL Server's `sp_executesql`, quoted or not; a qualified name ends in it.
fn is_execute_sql(src: &str, t: &Token) -> bool {
    matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) && ident_text(src, t).eq_ignore_ascii_case("sp_executesql")
}

/// Where the values are that the procedure call whose first argument is at index `from` of `toks`
/// passes.
pub(super) fn argument_values(src: &str, toks: &[Token], from: usize) -> impl Iterator<Item = Range<usize>> {
    arguments(src, toks, from).into_iter().map(|a| a.value)
}

/// The arguments of the procedure call whose first argument is at index `from` of `toks`, by
/// name (`@p = value`) or by position, each up to the comma after it (and its `OUTPUT`). They
/// end where no comma follows, such as at the next T-SQL statement written without `;`.
fn arguments(src: &str, toks: &[Token], from: usize) -> Vec<Argument> {
    let c = Code::new(src, toks);
    let mut out = Vec::new();
    let mut j = from;
    while j < toks.len() {
        let name = (c.kind(j) == Some(TokenKind::Variable) && c.op(j + 1, "=")).then_some(j);
        let start = if name.is_some() { j + 2 } else { j };
        let len = value_len(src, toks.get(start..).unwrap_or_default());
        if len == 0 {
            break;
        }
        out.push(Argument { name, value: start..start + len });
        j = start + len;
        if c.word(j, &["OUTPUT", "OUT"]) {
            j += 1;
        }
        if c.kind(j) != Some(TokenKind::Comma) {
            break;
        }
        j += 1;
    }
    out
}
