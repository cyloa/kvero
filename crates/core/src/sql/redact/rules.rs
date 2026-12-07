//! What counts as a secret in a statement: the password keywords and the literal after them,
//! the procedures and functions that take a password or a key, connection strings with a
//! password in them, and where a prepared statement's parameter goes.

use std::collections::HashSet;

use super::super::code::Code;
use super::super::decode::{ident_text, string_text};
use super::super::lexer::{Token, TokenKind};
use crate::sql::Dialect;

/// The words after which a secret follows in any statement.
const TRIGGERS: &[&str] = &["PASSWD", "IDENTIFIED", "SECRET", "KEY_SOURCE", "IDENTITY_VALUE"];

/// SQLCipher's words after which its key follows, in `PRAGMA key` or `ATTACH … KEY` only.
const KEY_TRIGGERS: &[&str] = &["KEY", "REKEY", "HEXKEY", "TEXTKEY", "HEXREKEY", "TEXTREKEY"];

/// SQL Server's procedures that take a password by position, besides those named for one.
const PASSWORD_PROCEDURES: &[&str] = &["sp_addapprole", "sp_addlinkedsrvlogin", "sp_addlogin", "sp_change_users_login", "sp_setapprole"];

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
/// `OPENROWSET`. A literal without any of them holds no SQL with a secret in it, so it is not
/// read as SQL: most literals are data, and reading each one again would slow the masking of a
/// long script.
const HINTS: &[&str] = &[
    "pass", "pwd", "identified", "secret", "key", "identity_value", "crypt", "sign", "hmac", "aes_", "des_", "asymmetric_", "pgp_", "encode", "decode", "sp_",
    "://", "openrowset",
];

/// Whether `text` may hold SQL that hands something to a secret function, a password procedure
/// or a password keyword (see [`HINTS`]).
pub(super) fn may_hold_secret(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    HINTS.iter().any(|h| t.contains(h))
}

/// Where the secret after a password keyword is.
pub(super) enum Found {
    /// This token (index into the statement).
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
/// or an `ATTACH … KEY`. SQL Server's procedure parameters (`@rmtpassword = '…'`, `@passwd`) are
/// variables that name a password; `KEY_SOURCE` and `IDENTITY_VALUE` of a symmetric key are the
/// phrases its key is derived from.
pub(super) fn is_trigger(src: &str, t: &Token, keyed: bool) -> bool {
    if t.kind == TokenKind::Variable {
        return t.text(src).to_ascii_lowercase().contains("passw");
    }
    if t.kind != TokenKind::Word {
        return false;
    }
    let w = t.text(src).to_ascii_uppercase();
    // `PASSWORD`, `OLD_PASSWORD`, `SOURCE_PASSWORD`, `MEDIAPASSWORD`.
    TRIGGERS.contains(&w.as_str()) || (keyed && KEY_TRIGGERS.contains(&w.as_str())) || w.ends_with("PASSWORD")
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

/// A connection string with a password in it (`dblink_connect('… password=…')`, an
/// `OPENROWSET` provider string with `Pwd=…`, a URL such as `postgresql://user:pw@host/db`).
pub(super) fn holds_password(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    ["password=", "password =", "pwd=", "pwd =", "passwd="].iter().any(|p| t.contains(p)) || url_has_password(&t)
}

/// Whether a `scheme://user:password@host` appears in `text`.
fn url_has_password(text: &str) -> bool {
    text.match_indices("://").any(|(i, _)| {
        let rest = &text[i + 3..];
        let authority = &rest[..rest.find(['/', '?', '#', '\'', '"', ' ', '\t', '\n']).unwrap_or(rest.len())];
        authority.rsplit_once('@').is_some_and(|(userinfo, _)| userinfo.contains(':'))
    })
}

/// Looks for the secret after the trigger at `i` (an index into the statement's tokens `toks`).
/// In a `PRAGMA` the value may also be a name (`PRAGMA key = "x'2DD2…'"`, `PRAGMA key = word`),
/// as SQLite reads it.
pub(super) fn find_secret(src: &str, toks: &[Token], i: usize, pragma: bool) -> Found {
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
            TokenKind::Number if after_eq => return Found::At(j),
            TokenKind::Variable if parameter(src, toks, j).is_some() => return Found::Parameter(j),
            TokenKind::Variable if after_eq => return Found::Variable(j),
            TokenKind::OpenParen => {
                after_paren = true;
                j += 1
            }
            TokenKind::Operator if t.is_op(src, "=") => {
                after_eq = true;
                j += 1;
            }
            TokenKind::Word if t.is_word(src, &["NULL"]) => return Found::Nothing,
            TokenKind::Word if t.is_word(src, &["BY", "AS", "PASSWORD", "ENCRYPTED", "UNENCRYPTED"]) => j += 1,
            // `IDENTIFIED WITH plugin BY '…'`: the plugin's name may be a string itself.
            TokenKind::Word if t.is_word(src, &["WITH"]) => j += 2,
            // `SET PASSWORD FOR user@host = '…'`: the user comes first.
            TokenKind::Word if t.is_word(src, &["FOR"]) => match (j + 1..toks.len()).find(|&n| toks[n].is_op(src, "=")) {
                Some(n) => j = n,
                None => return Found::Unknown,
            },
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
        let lists = [TRIGGERS, KEY_TRIGGERS, PASSWORD_PROCEDURES, SECRET_FUNCTION_PREFIXES, SECRET_FUNCTIONS, MYSQL_SECRET_FUNCTIONS];
        for name in lists.iter().flat_map(|l| l.iter()).chain(&["PASSWORD", "PASSPHRASE", "password=", "pwd=", "OPENROWSET", "postgres://"]) {
            assert!(may_hold_secret(name), "{name}");
        }
        assert!(!may_hold_secret("SELECT 'keep' FROM t"));
    }
}
