//! What a quoted token holds: the name of a quoted identifier, the text of a string literal.
//! Every pass that reads a literal's contents (redaction's prepared statements and settings, the
//! masking of errors for the history) reads it here, so each form of literal is read once and
//! the same way: a dollar-quoted string that one pass took for empty kept a secret in the
//! history (bug B5 of the quality review). Which form a literal has is the lexer's answer
//! ([`Token::quoting`]), not worked out again from the text, so the two cannot disagree.

use super::lexer::{Quoting, Token, TokenKind};

/// The text of an identifier token without its quotes and escapes; a word as written.
/// For PostgreSQL `U&"…"` identifiers, `\XXXX`, `\+XXXXXX` and `\\` Unicode escapes are decoded.
pub fn ident_text(src: &str, token: &Token) -> String {
    let t = token.text(src);
    if token.kind != TokenKind::QuotedIdent {
        return t.to_string();
    }
    let unicode = token.quoting == Quoting::Unicode;
    let t = t.get(token.quoting.prefix()..).unwrap_or_default();
    let mut chars = t.chars();
    let Some(open) = chars.next() else { return String::new() };
    let close = if open == '[' { ']' } else { open };
    let inner = chars.as_str();
    let inner = inner.strip_suffix(close).unwrap_or(inner);
    let doubled: String = [close, close].iter().collect();
    let unquoted = inner.replace(&doubled, &close.to_string());
    if !unicode || !unquoted.contains('\\') {
        return unquoted;
    }
    let mut out = Vec::with_capacity(unquoted.len());
    let mut chars = unquoted.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            unicode_escape(&mut out, &mut chars);
        } else {
            push(&mut out, c);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What a string literal token holds, as the server reads it by default: without its prefix
/// (`E`, `N`, `X`, `B`, `U&`), its quotes or its dollar tags, with doubled quotes made single and
/// the escapes of its form read: MySQL's backslash escapes in its quoted strings, PostgreSQL's in
/// `E'…'` and its Unicode escapes in `U&'…'`. A dollar-quoted string holds its text as written.
/// An unterminated literal holds what follows its quote; a token that is no literal, such as a
/// mysql client command's argument, holds itself.
pub fn string_text(src: &str, token: &Token) -> String {
    Literal::of(src, token).read(None)
}

/// Each text a string literal may hold: [`string_text`], and when the literal has a backslash,
/// also the text read the other way, since whether a backslash escapes is a setting of the
/// server (MySQL's `NO_BACKSLASH_ESCAPES`, PostgreSQL's `standard_conforming_strings`). What an
/// error may quote of a literal is one of these.
pub fn string_texts(src: &str, token: &Token) -> Vec<String> {
    let literal = Literal::of(src, token);
    let read = literal.read(None);
    let mut out = vec![read.clone()];
    if literal.body.contains('\\') && !literal.as_written() {
        let other = literal.read(Some(!matches!(literal.quoting, Quoting::Escapes { .. })));
        if other != read {
            out.push(other);
        }
    }
    out
}

/// The string literal `token` written again to hold `text`, in its own form: with its prefix and
/// its quotes doubled inside, or between its dollar tags. What the masking of SQL held in a
/// literal (a function's body, a text to run) writes back, so that the history keeps the SQL.
/// None where the form cannot be written back with certainty: a literal whose backslashes may
/// escape (MySQL's, PostgreSQL's `E'…'` and `U&'…'`), a dollar-quoted one whose tag `text`
/// holds, and a token that is no literal, such as a command's argument.
pub(crate) fn rewrite_string(src: &str, token: &Token, text: &str) -> Option<String> {
    let written = token.text(src);
    let literal = Literal::of(src, token);
    match literal.quoting {
        Quoting::Dollar => {
            let tag = &written[..written[1..].find('$')? + 2];
            // Neither the body nor its join with the closing tag may contain `tag`, or the
            // literal would close early (e.g. `$a$` with a body ending in `$a`).
            let wrapped = format!("{text}{tag}");
            (wrapped.find(tag) == Some(text.len())).then(|| format!("{tag}{wrapped}"))
        }
        Quoting::Plain { prefix } => {
            let (prefix, quote) = (written.get(..usize::from(prefix))?, literal.quote);
            let doubled: String = [quote, quote].iter().collect();
            Some(format!("{prefix}{quote}{}{quote}", text.replace(quote, &doubled)))
        }
        _ => None,
    }
}

/// A string literal taken apart: how the lexer read it ([`Token::quoting`]), its quote and its
/// body.
struct Literal<'a> {
    quoting: Quoting,
    quote: char,
    body: &'a str,
}

