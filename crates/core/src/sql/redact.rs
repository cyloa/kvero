//! Masking secrets in SQL before it is kept anywhere (the history): the password of
//! `ALTER USER … PASSWORD '…'`, `CREATE LOGIN … WITH PASSWORD = '…'`, `IDENTIFIED BY '…'`
//! (and the old one after `REPLACE`), `SET PASSWORD …`, `SECRET = '…'`, `MEDIAPASSWORD = '…'`,
//! `@…password… = '…'` parameters, SQL Server's `KEY_SOURCE` and `IDENTITY_VALUE`, SQLCipher's
//! `KEY '…'` and `PRAGMA hexkey` (and the other key pragmas), connection strings with a
//! `password=`, `pwd=`, an account key, a SAS URL's `sig=` or `user:password@` in them,
//! `OPENROWSET`'s `'server';'user';'password'`, and the commands with a password (`-P …`) in a text
//! that calls `xp_cmdshell`.
//! Every literal of a call to one of SQL Server's password procedures (`sp_password`,
//! `sp_addlogin`, …) is masked, since they take the password by position, and so is every
//! literal argument of a function that takes a passphrase or a key (`DECRYPTBYPASSPHRASE`,
//! `PWDCOMPARE`, `pgp_sym_decrypt`, `AES_DECRYPT`, …, and any function named for a password,
//! such as `VALIDATE_PASSWORD_STRENGTH`). When such a call or procedure takes a
//! variable instead (`DECRYPTBYPASSPHRASE(@pp, …)`), what the same text assigns to the variable
//! is masked (`DECLARE @pp … = N'…'`, `SET @pp = '…'`, `SELECT '…' INTO @pp`). The same goes
//! for what an execute passes for the parameters of a prepared statement whose text hands them
//! to such a function or puts them after a password keyword (MySQL's `PREPARE s FROM '…'` then
//! `EXECUTE s USING @k`, MariaDB's `EXECUTE IMMEDIATE`, PostgreSQL's `PREPARE p AS …` then
//! `EXECUTE p('…')`), parameter by parameter: in a statement with such a function, a parameter
//! is taken for a secret unless it only counts rows or is compared with a column the function
//! does not take (`id = ?`), since it may reach the function through a column. A text built
//! from pieces makes every parameter a secret. And it goes for the PostgreSQL settings that a
//! statement with such a function reads with `current_setting('my.key')`, wherever in it: what
//! `SET my.key = '…'` (or a bare word, or a list) or `set_config('my.key', '…', …)` gives them
//! is masked.
//!
//! SQL that the server runs from a literal (PostgreSQL's `DO` blocks and function bodies,
//! PL/pgSQL's `EXECUTE`, SQL Server's `EXEC('…')` and `sp_executesql`) is masked as the SQL it
//! holds, and `sp_executesql`'s arguments per parameter as a prepared statement's are: see
//! [`dynamic`].
//!
//! It works on the lexer's tokens, statement by statement as the [`Script`] cuts them for every
//! pass, but in SQL Server piece by piece ([`Script::piece_statements`]): a piece holds every T-SQL
//! statement written without `;` between them, and when in doubt the masking hides all of what it
//! works on. String literals, quoted names and comments are told apart as the server would; the
//! content of a MySQL executable comment is code to the lexer, so its secrets are found too, and
//! any other comment is read as the SQL it may hold (see [`comments`]). The text of a literal (a
//! prepared statement, a setting's name) is read by the shared decoder, dollar quotes and escapes
//! included. The literal after a password keyword is replaced by `'***'`. Where the statement takes
//! a password and no column can stand (`ALTER LOGIN … WITH PASSWORD = …`, `IDENTIFIED BY …`, the
//! arguments of `EXEC`), a bare word or one in double quotes is a password without its quotes, and
//! masked as well; elsewhere it is a column's name and stays. Where a statement names a password
//! keyword but the literal cannot be located with certainty (a column called `password`, a form not
//! known here), every string literal of that statement is masked: a history entry with too much
//! hidden is better than one with a password in it. A name in quotes (`[password]`) only does that
//! where the statement writes rows or compares it: tools quote every column they list.
//!
//! An error kept beside such a statement can quote it, or the row it wrote:
//! [`Redacted::mask_error`] masks what the masking took out of the statement wherever the error
//! repeats it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::Dialect;
use super::code::Code;
use super::decode::{ident_text, string_text, string_texts};
use super::lexer::{Token, TokenKind};
use super::script::{Script, Stmt};

mod comments;
mod dynamic;
mod rules;
mod values;

use rules::{
    Found, bare_values, compared, find_secret, is_operand, is_password_procedure, is_secret_function, is_shell, is_trigger, parameter, setting_read,
    shell_passwords, writes_rows, written_secrets,
};
use values::{Assigned, assignment, value_len};

