//! The hand-written KQL lexer. Like the SQL one, it turns any text into tokens that tile it
//! exactly, rejects nothing, and carries its state from line to line explicitly, so the editor
//! can relex from an edited line. Only a multi-line string (```` ```…``` ```` or `~~~…~~~`)
//! reaches past its line; every other token ends at the line break, as KQL's own strings do.
//!
//! The forms (learn.microsoft.com/kusto/query: strings, timespan, comments, entity names; where
//! the documentation says nothing, as Kusto.Language's lexer reads them: `TokenParser.cs`,
//! `TextFacts.cs`). Where the two could differ, it takes the reading that hides more (a hidden
//! string) and ends a comment sooner, so that masking and the check's "one query only" hold
//! whichever reading the server has:
//!
//! - White space: the ASCII blanks, and the no-break, typographic, zero-width and ideographic
//!   spaces, the byte order mark and the line and paragraph separators, which the server reads
//!   as white space too.
//! - Names, and the operator names with a `-` in them (`project-away`) as one word; `$left`,
//!   `$right` and `$1` too. A name holds ASCII letters, digits and `_`, and letters and digits
//!   of any other script; any other character ends it. Kusto's lexer takes only ASCII letters
//!   into a name, so a hidden string can start right after a letter beyond ASCII: the name ends
//!   there. The string operators with a `!` or `~` (`!has`, `in~`) are one word.
//! - A name may start with a digit: a run of ASCII letters, digits and `_` that starts with one
//!   is a name (`1abc`, `1e1d`, `0xg`, `1_000`) unless the whole run is a number (`10`, `1e5`,
//!   `0x1F`) or a number and a timespan unit (`10m`), as Kustainer reads them (2026-12-05).
//! - `['…']` and `["…"]`: a name with characters a plain one cannot hold.
//! - Numbers, with a timespan unit right after them (`2d`, `1.5h`, `100ms`, `10microsecond`,
//!   `20tick`, `3minutes`), never after an exponent; and the typed literals ([`LITERALS`]:
//!   `datetime(…)`, `long(…)`, `bool(…)` …) up to their `)` on the same line, each one number
//!   token, when what is inside has a literal's shape. The server reads such a literal raw up
//!   to the first `)` after it, whatever is between, also lines away; where the inside is not
//!   a literal's shape this lexer reads tokens, and the MCP client's check refuses a text where
//!   the two readings end the literal at different places (`kql::gate::unclear`).
//!   `dynamic(…)` holds ordinary tokens, as it does for the server.
//! - Strings in `'…'` or `"…"` with `\` escapes; verbatim strings `@'…'` and `@"…"`, where a
//!   `\` is itself and a doubled quote is the quote. They end at `\r` or `\n`, as the
//!   server's do. Multi-line strings in ```` ``` ```` or `~~~`, each closed only by its own.
//! - Hidden strings: an `h` or `H` right before a single-line string, plain or verbatim
//!   (`h'…'`, `H@"…"`). They are string tokens that start with the `h` ([`is_hidden`]).
//! - `//` comments to the end of the line: at `\n`, `\r`, U+2028 or U+2029, each of which the
//!   server ends a comment at. KQL has no block comments.
//! - `;` ends a statement; `==`, `!=`, `<>`, `<=`, `>=`, `=~`, `!~`, `..`, `=>` and `|` are one
//!   operator token each, any other character one of its own.

use super::words::{DASHED, STRING_OPERATORS};
use crate::sql::{Quoting, Token, TokenKind};

/// The units a number can carry to be a timespan, as Kustainer takes them (2026-12-05), with
/// their case: `1mins`, `1secs`, `1ns`, `1us`, `1w` and `1D` are names there, not timespans.
const UNITS: &[&str] = &[
    "d", "day", "days", "h", "hr", "hrs", "hour", "hours", "m", "min", "minute", "minutes", "s", "sec", "second", "seconds", "ms", "milli", "millis",
    "millisec", "millisecond", "milliseconds", "micro", "micros", "microsec", "microsecond", "microseconds", "tick", "ticks", "nano", "nanos", "nanosec",
    "nanosecond", "nanoseconds",
];

/// The words that, right before a `(`, make a literal that the server reads raw up to the
/// first `)` after it (`datetime(2026-12-01 10:00)`, `long(-1)`, `guid(74be27de-…)`), with their
/// case, as Kustainer reads them (2026-12-05): `print a = W('1) | extend b = 1` runs there for
/// each of these, and for no other word (not `uuid`, `uniqueid`, `boolean`, `float`,
/// `Datetime`). Its content is not KQL, so it is one token.
pub(super) const LITERALS: &[&str] = &["datetime", "date", "time", "timespan", "guid", "long", "int", "int64", "real", "double", "decimal", "bool"];

/// Which three-character fence opened a multi-line string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Fence {
    /// ```` ```…``` ````
    Backtick,
    /// `~~~…~~~`
    Tilde,
}

impl Fence {
    fn byte(self) -> u8 {
        match self {
            Fence::Backtick => b'`',
            Fence::Tilde => b'~',
        }
    }

