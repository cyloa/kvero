//! A KQL string token taken apart once: its `h` (hidden) and `@` (verbatim) prefixes, its
//! quote or multi-line fence, where its content lies, whether it is closed, and what it says
//! with its escapes read as the server reads them. Every pass that looks inside a string reads
//! it here: the MCP client's gate (is it closed, what name a bracketed one gives), the names
//! and the predicted shape (`['My Table']`, `table('T')`), completion (a string still typed)
//! and the masking of secrets (which character came from which bytes).

use std::ops::Range;

/// What a string's content stands between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delim {
    /// `'…'` or `"…"`, one line.
    Quote(u8),
    /// ```` ```…``` ```` or `~~~…~~~`: a multi-line string, its content as written.
    Fence(u8),
}

/// A string token's parts, as offsets into its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StringToken<'s> {
    text: &'s str,
    /// `h'…'`, `H@"…"`: kept out of the server's logs.
    pub(super) hidden: bool,
    /// `@'…'`: no escapes, a doubled quote is the quote.
    pub(super) verbatim: bool,
    pub(super) delim: Delim,
    /// The content: after the opening quote or fence, before the closing one, or to the end of
    /// a string still open.
    pub(super) body: Range<usize>,
    /// A one-line string closed by its quote before its line ended, a multi-line one by its
    /// fence before the text ended.
    pub(super) closed: bool,
}

