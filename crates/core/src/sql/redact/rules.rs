//! What counts as a secret in a statement: the password keywords and the value after them,
//! the procedures and functions that take a password or a key, connection strings with a
//! password in them, the commands of `xp_cmdshell`, and where a prepared statement's parameter
//! goes.

use std::collections::HashSet;
use std::ops::Range;

use super::super::code::Code;
use super::super::decode::{ident_text, string_text};
use super::super::lexer::{Token, TokenKind};
use crate::sql::Dialect;

/// The words after which a secret follows in any statement.
const TRIGGERS: &[&str] = &["PASSWD", "PWD", "IDENTIFIED", "SECRET", "KEY_SOURCE", "IDENTITY_VALUE"];

/// The names, besides those that end in `PASSWORD`, that hold a secret when they are quoted:
/// the other words of [`TRIGGERS`] are keywords, which a quoted name never is.
const QUOTED_TRIGGERS: &[&str] = &["PASSWD", "PWD", "SECRET"];

/// What `CREATE` and `ALTER` make that has a password or a key: in such a statement a bare word
/// after a password keyword is the password itself, typed without its quotes.
const WITH_PASSWORD: &[&str] =
    &["APPLICATION", "ASYMMETRIC", "CERTIFICATE", "CREDENTIAL", "DATABASE", "GROUP", "LOGIN", "MASTER", "ROLE", "SERVER", "SERVICE", "SYMMETRIC", "USER"];

/// The words after `PASSWORD` that set how passwords are used and hold none (MySQL's `PASSWORD
/// EXPIRE`).
const PASSWORD_POLICY: &[&str] = &["EXPIRE", "HISTORY", "REQUIRE", "REUSE"];

/// The words after a password keyword that are never a password without its quotes: what stands
/// for a value the server makes or has, and what goes on with a clause or a sentence.
const NO_PASSWORD: &[&str] = &["AND", "DEFAULT", "FROM", "IN", "IS", "OF", "ON", "OR", "OUTPUT", "RANDOM", "TO"];

/// The keys whose value is a secret in a connection string or in a URL (a SAS URL's signature),
/// in lower case; a longer key may end in one (`sslpassword`), but for `sig`.
const KEYS: &[&str] = &["password", "passwd", "pwd", "accountkey", "accesskey", "sig"];

/// SQLCipher's words after which its key follows, in `PRAGMA key` or `ATTACH … KEY` only.
const KEY_TRIGGERS: &[&str] = &["KEY", "REKEY", "HEXKEY", "TEXTKEY", "HEXREKEY", "TEXTREKEY"];

/// SQL Server's procedures that take a password by position, besides those named for one.
const PASSWORD_PROCEDURES: &[&str] =
    &["sp_addapprole", "sp_addlinkedsrvlogin", "sp_addlogin", "sp_change_users_login", "sp_setapprole", "sp_xp_cmdshell_proxy_account"];

/// SQL Server's procedure that runs a command line.
const SHELL: &str = "xp_cmdshell";

/// The beginnings of the names of functions that take a key or a passphrase.
const SECRET_FUNCTION_PREFIXES: &[&str] = &["PGP_SYM_", "PGP_PUB_DECRYPT", "AES_", "DES_", "ASYMMETRIC_"];

/// Functions that take a passphrase, a password or a key, in every dialect.
const SECRET_FUNCTIONS: &[&str] = &[
    "ENCRYPTBYPASSPHRASE", "DECRYPTBYPASSPHRASE", "PWDCOMPARE", "PWDENCRYPT", "DECRYPTBYKEYAUTOCERT", "DECRYPTBYKEYAUTOASYMKEY", "DECRYPTBYCERT",
    "DECRYPTBYASYMKEY", "SIGNBYCERT", "SIGNBYASYMKEY", "ENCRYPT", "DECRYPT", "ENCRYPT_IV", "DECRYPT_IV", "HMAC", "CRYPT",
];

/// Functions that take a key in MySQL only: elsewhere they are the plain text encodings.
const MYSQL_SECRET_FUNCTIONS: &[&str] = &["ENCODE", "DECODE"];

