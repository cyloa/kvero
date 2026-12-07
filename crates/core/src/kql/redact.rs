//! Masking secrets in KQL before it is kept anywhere (the history, a log): the KQL counterpart
//! of [`crate::sql::redact`], giving the same [`Redacted`], so the history and its error texts
//! are masked alike for both languages.
//!
//! KQL's hidden strings (`h'…'`, `H@"…"`) keep a literal out of the server's own logs, and
//! people put keys and connection strings in them: Microsoft's `externaldata` examples hide a
//! storage URL with its key that way. So every hidden string is a secret, masked whole as
//! `h'***'`, which is still KQL; so is a multi-line string with an `h` right before it, which
//! the server's lexer reads as one string with its `h` (the documentation says such a string
//! cannot be hidden, but whoever wrote the `h` meant it to be).
//!
//! In every other string, of any form, what follows `password=`, `pwd=`, `sig=` or
//! `AccountKey=` (any case, spaces around the `=` allowed) is masked as `***`: a connection
//! string's password, a SAS URL's signature, a storage account's key. So it is in the string of
//! a bracketed name (`['…']`): `externaldata`'s URL list written as `['https://…?sig=…']`, the
//! quotes touching the brackets, lexes as one. The keys and values are
//! found in the string as the server reads it, its escapes read (`\'`, `\"`, `\\`, `\t`,
//! `ä` …, or a verbatim string's doubled quote), so a quote the string escapes is a quote
//! of the value. A value in quotes ends at its own closing quote (a doubled one inside it is a
//! quote, as connection strings write one); any other runs to a `;`, a `&`, a line break or the
//! end of the string, spaces and all. Values that overlap are masked as one. What is masked is
//! the value as written, escapes and all.

use std::ops::Range;

use super::lexer::{is_hidden, tokenize};
use super::literal::StringToken;
use crate::sql::{Redacted, TokenKind};

/// The keys whose value in a string is a secret, in lower case.
const KEYS: &[&str] = &["password", "pwd", "sig", "accountkey"];

/// `text` with its secrets masked (see the module documentation), and what the masking took
/// out of it, so [`Redacted::mask_error`] masks the same values in an error kept beside it.
pub fn redact(text: &str) -> Redacted {
    let tokens = tokenize(text);
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut secrets = Vec::new();
    for t in &tokens {
        // Where the string is in the text: a string token whole, a bracketed name's string
        // inside its brackets.
        let (at, s) = match t.kind {
            TokenKind::String => (t.start, t.text(text)),
            TokenKind::QuotedIdent => (t.start + 1, &text[t.start + 1..t.end - 1]),
            _ => continue,
        };
        let read = Literal::read(s);
        if t.kind == TokenKind::String && is_hidden(t, text) {
            edits.push((t.start..t.end, format!("{}'***'", &text[t.start..t.start + 1])));
            secrets.push(text[t.start..t.end].to_string());
            secrets.push(s[read.content.clone()].to_string());
            secrets.push(read.text.clone());
            for r in keyed_values(&read.text) {
                secrets.extend(read.forms(s, r));
            }
            continue;
        }
        for r in keyed_values(&read.text) {
            let raw = read.raw(r.clone());
            secrets.extend(read.forms(s, r));
            edits.push((at + raw.start..at + raw.end, "***".to_string()));
        }
    }
    let changed = !edits.is_empty();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (r, with) in edits {
        out.push_str(&text[at..r.start]);
        out.push_str(&with);
        at = r.end;
    }
    out.push_str(&text[at..]);
    Redacted::new(out, changed, secrets)
}

/// A string token as the server reads it: where its content is in the token's text, the
/// content with its escapes read, and for each character read the bytes of the token's text
/// it came from.
struct Literal {
    content: Range<usize>,
    text: String,
    /// For each character of `text`: where it starts in `text`, and the bytes of the token's
    /// text it was read from.
    from: Vec<(usize, Range<usize>)>,
}

