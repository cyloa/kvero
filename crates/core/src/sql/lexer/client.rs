//! The mysql client's own commands, which it runs itself instead of sending them: `DELIMITER`,
//! the named commands at a line start (`USE db`, `source f`) or ended by the delimiter
//! (`status;`), and the backslash commands (`\u db`, `\d //`, `\W`). Where each ends, and what
//! of the text it takes, decides where the statements around it end and what of them is sent.

use super::{Lexer, TokenKind};

/// The mysql client's named commands other than `delimiter` and `use`, which the lexer handles
/// apart, and whether each takes an argument. At a line start with no statement open the client
/// runs such a line itself, and a statement made of one that the delimiter ends
/// ([`Lexer::command_statement`]); a command that takes no argument is SQL when one follows it.
/// Taken from `help` and `mysql < file` on MySQL 8.4.
const MYSQL_NAMED_COMMANDS: &[(&str, bool)] = &[
    ("?", true),
    ("charset", true),
    ("clear", false),
    ("connect", true),
    ("edit", false),
    ("ego", false),
    ("exit", false),
    ("go", false),
    ("help", true),
    ("nopager", false),
    ("notee", false),
    ("nowarning", false),
    ("pager", true),
    ("print", false),
    ("prompt", true),
    ("query_attributes", true),
    ("quit", false),
    ("rehash", false),
    ("resetconnection", false),
    ("source", true),
    ("ssl_session_data_print", true),
    ("status", false),
    ("system", true),
    ("tee", true),
    ("warnings", false),
];

/// The named commands that are SQL where the delimiter ends them: there the client carries out
/// `go` and `ego` by sending the statement they end, which is their own name (`go;` sends `go`,
/// which the server rejects).
const SENT_AT_THE_DELIMITER: &[&str] = &["go", "ego"];

/// The mysql client's backslash commands other than `\g` and `\G` (which end a statement), `\c`
/// (which drops it) and `\d` (`DELIMITER`), and whether each takes an argument: `\u db`, `\.
/// file`, `\C charset`, …. The client acts on them wherever they stand outside strings and
/// comments, also inside a statement, and takes them out of what it sends: `SELECT 1 \u db;
/// SELECT 2;` sends `SELECT 1  SELECT 2`. The argument runs up to the delimiter or the line
/// break; inside a statement through the delimiter, so the statement goes on, and in an
/// executable comment up to the comment's `*/`. One without an argument changes nothing of
/// where the statement ends, and goes too: `\p` prints the statement, `\W` and `\w` switch
/// warnings, `\s` shows the status, `\t` and `\n` stop the tee and the pager, `\#` rehashes,
/// `\x` resets the session, `\e` opens an editor. `\q`,
/// which quits, is a token of its own ([`TokenKind::QuitCommand`]). Taken from `mysql --force
/// -vvv` on MySQL 8.4.
const MYSQL_BACKSLASH_COMMANDS: &[(u8, bool)] = &[
    (b'?', true),
    (b'h', true),
    (b'r', true),
    (b'P', true),
    (b'R', true),
    (b'.', true),
    (b'!', true),
    (b'T', true),
    (b'u', true),
    (b'C', true),
    (b'e', false),
    (b'n', false),
    (b't', false),
    (b'p', false),
    (b'#', false),
    (b's', false),
    (b'W', false),
    (b'w', false),
    (b'x', false),
];

/// How a line that starts with a mysql client command is lexed.
pub(super) enum CommandLine {
    /// `USE db`: lexed as SQL, ended at the line break.
    Use,
    /// A command's name, `len` bytes, then its argument (none, or the rest of the line, or up
    /// to the delimiter) as one [`TokenKind::CommandArgument`]. `ends_line`: the line holds no
    /// delimiter, so the line break ends the statement.
    Command { len: usize, args_end: Option<usize>, ends_line: bool },
}

/// Where the delimiter that ends a statement stands in `line`, as the mysql client reads up to
/// it: past strings in quotes (`'`, `"`, `` ` ``, a backslash in one taking the next byte). `None`
/// where a comment or a backslash command comes first, or no delimiter does.
fn statement_end(line: &str, delimiter: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut quote = None;
    let mut i = 0;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, _) if b[i..].starts_with(delimiter.as_bytes()) => return Some(i),
            (None, c @ (b'\'' | b'"' | b'`')) => quote = Some(c),
            (None, b'#' | b'\\') => return None,
            (None, b'-') if b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(u8::is_ascii_whitespace) => return None,
            (None, b'/') if b.get(i + 1) == Some(&b'*') => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