/// What every text that the masking finds a secret in holds, lower-cased: a part of each name
/// above, of the names that hold `PASSWORD` or `PASSPHRASE`, of connection strings and of
/// `OPENROWSET`. A literal or a comment without any of them holds no SQL with a secret in it, so
/// it is not read as SQL: most literals are data, and reading each one again would slow the
/// masking of a long script.
const HINTS: &[&str] = &[
    "pass", "pwd", "identified", "secret", "key", "identity_value", "crypt", "sign", "hmac", "aes_", "des_", "asymmetric_", "pgp_", "encode", "decode", "sp_",
    "://", "openrowset", "cmdshell", "sig=", "sig ",
];

/// Whether `text` may hold SQL that hands something to a secret function, a password procedure
/// or a password keyword (see [`HINTS`]).
pub(super) fn may_hold_secret(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    HINTS.iter().any(|h| t.contains(h))
}

/// Where the secret after a password keyword is.
pub(super) enum Found {
    /// This token (index into the statement), and those written against it (`p@ss!word`).
    At(usize),
    /// A variable that holds the secret (`@rmtpassword = @pw`), at this index.
    Variable(usize),
    /// A prepared statement's parameter (`IDENTIFIED BY ?`), at this index.
    Parameter(usize),
    /// The keyword takes no literal here (`PASSWORD NULL`).
    Nothing,
    /// Not a form known here.
    Unknown,
}

/// The words after which a secret follows. `keyed`: the statement is SQLCipher's `PRAGMA key`
/// or an `ATTACH … KEY`. SQL Server's procedure parameters (`@rmtpassword = '…'`, `@passwd`,
/// `@pwd`) are variables that name a password; `KEY_SOURCE` and `IDENTITY_VALUE` of a symmetric
/// key are the phrases its key is derived from. A quoted name is one as well: a column
/// (`[password] = '…'`) or an option (`OPTIONS (SET "password" '…')`).
pub(super) fn is_trigger(src: &str, t: &Token, keyed: bool) -> bool {
    match t.kind {
        TokenKind::Variable => {
            let v = t.text(src).to_ascii_lowercase();
            v.contains("passw") || v.contains("pwd")
        }
        // `PASSWORD`, `OLD_PASSWORD`, `SOURCE_PASSWORD`, `MEDIAPASSWORD`.
        TokenKind::Word => {
            let w = t.text(src).to_ascii_uppercase();
            TRIGGERS.contains(&w.as_str()) || (keyed && KEY_TRIGGERS.contains(&w.as_str())) || w.ends_with("PASSWORD")
        }
        TokenKind::QuotedIdent => {
            let w = ident_text(src, t).to_ascii_uppercase();
            QUOTED_TRIGGERS.contains(&w.as_str()) || w.ends_with("PASSWORD")
        }
        _ => false,
    }
}

/// Whether token `i` of `c`, a word, makes the words after it values where a value is expected
/// (`true`), as a password typed without its quotes is one in `ALTER LOGIN sa WITH PASSWORD =
/// hunter2`, or names of columns again (`false`), as in `UPDATE t SET password = hash`; None
/// where it changes nothing. T-SQL's `EXEC` takes a bare word as a string.
pub(super) fn bare_values(dialect: Dialect, c: Code, i: usize) -> Option<bool> {
    if c.word(i, &["CREATE", "ALTER"]) {
        let object = if c.word(i + 1, &["OR"]) { i + 3 } else { i + 1 };
        return Some(c.word(object, WITH_PASSWORD));
    }
    if i == 0 && (c.word(i, &["CHANGE", "GRANT", "START"]) || (c.word(i, &["SET"]) && c.word(i + 1, &["PASSWORD"]))) {
        return Some(true);
    }
    let mssql = dialect == Dialect::Mssql;
    if mssql && c.word(i, &["BACKUP", "OPEN", "RESTORE"]) && c.word(i + 1, &["CERTIFICATE", "DATABASE", "LOG", "MASTER", "SERVICE", "SYMMETRIC"]) {
        return Some(true);
    }
    if mssql && c.word(i, &["EXEC", "EXECUTE"]) {
        return Some(true);
    }
    // The privileges of a `GRANT` are such words too, and what follows them is no column's.
    let ends = c.word(i, &["DECLARE", "DELETE", "INSERT", "MERGE", "SELECT", "UPDATE"]) && !c.word(0, &["GRANT"]);
    (ends || (mssql && c.word(i, &["SET"]))).then_some(false)
}