impl Literal {
    /// Reads string token `s` ([`StringToken`]): its content, each character as the server
    /// reads it and the bytes it came from.
    fn read(s: &str) -> Literal {
        let mut lit = Literal { content: s.len()..s.len(), text: String::new(), from: Vec::new() };
        let Some(string) = StringToken::parse(s) else { return lit };
        lit.content = string.body.clone();
        for (c, raw) in string.chars() {
            lit.push(c, raw);
        }
        lit
    }

    fn push(&mut self, c: char, raw: Range<usize>) {
        self.from.push((self.text.len(), raw));
        self.text.push(c);
    }

    /// The bytes of the token's text that the characters `r` of [`Literal::text`] were read
    /// from.
    fn raw(&self, r: Range<usize>) -> Range<usize> {
        let first = self.from.partition_point(|(at, _)| *at < r.start);
        let last = self.from.partition_point(|(at, _)| *at < r.end).saturating_sub(1);
        match (self.from.get(first), self.from.get(last)) {
            (Some((_, a)), Some((_, z))) => a.start..z.end.max(a.end),
            _ => self.content.end..self.content.end,
        }
    }

    /// The forms in which an error may repeat the value at `r` of [`Literal::text`]: as written
    /// in the token `s`, as read, and without its quotes (a doubled quote inside read as one),
    /// each also without the spaces around it.
    fn forms(&self, s: &str, r: Range<usize>) -> Vec<String> {
        let read = &self.text[r.clone()];
        let mut out = vec![s[self.raw(r)].to_string(), read.to_string()];
        if let Some(q) = read.chars().next().filter(|q| matches!(q, '\'' | '"')) {
            let inner = read[1..].strip_suffix(q).unwrap_or(&read[1..]);
            out.push(inner.replace(&format!("{q}{q}"), &q.to_string()));
            out.push(inner.to_string());
        }
        let trimmed: Vec<String> = out.iter().map(|v| v.trim().to_string()).filter(|v| !out.contains(v)).collect();
        out.extend(trimmed);
        out
    }
}

