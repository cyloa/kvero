//! The hand-written SQL lexer. It turns any text into tokens that tile it exactly: no input is
//! rejected and no byte is lost, so what it does not understand still goes to the server as
//! typed. Its state between lines is explicit ([`LexState`]), which is what lets the editor relex
//! only from an edited line. It is one lexer for every dialect: where they differ, it reads the
//! dialect's [`Facts`].

use super::Dialect;
use super::dialect::Facts;
use client::CommandLine;

mod client;

/// U+FEFF, the byte order mark, in UTF-8.
const BOM: &[u8] = "\u{feff}".as_bytes();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Spaces, tabs, line breaks and byte order marks.
    Whitespace,
    /// `-- …` (and `# …` in MySQL), without the line break.
    LineComment,
    /// `/* … */`, nested in PostgreSQL and MSSQL as their servers do. Of a MySQL executable
    /// comment only the opening (`/*!50001`) and the closing `*/`: its content is code.
    BlockComment,
    /// Every string literal form, including prefixed (`E'…'`, `N'…'`, `X'…'`) and PostgreSQL
    /// dollar-quoted ones; [`Token::quoting`] says which.
    String,
    /// `"…"`, `[…]` or `` `…` ``, depending on the dialect.
    QuotedIdent,
    /// An identifier or a keyword; see [`super::is_keyword`].
    Word,
    Number,
    /// Variables and parameters: `@x`, `@@x`, `$1`, `?`, `:name`.
    Variable,
    /// Any other character, one per token.
    Operator,
    OpenParen,
    CloseParen,
    Comma,
    Dot,
    /// The statement terminator: `;`, or the one set by MySQL `DELIMITER`.
    Delimiter,
    /// An MSSQL `GO` or `GO n` line (the count included, a trailing comment not).
    BatchSeparator,
    /// A MySQL client `DELIMITER x` line, up to the line break.
    DelimiterCommand,
    /// The line break (`\n` alone) that ends a line the mysql client runs as its own command
    /// (`USE db`, `source f`, `\u db`, without a delimiter): the end of that statement. Only
    /// a lexer that sees the line break gives it; line by line, the state carries the end to
    /// the next line.
    CommandEnd,
    /// The mysql client's `\c`, wherever it stands outside strings and comments: the client
    /// drops the statement typed so far, which is never sent, and the next one starts after it.
    ClearCommand,
    /// One of the mysql client's backslash commands that it acts on where it stands and takes
    /// out of the statement it sends: inside a statement any of them (`\u db;`, `\. f;`, `\d
    /// //`, `\W`, `\p`), with its argument, and elsewhere one without an argument that more
    /// follows on its line (`\W SELECT 1;`). Never sent ([`super::Batch::text`]), so to the
    /// statement around it it is like a comment.
    ClientCommand,
    /// The name of a mysql client command that is a line of its own where no statement is open
    /// (`\u`, `status`, `source`), or a statement of its own that the delimiter ends (`status;`,
    /// `help contents;`), its argument a [`TokenKind::CommandArgument`] after it: the client runs
    /// it itself, so the app sends none of it ([`super::ClientCommand`]).
    CommandName,
    /// The argument of a [`TokenKind::CommandName`] (`db` of `\u db`, the file of `source f`),
    /// as the client reads it: raw text up to the line break or the delimiter, in which a quote
    /// or `--` is part of a file name, not SQL. It is no literal and holds itself.
    CommandArgument,
    /// The mysql client's `\q`, wherever it stands outside strings and comments: the client
    /// sends the statement typed so far and stops reading, so it ends that statement.
    QuitCommand,
}

impl TokenKind {
    /// Whitespace (a [`TokenKind::CommandEnd`] included), comments and the mysql client's
    /// commands that are taken out of a statement ([`TokenKind::ClientCommand`]): what the
    /// parser-like users skip, since the server never sees them.
    pub fn is_trivia(self) -> bool {
        matches!(self, TokenKind::Whitespace | TokenKind::CommandEnd | TokenKind::LineComment | TokenKind::BlockComment | TokenKind::ClientCommand)
    }

    pub fn is_comment(self) -> bool {
        matches!(self, TokenKind::LineComment | TokenKind::BlockComment)
    }
}