/// Whether the quoted name at token `i` of `c`, which names a password, is a column that a value
/// is compared with or worked into (`[password] IN ('…')`).
pub(super) fn is_operand(c: Code, i: usize) -> bool {
    c.kind(i + 1) == Some(TokenKind::Operator) || c.word(i + 1, &["BETWEEN", "GLOB", "ILIKE", "IN", "LIKE", "NOT"])
}

/// Whether the statement `c` writes rows, whose values may stand far from the names of their
/// columns (`INSERT INTO t (name, [password]) VALUES (…)`).
pub(super) fn writes_rows(c: Code) -> bool {
    (0..c.toks.len()).any(|i| match c.toks[i].kind {
        TokenKind::Word => {
            c.word(i, &["INSERT", "MERGE"])
                || (c.word(i, &["REPLACE"]) && c.kind(i + 1) != Some(TokenKind::OpenParen))
                || (c.word(i, &["UPDATE"]) && !(i > 0 && c.word(i - 1, &["FOR", "KEY", "ON"])))
        }
        _ => false,
    })
}

/// Whether `t` names SQL Server's `xp_cmdshell`, quoted or not.
pub(super) fn is_shell(src: &str, t: &Token) -> bool {
    matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) && t.text(src).trim_matches(['[', ']', '"']).eq_ignore_ascii_case(SHELL)
}

/// The passwords that the command line `text` for [`SHELL`] holds: what follows `-P` or `/P`
/// (`bcp`, `sqlcmd`), or `-p` (`mysql`, `psexec`), written against it or after a blank; empty
/// where the text ends there. `net use` and `net user` take one without a name for it, so of
/// those it is each word that follows. None for a command without one.
pub(super) fn shell_passwords(text: &str) -> Vec<&str> {
    let blank = |c: char| c.is_whitespace() || matches!(c, '\'' | '"');
    let mut out = Vec::new();
    let mut before = ' ';
    for (i, c) in text.char_indices() {
        let rest = &text[i + c.len_utf8()..];
        if blank(before) && ((c == '-' && rest.starts_with(['P', 'p'])) || (c == '/' && rest.starts_with('P'))) {
            let value = rest[1..].trim_start_matches(blank);
            out.push(&value[..value.find(blank).unwrap_or(value.len())]);
        }
        before = c;
    }
    if let Some(net) = ["net use", "net1 use"].iter().filter_map(|n| find_ignoring_case(text, n).map(|at| at + n.len())).min() {
        out.extend(text[net..].split_whitespace());
    }
    out
}

fn find_ignoring_case(text: &str, part: &str) -> Option<usize> {
    text.as_bytes().windows(part.len()).position(|w| w.eq_ignore_ascii_case(part.as_bytes()))
}

/// SQL Server's procedures that take a password by position (`sp_password NULL, 'new', 'sa'`),
/// so every literal of a statement that calls one is masked. The name may be quoted
/// (`[sys].[sp_addlogin]`, `"sp_password"`): the server calls the same procedure.
pub(super) fn is_password_procedure(src: &str, t: &Token) -> bool {
    if !matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) {
        return false;
    }
    let w = ident_text(src, t).to_ascii_lowercase();
    (w.starts_with("sp_") && w.contains("password")) || PASSWORD_PROCEDURES.contains(&w.as_str())
}

/// Functions that take a passphrase, a password or a key as an argument, so every literal of a
/// call to one is masked: SQL Server's `ENCRYPTBYPASSPHRASE`, the functions that open a
/// certificate or asymmetric key with its password, and `PWDCOMPARE` and `PWDENCRYPT`, which
/// take a login's password; pgcrypto's `pgp_sym_*`, `pgp_pub_decrypt*`, `encrypt`, `decrypt`,
/// `hmac` and `crypt`; MySQL's `AES_*`, `DES_*`, `asymmetric_*` (a private key), `ENCODE` and
/// `DECODE`; and every function named for a password or a passphrase, such as MySQL's
/// `VALIDATE_PASSWORD_STRENGTH` or a function of the database's own (`check_password(…)`). The
/// name may be quoted or qualified (`public."pgp_sym_decrypt"`): the server calls the same
/// function.
pub(super) fn is_secret_function(dialect: Dialect, src: &str, t: &Token) -> bool {
    let name = match t.kind {
        TokenKind::Word | TokenKind::QuotedIdent => ident_text(src, t),
        // On MySQL with `ANSI_QUOTES`, `"aes_decrypt"(…)` is a quoted function name.
        TokenKind::String if dialect.facts().double_quoted_strings && t.text(src).starts_with('"') => {
            let text = t.text(src);
            let inner = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&text[1..]);
            inner.replace("\"\"", "\"")
        }
        _ => return false,
    };
    let w = name.to_ascii_uppercase();
    SECRET_FUNCTION_PREFIXES.iter().any(|p| w.starts_with(p))
        || SECRET_FUNCTIONS.contains(&w.as_str())
        || w.contains("PASSWORD")
        || w.contains("PASSPHRASE")
        || (dialect == Dialect::Mysql && MYSQL_SECRET_FUNCTIONS.contains(&w.as_str()))
}