impl<'a> Literal<'a> {
    fn of(src: &'a str, token: &Token) -> Literal<'a> {
        let text = token.text(src);
        let as_written = Literal { quoting: Quoting::None, quote: '\'', body: text };
        match token.quoting {
            Quoting::None => as_written,
            Quoting::Dollar => {
                let Some(end) = text.get(1..).and_then(|rest| rest.find('$')) else { return as_written };
                let tag = &text[..end + 2];
                let body = &text[tag.len()..];
                Literal { quoting: Quoting::Dollar, quote: '$', body: body.strip_suffix(tag).unwrap_or(body) }
            }
            quoting => {
                let rest = text.get(quoting.prefix()..).unwrap_or_default();
                let Some(quote) = rest.chars().next() else { return as_written };
                let body = &rest[quote.len_utf8()..];
                Literal { quoting, quote, body: body.strip_suffix(quote).unwrap_or(body) }
            }
        }
    }

    /// Whether its body is what it holds, as written: a dollar-quoted string, or no literal.
    fn as_written(&self) -> bool {
        matches!(self.quoting, Quoting::None | Quoting::Dollar)
    }

    /// The body read: by its form, or with `escapes` saying whether a backslash escapes.
    fn read(&self, escapes: Option<bool>) -> String {
        if self.as_written() {
            return self.body.to_string();
        }
        let escapes = escapes.unwrap_or(matches!(self.quoting, Quoting::Escapes { .. }));
        let mut out: Vec<u8> = Vec::with_capacity(self.body.len());
        let mut chars = self.body.chars().peekable();
        while let Some(c) = chars.next() {
            if c == self.quote && chars.peek() == Some(&self.quote) {
                chars.next();
                push(&mut out, c);
            } else if c == '\\' && escapes {
                escape(&mut out, &mut chars);
            } else if c == '\\' && self.quoting == Quoting::Unicode {
                unicode_escape(&mut out, &mut chars);
            } else {
                push(&mut out, c);
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

fn push(out: &mut Vec<u8>, c: char) {
    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// The escape after a backslash, as MySQL and PostgreSQL's `E'…'` read it: the usual control
/// characters, PostgreSQL's octal, hex and Unicode forms, and otherwise the character itself.
/// MySQL keeps the backslash of `\%` and `\_`, which are its pattern escapes.
fn escape(out: &mut Vec<u8>, chars: &mut Chars) {
    let Some(c) = chars.next() else {
        out.push(b'\\');
        return;
    };
    match c {
        'n' => out.push(b'\n'),
        't' => out.push(b'\t'),
        'r' => out.push(b'\r'),
        'b' => out.push(0x08),
        'f' => out.push(0x0c),
        'Z' => out.push(0x1a),
        '%' | '_' => {
            out.push(b'\\');
            push(out, c);
        }
        '0'..='7' => {
            let mut n = c.to_digit(8).unwrap_or(0);
            for _ in 0..2 {
                match chars.peek().and_then(|d| d.to_digit(8)) {
                    Some(d) => {
                        n = n * 8 + d;
                        chars.next();
                    }
                    None => break,
                }
            }
            out.push((n & 0xff) as u8);
        }
        'x' if chars.peek().is_some_and(char::is_ascii_hexdigit) => {
            let n = hex(chars, 2).unwrap_or(0);
            out.push(n as u8);
        }
        'u' | 'U' if chars.peek().is_some_and(char::is_ascii_hexdigit) => {
            let digits = if c == 'u' { 4 } else { 8 };
            match hex(chars, digits).and_then(char::from_u32) {
                Some(ch) => push(out, ch),
                None => push(out, c),
            }
        }
        c => push(out, c),
    }
}

/// A PostgreSQL Unicode escape after its backslash: `\XXXX`, `\+XXXXXX`, or `\\`.
fn unicode_escape(out: &mut Vec<u8>, chars: &mut Chars) {
    let digits = if chars.peek() == Some(&'+') {
        chars.next();
        6
    } else if chars.peek() == Some(&'\\') {
        chars.next();
        out.push(b'\\');
        return;
    } else {
        4
    };
    match hex(chars, digits).and_then(char::from_u32) {
        Some(ch) => push(out, ch),
        None => out.push(b'\\'),
    }
}

/// Up to `n` hex digits as a number; None when none follow.
fn hex(chars: &mut Chars, n: usize) -> Option<u32> {
    let mut value = None;
    for _ in 0..n {
        let Some(d) = chars.peek().and_then(|c| c.to_digit(16)) else { break };
        chars.next();
        value = Some(value.unwrap_or(0) * 16 + d);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::{Dialect, tokenize};

    #[test]
    fn identifiers_unquote() {
        let cases = [
            (Dialect::Postgres, "\"a\"\"b\"", "a\"b"),
            (Dialect::Mssql, "[x]]y]", "x]y"),
            (Dialect::Mysql, "`q`", "q"),
            (Dialect::Postgres, "\"open", "open"),
            (Dialect::Postgres, "plain", "plain"),
            (Dialect::Postgres, "U&\"\\0070gp_sym_decrypt\"", "pgp_sym_decrypt"),
            (Dialect::Postgres, "u&\"a\\\\\\+000062\"\"c\"", "a\\b\"c"),
        ];
        for (d, src, want) in cases {
            let t = tokenize(d, src)[0];
            assert_eq!(ident_text(src, &t), want);
        }
    }

    /// Every form of string literal the lexer knows, read as its server reads it.
    #[test]
    fn literals_read_as_the_server_does() {
        let cases: &[(Dialect, &str, &str)] = &[
            (Dialect::Postgres, "'it''s'", "it's"),
            (Dialect::Postgres, "'a\\nb'", "a\\nb"),
            (Dialect::Postgres, "E'a\\nb\\'c'", "a\nb'c"),
            (Dialect::Postgres, "e'\\x41\\101\\u00e9'", "AAé"),
            (Dialect::Postgres, "U&'d\\0061t\\+000061'", "data"),
            (Dialect::Postgres, "$$my.key$$", "my.key"),
            (Dialect::Postgres, "$k$a 'b' $c$k$", "a 'b' $c"),
            (Dialect::Postgres, "$$open", "open"),
            (Dialect::Postgres, "B'0101'", "0101"),
            (Dialect::Postgres, "'open", "open"),
            (Dialect::Mysql, "'a\\'b\\n\\%'", "a'b\n\\%"),
            (Dialect::Mysql, "\"say \"\"hi\"\"\"", "say \"hi\""),
            (Dialect::Mysql, "N'\\0'", "\0"),
            (Dialect::Mysql, "X'4142'", "4142"),
            (Dialect::Mssql, "N'P@ss;''word'", "P@ss;'word"),
            (Dialect::Mssql, "'a\\nb'", "a\\nb"),
            (Dialect::Sqlite, "'x''y'", "x'y"),
        ];
        for (d, src, want) in cases {
            let t = tokenize(*d, src)[0];
            assert_eq!(t.kind, TokenKind::String, "{d:?}: {src}");
            assert_eq!(string_text(src, &t), *want, "{d:?}: {src}");
        }
    }

    /// A mysql client command's argument is no literal: it holds itself, also where it starts
    /// as a literal would (`n'b`, `'f.sql'`) or holds quotes or dollar signs, and it has no
    /// other reading and no form to be written back in.
    #[test]
    fn command_arguments_hold_themselves() {
        let cases = [
            ("\\u a'b", "a'b"),
            ("\\u n'b", "n'b"),
            ("\\u x'41'", "x'41'"),
            ("source 'f.sql'", "'f.sql'"),
            ("\\. \"f.sql\"", "\"f.sql\""),
            ("help 'contents';", "'contents'"),
            ("source /tmp/it's.sql", "/tmp/it's.sql"),
            ("source it's.sql", "it's.sql"),
            ("source $HOME$/a.sql", "$HOME$/a.sql"),
            ("source 'C:\\a.sql'", "'C:\\a.sql'"),
        ];
        for (src, want) in cases {
            let arg = tokenize(Dialect::Mysql, src).into_iter().find(|t| t.kind == TokenKind::CommandArgument).unwrap();
            assert_eq!(arg.quoting, Quoting::None, "{src}");
            assert_eq!(string_text(src, &arg), want, "{src}");
            assert_eq!(string_texts(src, &arg), [want], "{src}");
            assert_eq!(rewrite_string(src, &arg, "x"), None, "{src}");
        }
    }

    /// What an error may quote: the literal read either way when it has a backslash.
    #[test]
    fn literals_with_backslashes_read_both_ways() {
        let texts = |d: Dialect, src: &str| string_texts(src, &tokenize(d, src)[0]);
        assert_eq!(texts(Dialect::Mysql, "'a\\'b'"), ["a'b", "a\\'b"]);
        assert_eq!(texts(Dialect::Postgres, "'a\\tb'"), ["a\\tb", "a\tb"]);
        assert_eq!(texts(Dialect::Postgres, "E'hunt''er2'"), ["hunt'er2"]);
        assert_eq!(texts(Dialect::Postgres, "$p$a\\b$p$"), ["a\\b"]);
    }

    /// A literal written again in its own form, or not at all where that form is not certain.
    #[test]
    fn literals_rewrite_in_their_own_form() {
        let rewrite = |d: Dialect, src: &str, text: &str| rewrite_string(src, &tokenize(d, src)[0], text);
        assert_eq!(rewrite(Dialect::Postgres, "$b$x$b$", "it's").as_deref(), Some("$b$it's$b$"));
        assert_eq!(rewrite(Dialect::Postgres, "'x'", "it's").as_deref(), Some("'it''s'"));
        assert_eq!(rewrite(Dialect::Mssql, "N'x'", "it's").as_deref(), Some("N'it''s'"));
        assert_eq!(rewrite(Dialect::Mssql, "'open", "a").as_deref(), Some("'a'"));
        assert_eq!(rewrite(Dialect::Postgres, "$b$x$b$", "a $b$ b"), None);
        assert_eq!(rewrite(Dialect::Postgres, "$a$x$a$", "foo $a"), None);
        assert_eq!(rewrite(Dialect::Postgres, "$$x$$", "a$"), None);
        assert_eq!(rewrite(Dialect::Postgres, "E'x'", "a"), None);
        assert_eq!(rewrite(Dialect::Mysql, "'x'", "a"), None);
    }
}