/// How a string literal or a quoted name is written, as the lexer read it where it opened: the
/// prefix before its opening quote, and what its body holds besides doubled quotes. What a
/// literal holds is read from this ([`super::decode`]), so no pass works the form out from the
/// text again, and none can read a literal otherwise than the lexer cut it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Quoting {
    /// No literal or quoted name to read: every other token, a mysql client command's argument
    /// ([`TokenKind::CommandArgument`]), and the rest of a literal that goes on from an earlier
    /// line when lexing starts inside it ([`Lexer::with_state`]), which holds no opening quote.
    /// KQL's tokens have it too: [`crate::kql`] reads its own string forms.
    #[default]
    None,
    /// Between quotes, a doubled quote standing for one, after a prefix of `prefix` bytes: a
    /// string without escapes (`'…'` and `N'…'` outside MySQL, `X'…'`, `B'…'`) or a quoted name
    /// (`"…"`, `[…]`, `` `…` ``).
    Plain { prefix: u8 },
    /// Between quotes, a doubled quote or a backslash escape standing for a character, after a
    /// prefix of `prefix` bytes: MySQL's strings and PostgreSQL's `E'…'`.
    Escapes { prefix: u8 },
    /// PostgreSQL's `U&'…'` and `U&"…"`: doubled quotes, and `\XXXX` and `\+XXXXXX` code points.
    Unicode,
    /// PostgreSQL's `$tag$…$tag$`: its text as written between its tags.
    Dollar,
}

impl Quoting {
    /// A string after a prefix of `prefix` bytes; `backslash`: a backslash in it escapes.
    fn string(prefix: u8, backslash: bool) -> Quoting {
        if backslash { Quoting::Escapes { prefix } } else { Quoting::Plain { prefix } }
    }

    /// The length in bytes of what stands before the opening quote (`E`, `U&`); for a
    /// dollar-quoted string, whose tag is its quote, and for no literal, none.
    pub fn prefix(self) -> usize {
        match self {
            Quoting::Plain { prefix } | Quoting::Escapes { prefix } => prefix.into(),
            Quoting::Unicode => 2,
            Quoting::None | Quoting::Dollar => 0,
        }
    }
}

/// A token's kind, its byte range in the lexed text and, for a string or a quoted name, how it
/// is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
    pub quoting: Quoting,
}

impl Token {
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }

    /// Whether the token is a word, and one of `words` (written in upper case), its case
    /// ignored as SQL ignores it.
    pub fn is_word(&self, src: &str, words: &[&str]) -> bool {
        self.kind == TokenKind::Word && words.iter().any(|w| self.text(src).eq_ignore_ascii_case(w))
    }

    /// Whether the token is the operator `op`.
    pub fn is_op(&self, src: &str, op: &str) -> bool {
        self.kind == TokenKind::Operator && self.text(src) == op
    }
}

/// Where the lexer stands at a point in the text: inside a construct that spans lines, and the
/// current MySQL delimiter. Two equal states lex what follows identically.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LexState {
    mode: Mode,
    delimiter: Option<Box<str>>,
    /// Inside a MySQL executable comment (`/*! … */`, `/*M! … */`). MySQL and MariaDB run its
    /// content as SQL, so it is lexed as code; only its opening and its `*/` are comment tokens.
    exec_comment: bool,
    /// In MySQL, a statement has begun and not yet ended: something other than whitespace and
    /// comments came after the last terminator. The mysql client takes a line as its `DELIMITER`
    /// command only when no statement is open; inside one, `delimiter = ';'` is SQL.
    open: bool,
    /// In MySQL, the current line is one the mysql client runs as its own command (`USE db`,
    /// `source file`, `\u db`, … without a delimiter): its line break is a
    /// [`TokenKind::CommandEnd`], and the next line starts with no statement open.
    command_line: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
enum Mode {
    #[default]
    Normal,
    Comment {
        depth: u32,
    },
    Quoted {
        close: u8,
        backslash: bool,
        ident: bool,
    },
    Dollar {
        tag: Box<str>,
    },
}

impl LexState {
    /// Outside any string, comment or quoted identifier.
    pub fn is_normal(&self) -> bool {
        self.mode == Mode::Normal && !self.exec_comment
    }