/// Where the secrets are in the text of a connection string or a URL (`dblink_connect('…
/// password=…')`, an `OPENROWSET` provider string with `Pwd=…`, `https://…?sig=…`): the value after
/// each of [`KEYS`] and its `=`, up to a `;`, a `&`, a quote or a line break, and the password of
/// `postgresql://user:pw@host/db`. A value may be empty. They are in the order of the text, and
/// none overlap.
pub(super) fn written_secrets(text: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut from = 0;
    while let Some(eq) = text[from..].find('=').map(|n| from + n) {
        from = eq + 1;
        let before = text[..eq].trim_end_matches([' ', '\t']).as_bytes();
        let is = |key: &&&str| before.len() >= key.len() && before[before.len() - key.len()..].eq_ignore_ascii_case(key.as_bytes());
        let Some(key) = KEYS.iter().find(is) else { continue };
        if *key == "sig" && before.len() > 3 && before[before.len() - 4].is_ascii_alphanumeric() {
            continue;
        }
        let rest = text[from..].trim_start_matches([' ', '\t']);
        let start = text.len() - rest.len();
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let end = match quote {
            Some(q) => rest[1..].find(q).map_or(rest.len(), |n| n + 2),
            None => rest.find([';', '&', '\'', '"', '\n', '\r']).unwrap_or(rest.len()),
        };
        out.push(start..start + end);
        from = start + end;
    }
    let values = out.len();
    out.extend(text.match_indices("://").filter_map(|(i, _)| url_password(text, i + 3)));
    if out.len() > values {
        out.sort_by_key(|r| (r.start, r.end));
        out.dedup_by(|r, last| {
            let overlaps = r.start < last.end;
            if overlaps {
                last.end = last.end.max(r.end);
            }
            overlaps
        });
    }
    out
}

/// Where the password is in the `user:password@host` that starts at `at` of `text`.
fn url_password(text: &str, at: usize) -> Option<Range<usize>> {
    let rest = &text[at..];
    let authority = &rest[..rest.find(['/', '?', '#', '\'', '"', ' ', '\t', '\n']).unwrap_or(rest.len())];
    let (userinfo, _) = authority.rsplit_once('@')?;
    let (user, _) = userinfo.split_once(':')?;
    Some(at + user.len() + 1..at + userinfo.len())
}