/// What a masked literal is written as.
pub const MASK: &str = "'***'";

/// `sql` with its secrets masked (see the module documentation), and what the masking took out
/// of it.
pub fn redact(dialect: Dialect, sql: &str) -> Redacted {
    let scan = scan(dialect, sql);
    Redacted::new(scan.text(sql), scan.changed(), scan.secrets)
}

/// A text with its secrets masked, as [`redact`] gives it.
#[derive(Clone, Debug)]
pub struct Redacted {
    /// The text, its secrets masked; a text without any as it was.
    pub text: String,
    changed: bool,
    /// What the masking took out, longest first: each masked token's text and, for a literal,
    /// what it holds, read either way when a backslash in it may or may not escape.
    secrets: Vec<String>,
}

impl Redacted {
    /// The masked `text`, whether anything was masked, and the `secrets` taken out of it: what
    /// [`redact`] gives, and [`crate::kql::redact`] for KQL.
    pub(crate) fn new(text: String, changed: bool, mut secrets: Vec<String>) -> Redacted {
        // Values of fewer than three characters are left out: masking them everywhere would garble
        // an error, and they hide next to nothing.
        secrets.retain(|v| v.chars().count() >= 3);
        secrets.sort_by_key(|v| std::cmp::Reverse(v.len()));
        secrets.dedup();
        Redacted { text, changed, secrets }
    }

    /// Whether the masking took something out.
    pub fn changed(&self) -> bool {
        self.changed
    }

    /// The error of a run of the text, for the history. Errors can quote the statement or the
    /// row it wrote, so when the text held a secret, every value the masking took out is masked
    /// wherever it appears (PostgreSQL's "Failing row contains (…)"), and then everything quoted
    /// (see [`mask_quoted`]). The error of a text without secrets comes back as it is.
    pub fn mask_error(&self, error: &str) -> String {
        if !self.changed {
            return error.to_string();
        }
        let mut out = error.to_string();
        for value in &self.secrets {
            out = out.replace(value.as_str(), "***");
        }
        mask_quoted(&out)
    }
}

/// `text` with everything from its first quote (`'`, `"` or `` ` ``) to its last replaced by
/// `'***'`, or to its end when the quotes do not pair up. Quotes inside cannot be paired: MySQL's
/// `near '…'` repeats the statement's own, as in `near 'IDENTIFIED BY 'S3cret'' at line 1`.
fn mask_quoted(text: &str) -> String {
    let is_quote = |c: char| matches!(c, '\'' | '"' | '`');
    let Some(first) = text.find(is_quote) else { return text.to_string() };
    let last = text.rfind(is_quote).unwrap_or(first);
    let paired = text.matches(is_quote).count() % 2 == 0;
    let rest = if paired { &text[last + 1..] } else { "" };
    format!("{}'***'{rest}", &text[..first])
}

/// What carries a secret into a secret function, a password procedure or a password keyword.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Carrier {
    /// A variable, lower-cased: T-SQL and MySQL compare their names without case.
    Variable(String),
    /// A PostgreSQL setting such a function reads (`current_setting('my.key')`), lower-cased
    /// as the server compares it.
    Setting(String),
    /// A name that may be a PL/pgSQL variable of a `DO` block's or a function's body, which
    /// such a function takes (`pgp_sym_decrypt(enc, k)`) or a text run with `EXECUTE` is built
    /// from (`format('… PASSWORD %L', pw)`), lower-cased. Columns are among them too, which
    /// is harmless: only what PL/pgSQL assigns to the name is masked.
    Local(String),
    /// Parameter `n` (from 1; `?`, `$n`) of the statement whose first token is at this index of
    /// the script's code: what [`Carrier::Argument`] is found from.
    Parameter(usize, usize),
    /// What an execute of this prepared statement passes for parameter `n`, which is a secret.
    /// None: every parameter, as the statement's text could not be read whole.
    Argument(Prepared, Option<usize>),
}

/// A prepared statement, as its execute names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Prepared {
    /// By its name, lower-cased.
    Named(String),
    /// MariaDB's `EXECUTE IMMEDIATE`, by the number of its statement.
    Immediate(usize),
}

impl Carrier {
    fn variable(src: &str, t: &Token) -> Carrier {
        Carrier::Variable(t.text(src).to_ascii_lowercase())
    }

    fn setting(name: &str) -> Carrier {
        Carrier::Setting(name.to_ascii_lowercase())
    }
}

impl Prepared {
    fn named(src: &str, t: &Token) -> Prepared {
        Prepared::Named(ident_text(src, t).to_ascii_lowercase())
    }
}

/// A part of a text that is masked.
struct Edit {
    range: Range<usize>,
    /// What is written there.
    with: String,
    /// It is a literal that holds SQL with a secret, written again with that SQL masked.
    sql: bool,
}