    fn from_byte(b: u8) -> Option<Fence> {
        match b {
            b'`' => Some(Fence::Backtick),
            b'~' => Some(Fence::Tilde),
            _ => None,
        }
    }
}

/// Where the KQL lexer stands at the end of a line, which the next line is lexed from. Only a
/// multi-line string reaches past a line, so that is all it holds. Two equal states lex what
/// follows identically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LexState {
    multi_line: Option<Fence>,
}

impl LexState {
    /// Outside any multi-line string.
    pub fn is_normal(&self) -> bool {
        self.multi_line.is_none()
    }
}

/// An iterator over the tokens of a KQL text.
#[derive(Clone, Debug)]
pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    state: LexState,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Lexer<'a> {
        Lexer::with_state(src, LexState::default())
    }

    /// Continues lexing from `state`; `src` must start at the beginning of a line.
    pub fn with_state(src: &'a str, state: LexState) -> Lexer<'a> {
        Lexer { src, pos: 0, state }
    }

    /// The state after the tokens returned so far.
    pub fn state(&self) -> &LexState {
        &self.state
    }

    pub fn into_state(self) -> LexState {
        self.state
    }

    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes().get(self.pos + ahead).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        self.bytes()[self.pos..].starts_with(s.as_bytes())
    }

    /// Where the current line ends as the server reads it, for a comment and a literal: at
    /// `\n`, `\r`, U+2028 or U+2029, or the end of the text.
    fn line_end(&self) -> usize {
        self.src[self.pos..].find(['\n', '\r', '\u{2028}', '\u{2029}']).map_or(self.src.len(), |i| self.pos + i)
    }

    fn eat_while(&mut self, f: impl Fn(u8) -> bool) {
        while self.peek(0).is_some_and(&f) {
            self.pos += 1;
        }
    }

    /// The white space from the current position on ([`is_blank`]).
    fn eat_blanks(&mut self) {
        let rest = &self.src[self.pos..];
        self.pos += rest.find(|c: char| !is_blank(c)).unwrap_or(rest.len());
    }

    /// The rest of a multi-line string, from the current position: up to three of its `fence`
    /// (```` ``` ```` or `~~~`), which may be lines away, or to the end of the text, the state
    /// then saying that the string goes on.
    fn multi_line(&mut self, fence: Fence) -> TokenKind {
        let close = [fence.byte(); 3];
        match self.bytes()[self.pos..].windows(3).position(|w| w == close) {
            Some(i) => {
                self.pos += i + 3;
                self.state = LexState { multi_line: None };
            }
            None => {
                self.pos = self.src.len();
                self.state = LexState { multi_line: Some(fence) };
            }
        }
        TokenKind::String
    }

    /// A single-line string whose opening quote `quote` is at the current position: with `\`
    /// escapes, or `verbatim`, where a doubled quote is the quote. It ends at its closing quote,
    /// or unclosed at a `\n` or `\r`, which it never takes in: the server's strings end at
    /// those two only, not at U+2028 or U+2029.
    fn string(&mut self, quote: u8, verbatim: bool) -> TokenKind {
        self.pos += 1;
        let b = self.bytes();
        while let Some(&c) = b.get(self.pos) {
            match c {
                b'\n' | b'\r' => break,
                b'\\' if !verbatim => {
                    // An escape never takes the line break: the string ends there.
                    self.pos += if b.get(self.pos + 1).is_some_and(|&n| n != b'\n' && n != b'\r') { 2 } else { 1 };
                }
                _ if c == quote => {
                    if verbatim && b.get(self.pos + 1) == Some(&quote) {
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                        break;
                    }
                }
                _ => self.pos += 1,
            }
        }
        self.pos = self.pos.min(b.len());
        TokenKind::String
    }

    /// A string at the current position, after a prefix of `prefix` bytes (`h`, `@`, `h@`), if
    /// one opens there: a quote (verbatim after `@`), or a multi-line fence (```` ``` ```` or
    /// `~~~`), which the server's lexer also takes with its `h` or `@` as one string token.
    fn prefixed_string(&mut self, prefix: usize) -> Option<TokenKind> {
        let verbatim = self.peek(prefix) == Some(b'@');
        let at = if verbatim { prefix + 1 } else { prefix };
        if let Some(fence) = self.peek(at).and_then(Fence::from_byte)
            && self.bytes()[self.pos + at..].starts_with(&[fence.byte(); 3])
        {
            self.pos += at + 3;
            return Some(self.multi_line(fence));
        }
        let quote = self.peek(at).filter(|q| matches!(q, b'\'' | b'"'))?;
        self.pos += at;
        Some(self.string(quote, verbatim))
    }

    /// `['…']` or `["…"]` at the current position: a name, if the quoted string closes right
    /// before a `]`. Otherwise nothing, and the `[` is an operator of its own.
    fn bracket_name(&mut self) -> Option<TokenKind> {
        let quote = self.peek(1).filter(|q| matches!(q, b'\'' | b'"'))?;
        let start = self.pos;
        self.pos += 1;
        self.string(quote, false);
        let closed = self.pos > start + 2 && self.bytes()[self.pos - 1] == quote && self.peek(0) == Some(b']');
        if closed {
            self.pos += 1;
            return Some(TokenKind::QuotedIdent);
        }
        self.pos = start;
        None
    }

    /// The length in bytes of the name that starts at `at`: its characters ([`is_word_char`]),
    /// up to a string with an `h` before it that opens right after a character beyond ASCII,
    /// where the server's lexer, which takes only ASCII letters into a name, starts one.
    fn word_len(&self, at: usize) -> usize {
        let rest = &self.src[at..];
        let mut end = 0;
        for (i, c) in rest.char_indices() {
            if !is_word_char(c) {
                break;
            }
            end = i + c.len_utf8();
            if !c.is_ascii() && h_string_opens(&rest.as_bytes()[end..]) {
                break;
            }
        }
        end
    }

    fn eat_word(&mut self) {
        self.pos += self.word_len(self.pos);
    }

    /// A number that starts at a digit, and the timespan unit right after it if there is one;
    /// or a name that starts with a digit. The server reads the run of ASCII letters, digits
    /// and `_` from here as one name unless all of it is a number: digits (`10`), a hex number
    /// (`0x1F`), digits with an exponent (`1e5`), or digits and a unit (`10m`). So `1abc`,
    /// `10mx`, `1d2`, `1e1d` (no unit after an exponent), `0xg` and `1_000` are names (Kustainer,
    /// 2026-12-05). A number with a fraction or a signed exponent (`1.5h`, `1e-5`) is read on as
    /// a number; letters run into it after that (`1.5x`) are a name of their own, which the
    /// server refuses too.
    fn number(&mut self) -> TokenKind {
        let start = self.pos;
        let b = self.bytes();
        let run = b[start..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').count();
        let word = &self.src[start..start + run];
        let digits = word.bytes().take_while(u8::is_ascii_digit).count();
        // A run of digits alone may go on as a number: a fraction, or an exponent with a sign.
        if digits == run {
            self.pos += run;
            return self.number_tail();
        }
        let after = &word[digits..];
        let hex = (word.starts_with("0x") || word.starts_with("0X")) && word.len() > 2 && word[2..].bytes().all(|c| c.is_ascii_hexdigit());
        let exponent = matches!(after.as_bytes()[0], b'e' | b'E') && after.len() > 1 && after[1..].bytes().all(|c| c.is_ascii_digit());
        if hex || exponent || UNITS.contains(&after) {
            self.pos += run;
            return TokenKind::Number;
        }
        // `1e+5`: the run so far is the digits and the `e`, and the sign and its digits follow.
        if after.len() == 1 && matches!(after.as_bytes()[0], b'e' | b'E') && matches!(b.get(start + run), Some(b'+' | b'-')) {
            let digits_after = b[start + run + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            let next = b.get(start + run + 1 + digits_after);
            if digits_after > 0 && !next.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                self.pos += run + 1 + digits_after;
                return TokenKind::Number;
            }
        }
        self.pos += run;
        TokenKind::Word
    }

    /// The rest of a number after its digits (or after its `.` when it starts with one): a
    /// fraction, an exponent, and a unit when there is no exponent (`1.5h`).
    fn number_tail(&mut self) -> TokenKind {
        let b = self.bytes();
        // `1..10` is a range: the `.` belongs to the `..`.
        if self.peek(0) == Some(b'.') && self.peek(1) != Some(b'.') {
            self.pos += 1;
            self.eat_while(|c| c.is_ascii_digit());
        }
        if matches!(self.peek(0), Some(b'e' | b'E')) {
            let digit_at = if matches!(self.peek(1), Some(b'+' | b'-')) { 2 } else { 1 };
            if self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += digit_at;
                self.eat_while(|c| c.is_ascii_digit());
                return TokenKind::Number;
            }
        }
        // A unit only when the whole word after the digits is one: `1.5h` is ninety minutes,
        // `1.5hx` a number and a name.
        let n = self.word_len(self.pos);
        if n > 0 && UNITS.iter().any(|u| u.as_bytes() == &b[self.pos..self.pos + n]) {
            self.pos += n;
        }
        TokenKind::Number
    }

    /// A word that starts at the current position: a name, a keyword, a dashed operator name,
    /// `in~`, a literal like `datetime(…)` (a number), or a hidden string after its `h`. A
    /// character beyond ASCII that is not a letter is an operator of its own.
    fn word(&mut self) -> TokenKind {
        let b = self.bytes()[self.pos];
        if matches!(b, b'h' | b'H')
            && let Some(k) = self.prefixed_string(1)
        {
            return k;
        }
        let c = self.src[self.pos..].chars().next().unwrap_or(' ');
        if b >= 0x80 && !c.is_alphabetic() {
            self.pos += c.len_utf8();
            return TokenKind::Operator;
        }
        let start = self.pos;
        self.eat_word();
        let word = &self.src[start..self.pos];
        if self.peek(0) == Some(b'-')
            && let Some(name) = self.dashed(start)
        {
            self.pos = start + name.len();
            return TokenKind::Word;
        }
        if word == "in" && self.peek(0) == Some(b'~') {
            self.pos += 1;
            return TokenKind::Word;
        }
        if LITERALS.contains(&word) && self.peek(0) == Some(b'(') {
            let end = self.line_end();
            if let Some(close) = self.src[self.pos..end].find(')')
                && literal_body(word, &self.src[self.pos + 1..self.pos + close])
            {
                self.pos += close + 1;
                return TokenKind::Number;
            }
        }
        TokenKind::Word
    }

    /// The longest dashed operator name that starts at `start` and ends where a word does.
    fn dashed(&self, start: usize) -> Option<&'static str> {
        let rest = &self.src[start..];
        DASHED.iter().copied().filter(|n| rest.starts_with(n) && !rest[n.len()..].chars().next().is_some_and(is_word_char)).max_by_key(|n| n.len())
    }

    /// A `!` that negates a string operator (`!has`, `!in~`), taken with it as one word.
    fn negated(&mut self) -> Option<TokenKind> {
        let rest = &self.bytes()[self.pos..];
        let n = 1 + self.word_len(self.pos + 1);
        let n = if rest.get(n) == Some(&b'~') { n + 1 } else { n };
        let word = &self.src[self.pos..self.pos + n];
        if !STRING_OPERATORS.contains(&word) {
            return None;
        }
        self.pos += n;
        Some(TokenKind::Word)
    }

    /// The next token outside a multi-line string.
    fn normal(&mut self) -> TokenKind {
        let b = self.bytes()[self.pos];
        let next = self.peek(1);
        match b {
            _ if self.src[self.pos..].starts_with(is_blank) => {
                self.eat_blanks();
                TokenKind::Whitespace
            }
            b'/' if next == Some(b'/') => {
                self.pos = self.line_end();
                TokenKind::LineComment
            }
            b'`' | b'~' if self.starts_with(if b == b'`' { "```" } else { "~~~" }) => {
                self.pos += 3;
                self.multi_line(if b == b'`' { Fence::Backtick } else { Fence::Tilde })
            }
            b'\'' | b'"' => self.string(b, false),
            b'@' => self.prefixed_string(0).unwrap_or_else(|| self.symbol(1)),
            b'[' => self.bracket_name().unwrap_or_else(|| self.symbol(1)),
            b'0'..=b'9' => self.number(),
            // `.5`: the tail takes the `.` and its digits as the fraction.
            b'.' if next.is_some_and(|c| c.is_ascii_digit()) => self.number_tail(),
            b'.' if next == Some(b'.') => self.symbol(2),
            b'.' => {
                self.pos += 1;
                TokenKind::Dot
            }
            // `$left`, `$right`, `$table`, and `$1`: names to the server.
            b'$' if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') => {
                self.pos += 1;
                self.eat_word();
                TokenKind::Word
            }
            b'!' if next.is_some_and(|c| c.is_ascii_alphabetic()) => self.negated().unwrap_or_else(|| self.symbol(1)),
            b';' => {
                self.pos += 1;
                TokenKind::Delimiter
            }
            b'(' => {
                self.pos += 1;
                TokenKind::OpenParen
            }
            b')' => {
                self.pos += 1;
                TokenKind::CloseParen
            }
            b',' => {
                self.pos += 1;
                TokenKind::Comma
            }
            _ if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 => self.word(),
            _ => {
                let two = matches!((b, next), (b'=', Some(b'=' | b'~' | b'>')) | (b'!', Some(b'=' | b'~')) | (b'<', Some(b'>' | b'=')) | (b'>', Some(b'=')));
                self.symbol(if two { 2 } else { 1 })
            }
        }
    }

    /// An operator of `len` ASCII bytes.
    fn symbol(&mut self, len: usize) -> TokenKind {
        self.pos += len;
        TokenKind::Operator
    }
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if self.pos >= self.src.len() {
            return None;
        }
        let start = self.pos;
        let kind = match self.state.multi_line {
            Some(fence) => self.multi_line(fence),
            None => self.normal(),
        };
        debug_assert!(self.pos > start, "the lexer must always move on");
        if self.pos <= start {
            // Never reached; a guard so a lexer bug cannot turn into an endless loop.
            self.pos = start + self.src[start..].chars().next().map_or(1, char::len_utf8);
        }
        // The forms of SQL literals are not KQL's: `kql::literal` reads KQL's strings.
        Some(Token { kind, start, end: self.pos, quoting: Quoting::None })
    }
}