impl Lexer<'_> {
    /// A MySQL client `DELIMITER x` line at the current position. The client takes the whole
    /// line: what follows the delimiter on it is never sent. The short form `\d x` is
    /// [`Lexer::backslash_command`]'s, since the client reads it as it reads `\u`.
    pub(super) fn delimiter_command(&mut self) -> Option<TokenKind> {
        let b = &self.bytes()[self.pos..];
        let name = 9;
        if !(b.len() > name && b[..name].eq_ignore_ascii_case(b"delimiter")) {
            return None;
        }
        if !b.get(name).is_some_and(|c| matches!(c, b' ' | b'\t')) {
            return None;
        }
        let end = self.rest_of_line();
        let args = &self.src[self.pos + name..end];
        if let Some(d) = args.split_whitespace().next() {
            self.state.delimiter = if d == ";" { None } else { Some(d.into()) };
        }
        self.pos = end;
        Some(TokenKind::DelimiterCommand)
    }

    /// Whether a line the mysql client runs as a command of its own starts at the current
    /// position (a line start with no statement open). A named command (`USE db`, `source f`,
    /// `status`) is one only when the line holds neither the delimiter nor a `\g`: then it is SQL
    /// like any other line. A backslash command that takes an argument (`\u db`, `\. f`) takes
    /// it up to the delimiter, and one that takes none (`\W`) makes a line of its own only when
    /// nothing follows it.
    pub(super) fn command_line(&self) -> Option<CommandLine> {
        let end = self.rest_of_line();
        let line = &self.src[self.pos..end];
        let blank = |s: &str| s.trim().is_empty();
        if line.starts_with('\\') {
            return self.backslash_line();
        }
        if line.contains(self.state.delimiter()) || line.contains("\\g") {
            return None;
        }
        let len = line.find([' ', '\t', '\r']).unwrap_or(line.len());
        let (name, args) = line.split_at(len);
        if name.eq_ignore_ascii_case("use") {
            return Some(CommandLine::Use);
        }
        let &(_, takes) = MYSQL_NAMED_COMMANDS.iter().find(|(n, _)| name.eq_ignore_ascii_case(n))?;
        if !blank(args) && !takes {
            return None;
        }
        Some(CommandLine::Command { len, args_end: (!blank(args)).then_some(end), ends_line: true })
    }

    /// Whether a named command that the delimiter ends (`status;`, `help contents;`, `quit;`)
    /// starts at the current position, where no statement is open. At each delimiter the
    /// client looks up the statement it ends, past the whitespace and `/* … */` comments before
    /// it (`find_command` in `client/mysql.cc`): a command's name, its case ignored, then
    /// nothing, or a space or tab and, for a command that takes one, an argument. It runs that
    /// command and sends nothing; `go` and `ego` it carries out by sending the statement, which
    /// is SQL then ([`SENT_AT_THE_DELIMITER`]). Read on the line of the name: a statement that
    /// holds a line break, a comment, a backslash or the delimiter in quotes is no command to
    /// the client either (`status⏎;` sends `status`). Compared with `mysql --force -vvv` on
    /// MySQL 8.4.
    pub(super) fn command_statement(&self) -> Option<CommandLine> {
        let line = &self.src[self.pos..self.rest_of_line()];
        let delimiter = self.state.delimiter();
        let text = &line[..statement_end(line, delimiter)?];
        if text.contains(delimiter) {
            return None;
        }
        let len = text.find([' ', '\t']).unwrap_or(text.len());
        let (name, args) = text.split_at(len);
        if SENT_AT_THE_DELIMITER.iter().any(|n| name.eq_ignore_ascii_case(n)) {
            return None;
        }
        let &(_, takes) = MYSQL_NAMED_COMMANDS.iter().find(|(n, _)| name.eq_ignore_ascii_case(n))?;
        let blank = args.trim().is_empty();
        if !blank && !takes {
            return None;
        }
        Some(CommandLine::Command { len, args_end: (!blank).then_some(self.pos + text.trim_end().len()), ends_line: false })
    }

    /// The command of [`MYSQL_BACKSLASH_COMMANDS`] at the current position where no statement
    /// is open, at a line start or after a terminator: as [`Lexer::command_line`] reads a line.
    fn backslash_line(&self) -> Option<CommandLine> {
        let rest = &self.src[self.pos + 1..self.rest_of_line()];
        let blank = |s: &str| s.trim().is_empty();
        let c = *rest.as_bytes().first()?;
        let &(_, takes) = MYSQL_BACKSLASH_COMMANDS.iter().find(|(ch, _)| *ch == c)?;
        let rest = &rest[1..];
        if !takes {
            return blank(rest).then_some(CommandLine::Command { len: 2, args_end: None, ends_line: true });
        }
        let delimiter = rest.find(self.state.delimiter());
        let args = &rest[..delimiter.unwrap_or(rest.len())];
        let args_end = (!blank(args)).then_some(self.pos + 2 + args.len());
        Some(CommandLine::Command { len: 2, args_end, ends_line: delimiter.is_none() })
    }

    /// Where the mysql client stops taking the argument of the backslash command at the current
    /// position inside a statement: right after the delimiter, or at the line break. Inside an
    /// executable comment opened on its line, at the comment's `*/`, which then closes the
    /// comment as usual: the client discards the argument only up to there, so `SELECT 1
    /// /*!99999 \u db */;` sends `SELECT 1 /*!99999 */` and ends at the `;`.
    fn argument_end(&self) -> usize {
        let end = self.rest_of_line();
        let from = (self.pos + 2).min(end);
        if self.in_executable_comment_of_line() {
            return self.src[from..end].find("*/").map_or(end, |i| from + i);
        }
        let delimiter = self.state.delimiter();
        self.src[from..end].find(delimiter).map_or(end, |i| from + i + delimiter.len())
    }

    /// Whether the current position is inside a MySQL executable comment (`/*!…`) that opened on
    /// its line. The client tracks such a comment line by line, so one opened on a line above
    /// changes nothing of how it takes a backslash command's argument.
    fn in_executable_comment_of_line(&self) -> bool {
        let line_start = self.src[..self.pos].rfind('\n').map_or(0, |i| i + 1);
        self.state.exec_comment && self.src[line_start..self.pos].contains("/*!")
    }

    /// A mysql client backslash command at the current position, a `\` outside strings and
    /// comments, as the client acts on it there: `\g` and `\G` end the statement, `\c` drops it,
    /// `\d x` sets the delimiter, and the commands of [`MYSQL_BACKSLASH_COMMANDS`] take their
    /// argument; inside a statement each is a [`TokenKind::ClientCommand`], argument included.
    /// `None` where the client leaves it to the server: `\N` is NULL, and an unknown one it keeps
    /// after a warning.
    pub(super) fn backslash_command(&mut self) -> Option<TokenKind> {
        let c = self.peek(1)?;
        match c {
            b'g' | b'G' => {
                self.pos += 2;
                Some(TokenKind::Delimiter)
            }
            b'c' => {
                self.pos += 2;
                Some(TokenKind::ClearCommand)
            }
            // The client sends what came before it and reads no further.
            b'q' => {
                self.pos += 2;
                Some(TokenKind::QuitCommand)
            }
            b'd' => {
                // The new delimiter is the first word after `\d`, if it has no backslash; else
                // the client says so and keeps the one it had. Then it takes the line up to and
                // with the delimiter now in effect, and sends what follows: `\d // SELECT 1//`
                // sends `SELECT 1`.
                let line = &self.src[self.pos + 2..self.rest_of_line()];
                if let Some(d) = line.split_whitespace().next().filter(|d| !d.contains('\\')) {
                    self.state.delimiter = if d == ";" { None } else { Some(d.into()) };
                }
                let end = self.argument_end();
                if !self.state.open {
                    self.pos = end;
                    return Some(TokenKind::DelimiterCommand);
                }
                // Inside a statement, which goes on after it without the command.
                self.pos = end;
                Some(TokenKind::ClientCommand)
            }
            _ => {
                let &(_, takes) = MYSQL_BACKSLASH_COMMANDS.iter().find(|(ch, _)| *ch == c)?;
                // Where no statement is open, one with an argument, or one without that stands
                // alone on its line, is a line of its own; not in an executable comment, which
                // the client goes on reading after the command.
                if !self.state.open
                    && !self.in_executable_comment_of_line()
                    && let Some(CommandLine::Command { len, args_end, ends_line }) = self.backslash_line()
                {
                    self.state.command_line = ends_line;
                    self.args_end = args_end;
                    self.pos += len;
                    return Some(TokenKind::CommandName);
                }
                // Else it goes from the statement, which goes on after it.
                self.pos = if takes { self.argument_end() } else { self.pos + 2 };
                Some(TokenKind::ClientCommand)
            }
        }
    }

    /// The argument of the client command just lexed, as the client reads it: raw text, in
    /// which a quote or `--` is part of a file name, not SQL.
    pub(super) fn command_argument(&mut self, end: usize) -> Option<TokenKind> {
        if matches!(self.peek(0), Some(b' ' | b'\t')) {
            self.eat_while(|c| c == b' ' || c == b'\t');
            return Some(TokenKind::Whitespace);
        }
        self.args_end = None;
        if self.pos >= end {
            return None;
        }
        self.pos = end;
        Some(TokenKind::CommandArgument)
    }
}