    /// The statement terminator in effect.
    pub fn delimiter(&self) -> &str {
        self.delimiter.as_deref().unwrap_or(";")
    }
}

/// An iterator over the tokens of a text.
#[derive(Clone, Debug)]
pub struct Lexer<'a> {
    facts: &'static Facts,
    src: &'a str,
    pos: usize,
    state: LexState,
    /// Only blanks since the last line break (or the start): where `GO` and `DELIMITER` count.
    line_start: bool,
    /// Where the argument of the mysql client command just lexed ends, while it is still to
    /// come. It never reaches past its line.
    args_end: Option<usize>,
    /// How the token being lexed is written, if it opens a string or a quoted name.
    quoting: Quoting,
}

/// Where a lexer stood in a text, so that lexing can go on from there later
/// ([`Lexer::resume`]) without lexing the text before it again. It holds for any text that has
/// the same bytes up to the end of the line the point is on: what the lexer decided there can
/// depend on the rest of that line (a mysql client command line), never on the lines after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexPoint {
    offset: usize,
    state: LexState,
    line_start: bool,
    args_end: Option<usize>,
}

impl LexPoint {
    /// The start of a text.
    pub fn start() -> LexPoint {
        LexPoint { offset: 0, state: LexState::default(), line_start: true, args_end: None }
    }

    /// The byte offset of the point.
    pub fn offset(&self) -> usize {
        self.offset
    }
}