/// Whether `c` is white space between tokens: what Kusto.Language's `TextFacts.IsWhitespace`
/// takes (the ASCII blanks, U+00A0, U+1680, U+180E, U+2000 to U+200B, U+202F, U+205F, U+3000,
/// U+FEFF), and the vertical tab and the line and paragraph separators (U+2028, U+2029), which
/// separate tokens all the same.
fn is_blank(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{a0}' | '\u{1680}' | '\u{180e}' | '\u{2000}'
            ..='\u{200b}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// Whether `c` belongs in a name: an ASCII letter, digit or `_`, or a letter or digit of
/// another script.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && c.is_alphanumeric())
}

/// Whether a string with an `h` before it opens at the start of `rest`: `h` or `H`, an
/// optional `@`, and a quote or a multi-line string's fence. The server's lexer reads all of
/// these as one string token with its `h`.
fn h_string_opens(rest: &[u8]) -> bool {
    let rest = match rest {
        [b'h' | b'H', b'@', more @ ..] | [b'h' | b'H', more @ ..] => more,
        _ => return false,
    };
    matches!(rest, [b'\'' | b'"', ..] | [b'`', b'`', b'`', ..] | [b'~', b'~', b'~', ..])
}

/// Whether `body` between `(` and `)` has the shape of a KQL `word(...)` literal
/// ([`LITERALS`]). Anything else (a `//` comment, a string, a subquery like
/// `partition by time(union *)`) is left to lex as tokens of its own.
fn literal_body(word: &str, body: &str) -> bool {
    let body = body.trim_matches([' ', '\t']);
    if body.is_empty() || body.contains("//") {
        return false;
    }
    if body.eq_ignore_ascii_case("null") {
        return true;
    }
    if !body.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'\t' | b'-' | b':' | b'.' | b'/' | b'+' | b',')) {
        return false;
    }
    let unsigned = body.strip_prefix(['+', '-']).unwrap_or(body);
    match word {
        "long" | "int" | "int64" => {
            unsigned.bytes().all(|b| b.is_ascii_digit())
                || (unsigned.len() > 2 && unsigned[..2].eq_ignore_ascii_case("0x") && unsigned[2..].bytes().all(|b| b.is_ascii_hexdigit()))
        }
        "real" | "double" | "decimal" => ["inf", "nan"].iter().any(|w| unsigned.eq_ignore_ascii_case(w)) || real_text(unsigned),
        "bool" => ["true", "false"].iter().any(|w| body.eq_ignore_ascii_case(w)) || body.bytes().all(|b| b.is_ascii_digit()),
        "guid" => body.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') && body.bytes().any(|b| b.is_ascii_hexdigit()),
        "timespan" | "time" => {
            let b = body.strip_prefix(['+', '-']).unwrap_or(body);
            if !b.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                return false;
            }
            let num_end = b.bytes().position(|c| !(c.is_ascii_digit() || matches!(c, b'.' | b':'))).unwrap_or(b.len());
            let tail = b[num_end..].trim_start_matches([' ', '\t']);
            tail.is_empty() || UNITS.contains(&tail)
        }
        "datetime" | "date" => {
            if !body.bytes().any(|b| b.is_ascii_digit()) {
                return false;
            }
            let mut i = 0;
            let bytes = body.as_bytes();
            while i < bytes.len() {
                if bytes[i].is_ascii_alphabetic() {
                    let start = i;
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let part = &body[start..i];
                    // `T` and `Z` only belong after digits (ISO-8601), never at the start (`T1`).
                    if start == 0 && (part.eq_ignore_ascii_case("t") || part.eq_ignore_ascii_case("z")) {
                        return false;
                    }
                    if !DATETIME_WORDS.iter().any(|w| part.eq_ignore_ascii_case(w)) {
                        return false;
                    }
                } else {
                    i += 1;
                }
            }
            true
        }
        _ => false,
    }
}