/// What masking a text found.
struct Scan {
    /// What is masked, in the order of the text.
    edits: Vec<Edit>,
    /// What was masked ([`Redacted`]), values of any length.
    secrets: Vec<String>,
    /// It hands something to a secret function, a password procedure or a password keyword.
    secretive: bool,
    carriers: HashSet<Carrier>,
}

impl Scan {
    /// Something was masked.
    fn changed(&self) -> bool {
        !self.edits.is_empty()
    }

    /// `src`, the text that was read, its secrets masked.
    fn text(&self, src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        let mut at = 0;
        for e in &self.edits {
            out.push_str(&src[at..e.range.start]);
            out.push_str(&e.with);
            at = e.range.end;
        }
        out.push_str(&src[at..]);
        out
    }
}

/// How a text is read when it is SQL held in a literal or a comment of another one.
#[derive(Default)]
struct Context {
    /// The parameters `sp_executesql` declares for it, lower-cased: they are its prepared
    /// statement's parameters, as `?` and `$n` are elsewhere.
    declared: HashSet<String>,
    /// Every literal of it is masked: it is a piece of a text built from pieces that hands
    /// something to a secret function or a password keyword, where the pieces around it may
    /// hold the rest of the secret.
    every_literal: bool,
    /// The carriers of the text around it.
    carriers: HashSet<Carrier>,
}

/// `sql` with its secrets masked, whether it hands anything to a secret function, a password
/// procedure or a password keyword, and what carries a secret in it: what a prepared statement's
/// text is looked at for.
fn scan(dialect: Dialect, sql: &str) -> Scan {
    scan_in(dialect, sql, &Context::default())
}

/// [`scan`] of a text read in context `cx`.
fn scan_in(dialect: Dialect, sql: &str, cx: &Context) -> Scan {
    let script = Script::new(dialect, sql);
    let statements: Vec<Stmt> = script.piece_statements().collect();
    let code = script.code();
    let mut r = Redactor {
        dialect,
        src: sql,
        code,
        masked: vec![false; code.len()],
        replaced: HashMap::new(),
        read: vec![false; code.len()],
        declared: cx.declared.clone(),
        carriers: cx.carriers.clone(),
        inner: Vec::new(),
        here: Vec::new(),
        comments: Vec::new(),
    };
    let mut secretive = false;
    // `PREPARE s FROM @q` and `EXECUTE IMMEDIATE @q`: the prepared statement, and the variable
    // that holds its text; and the same for `sp_executesql @q`.
    let mut texts = Vec::new();
    let mut executes = Vec::new();
    for (n, st) in statements.iter().enumerate() {
        secretive |= r.mask_statement(st);
        r.mask_prepared(st, n, &mut texts);
        secretive |= r.mask_dynamic(st, n, &mut executes);
        secretive |= r.mask_sql_strings(st);
    }
    for execute in executes {
        r.mask_execute_sql_text(&statements, execute);
    }
    for (key, var) in texts {
        let (mut hands_on, mut whole, mut params) = (false, true, Vec::new());
        for st in &statements {
            let (literals, one) = r.assigned_literals(st, &var);
            whole &= one;
            for k in literals {
                let (secret, found) = r.mask_sql_literal(k);
                hands_on |= secret;
                params.extend(found);
            }
        }
        // A text built from pieces (`CONCAT('…', '?)')`) cannot be read whole: when one of its
        // pieces hands something on, every parameter is taken for a secret.
        if whole {
            r.carriers.extend(params.into_iter().map(|p| Carrier::Argument(key.clone(), Some(p))));
        } else if hands_on {
            r.carriers.insert(Carrier::Argument(key, None));
        }
    }
    if dialect == Dialect::Mssql && code.iter().any(|t| is_shell(sql, t)) {
        for st in &statements {
            r.mask_commands(st);
        }
    }
    let mut comments = comments::comments(sql, script.tokens());
    r.read_comments(&mut comments);
    // What the text assigns to those variables and settings is the secret too. A variable
    // assigned from another one passes it on, so this goes on until no new carrier turns up.
    loop {
        let known = r.carriers.len();
        r.link_parameters();
        for (n, st) in statements.iter().enumerate() {
            r.mask_assignments(st);
            r.mask_locals(st);
            r.mask_executes(st, n);
            r.mask_settings(st);
        }
        if r.carriers.len() == known {
            break;
        }
    }
    if cx.every_literal {
        for (k, t) in code.iter().enumerate() {
            r.masked[k] |= t.kind == TokenKind::String;
        }
    }
    r.mask_comments(comments);
    r.scan(secretive)
}