impl<'s> StringToken<'s> {
    /// `text`, a string token's text as the lexer gives it (or the string inside a bracketed
    /// name's brackets), taken apart; `None` when it starts with no quote or fence after its
    /// prefixes.
    pub(super) fn parse(text: &'s str) -> Option<StringToken<'s>> {
        let b = text.as_bytes();
        let hidden = matches!(b, [b'h' | b'H', b'\'' | b'"' | b'@' | b'`' | b'~', ..]);
        let mut open = usize::from(hidden);
        let verbatim = b.get(open) == Some(&b'@');
        open += usize::from(verbatim);
        let q = *b.get(open)?;
        if matches!(q, b'`' | b'~') {
            let fence = [q; 3];
            if !b[open..].starts_with(&fence) {
                return None;
            }
            let closed = b.len() - open >= 6 && b.ends_with(&fence);
            let end = if closed { b.len() - 3 } else { b.len() };
            return Some(StringToken { text, hidden, verbatim, delim: Delim::Fence(q), body: open + 3..end, closed });
        }
        if !matches!(q, b'\'' | b'"') {
            return None;
        }
        // The content ends at the first quote that is neither escaped nor doubled; the string
        // is closed when that quote ends the token.
        let mut i = open + 1;
        let mut end = None;
        while i < b.len() {
            match b[i] {
                b'\\' if !verbatim => i += 2,
                c if c == q && verbatim && b.get(i + 1) == Some(&q) => i += 2,
                c if c == q => {
                    end = Some(i);
                    break;
                }
                _ => i += 1,
            }
        }
        let closed = end == Some(b.len() - 1);
        Some(StringToken { text, hidden, verbatim, delim: Delim::Quote(q), body: open + 1..end.unwrap_or(b.len()), closed })
    }

    /// Each character the string says, with the bytes of the token's text it was read from: a
    /// plain string's `\` escapes read as the server reads them ([`escape`]), a verbatim
    /// string's doubled quote as the quote, a multi-line string as written.
    pub(super) fn chars(&self) -> Vec<(char, Range<usize>)> {
        let body = &self.text[self.body.clone()];
        let at = self.body.start;
        let mut out = Vec::with_capacity(body.len());
        let mut i = 0;
        while let Some(c) = body[i..].chars().next() {
            let len = match (self.delim, c) {
                (Delim::Quote(_), '\\') if !self.verbatim => {
                    let (read, len) = escape(&body[i + 1..]);
                    out.push((read, at + i..at + i + 1 + len));
                    i += 1 + len;
                    continue;
                }
                (Delim::Quote(q), c) if self.verbatim && c as u32 == u32::from(q) && body[i + 1..].starts_with(q as char) => 2,
                _ => c.len_utf8(),
            };
            out.push((c, at + i..at + i + len));
            i += len;
        }
        out
    }

    /// What the string says ([`StringToken::chars`]).
    pub(super) fn value(&self) -> String {
        self.chars().into_iter().map(|(c, _)| c).collect()
    }

    /// Whether a plain one-line string holds a `\` or its own quote: an escape, whose reading
    /// the MCP client's gate does not take on trust where a name is meant.
    pub(super) fn has_escapes(&self) -> bool {
        match self.delim {
            Delim::Quote(q) if !self.verbatim => self.text[self.body.clone()].bytes().any(|b| b == b'\\' || b == q),
            _ => false,
        }
    }
}

/// `text` as a KQL string literal, for KQL that Kvero writes itself (a list of values, a
/// filter on a value of the grid, the id of an operation): in single quotes, with `\` and `'` escaped by a `\`, and the
/// line breaks and the tab written as `\n`, `\r` and `\t`, so the literal stays on its line
/// and the server reads back exactly `text` ([`escape`]).
pub fn string_literal(text: &str) -> String {
    let mut v = String::with_capacity(text.len() + 2);
    v.push('\'');
    for c in text.chars() {
        match c {
            '\\' => v.push_str("\\\\"),
            '\'' => v.push_str("\\'"),
            '\n' => v.push_str("\\n"),
            '\r' => v.push_str("\\r"),
            '\t' => v.push_str("\\t"),
            c => v.push(c),
        }
    }
    v.push('\'');
    v
}

/// The character an escape stands for, and how many bytes after its `\` it takes: `rest` is
/// the text after the `\`. As the server reads them (Kusto.Language's `KustoFacts.DecodeEscapes`):
/// `\'`, `\"`, `\\`, `\a`, `\b`, `\f`, `\n`, `\r`, `\t`, `\v`, `\u` with four hex digits, `\U`
/// with eight, `\x` with two, up to three octal digits, and any other character as itself.
pub(super) fn escape(rest: &str) -> (char, usize) {
    let Some(c) = rest.chars().next() else { return ('\\', 0) };
    let hex = |n: usize| rest.get(1..1 + n).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|h| u32::from_str_radix(h, 16).ok());
    let simple = match c {
        'a' => '\u{7}',
        'b' => '\u{8}',
        'f' => '\u{c}',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\u{b}',
        'u' | 'U' | 'x' => {
            let n = match c {
                'u' => 4,
                'U' => 8,
                _ => 2,
            };
            return match hex(n) {
                Some(v) => (char::from_u32(v).unwrap_or(char::REPLACEMENT_CHARACTER), 1 + n),
                None => (c, 1),
            };
        }
        '0'..='7' => {
            let n = rest.bytes().take(3).take_while(|b| (b'0'..=b'7').contains(b)).count();
            let v = u32::from_str_radix(&rest[..n], 8).unwrap_or(0);
            return (char::from_u32(v).unwrap_or(char::REPLACEMENT_CHARACTER), n);
        }
        other => other,
    };
    (simple, c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(text: &str) -> (bool, bool, Delim, &str, bool) {
        let s = StringToken::parse(text).unwrap();
        (s.hidden, s.verbatim, s.delim, &text[s.body.clone()], s.closed)
    }

    #[test]
    fn a_string_is_taken_apart_once() {
        assert_eq!(parts("'a'"), (false, false, Delim::Quote(b'\''), "a", true));
        assert_eq!(parts("h@\"a\"\"b\""), (true, true, Delim::Quote(b'"'), "a\"\"b", true));
        assert_eq!(parts("H```a\nb```"), (true, false, Delim::Fence(b'`'), "a\nb", true));
        assert_eq!(parts("@~~~a~~~"), (false, true, Delim::Fence(b'~'), "a", true));
        // Still open: to the end of the line, or of the text.
        assert_eq!(parts("'a\\'"), (false, false, Delim::Quote(b'\''), "a\\'", false));
        assert_eq!(parts("@'a''"), (false, true, Delim::Quote(b'\''), "a''", false));
        assert_eq!(parts("```a``"), (false, false, Delim::Fence(b'`'), "a``", false));
        assert_eq!(parts("```"), (false, false, Delim::Fence(b'`'), "", false));
        assert_eq!(parts("'"), (false, false, Delim::Quote(b'\''), "", false));
        assert_eq!(parts("@''"), (false, true, Delim::Quote(b'\''), "", true));
        assert_eq!(StringToken::parse("abc"), None);
        assert_eq!(StringToken::parse("@`a`"), None);
    }

    #[test]
    fn what_a_string_says() {
        let value = |text: &str| StringToken::parse(text).unwrap().value();
        assert_eq!(value("'it\\'s'"), "it's");
        assert_eq!(value("'a\\x62\\u0063\\144\\t'"), "abcd\t");
        assert_eq!(value("@'C:\\x'"), "C:\\x");
        assert_eq!(value("@'it''s'"), "it's");
        assert_eq!(value("h'S3cret'"), "S3cret");
        assert_eq!(value("```a\\x62```"), "a\\x62");
        assert_eq!(value("'a\\"), "a\\");
        // Each character keeps the bytes it was read from.
        let s = StringToken::parse("'a\\x62'").unwrap();
        assert_eq!(s.chars(), [('a', 1..2), ('b', 2..6)]);
        let s = StringToken::parse("@\"a\"\"\"").unwrap();
        assert_eq!(s.chars(), [('a', 2..3), ('"', 3..5)]);
    }

    #[test]
    fn escapes_are_told() {
        let escapes = |text: &str| StringToken::parse(text).unwrap().has_escapes();
        assert!(escapes("'a\\x62'") && escapes("\"a\\\"\""));
        assert!(!escapes("'a'") && !escapes("@'a\\b'") && !escapes("```a\\b```") && !escapes("h'a'"));
    }

    /// A literal Kvero writes is one string token, closed on its line, that says the text back.
    #[test]
    fn a_written_literal_reads_back() {
        for text in ["abc", "it's", "C:\\x\\'", "two\nlines\r\n", "tab\there", "", "ä😀", "\"q\""] {
            let lit = string_literal(text);
            assert!(!lit.contains('\n') && !lit.contains('\r'), "{lit:?}");
            let toks = crate::kql::tokenize(&lit);
            assert_eq!(toks.len(), 1, "{lit:?}");
            assert_eq!(toks[0].kind, crate::sql::TokenKind::String, "{lit:?}");
            let s = StringToken::parse(&lit).unwrap();
            assert!(s.closed && !s.hidden, "{lit:?}");
            assert_eq!(s.value(), text);
        }
        assert_eq!(string_literal("o'b\\"), "'o\\'b\\\\'");
    }

    #[test]
    fn escapes_as_the_server_reads_them() {
        assert_eq!(escape("n"), ('\n', 1));
        assert_eq!(escape("x41"), ('A', 3));
        assert_eq!(escape("x4"), ('x', 1));
        assert_eq!(escape("u00e4"), ('ä', 5));
        assert_eq!(escape("U0001F600"), ('😀', 9));
        assert_eq!(escape("101"), ('A', 3));
        assert_eq!(escape("08"), ('\0', 1));
        assert_eq!(escape("q"), ('q', 1));
        assert_eq!(escape(""), ('\\', 0));
    }
}