/// Whether `s` is a real number without its sign: digits with a fraction or not, and an
/// exponent or not (`1`, `1.5`, `.5`, `1e3`, `1.5e-3`).
fn real_text(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let int = digits(0);
    let mut i = int;
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        frac = digits(i + 1);
        i += 1 + frac;
    }
    if int + frac == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let e = digits(i);
        if e == 0 {
            return false;
        }
        i += e;
    }
    i == b.len()
}

/// The alphabetic words that may appear inside a `datetime(...)` literal.
const DATETIME_WORDS: &[&str] = &[
    "t", "z", "am", "pm", "gmt", "utc", "jan", "january", "feb", "february", "mar", "march", "apr", "april", "may", "jun", "june", "jul", "july", "aug",
    "august", "sep", "sept", "september", "oct", "october", "nov", "november", "dec", "december", "mon", "monday", "tue", "tues", "tuesday", "wed",
    "wednesday", "thu", "thur", "thurs", "thursday", "fri", "friday", "sat", "saturday", "sun", "sunday",
];

/// All tokens of `src`.
pub fn tokenize(src: &str) -> Vec<Token> {
    Lexer::new(src).collect()
}

/// Whether `token` is a hidden string (`h'…'`, `H@"…"`, `h```…``` `, `H~~~…~~~`): one KQL
/// keeps out of the server's logs, and Kvero takes for a secret. For tokens of a whole text,
/// as [`tokenize`] gives them: a line inside a multi-line string, lexed on its own, may start
/// with an `h` as well.
pub fn is_hidden(token: &Token, src: &str) -> bool {
    token.kind == TokenKind::String && h_string_opens(token.text(src).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<(TokenKind, &str)> {
        tokenize(src).into_iter().filter(|t| t.kind != TokenKind::Whitespace).map(|t| (t.kind, t.text(src))).collect()
    }

    #[test]
    fn names_words_and_operators() {
        use TokenKind::*;
        assert_eq!(
            kinds("requests | where success == false and name !has 'x' | project-away id"),
            [
                (Word, "requests"),
                (Operator, "|"),
                (Word, "where"),
                (Word, "success"),
                (Operator, "=="),
                (Word, "false"),
                (Word, "and"),
                (Word, "name"),
                (Word, "!has"),
                (String, "'x'"),
                (Operator, "|"),
                (Word, "project-away"),
                (Word, "id")
            ]
        );
        assert_eq!(kinds("a-b"), [(Word, "a"), (Operator, "-"), (Word, "b")]);
        assert_eq!(kinds("project-awayx"), [(Word, "project"), (Operator, "-"), (Word, "awayx")]);
        assert_eq!(kinds("T | mv-expand x"), [(Word, "T"), (Operator, "|"), (Word, "mv-expand"), (Word, "x")]);
        assert_eq!(kinds("x in~ ('a') and y !in~ (1)")[1], (Word, "in~"));
        assert_eq!(kinds("x in~ ('a') and y !in~ (1)")[7], (Word, "!in~"));
        assert_eq!(
            kinds("!x != y =~ z !~ w <> v <= u >= t => s"),
            [
                (Operator, "!"),
                (Word, "x"),
                (Operator, "!="),
                (Word, "y"),
                (Operator, "=~"),
                (Word, "z"),
                (Operator, "!~"),
                (Word, "w"),
                (Operator, "<>"),
                (Word, "v"),
                (Operator, "<="),
                (Word, "u"),
                (Operator, ">="),
                (Word, "t"),
                (Operator, "=>"),
                (Word, "s")
            ]
        );
        assert_eq!(kinds("on $left.id == $right.id")[1], (Word, "$left"));
        assert_eq!(
            kinds("f(a, b); g"),
            [(Word, "f"), (OpenParen, "("), (Word, "a"), (Comma, ","), (Word, "b"), (CloseParen, ")"), (Delimiter, ";"), (Word, "g")]
        );
        assert_eq!(kinds("a.b"), [(Word, "a"), (Dot, "."), (Word, "b")]);
        assert_eq!(kinds("x // a comment\ny"), [(Word, "x"), (LineComment, "// a comment"), (Word, "y")]);
        assert_eq!(kinds("/* no */"), [(Operator, "/"), (Operator, "*"), (Word, "no"), (Operator, "*"), (Operator, "/")]);
    }

    #[test]
    fn bracketed_names() {
        use TokenKind::*;
        assert_eq!(kinds("['my col'] [\"a-b\"]"), [(QuotedIdent, "['my col']"), (QuotedIdent, "[\"a-b\"]")]);
        assert_eq!(kinds("x['key']"), [(Word, "x"), (QuotedIdent, "['key']")]);
        assert_eq!(
            kinds("dynamic(['a', 'b'])"),
            [(Word, "dynamic"), (OpenParen, "("), (Operator, "["), (String, "'a'"), (Comma, ","), (String, "'b'"), (Operator, "]"), (CloseParen, ")")]
        );
        assert_eq!(kinds("['open"), [(Operator, "["), (String, "'open")]);
    }

    #[test]
    fn numbers_and_timespans() {
        use TokenKind::*;
        for n in [
            "1", "1.5", ".5", "1e10", "1.5e-3", "0x1F", "2d", "1.5h", "5m", "30s", "100ms", "10microsecond", "20tick", "1hour", "2days", "3minutes",
            "1millisecond", "5microseconds", "10ticks", "7sec",
        ] {
            assert_eq!(kinds(n), [(Number, n)], "{n}");
        }
        // A run of ASCII letters, digits and `_` that starts with a digit is one name unless all
        // of it is a number, as Kustainer reads it (2026-12-05): no unit after an exponent,
        // none but the units it knows, with their case.
        for name in ["10mx", "1abc", "1e1d", "1d2", "0xg", "0x", "1_000", "1mins", "1secs", "1ns", "1us", "1w", "1D", "1E5m", "2days_"] {
            assert_eq!(kinds(name), [(Word, name)], "{name}");
        }
        for n in ["1nanosecond", "5nanos", "1e5", "1E+5", "1e-5", "0X1f", "1micros"] {
            assert_eq!(kinds(n), [(Number, n)], "{n}");
        }
        assert_eq!(kinds("1e+5x"), [(Word, "1e"), (Operator, "+"), (Word, "5x")]);
        assert_eq!(kinds("1.5x"), [(Number, "1.5"), (Word, "x")], "a fraction stays a number; the gate refuses what runs into it");
        assert_eq!(kinds("$1 $left"), [(Word, "$1"), (Word, "$left")]);
        assert_eq!(kinds("1..10"), [(Number, "1"), (Operator, ".."), (Number, "10")]);
        for lit in [
            "datetime(2026-12-01 10:00:00)",
            "datetime(null)",
            "timespan(1.02:03:04)",
            "time(1d)",
            "guid(74be27de-1e4e-49d9-b579-fe0b331d3642)",
            "date(2026-12-01)",
            "long(-1)",
            "int(0x1F)",
            "int64(5)",
            "real(1.5e-3)",
            "double(-inf)",
            "decimal(.5)",
            "bool(true)",
            "bool(1)",
        ] {
            assert_eq!(kinds(lit), [(Number, lit)], "{lit}");
        }
        for not in ["long(x)", "real(1.5h)", "bool(yes)", "int(1.5)"] {
            assert_eq!(kinds(not)[..2], [(Word, &not[..not.find('(').unwrap()]), (OpenParen, "(")], "{not}");
        }
        assert_eq!(kinds("todatetime(x)")[0], (Word, "todatetime"));
        assert_eq!(
            kinds("datetime(2026-12-01\n)"),
            [(Word, "datetime"), (OpenParen, "("), (Number, "2026"), (Operator, "-"), (Number, "12"), (Operator, "-"), (Number, "01"), (CloseParen, ")")]
        );
        // Non-literal content inside `time(...)` / `datetime(...)` is lexed as KQL tokens, never
        // swallowed up to a `)` inside a comment or subquery.
        assert_eq!(kinds("time( // ) ```\nT")[..3], [(Word, "time"), (OpenParen, "("), (LineComment, "// ) ```")]);
        assert_eq!(kinds("time(union *)"), [(Word, "time"), (OpenParen, "("), (Word, "union"), (Operator, "*"), (CloseParen, ")")]);
        assert_eq!(kinds("datetime(T1)"), [(Word, "datetime"), (OpenParen, "("), (Word, "T1"), (CloseParen, ")")]);
        assert_eq!(kinds("datetime(Mon, 01 Dec 2026 10:00:00 GMT)"), [(Number, "datetime(Mon, 01 Dec 2026 10:00:00 GMT)")]);
        assert_eq!(kinds("dynamic({\"a\": [1]})")[..3], [(Word, "dynamic"), (OpenParen, "("), (Operator, "{")]);
    }

    #[test]
    fn strings() {
        use TokenKind::*;
        assert_eq!(kinds(r#"'a\'b' "c\"d" 'e'"#), [(String, r"'a\'b'"), (String, r#""c\"d""#), (String, "'e'")]);
        assert_eq!(kinds(r"@'a\' x"), [(String, r"@'a\'"), (Word, "x")], "no escapes in a verbatim string");
        assert_eq!(kinds(r#"@"a""b" x"#), [(String, r#"@"a""b""#), (Word, "x")], "a doubled quote is the quote");
        assert_eq!(kinds("'open\nnext"), [(String, "'open"), (Word, "next")], "a single-line string ends at the line break");
        assert_eq!(kinds("'open\\\nnext"), [(String, "'open\\"), (Word, "next")]);
        assert_eq!(kinds("@ x"), [(Operator, "@"), (Word, "x")]);
    }

    #[test]
    fn hidden_strings() {
        let src = r#"h'a' H"b" h@'c\' H@"d" hx 'e' h```f``` h@~~~g~~~"#;
        let toks = tokenize(src);
        let hidden: Vec<&str> = toks.iter().filter(|t| is_hidden(t, src)).map(|t| t.text(src)).collect();
        assert_eq!(hidden, ["h'a'", "H\"b\"", r"h@'c\'", "H@\"d\"", "h```f```", "h@~~~g~~~"]);
        assert!(toks.iter().any(|t| t.kind == TokenKind::Word && t.text(src) == "hx"));
    }

    /// A multi-line string spans lines in one go, and line by line through the state.
    #[test]
    fn multi_line_strings_carry_over_lines() {
        let src = "print ```a\n\nb``` , x";
        assert_eq!(kinds(src), [(TokenKind::Word, "print"), (TokenKind::String, "```a\n\nb```"), (TokenKind::Comma, ","), (TokenKind::Word, "x")]);
        let mut lx = Lexer::new("print ```a");
        assert_eq!(lx.by_ref().last().map(|t| t.kind), Some(TokenKind::String));
        let state = lx.into_state();
        assert!(state == LexState { multi_line: Some(Fence::Backtick) } && !state.is_normal());
        let mut lx = Lexer::with_state("", state);
        assert_eq!(lx.next(), None);
        assert_eq!(lx.into_state(), state, "an empty line inside keeps the state");
        let mut lx = Lexer::with_state("b``` , x", state);
        assert_eq!(lx.next(), Some(Token { kind: TokenKind::String, start: 0, end: 4, quoting: Quoting::None }));
        assert_eq!(lx.by_ref().count(), 4);
        assert_eq!(lx.into_state(), LexState::default());
    }

    #[test]
    fn odd_characters_are_operators() {
        use TokenKind::*;
        assert_eq!(kinds("ä 😀 \u{0} ` ~"), [(Word, "ä"), (Operator, "😀"), (Operator, "\u{0}"), (Operator, "`"), (Operator, "~")]);
        assert_eq!(kinds("\u{feff}x"), [(Word, "x")]);
    }

    /// The server takes these for white space as it does a space (Kusto.Language's
    /// `TextFacts.IsWhitespace`), so a hidden string after one is a hidden string, and `|`
    /// before `fork` is that operator.
    #[test]
    fn unicode_white_space_separates() {
        use TokenKind::*;
        for space in [
            '\u{a0}', '\u{1680}', '\u{180e}', '\u{2000}', '\u{2005}', '\u{200a}', '\u{200b}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}', '\u{2028}',
            '\u{2029}',
        ] {
            let src = format!("T | where Name has{space}h'S3cret' |{space}fork");
            let toks = tokenize(&src);
            assert!(toks.iter().any(|t| is_hidden(t, &src) && t.text(&src) == "h'S3cret'"), "{space:?}: {:?}", kinds(&src));
            assert_eq!(kinds(&src)[4..], [(Word, "has"), (String, "h'S3cret'"), (Operator, "|"), (Word, "fork")], "{space:?}");
            assert!(toks.iter().filter(|t| t.kind == Whitespace).any(|t| t.text(&src).contains(space)), "{space:?}");
        }
    }

    /// A name holds letters and digits of any script, but no other character beyond ASCII:
    /// one ends it, as Kusto's own lexer ends a name there. And as that lexer takes only ASCII
    /// letters into a name, a hidden string may start right after any other character.
    #[test]
    fn names_end_at_characters_that_are_no_letters() {
        use TokenKind::*;
        assert_eq!(kinds("Straße_2 Ünïcödé١"), [(Word, "Straße_2"), (Word, "Ünïcödé١")]);
        assert_eq!(kinds("a€b x™y"), [(Word, "a"), (Operator, "€"), (Word, "b"), (Word, "x"), (Operator, "™"), (Word, "y")]);
        assert_eq!(kinds("x = äh'S3cret'"), [(Word, "x"), (Operator, "="), (Word, "ä"), (String, "h'S3cret'")]);
        assert_eq!(kinds("x = äH@\"S3cret\""), [(Word, "x"), (Operator, "="), (Word, "ä"), (String, "H@\"S3cret\"")]);
        assert_eq!(kinds("xh'a' ähx"), [(Word, "xh"), (String, "'a'"), (Word, "ähx")], "an ASCII name takes the h, as the server's does");
        assert_eq!(kinds("10mä 10m€"), [(Number, "10m"), (Word, "ä"), (Number, "10m"), (Operator, "€")], "a number's run is ASCII");
        assert_eq!(kinds("project-away€ !has€"), [(Word, "project-away"), (Operator, "€"), (Word, "!has"), (Operator, "€")]);
    }

    /// A `//` comment ends at any line break the server knows: `\r`, U+2028 and U+2029 as
    /// well as `\n` (`TextFacts.IsLineBreakStart`). A single-line string ends only at `\r` and
    /// `\n`, as the server's does ("string only sees \r & \n as line breaks").
    #[test]
    fn line_ends_of_comments_and_strings() {
        use TokenKind::*;
        for end in ["\r", "\u{2028}", "\u{2029}", "\r\n"] {
            let src = format!("T // note{end}; U");
            assert_eq!(kinds(&src), [(Word, "T"), (LineComment, "// note"), (Delimiter, ";"), (Word, "U")], "{end:?}");
        }
        assert_eq!(kinds("'a\rb'"), [(String, "'a"), (Word, "b"), (String, "'")]);
        assert_eq!(kinds("'a\\\rb'"), [(String, "'a\\"), (Word, "b"), (String, "'")], "an escape never takes the line break");
        assert_eq!(kinds("'a\u{2028}b'; c"), [(String, "'a\u{2028}b'"), (Delimiter, ";"), (Word, "c")]);
        assert_eq!(kinds("datetime(2026\r) x"), [(Word, "datetime"), (OpenParen, "("), (Number, "2026"), (CloseParen, ")"), (Word, "x")]);
    }

    /// `~~~…~~~` is a multi-line string as ```` ```…``` ```` is; neither closes the other, and
    /// neither can be hidden.
    #[test]
    fn tilde_multi_line_strings() {
        use TokenKind::*;
        assert_eq!(kinds("print ~~~a\n\n'b; ```~~~ , x"), [(Word, "print"), (String, "~~~a\n\n'b; ```~~~"), (Comma, ","), (Word, "x")]);
        assert_eq!(kinds("print ```a ~~~ b```"), [(Word, "print"), (String, "```a ~~~ b```")]);
        assert_eq!(kinds("~ ~~ x"), [(Operator, "~"), (Operator, "~"), (Operator, "~"), (Word, "x")]);
        let src = "h~~~f~~~";
        assert_eq!(kinds(src), [(String, "h~~~f~~~")]);
        assert!(tokenize(src).iter().any(|t| is_hidden(t, src)));
        let mut lx = Lexer::new("print ~~~a");
        assert_eq!(lx.by_ref().last().map(|t| t.kind), Some(String));
        let state = lx.into_state();
        assert_eq!(state, LexState { multi_line: Some(Fence::Tilde) });
        let mut lx = Lexer::with_state("b ``` c", state);
        assert_eq!(lx.by_ref().count(), 1, "``` does not close ~~~");
        assert_eq!(lx.into_state(), state);
        let mut lx = Lexer::with_state("b~~~ , x", state);
        assert_eq!(lx.next(), Some(Token { kind: String, start: 0, end: 4, quoting: Quoting::None }));
        assert_eq!(lx.into_state(), LexState::default());
    }
}