/// Looks for the secret after the trigger at `i` (an index into the statement's tokens `toks`).
/// In a `PRAGMA` the value may also be a name (`PRAGMA key = "x'2DD2…'"`, `PRAGMA key = word`),
/// as SQLite reads it, and so it may be where `bare` says that words are values
/// ([`bare_values`]).
pub(super) fn find_secret(src: &str, toks: &[Token], i: usize, pragma: bool, bare: bool) -> Found {
    let c = Code::new(src, toks);
    let trigger = &toks[i];
    // MySQL's clauses about the password before this one.
    if i > 1 && c.word(i - 2, &["DISCARD", "RETAIN"]) && c.word(i - 1, &["CURRENT", "OLD"]) {
        return Found::Nothing;
    }
    // `PASSWORD hunter2`, `KEY "hunter2"`: the keyword takes its value without a `=`, unless the
    // word before it says that it is the end of a clause or a name.
    let named = i > 1 && c.word(i - 1, WITH_PASSWORD) && c.word(i - 2, &["CREATE", "ALTER"]);
    let not_after = named || (i > 0 && c.word(i - 1, &["RANDOM"]));
    let takes = trigger.kind != TokenKind::Variable && {
        let w = ident_text(src, trigger).to_ascii_uppercase();
        w == "PASSWORD" || KEY_TRIGGERS.contains(&w.as_str())
    };
    let mut value = bare && takes && !not_after;
    // After `AS` a hash follows (`IDENTIFIED WITH plugin AS 0x…`).
    let mut hash = false;
    let mut j = i + 1;
    let mut after_eq = false;
    let mut after_paren = false;
    // A handful of glue tokens at most stand between the keyword and its literal.
    for _ in 0..12 {
        let Some(t) = toks.get(j) else { return Found::Unknown };
        if pragma && (after_eq || after_paren) && matches!(t.kind, TokenKind::QuotedIdent | TokenKind::Word) {
            return Found::At(j);
        }
        match t.kind {
            TokenKind::String => return Found::At(j),
            // `PASSWORD = 0x0200… HASHED` (SQL Server): a password hash.
            TokenKind::Number if after_eq || value || hash => return Found::At(j),
            TokenKind::Variable if parameter(src, toks, j).is_some() => return Found::Parameter(j),
            TokenKind::Variable if after_eq => return Found::Variable(j),
            TokenKind::OpenParen => {
                after_paren = true;
                value = false;
                j += 1
            }
            TokenKind::Operator if t.is_op(src, "=") => {
                after_eq = true;
                value = bare;
                j += 1;
            }
            TokenKind::Word if t.is_word(src, &["NULL"]) => return Found::Nothing,
            TokenKind::Word if value && !after_eq && t.is_word(src, PASSWORD_POLICY) => return Found::Nothing,
            // A column's other name (`SELECT [password] AS 'Password'`).
            TokenKind::Word if trigger.kind == TokenKind::QuotedIdent && t.is_word(src, &["AS"]) => return Found::Unknown,
            TokenKind::Word if t.is_word(src, &["BY", "AS", "PASSWORD", "ENCRYPTED", "UNENCRYPTED", "VALUES"]) => {
                hash = t.is_word(src, &["AS", "BY"]);
                value = bare && !t.is_word(src, &["AS"]);
                j += 1;
            }
            // `IDENTIFIED WITH plugin BY '…'`: the plugin's name may be a string itself.
            TokenKind::Word if t.is_word(src, &["WITH"]) => {
                value = false;
                j += 2;
            }
            // `SET PASSWORD FOR user@host = '…'`: the user comes first, a few tokens at most.
            TokenKind::Word if t.is_word(src, &["FOR"]) => match (j + 1..toks.len().min(j + 9)).find(|&n| toks[n].is_op(src, "=")) {
                Some(n) => j = n,
                None => return Found::Unknown,
            },
            // A call (`PASSWORD = f('…')`) is none.
            TokenKind::Word if value && c.kind(j + 1) != Some(TokenKind::OpenParen) && !t.is_word(src, NO_PASSWORD) => {
                return Found::At(j);
            }
            TokenKind::QuotedIdent if value => return Found::At(j),
            // `password = "hunter2"`: SQL Server and SQLite may read double quotes as a string's.
            // Beside a name in the same quotes, or with a `.` after it, it is a column.
            TokenKind::QuotedIdent
                if after_eq && t.text(src).starts_with('"') && !trigger.text(src).starts_with('"') && c.kind(j + 1) != Some(TokenKind::Dot) =>
            {
                return Found::At(j);
            }
            // `PASSWORD %L`: where `format` puts a value.
            TokenKind::Operator if t.is_op(src, "%") && c.word(j + 1, &["I", "L", "S"]) => return Found::Unknown,
            // `IDENTIFIED BY !hunter2`: the first of the characters of a password without quotes.
            TokenKind::Operator if value && toks.get(j + 1).is_some_and(|n| n.start == t.end) => return Found::At(j),
            _ => return Found::Unknown,
        }
    }
    Found::Unknown
}

/// The number, from 1, of the prepared statement's parameter at index `j` of `toks`: of
/// PostgreSQL's `$n` (and SQLite's `?n`) the one it names, of a bare `?` (MySQL) its place among
/// the statement's.
pub(super) fn parameter(src: &str, toks: &[Token], j: usize) -> Option<usize> {
    let t = toks.get(j).filter(|t| t.kind == TokenKind::Variable)?;
    match t.text(src) {
        "?" => Some(toks[..=j].iter().filter(|t| t.kind == TokenKind::Variable && t.text(src) == "?").count()),
        text => text.strip_prefix(['$', '?']).and_then(|n| n.parse().ok()),
    }
}