/// The masking of one text, statement by statement.
struct Redactor<'a> {
    dialect: Dialect,
    src: &'a str,
    /// The script's tokens that are neither whitespace nor comments; a statement's tokens are a
    /// range of them, from [`Stmt::at`].
    code: &'a [Token],
    /// Per token of `code`: it is masked.
    masked: Vec<bool>,
    /// String literals of `code` that hold SQL with a secret, and what they are written as: the
    /// literal again, holding that SQL masked. A token that is masked as well is masked.
    replaced: HashMap<usize, String>,
    /// Per token of `code`: it was read as SQL already.
    read: Vec<bool>,
    /// The parameters of this text, when it is `sp_executesql`'s statement ([`Context`]).
    declared: HashSet<String>,
    carriers: HashSet<Carrier>,
    /// What the masking of the prepared statements in literals took out of them, of the
    /// comments and of the commands of `xp_cmdshell`.
    inner: Vec<String>,
    /// PostgreSQL's `PREPARE p AS …`: each prepared statement, and the index in `code` of the
    /// first token of the statement that prepares it, which its parameters are found in.
    here: Vec<(Prepared, usize)>,
    /// What is masked in the comments.
    comments: Vec<Edit>,
}

impl Redactor<'_> {
    /// What the masking found. A masked literal is written as [`MASK`], anything else as `***`,
    /// masked tokens without a gap between them as one; and a literal that holds SQL with a
    /// secret as that SQL masked ([`Redactor::replaced`]). What was taken out is the text of
    /// each of those, what a literal or a quoted name holds, the passwords written in it, and
    /// what was taken out of the prepared statements in literals.
    fn scan(mut self, secretive: bool) -> Scan {
        let mut edits: Vec<Edit> = Vec::new();
        let mut secrets = std::mem::take(&mut self.inner);
        // The masked token before this one, if this one follows without a gap.
        let mut joined = None;
        for (k, t) in self.code.iter().enumerate() {
            let literal = t.kind == TokenKind::String;
            if self.masked[k] {
                match edits.last_mut().filter(|_| joined == Some(t.start)) {
                    Some(e) => {
                        e.range.end = t.end;
                        if literal {
                            e.with = MASK.into();
                        }
                    }
                    None => edits.push(Edit { range: t.start..t.end, with: if literal { MASK } else { "***" }.into(), sql: false }),
                }
                secrets.push(t.text(self.src).to_string());
                let held = match t.kind {
                    TokenKind::String => string_texts(self.src, t),
                    TokenKind::QuotedIdent => vec![ident_text(self.src, t)],
                    _ => Vec::new(),
                };
                for text in held {
                    secrets.extend(written_secrets(&text).into_iter().map(|r| text[r].trim_matches(['\'', '"']).to_string()));
                    secrets.push(text);
                }
                joined = Some(t.end);
            } else {
                joined = None;
                if let Some(sql) = self.replaced.remove(&k) {
                    edits.push(Edit { range: t.start..t.end, with: sql, sql: true });
                }
            }
        }
        // Several tokens masked as one are one secret (`p@ss!word`).
        secrets.extend(edits.iter().filter(|e| !e.sql).map(|e| self.src[e.range.clone()].to_string()));
        edits.append(&mut self.comments);
        edits.sort_by_key(|e| e.range.start);
        Scan { edits, secrets, secretive, carriers: self.carriers }
    }

    /// Masks the value at token `i` of statement `st`, with what is written against it: a
    /// password typed without its quotes may be several tokens (`p@ss!word`), and so is one with
    /// a quote in it (`'hun'ter2'`). Returns the index after it.
    fn mask_written(&mut self, st: &Stmt, i: usize) -> usize {
        let toks = st.tokens();
        let mut next = i + 1;
        // Inside what was masked with an earlier value, to its end.
        if self.masked[st.at() + i] && toks.get(next).is_some_and(|t| t.start == toks[i].end && self.masked[st.at() + next]) {
            return next;
        }
        if toks[i].kind != TokenKind::String || toks.get(next).is_some_and(|t| matches!(t.kind, TokenKind::Word | TokenKind::Number | TokenKind::String)) {
            let ends = |t: &Token| matches!(t.kind, TokenKind::Comma | TokenKind::OpenParen | TokenKind::CloseParen | TokenKind::Delimiter);
            while toks.get(next).is_some_and(|t| t.start == toks[next - 1].end && !ends(t)) {
                next += 1;
            }
        }
        self.masked[st.at() + i..st.at() + next].fill(true);
        next
    }

    /// Masks the command lines with a password in statement `st` of a text that calls
    /// `xp_cmdshell`: each literal that holds one ([`shell_passwords`]), and what is joined to one
    /// that ends where the password goes (`'… -P ' + @pw`).
    fn mask_commands(&mut self, st: &Stmt) {
        let (src, toks) = (self.src, st.tokens());
        for (i, t) in toks.iter().enumerate() {
            if t.kind != TokenKind::String {
                continue;
            }
            let text = string_text(src, t);
            let passwords = shell_passwords(&text);
            let Some(last) = passwords.last() else { continue };
            self.masked[st.at() + i] = true;
            if last.is_empty() && toks.get(i + 1).is_some_and(|t| t.is_op(src, "+")) {
                self.mask_value(st, i + 2);
            }
            self.inner.extend(passwords.into_iter().map(str::to_string));
        }
    }

    /// Looks at the string literal at `k` (in `code`) as the text of a statement to be prepared:
    /// masks it whole when that text holds a secret itself, adds to the carriers the variables of
    /// the text that carry a secret (`'SELECT AES_DECRYPT(enc, @k)'`), and returns whether it
    /// hands something to a secret function, a password procedure or a password keyword, and
    /// the numbers of its parameters that carry a secret.
    fn mask_sql_literal(&mut self, k: usize) -> (bool, Vec<usize>) {
        let text = string_text(self.src, &self.code[k]);
        let inner = scan(self.dialect, &text);
        if inner.changed() {
            self.masked[k] = true;
            self.inner.extend(inner.secrets);
        }
        let params = inner.carriers.iter().filter_map(|c| if let Carrier::Parameter(_, n) = c { Some(*n) } else { None }).collect();
        self.carriers.extend(inner.carriers.into_iter().filter(|c| matches!(c, Carrier::Variable(_))));
        (inner.secretive, params)
    }

    /// `PREPARE s FROM '…'`, `PREPARE s FROM @q`, PostgreSQL's `PREPARE s [(types)] AS …` and
    /// MariaDB's `EXECUTE IMMEDIATE '…'` (statement `n`): adds to the carriers the parameters of
    /// the prepared statement that its text hands to a secret function or a password keyword,
    /// or adds the statement to `texts` with the variable its text is in. The PostgreSQL form is
    /// kept in `here`: its parameters are found as the statement is masked.
    fn mask_prepared(&mut self, st: &Stmt, n: usize, texts: &mut Vec<(Prepared, String)>) {
        let (src, toks) = (self.src, st.tokens());
        let c = Code::new(src, toks);
        let (key, text_at) = if c.word(0, &["PREPARE"]) && matches!(c.kind(1), Some(TokenKind::Word | TokenKind::QuotedIdent)) {
            let key = Prepared::named(src, &toks[1]);
            if !c.word(2, &["FROM"]) {
                self.here.push((key, st.at()));
                return;
            }
            (key, 3)
        } else if c.word(0, &["EXECUTE"]) && c.word(1, &["IMMEDIATE"]) {
            (Prepared::Immediate(n), 2)
        } else {
            return;
        };
        match toks.get(text_at) {
            Some(t) if t.kind == TokenKind::String => {
                let (_, params) = self.mask_sql_literal(st.at() + text_at);
                self.carriers.extend(params.into_iter().map(|p| Carrier::Argument(key.clone(), Some(p))));
            }
            Some(t) if t.kind == TokenKind::Variable => texts.push((key, t.text(src).to_ascii_lowercase())),
            _ => {}
        }
    }

    /// Adds to the carriers the arguments of PostgreSQL's prepared statements (`here`) whose
    /// parameters carry a secret.
    fn link_parameters(&mut self) {
        let mut found = Vec::new();
        for c in &self.carriers {
            if let Carrier::Parameter(at, n) = c {
                found.extend(self.here.iter().filter(|(_, a)| a == at).map(|(key, _)| Carrier::Argument(key.clone(), Some(*n))));
            }
        }
        self.carriers.extend(found);
    }

    /// `EXECUTE s USING @a, @b` (MySQL, and MariaDB's `EXECUTE IMMEDIATE` as statement `n`) and
    /// PostgreSQL's `EXECUTE p('…', …)` of a prepared statement with parameters among the
    /// carriers: what it passes for those parameters is a secret, so their variables join the
    /// carriers and their literals are masked. The arguments are counted at the commas between
    /// them, after `USING` or inside the parenthesis after the name.
    fn mask_executes(&mut self, st: &Stmt, n: usize) {
        let (src, toks) = (self.src, st.tokens());
        if !toks.first().is_some_and(|t| t.is_word(src, &["EXECUTE"])) {
            return;
        }
        let key = match toks.get(1) {
            Some(t) if t.is_word(src, &["IMMEDIATE"]) => Prepared::Immediate(n),
            Some(t) if matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) => Prepared::named(src, t),
            _ => return,
        };
        let secret: Vec<Option<usize>> =
            self.carriers.iter().filter_map(|c| if let Carrier::Argument(k, p) = c { (*k == key).then_some(*p) } else { None }).collect();
        if secret.is_empty() {
            return;
        }
        let every = secret.contains(&None);
        let args = toks.iter().position(|t| t.is_word(src, &["USING"])).unwrap_or(1);
        // PostgreSQL's arguments are inside a parenthesis, so the commas between them are one deep.
        let commas = u32::from(args == 1 && toks.get(2).is_some_and(|t| t.kind == TokenKind::OpenParen));
        let mut arg = 1;
        let passed = st.code().from(args + 1);
        for (j, depth) in passed.depths() {
            let t = &passed.toks[j];
            if t.kind == TokenKind::Comma && depth == commas {
                arg += 1;
            }
            if !every && !secret.contains(&Some(arg)) {
                continue;
            }
            match t.kind {
                TokenKind::Variable => {
                    self.carriers.insert(Carrier::variable(src, t));
                }
                TokenKind::String | TokenKind::Number => self.masked[st.at() + args + 1 + j] = true,
                _ => {}
            }
        }
    }

    /// Whether the token at index `j` of `toks` is a parameter of the prepared statement this
    /// text is: `?` or `$n` (see [`parameter`]), or one that `sp_executesql` declares for it.
    fn is_parameter(&self, toks: &[Token], j: usize) -> bool {
        parameter(self.src, toks, j).is_some() || (toks[j].kind == TokenKind::Variable && self.declared.contains(&toks[j].text(self.src).to_ascii_lowercase()))
    }

    /// Adds the variable at index `j` of statement `st` to the carriers, or the parameter of a
    /// prepared statement (`?`, `$1`) that it is.
    fn carry(&mut self, st: &Stmt, j: usize) {
        let toks = st.tokens();
        let carrier = match parameter(self.src, toks, j) {
            Some(n) => Carrier::Parameter(st.at(), n),
            None => Carrier::variable(self.src, &toks[j]),
        };
        self.carriers.insert(carrier);
    }

    /// Masks what statement `st` gives a PostgreSQL setting among the carriers: the value of
    /// `SET [SESSION | LOCAL] name {= | TO} …` (also in `ALTER ROLE … SET`), and the value
    /// argument of `set_config('name', …, …)`.
    fn mask_settings(&mut self, st: &Stmt) {
        if !self.carriers.iter().any(|c| matches!(c, Carrier::Setting(_))) {
            return;
        }
        let (src, toks) = (self.src, st.tokens());
        let c = Code::new(src, toks);
        for (i, t) in toks.iter().enumerate() {
            if t.is_word(src, &["SET"]) {
                let mut j = i + 1;
                if toks.get(j).is_some_and(|w| w.is_word(src, &["SESSION", "LOCAL"])) {
                    j += 1;
                }
                let (name, j) = match c.name_at(j) {
                    Some(n) => (n.parts().map(|p| ident_text(src, &toks[p])).collect::<Vec<_>>().join("."), n.next),
                    None => (String::new(), j),
                };
                let assigns = toks.get(j).is_some_and(|o| o.is_op(src, "=") || o.is_word(src, &["TO"]));
                if !name.is_empty() && assigns && self.carriers.contains(&Carrier::setting(&name)) {
                    self.mask_setting_values(st, j + 1);
                }
            }
            let set_config = matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) && ident_text(src, t).eq_ignore_ascii_case("set_config");
            if set_config
                && c.kind(i + 1) == Some(TokenKind::OpenParen)
                && c.kind(i + 2) == Some(TokenKind::String)
                && c.kind(i + 3) == Some(TokenKind::Comma)
                && self.carriers.contains(&Carrier::setting(&string_text(src, &toks[i + 2])))
            {
                self.mask_value(st, i + 4);
            }
        }
    }

    /// Masks the values a `SET` gives a setting, from token `from` of statement `st`. PostgreSQL
    /// takes each as a literal, a number, a bare word or a quoted name, signed or not, and takes
    /// a list of them (`SET my.key = hunter2`, `TO "a", 'b'`). The list ends at the first token
    /// that cannot go on with it, such as the next clause of `CREATE FUNCTION … SET name = value
    /// LANGUAGE …`. `DEFAULT` sets no value of its own and stays.
    fn mask_setting_values(&mut self, st: &Stmt, from: usize) {
        let (src, toks) = (self.src, st.tokens());
        let mut value = true;
        let mut end = None;
        for (k, t) in toks.iter().enumerate().skip(from) {
            // A token written against the value goes on with it (`12abc`).
            let joined = end == Some(t.start);
            match t.kind {
                TokenKind::Operator if value && (t.is_op(src, "-") || t.is_op(src, "+")) => {}
                TokenKind::Word if k == from && t.is_word(src, &["DEFAULT"]) => value = false,
                TokenKind::String | TokenKind::Number | TokenKind::Word | TokenKind::QuotedIdent if value || joined => {
                    self.masked[st.at() + k] = true;
                    value = false;
                }
                TokenKind::Comma if !value => value = true,
                _ => break,
            }
            end = Some(t.end);
        }
    }

    /// Masks the secrets of statement `st`, and adds to the carriers the variables and settings
    /// it passes to a secret function or password procedure. Returns whether it hands anything
    /// to a secret function, a password procedure or a password keyword.
    fn mask_statement(&mut self, st: &Stmt) -> bool {
        let (dialect, src, toks, at) = (self.dialect, self.src, st.tokens(), st.at());
        let head = st.head();
        // SQLCipher's `PRAGMA key` and `ATTACH … KEY`; a pragma behind EXPLAIN too, which SQLite
        // carries out while it prepares it.
        let keyed = head.verb_is(&["PRAGMA", "ATTACH"]);
        // A bare word stands for a value here ([`bare_values`]).
        let mut bare = keyed;
        let mut rows = None;
        let pragma = head.verb_is(&["PRAGMA"]);
        let c = st.code();
        let mut all = false;
        let mut procedure = false;
        let mut openrowset = false;
        let mut found = false;
        // It calls a secret function, and the names in the arguments of those calls.
        let mut calls = false;
        let mut names = HashSet::new();
        for (i, t) in toks.iter().enumerate() {
            if matches!(t.kind, TokenKind::String | TokenKind::QuotedIdent) && !written_secrets(t.text(src)).is_empty() {
                self.masked[at + i] = true;
            }
            if t.kind == TokenKind::Word
                && let Some(b) = bare_values(dialect, c, i)
            {
                bare = b;
            }
            if is_password_procedure(src, t) {
                all = true;
                procedure = true;
                self.mask_procedure(st, i);
            }
            if t.is_word(src, &["OPENROWSET"]) {
                openrowset = true;
            }
            // Every literal up to the call's closing parenthesis, those of nested calls included
            // (`AES_DECRYPT(enc, UNHEX(SHA2('pw', 256)))`): keys are strings, or hex numbers.
            if is_secret_function(dialect, src, t) && c.kind(i + 1) == Some(TokenKind::OpenParen) {
                found = true;
                calls = true;
                let close = c.close(i + 1).unwrap_or(toks.len());
                for (j, arg) in toks.iter().enumerate().take(close).skip(i + 2) {
                    match arg.kind {
                        TokenKind::String | TokenKind::Number => self.masked[at + j] = true,
                        TokenKind::Variable => self.carry(st, j),
                        TokenKind::Word | TokenKind::QuotedIdent => {
                            names.insert(ident_text(src, arg).to_ascii_lowercase());
                        }
                        _ => {}
                    }
                }
            }
            // `OPENROWSET('provider', 'server';'user';'password', …)`.
            if openrowset
                && t.kind == TokenKind::String
                && [1, 3].iter().all(|&d| c.kind(i + d) == Some(TokenKind::Delimiter))
                && [2, 4].iter().all(|&d| c.kind(i + d) == Some(TokenKind::String))
            {
                self.masked[at + i + 4] = true;
            }
            if !is_trigger(src, t, keyed) {
                continue;
            }
            let secret = find_secret(src, toks, i, pragma, bare);
            // A quoted name is a column or an option, which takes no value everywhere: the
            // literals of a `SELECT` that only lists it are none of its.
            if t.kind == TokenKind::QuotedIdent && matches!(secret, Found::Unknown) && !is_operand(c, i) && !*rows.get_or_insert_with(|| writes_rows(c)) {
                continue;
            }
            found |= !matches!(secret, Found::Nothing);
            match secret {
                Found::At(j) => {
                    let next = self.mask_written(st, j);
                    // MySQL's `IDENTIFIED BY 'new' REPLACE 'old'`: the current password follows.
                    let old = |k| k == TokenKind::String || (bare && matches!(k, TokenKind::Word | TokenKind::Number));
                    if c.word(next, &["REPLACE"]) && c.kind(next + 1).is_some_and(old) {
                        self.mask_written(st, next + 1);
                    }
                }
                Found::Parameter(j) => {
                    self.carry(st, j);
                    if c.word(j + 1, &["REPLACE"]) && parameter(src, toks, j + 2).is_some() {
                        self.carry(st, j + 2);
                    }
                }
                // The form is not one known here either, so the statement's literals go as well.
                Found::Variable(j) => {
                    self.carriers.insert(Carrier::variable(src, &toks[j]));
                    all = true;
                }
                Found::Nothing => {}
                Found::Unknown => all = true,
            }
        }
        if all {
            // Between `VALUES` and the next clause double quotes hold a value: no column can be
            // named there.
            let mut values = false;
            for (i, t) in toks.iter().enumerate() {
                match t.kind {
                    TokenKind::String => self.masked[at + i] = true,
                    TokenKind::Word if t.is_word(src, &["VALUES"]) => values = true,
                    TokenKind::Word if t.is_word(src, &["ON", "RETURNING", "SELECT", "SET"]) => values = false,
                    TokenKind::QuotedIdent
                        if values && t.text(src).starts_with('"') && !matches!(c.kind(i + 1), Some(TokenKind::Dot | TokenKind::OpenParen)) =>
                    {
                        self.masked[at + i] = true;
                    }
                    // A password procedure takes its password by position, so any variable may be
                    // it; and any parameter may be the literal that would have been masked.
                    TokenKind::Variable if procedure || self.is_parameter(toks, i) => self.carry(st, i),
                    _ => {}
                }
            }
        }
        // What the statement reads may reach a secret function's arguments through a column (a
        // CTE's, a subquery's, a joined table's): every PostgreSQL setting it reads, and every
        // parameter that is not only compared with a column the calls do not take.
        if calls {
            for i in 0..toks.len() {
                if let Some(name) = setting_read(src, toks, i) {
                    self.carriers.insert(Carrier::setting(&name));
                }
                if self.is_parameter(toks, i) && !compared(src, toks, i, &names) {
                    self.carry(st, i);
                }
            }
            // In a PL/pgSQL body the names the calls take may be variables.
            if dialect == Dialect::Postgres {
                self.carriers.extend(names.into_iter().map(Carrier::Local));
            }
        }
        found || all
    }

    /// Masks the arguments of the call of a password procedure at token `i` of statement `st`
    /// that are no literals: T-SQL takes a bare word and one in double quotes for a string there
    /// (`EXEC sp_addlogin bob, hunter2`).
    fn mask_procedure(&mut self, st: &Stmt, i: usize) {
        let (src, toks) = (self.src, st.tokens());
        let c = st.code();
        // Its name has at most four parts.
        let mut first = i;
        while first > i.saturating_sub(6) && (c.kind(first - 1) == Some(TokenKind::Dot) || c.kind(first) == Some(TokenKind::Dot)) {
            first -= 1;
        }
        let called = first == 0
            || c.word(first - 1, &["EXEC", "EXECUTE"])
            || (first >= 3 && c.op(first - 1, "=") && c.kind(first - 2) == Some(TokenKind::Variable) && c.word(first - 3, &["EXEC", "EXECUTE"]));
        if self.dialect != Dialect::Mssql || !called {
            return;
        }
        for value in dynamic::argument_values(src, toks, i + 1) {
            if value.len() == 1 && toks[value.start].is_word(src, &["NULL", "DEFAULT"]) {
                continue;
            }
            for j in value {
                self.masked[st.at() + j] |= toks[j].kind != TokenKind::Variable;
            }
        }
    }

    /// Masks what statement `st` assigns to a variable among the carriers (see [`assignment`]):
    /// the literals of its value, or every literal of a statement that ends in `INTO @v`. The
    /// variables in such a value join the carriers, since they hold part of the secret.
    fn mask_assignments(&mut self, st: &Stmt) {
        let (src, toks) = (self.src, st.tokens());
        for (i, t) in toks.iter().enumerate() {
            if t.kind != TokenKind::Variable || !self.carriers.contains(&Carrier::variable(src, t)) {
                continue;
            }
            match assignment(src, toks, i) {
                Some(Assigned::Statement) => {
                    for (k, t) in toks.iter().enumerate() {
                        if t.kind == TokenKind::String {
                            self.masked[st.at() + k] = true;
                        }
                    }
                }
                Some(Assigned::Value(v)) => self.mask_value(st, v),
                None => {}
            }
        }
    }

    /// The string literals (indices into `code`) of what statement `st` assigns to variable
    /// `var` (lower-cased), and whether each of those values is a single literal.
    fn assigned_literals(&self, st: &Stmt, var: &str) -> (Vec<usize>, bool) {
        let (src, toks) = (self.src, st.tokens());
        let mut out = Vec::new();
        let mut single = true;
        for (i, t) in toks.iter().enumerate() {
            if t.kind != TokenKind::Variable || !t.text(src).eq_ignore_ascii_case(var) {
                continue;
            }
            let value: Range<usize> = match assignment(src, toks, i) {
                Some(Assigned::Statement) => 0..toks.len(),
                Some(Assigned::Value(v)) => v..v + value_len(src, &toks[v..]),
                None => continue,
            };
            single &= value.len() == 1 && toks[value.start].kind == TokenKind::String;
            out.extend(value.filter(|&k| toks[k].kind == TokenKind::String).map(|k| st.at() + k));
        }
        (out, single)
    }

    /// Masks the literals of the expression that starts at token `from` of statement `st` (see
    /// [`value_len`]), and adds its variables to the carriers.
    fn mask_value(&mut self, st: &Stmt, from: usize) {
        let (src, toks) = (self.src, st.tokens());
        let from = from.min(toks.len());
        let len = value_len(src, &toks[from..]);
        for (k, t) in toks.iter().enumerate().skip(from).take(len) {
            match t.kind {
                TokenKind::String | TokenKind::Number => self.masked[st.at() + k] = true,
                TokenKind::Variable => self.carry(st, k),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