impl<'a> Lexer<'a> {
    pub fn new(dialect: Dialect, src: &'a str) -> Lexer<'a> {
        Lexer::with_state(dialect, src, LexState::default())
    }

    /// Continues lexing from `state`; `src` must start at the beginning of a line.
    pub fn with_state(dialect: Dialect, src: &'a str, state: LexState) -> Lexer<'a> {
        Lexer { facts: dialect.facts(), src, pos: 0, state, line_start: true, args_end: None, quoting: Quoting::None }
    }

    /// Continues lexing `src` from `point`, taken with [`Lexer::point`] in a text with the same
    /// bytes up to the end of the point's line. Token offsets stay those of `src`. A point past
    /// the end of `src`, or not on a character boundary, lexes from the start instead.
    pub fn resume(dialect: Dialect, src: &'a str, point: &LexPoint) -> Lexer<'a> {
        if point.offset > src.len() || !src.is_char_boundary(point.offset) {
            return Lexer::new(dialect, src);
        }
        let LexPoint { offset, state, line_start, args_end } = point.clone();
        Lexer { facts: dialect.facts(), src, pos: offset, state, line_start, args_end, quoting: Quoting::None }
    }

    /// Where the lexer stands now, after the tokens returned so far.
    pub fn point(&self) -> LexPoint {
        LexPoint { offset: self.pos, state: self.state.clone(), line_start: self.line_start, args_end: self.args_end }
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

    fn is_word_byte(&self, b: u8) -> bool {
        b.is_ascii_alphanumeric()
            || b == b'_'
            || b >= 0x80
            || (b == b'$' && self.facts.dollar_in_words)
            || ((b == b'@' || b == b'#') && self.facts.at_and_hash_in_words)
    }

    /// Skips word bytes; non-ASCII bytes count as word bytes, so a multi-byte character is
    /// never split.
    fn eat_word(&mut self) {
        while let Some(b) = self.peek(0) {
            // MySQL scripts often use `$$` as the delimiter, right after a word: `END$$`.
            if let Some(d) = &self.state.delimiter
                && self.bytes()[self.pos..].starts_with(d.as_bytes())
            {
                break;
            }
            if self.is_word_byte(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn eat_while(&mut self, f: impl Fn(u8) -> bool) {
        while self.peek(0).is_some_and(&f) {
            self.pos += 1;
        }
    }

    /// Skips blanks and line breaks, and byte order marks: an editor that saves UTF-8 with a BOM
    /// (SSMS does) must not make the first statement start with a stray character. It stops at
    /// the line break of a client command line, which is a token of its own.
    fn eat_blanks(&mut self) {
        loop {
            if self.peek(0) == Some(b'\n') && self.state.command_line {
                break;
            }
            if self.peek(0).is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)) {
                self.pos += 1;
            } else if self.bytes()[self.pos..].starts_with(BOM) {
                self.pos += BOM.len();
            } else {
                break;
            }
        }
    }

    /// The length of a MySQL executable comment's opening at the current position: `/*!` or
    /// MariaDB's `/*M!`, and the server version that follows it.
    fn executable_opening(&self) -> Option<usize> {
        let b = &self.bytes()[self.pos..];
        let mut n = if b.starts_with(b"/*!") {
            3
        } else if b.starts_with(b"/*M!") {
            4
        } else {
            return None;
        };
        while b.get(n).is_some_and(u8::is_ascii_digit) {
            n += 1;
        }
        Some(n)
    }

    fn rest_of_line(&self) -> usize {
        self.src[self.pos..].find('\n').map(|i| self.pos + i).unwrap_or(self.src.len())
    }

    /// Where a `--` comment ends: at the line break, and in PostgreSQL and SQL Server also at a
    /// carriage return. What follows a lone CR there is code to the server, so it is code here
    /// too.
    fn line_comment_end(&self) -> usize {
        let stop: &[char] = if self.facts.cr_ends_dash_comment { &['\n', '\r'] } else { &['\n'] };
        self.src[self.pos..].find(stop).map(|i| self.pos + i).unwrap_or(self.src.len())
    }

    fn block_comment(&mut self, mut depth: u32) -> TokenKind {
        let nested = self.facts.nested_comments;
        let b = self.bytes();
        while self.pos < b.len() {
            if nested && b[self.pos] == b'/' && b.get(self.pos + 1) == Some(&b'*') {
                depth += 1;
                self.pos += 2;
            } else if b[self.pos] == b'*' && b.get(self.pos + 1) == Some(&b'/') {
                depth -= 1;
                self.pos += 2;
                if depth == 0 {
                    return TokenKind::BlockComment;
                }
            } else {
                self.pos += 1;
            }
        }
        self.state.mode = Mode::Comment { depth };
        TokenKind::BlockComment
    }

    /// A string, or with `ident` a quoted name, written as `quoting` says, whose opening quote
    /// stands after its prefix at the current position, and which `close` closes.
    fn open_quoted(&mut self, quoting: Quoting, close: u8, ident: bool) -> TokenKind {
        self.quoting = quoting;
        self.pos += quoting.prefix() + 1;
        self.quoted(close, matches!(quoting, Quoting::Escapes { .. }), ident)
    }

    fn quoted(&mut self, close: u8, backslash: bool, ident: bool) -> TokenKind {
        let kind = if ident { TokenKind::QuotedIdent } else { TokenKind::String };
        let b = self.bytes();
        while self.pos < b.len() {
            let c = b[self.pos];
            if backslash && c == b'\\' {
                self.pos = (self.pos + 2).min(b.len());
            } else if c == close {
                if b.get(self.pos + 1) == Some(&close) {
                    self.pos += 2;
                } else {
                    self.pos += 1;
                    return kind;
                }
            } else {
                self.pos += 1;
            }
        }
        self.state.mode = Mode::Quoted { close, backslash, ident };
        kind
    }

    fn dollar_body(&mut self, tag: Box<str>) -> TokenKind {
        let close = format!("${tag}$");
        match self.src[self.pos..].find(&close) {
            Some(i) => self.pos += i + close.len(),
            None => {
                self.pos = self.src.len();
                self.state.mode = Mode::Dollar { tag };
            }
        }
        TokenKind::String
    }

    /// At a `$` in PostgreSQL: a dollar-quoted string, a `$1` parameter, or an operator.
    fn dollar(&mut self) -> TokenKind {
        let b = self.bytes();
        let start = self.pos;
        let mut i = start + 1;
        if b.get(i).is_some_and(|c| c.is_ascii_digit()) {
            self.pos = i;
            self.eat_while(|c| c.is_ascii_digit());
            return TokenKind::Variable;
        }
        if b.get(i).is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_' || c >= 0x80) {
            while b.get(i).is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80) {
                i += 1;
            }
        }
        if b.get(i) == Some(&b'$') {
            let tag: Box<str> = self.src[start + 1..i].into();
            self.pos = i + 1;
            self.quoting = Quoting::Dollar;
            return self.dollar_body(tag);
        }
        self.pos = start + 1;
        TokenKind::Operator
    }

    fn number(&mut self) -> TokenKind {
        let b = self.bytes();
        if b[self.pos] == b'0' && matches!(b.get(self.pos + 1), Some(b'x' | b'X')) && b.get(self.pos + 2).is_some_and(|c| c.is_ascii_hexdigit()) {
            self.pos += 2;
            self.eat_while(|c| c.is_ascii_hexdigit());
            return TokenKind::Number;
        }
        self.eat_while(|c| c.is_ascii_digit() || c == b'_');
        if self.peek(0) == Some(b'.') {
            self.pos += 1;
            self.eat_while(|c| c.is_ascii_digit() || c == b'_');
        }
        if matches!(self.peek(0), Some(b'e' | b'E')) {
            let digit_at = if matches!(self.peek(1), Some(b'+' | b'-')) { 2 } else { 1 };
            if self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += digit_at;
                self.eat_while(|c| c.is_ascii_digit());
            }
        }
        TokenKind::Number
    }

    /// A MSSQL `GO` line at the current position: the length of `GO` plus its count, if the
    /// rest of the line holds nothing else but blanks and a `--` comment.
    fn go_len(&self) -> Option<usize> {
        let b = &self.bytes()[self.pos..];
        if b.len() < 2 || !b[..2].eq_ignore_ascii_case(b"go") {
            return None;
        }
        if b.get(2).is_some_and(|&c| self.is_word_byte(c)) {
            return None;
        }
        let blank = |c: &u8| *c == b' ' || *c == b'\t';
        let mut i = 2;
        while b.get(i).is_some_and(blank) {
            i += 1;
        }
        let mut end = 2;
        if b.get(i).is_some_and(|c| c.is_ascii_digit()) {
            while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
            end = i;
            while b.get(i).is_some_and(blank) {
                i += 1;
            }
        }
        match b.get(i) {
            None | Some(b'\n' | b'\r') => Some(end),
            Some(b'-') if b.get(i + 1) == Some(&b'-') => Some(end),
            _ => None,
        }
    }

    /// What starts a line outside the SQL the server reads: a MySQL `DELIMITER` line or a mysql
    /// client command where no statement is open, and an MSSQL `GO` line. The line break before
    /// it also ends a `USE` line, and the statement on it.
    fn line_start_command(&mut self) -> Option<TokenKind> {
        let f = self.facts;
        if self.state.command_line {
            self.state.command_line = false;
            self.state.open = false;
        }
        if f.client_commands
            && !self.state.open
            && let Some(k) = self.delimiter_command()
        {
            return Some(k);
        }
        if f.client_commands && !self.state.open {
            match self.command_line() {
                Some(CommandLine::Use) => self.state.command_line = true,
                Some(CommandLine::Command { len, args_end, ends_line }) => {
                    self.state.command_line = ends_line;
                    self.args_end = args_end;
                    self.pos += len;
                    return Some(TokenKind::CommandName);
                }
                None => {}
            }
        }
        if f.go_lines
            && let Some(n) = self.go_len()
        {
            self.pos += n;
            return Some(TokenKind::BatchSeparator);
        }
        None
    }

    /// The next token outside strings and comments. What the client reads comes first, then
    /// blanks and comments, then the openings of strings and quoted names, then the rest of the
    /// SQL; each step is tried only where the ones before it found nothing.
    fn normal(&mut self) -> TokenKind {
        if let Some(k) = self.client_token() {
            return k;
        }
        let b = self.bytes()[self.pos];
        let next = self.peek(1);
        if let Some(k) = self.blank_or_comment(b, next) {
            return k;
        }
        if let Some(k) = self.opening_quote(b) {
            return k;
        }
        self.code(b, next)
    }

    /// What the client reads at the current position rather than the server: the argument of
    /// the mysql client command just lexed, the `*/` that ends a MySQL executable comment, a
    /// command at the start of a line, a named command where a statement would start, the
    /// delimiter in effect, and a mysql backslash command.
    fn client_token(&mut self) -> Option<TokenKind> {
        let f = self.facts;
        if let Some(end) = self.args_end
            && let Some(k) = self.command_argument(end)
        {
            return Some(k);
        }
        if self.state.exec_comment && self.bytes()[self.pos..].starts_with(b"*/") {
            self.pos += 2;
            self.state.exec_comment = false;
            return Some(TokenKind::BlockComment);
        }
        if self.line_start
            && let Some(k) = self.line_start_command()
        {
            return Some(k);
        }
        // A named command that the delimiter ends, where a statement would start (`status;`).
        if f.client_commands
            && !self.state.open
            && !self.state.exec_comment
            && let Some(CommandLine::Command { len, args_end, .. }) = self.command_statement()
        {
            self.args_end = args_end;
            self.pos += len;
            return Some(TokenKind::CommandName);
        }
        if let Some(delim) = &self.state.delimiter
            && self.bytes()[self.pos..].starts_with(delim.as_bytes())
        {
            self.pos += delim.len();
            return Some(TokenKind::Delimiter);
        }
        if self.bytes()[self.pos] == b'\\'
            && f.client_commands
            && let Some(k) = self.backslash_command()
        {
            return Some(k);
        }
        None
    }

    /// Blanks, the line break that ends a client command line, and comments, at byte `b` with
    /// `next` after it.
    fn blank_or_comment(&mut self, b: u8, next: Option<u8>) -> Option<TokenKind> {
        let f = self.facts;
        let kind = match b {
            b'\n' if self.state.command_line => {
                self.pos += 1;
                TokenKind::CommandEnd
            }
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => {
                self.eat_blanks();
                TokenKind::Whitespace
            }
            0xef if self.bytes()[self.pos..].starts_with(BOM) => {
                self.eat_blanks();
                TokenKind::Whitespace
            }
            b'-' if next == Some(b'-') && (!f.dash_comment_needs_blank || self.peek(2).is_none_or(|c| c.is_ascii_whitespace() || c.is_ascii_control())) => {
                self.pos = self.line_comment_end();
                TokenKind::LineComment
            }
            b'#' if f.hash_comments => {
                self.pos = self.rest_of_line();
                TokenKind::LineComment
            }
            b'/' if next == Some(b'*') => {
                if f.executable_comments
                    && !self.state.exec_comment
                    && let Some(n) = self.executable_opening()
                {
                    self.pos += n;
                    self.state.exec_comment = true;
                    return Some(TokenKind::BlockComment);
                }
                self.pos += 2;
                self.block_comment(1)
            }
            _ => return None,
        };
        Some(kind)
    }

    /// A string or quoted name that opens with byte `b`, as each dialect quotes them, and a
    /// PostgreSQL `$`, which may open a dollar-quoted string.
    fn opening_quote(&mut self, b: u8) -> Option<TokenKind> {
        let f = self.facts;
        let string = Quoting::string(0, f.backslash_strings);
        let name = Quoting::Plain { prefix: 0 };
        let kind = match b {
            b'\'' => self.open_quoted(string, b'\'', false),
            b'"' if f.double_quoted_strings => self.open_quoted(string, b'"', false),
            b'"' => self.open_quoted(name, b'"', true),
            b'`' if f.backtick_names => self.open_quoted(name, b'`', true),
            b'[' if f.bracket_names => self.open_quoted(name, b']', true),
            b'$' if f.dollar_quotes => self.dollar(),
            _ => return None,
        };
        Some(kind)
    }

    /// Numbers, variables, punctuation, words and operators, at byte `b` with `next` after it.
    fn code(&mut self, b: u8, next: Option<u8>) -> TokenKind {
        match b {
            b'0'..=b'9' => self.number(),
            b'.' if next.is_some_and(|c| c.is_ascii_digit()) => self.number(),
            b'.' => {
                self.pos += 1;
                TokenKind::Dot
            }
            b'@' | b'$' | b':' | b'?' if self.variable_prefix(b, next) => self.variable(b, next),
            b'#' if self.facts.at_and_hash_in_words => {
                self.pos += 1;
                self.eat_word();
                TokenKind::Word
            }
            b';' if self.state.delimiter.is_none() => {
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
            _ if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 => self.word(b),
            _ => {
                self.pos += 1;
                TokenKind::Operator
            }
        }
    }

    /// A variable or parameter that starts with byte `b` ([`Lexer::variable_prefix`]), with
    /// `next` after it: `@x`, `@@x`, `$x`, `:x`, `?1`.
    fn variable(&mut self, b: u8, next: Option<u8>) -> TokenKind {
        self.pos += 1;
        if b == b'@' && next == Some(b'@') {
            self.pos += 1;
        }
        if b == b'?' {
            self.eat_while(|c| c.is_ascii_digit());
        } else {
            self.eat_word();
            // MySQL system variables: @@global.wait_timeout.
            while self.facts.dotted_variables && self.peek(0) == Some(b'.') && self.peek(1).is_some_and(|c| self.is_word_byte(c)) {
                self.pos += 1;
                self.eat_word();
            }
        }
        TokenKind::Variable
    }

    /// A word that starts with byte `b`, or a literal with a prefix (`N'…'`); a character
    /// beyond ASCII that is not a letter is an operator of its own.
    fn word(&mut self, b: u8) -> TokenKind {
        if let Some(k) = self.prefixed_literal() {
            return k;
        }
        let c = self.src[self.pos..].chars().next().unwrap_or(' ');
        if b >= 0x80 && !c.is_alphabetic() {
            self.pos += c.len_utf8();
            return TokenKind::Operator;
        }
        self.eat_word();
        TokenKind::Word
    }

    /// Whether `b` starts a variable or parameter in this dialect.
    fn variable_prefix(&self, b: u8, next: Option<u8>) -> bool {
        let f = self.facts;
        let word_next = next.is_some_and(|c| self.is_word_byte(c) && !c.is_ascii_digit());
        match b {
            b'?' => f.question_parameters,
            b'@' if next == Some(b'@') && f.system_variables => true,
            _ => word_next && f.variable_prefixes.contains(&b),
        }
    }

    /// `E'…'`, `N'…'`, `X'…'`, `B'…'` and PostgreSQL `U&'…'` / `U&"…"`.
    fn prefixed_literal(&mut self) -> Option<TokenKind> {
        let f = self.facts;
        let b = self.bytes()[self.pos].to_ascii_uppercase();
        let next = self.peek(1);
        if next == Some(b'\'') {
            let &(_, backslash) = f.string_prefixes.iter().find(|(prefix, _)| *prefix == b)?;
            return Some(self.open_quoted(Quoting::string(1, backslash), b'\'', false));
        }
        if f.unicode_escapes && b == b'U' && next == Some(b'&') {
            match self.peek(2) {
                Some(b'\'') => return Some(self.open_quoted(Quoting::Unicode, b'\'', false)),
                Some(b'"') => return Some(self.open_quoted(Quoting::Unicode, b'"', true)),
                _ => {}
            }
        }
        None
    }
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if self.pos >= self.src.len() {
            return None;
        }
        let start = self.pos;
        self.quoting = Quoting::None;
        let kind = match std::mem::take(&mut self.state.mode) {
            Mode::Normal => self.normal(),
            Mode::Comment { depth } => self.block_comment(depth),
            Mode::Quoted { close, backslash, ident } => self.quoted(close, backslash, ident),
            Mode::Dollar { tag } => self.dollar_body(tag),
        };
        debug_assert!(self.pos > start, "the lexer must always move on");
        if self.pos <= start {
            // Never reached; a guard so a lexer bug cannot turn into an endless loop.
            self.pos = start + self.src[start..].chars().next().map_or(1, char::len_utf8);
        }
        if matches!(kind, TokenKind::Whitespace | TokenKind::CommandEnd) {
            if self.src.as_bytes()[start..self.pos].contains(&b'\n') {
                self.line_start = true;
            }
        } else {
            self.line_start = false;
        }
        // Only the mysql client has a command that depends on it; elsewhere the state stays as
        // it was, so the lines of a statement end in the same state as their comments and
        // strings.
        if self.facts.client_commands {
            match kind {
                TokenKind::Delimiter | TokenKind::DelimiterCommand | TokenKind::ClearCommand | TokenKind::QuitCommand => self.state.open = false,
                k if k.is_trivia() => {}
                _ => self.state.open = true,
            }
        }
        Some(Token { kind, start, end: self.pos, quoting: self.quoting })
    }
}

/// All tokens of `src`.
pub fn tokenize(dialect: Dialect, src: &str) -> Vec<Token> {
    Lexer::new(dialect, src).collect()
}

#[cfg(test)]
mod tests;