/// The ranges in a string's text, as read, of the values after one of [`KEYS`]; overlapping
/// ones as their union.
fn keyed_values(text: &str) -> Vec<Range<usize>> {
    let lower = text.to_ascii_lowercase();
    let b = text.as_bytes();
    let blank = |i: &mut usize| {
        while b.get(*i).is_some_and(|c| *c == b' ' || *c == b'\t') {
            *i += 1;
        }
    };
    let mut found: Vec<Range<usize>> = Vec::new();
    for key in KEYS {
        for (at, _) in lower.match_indices(key) {
            let mut i = at + key.len();
            blank(&mut i);
            if b.get(i) != Some(&b'=') {
                continue;
            }
            i += 1;
            blank(&mut i);
            let start = i;
            let end = match b.get(i) {
                Some(&q @ (b'\'' | b'"')) => closing(b, i, q),
                _ => text[i..].find([';', '&', '\n', '\r']).map_or(b.len(), |n| i + n),
            };
            if end > start {
                found.push(start..end);
            }
        }
    }
    found.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in found {
        match out.last_mut() {
            Some(last) if r.start < last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// Where a value that opens with quote `q` at `open` ends: after its closing quote, a doubled
/// one being a quote inside it; at the end when it is not closed.
fn closing(b: &[u8], open: usize, q: u8) -> usize {
    let mut i = open + 1;
    while i < b.len() {
        if b[i] == q {
            if b.get(i + 1) == Some(&q) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_strings_are_masked_whole() {
        let text = r#"externaldata (a: string) [h@"https://x.blob.core.windows.net/c/f.csv?sv=1&sig=S3cretSig"] | where b == H'hidden\'one' | take 1"#;
        let r = redact(text);
        assert!(r.changed());
        assert_eq!(r.text, "externaldata (a: string) [h'***'] | where b == H'***' | take 1");
        for secret in ["S3cretSig", "hidden", "x.blob"] {
            assert!(!r.text.contains(secret), "{secret}");
        }
        let error = "Failed to read https://x.blob.core.windows.net/c/f.csv?sv=1&sig=S3cretSig: 403; value hidden'one";
        let masked = r.mask_error(error);
        assert!(!masked.contains("S3cretSig") && !masked.contains("hidden'one"), "{masked}");
    }

    #[test]
    fn keyed_values_in_strings_are_masked() {
        let cases = [
            ("print 'Server=x;Password=abc;Database=d'", "print 'Server=x;Password=***;Database=d'"),
            ("print \"pwd = abc def\"", "print \"pwd = ***\""),
            ("print @'https://a/b?sv=1&SIG=xyz%2B&se=2'", "print @'https://a/b?sv=1&SIG=***&se=2'"),
            (
                "print 'DefaultEndpointsProtocol=https;AccountName=a;AccountKey=k3y==;EndpointSuffix=core'",
                "print 'DefaultEndpointsProtocol=https;AccountName=a;AccountKey=***;EndpointSuffix=core'",
            ),
            ("print \"Password='a b';x=1\"", "print \"Password=***;x=1\""),
            ("print ```\nPassword=multi\n```", "print ```\nPassword=***\n```"),
            ("print 'password=open", "print 'password=***"),
        ];
        for (text, want) in cases {
            let r = redact(text);
            assert_eq!(r.text, want, "{text}");
            assert!(r.changed());
        }
    }

    /// A keyed value is found in the string as the server reads it: an escaped or doubled
    /// quote is a quote, so a quoted value ends at its own closing quote; an unquoted one runs
    /// to a `;`, a `&`, a line break or the end, spaces and all. What is masked is the value as
    /// written, escapes and all.
    #[test]
    fn keyed_values_are_read_through_escapes() {
        let cases = [
            (r"print @'Server=x;Password=''hunter2'';Database=d'", r"print @'Server=x;Password=***;Database=d'"),
            (r#"print @"Server=x;Password=""p@ss w0rd"";Database=d""#, r#"print @"Server=x;Password=***;Database=d""#),
            (r#"print "Server=x;Password=\"my secret\";Database=d""#, r#"print "Server=x;Password=***;Database=d""#),
            (r"print 'Server=x;Password=\'a;b\';Database=d'", r"print 'Server=x;Password=***;Database=d'"),
            ("print 'Server=x;Password=correct horse battery;Database=d'", "print 'Server=x;Password=***;Database=d'"),
            (r#"print 'Password="a""b;c";x=1'"#, "print 'Password=***;x=1'"),
            (r"print 'password=abc;x=1'", r"print 'password=***;x=1'"),
            ("print ~~~\nUser=x;\nPassword=multi line\n~~~", "print ~~~\nUser=x;\nPassword=***\n~~~"),
        ];
        for (text, want) in cases {
            assert_eq!(redact(text).text, want, "{text}");
        }
    }

    /// A string with its quotes touching brackets lexes as a bracketed name (`['…']`), and
    /// `externaldata`'s URL list is written that way: its keyed values are masked as in any
    /// string, in the text and in an error kept beside it.
    #[test]
    fn keyed_values_in_bracketed_names_are_masked() {
        let cases = [
            (
                "externaldata (a: string) ['https://x.blob.core.windows.net/c/f.csv?sv=1&sig=S3cretSig'] with (format='csv')",
                "externaldata (a: string) ['https://x.blob.core.windows.net/c/f.csv?sv=1&sig=***'] with (format='csv')",
                "403 for https://x.blob.core.windows.net/c/f.csv?sv=1&sig=S3cretSig",
            ),
            (
                r#"externaldata (a: string) ["https://x/f.csv?sig=S3cretSig&se=2"]"#,
                r#"externaldata (a: string) ["https://x/f.csv?sig=***&se=2"]"#,
                "Signature S3cretSig is not valid",
            ),
            (r"T | project ['Password=S3cretSig\';x']", r"T | project ['Password=***;x']", "no column S3cretSig' here"),
        ];
        for (text, want, error) in cases {
            let r = redact(text);
            assert_eq!(r.text, want, "{text}");
            assert!(r.changed(), "{text}");
            let masked = r.mask_error(error);
            assert!(!masked.contains("S3cretSig"), "{text}: {masked}");
        }
        for text in ["T | project ['my col'], x['key']", "print ['sig']"] {
            assert!(!redact(text).changed(), "{text}");
        }
    }

    /// Two keys whose values overlap mask the union of both: nothing of either is left.
    #[test]
    fn overlapping_values_are_masked_whole() {
        assert_eq!(redact(r#"print "sig='abc password=def'""#).text, r#"print "sig=***""#);
        assert_eq!(redact("print 'pwd=a sig=b;c'").text, "print 'pwd=***;c'");
    }

    /// An error kept with the history loses every form of a string's secrets: the keyed values
    /// inside a hidden string, alone, quoted or not, and its content with its escapes read.
    #[test]
    fn errors_lose_every_form_of_a_secret() {
        let cases = [
            (r#"print h@"https://acct.blob.core.windows.net/c/f.csv?sv=1&sig=S3cretSig""#, "Signature S3cretSig is not valid for acct", "S3cretSig"),
            ("print h'Server=x;Password=hunter22'", "login failed: password hunter22 rejected", "hunter22"),
            ("print h@'it''s s3cret'", "bad value it's s3cret here", "s3cret"),
            (r"print h'ab\tcd'", "bad value ab\tcd here", "ab\tcd"),
            (r"print h'\x41ä\101bc'", "bad value AäAbc here", "AäAbc"),
            (r#"print 'Server=x;Password="a b c"'"#, "login failed with a b c", "a b c"),
            (r#"print "Password=\"my secret\"""#, "rejected: my secret", "my secret"),
            ("print @'Password=''hunter2'''", "rejected hunter2 now", "hunter2"),
            (r"print 'Password=it\'s;x'", "rejected it's now", "it's"),
        ];
        for (text, error, secret) in cases {
            let masked = redact(text).mask_error(error);
            assert!(!masked.contains(secret), "{text}: {masked}");
        }
    }

    /// A hidden string the server reads as one is masked: after white space beyond ASCII,
    /// after a letter beyond ASCII (the server's names hold ASCII letters only), after a
    /// comment that ends at U+2028 or `\r`; and a multi-line string with an `h` before it,
    /// which the server's lexer reads as one string with its `h`, though the documentation says
    /// such a string cannot be hidden.
    #[test]
    fn hidden_strings_the_server_sees_are_masked() {
        let cases = [
            ("T | where Name has\u{a0}h'S3cret'", "T | where Name has\u{a0}h'***'"),
            ("T | where Name has\u{3000}H@\"S3cret\"", "T | where Name has\u{3000}H'***'"),
            ("print x = äh'S3cret'", "print x = äh'***'"),
            ("// note\u{2028}print h'S3cret'", "// note\u{2028}print h'***'"),
            ("// note\rprint h'S3cret'", "// note\rprint h'***'"),
            ("print h~~~S3cret~~~", "print h'***'"),
            ("print H```S3cret```", "print H'***'"),
            ("print h```S3\ncret```", "print h'***'"),
            ("print h@~~~S3cret~~~, äh```S3cret```", "print h'***', äh'***'"),
        ];
        for (text, want) in cases {
            let r = redact(text);
            assert_eq!(r.text, want, "{text}");
            assert!(r.changed(), "{text}");
            assert!(!text.contains("S3cret") || !r.mask_error("near S3cret").contains("S3cret"), "{text}");
        }
        // `time(...)` with non-literal content does not swallow hidden or keyed secrets.
        let r = redact("T | partition by time(where Secret == h'S3cret' and Name == 'Password=hunter2')");
        assert_eq!(r.text, "T | partition by time(where Secret == h'***' and Name == 'Password=***')");
        assert!(!r.mask_error("S3cret hunter2").contains("S3cret"));
        assert!(!r.mask_error("S3cret hunter2").contains("hunter2"));
    }

    #[test]
    fn other_text_is_left_alone() {
        for text in [
            "requests | where name has 'password' | project password = 1",
            "print h = 1, x = 'h'",
            "// h'not a string'\nT",
            "T | where sig == 'a'",
            "print h ```x```, h\n```y```",
        ] {
            let r = redact(text);
            assert_eq!(r.text, text);
            assert!(!r.changed());
            assert_eq!(r.mask_error("near 'x'"), "near 'x'");
        }
    }
}