/// The name of the PostgreSQL setting that `current_setting('name')` at index `i` of `toks`
/// reads.
pub(super) fn setting_read(src: &str, toks: &[Token], i: usize) -> Option<String> {
    let c = Code::new(src, toks);
    let call = matches!(c.kind(i), Some(TokenKind::Word | TokenKind::QuotedIdent)) && ident_text(src, &toks[i]).eq_ignore_ascii_case("current_setting");
    (call && c.kind(i + 1) == Some(TokenKind::OpenParen) && c.kind(i + 2) == Some(TokenKind::String)).then(|| string_text(src, &toks[i + 2]))
}

/// Whether the parameter at index `j` of `toks` only counts rows (`LIMIT ?`, `OFFSET ?`) or is
/// only compared with a column that none of the statement's secret functions takes (`id = ?`,
/// `id IN (?, ?)`, `name NOT LIKE ?`; `names` holds the names in their arguments). Such a value
/// reaches no secret function. Compared with a column they take (`WHERE k = ?` beside
/// `AES_DECRYPT(enc, k)`), it is the secret; and `:=`, `=>` or a value before the operator
/// (`lower(n) = ?`) count as no comparison, on the safe side.
pub(super) fn compared(src: &str, toks: &[Token], j: usize, names: &HashSet<String>) -> bool {
    let c = Code::new(src, toks);
    let column =
        |i: usize| matches!(c.kind(i), Some(TokenKind::Word | TokenKind::QuotedIdent)) && !names.contains(&ident_text(src, &toks[i]).to_ascii_lowercase());
    // The column before `[NOT] LIKE` or `[NOT] IN`, at index `w` of that keyword.
    let column_before = |w: usize| match w.checked_sub(1) {
        Some(n) if c.word(n, &["NOT"]) => n.checked_sub(1).is_some_and(column),
        Some(n) => column(n),
        None => false,
    };
    let Some(before) = j.checked_sub(1) else { return false };
    if c.word(before, &["LIMIT", "OFFSET"]) {
        return true;
    }
    if c.word(before, &["LIKE", "ILIKE", "GLOB"]) {
        return column_before(before);
    }
    // A list after `IN`: parameters and literals.
    let mut open = before;
    while open > 0 && (matches!(c.kind(open), Some(TokenKind::Comma | TokenKind::String | TokenKind::Number)) || parameter(src, toks, open).is_some()) {
        open -= 1;
    }
    if c.kind(open) == Some(TokenKind::OpenParen) {
        return open >= 1 && c.word(open - 1, &["IN"]) && column_before(open - 1);
    }
    // An operator of one or two characters.
    let mut first = before;
    if c.kind(first) != Some(TokenKind::Operator) {
        return false;
    }
    if first >= 1 && c.kind(first - 1) == Some(TokenKind::Operator) && toks[first - 1].end == toks[first].start {
        first -= 1;
    }
    let op = &src[toks[first].start..toks[before].end];
    matches!(op, "=" | "==" | "<" | ">" | "<=" | ">=" | "<>" | "!=") && first >= 1 && column(first - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every name the masking looks for holds one of the hints: a literal that held only that
    /// name would not be read as SQL otherwise.
    #[test]
    fn every_name_holds_a_hint() {
        let lists =
            [TRIGGERS, QUOTED_TRIGGERS, KEY_TRIGGERS, PASSWORD_PROCEDURES, SECRET_FUNCTION_PREFIXES, SECRET_FUNCTIONS, MYSQL_SECRET_FUNCTIONS, &[SHELL]];
        for name in lists.iter().flat_map(|l| l.iter()).chain(&["PASSWORD", "PASSPHRASE", "OPENROWSET", "postgres://"]) {
            assert!(may_hold_secret(name), "{name}");
        }
        for key in KEYS {
            assert!(may_hold_secret(&format!("{key}=x")) && may_hold_secret(&format!("{key} = x")), "{key}");
        }
        assert!(!may_hold_secret("SELECT 'keep' FROM t"));
    }
}
