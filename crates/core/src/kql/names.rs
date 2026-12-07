//! Names in KQL text: a name as the server reads it, and the table a query starts from, which
//! names its result and a pin made of it, as a SQL statement's first `FROM` table does.

use super::code::{Code, CodeBuf};
use super::literal::StringToken;
use super::syntax::{Statement, statement_kind, statements};
use super::words::{DASHED, TABULAR_OPERATORS};
use crate::sql::{Token, TokenKind};

/// A name as the server reads it, and the index of the token after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    /// Read for certain: false when a string of a bracketed name holds a backslash. Its
    /// escapes (`\x61`, `\u0062`) are read as the server reads them ([`StringToken`]), but the
    /// gate does not take a name so written on trust: a name it calls, defines or reads as a
    /// table has to be one written plainly.
    pub exact: bool,
    /// Written as a word, not in brackets: a word of KQL's so written (`take`) may be the
    /// keyword rather than a name.
    pub plain: bool,
    /// The index of the token after it, among the tokens it was read from.
    pub(super) next: usize,
}

impl Name {
    /// Whether it is one of `words`, its case ignored.
    pub(super) fn is(&self, words: &[&str]) -> bool {
        words.iter().any(|w| self.text.eq_ignore_ascii_case(w))
    }
}

/// The name at token `i` of `code`, if one starts there: a word, or a bracketed name. The
/// server takes more for a bracketed name than the lexer's `['…']` and `["…"]` (Kustainer,
/// 2026-12-03): any strings between `[` and `]`, with space around them, a verbatim `@'…'`, a
/// hidden `h'…'`, a multi-line string, and several strings in a row, which it joins
/// (`['data' 'base']` is `database`).
pub(super) fn name_at(code: Code, i: usize) -> Option<Name> {
    let t = code.get(i)?;
    let src = code.src;
    match t.kind {
        TokenKind::Word => Some(Name { text: t.text(src).to_string(), exact: true, plain: true, next: i + 1 }),
        TokenKind::QuotedIdent => Some(Name { text: ident_text(src, t), exact: !t.text(src).contains('\\'), plain: false, next: i + 1 }),
        TokenKind::Operator if t.text(src) == "[" => {
            let (mut text, mut exact, mut j) = (String::new(), true, i + 1);
            while let Some(s) = code.get(j).filter(|s| s.kind == TokenKind::String) {
                match StringToken::parse(s.text(src)) {
                    Some(string) => {
                        text.push_str(&string.value());
                        exact &= !string.has_escapes();
                    }
                    None => {
                        text.push_str(s.text(src));
                        exact = false;
                    }
                }
                j += 1;
            }
            (j > i + 1 && code.op(j, "]")).then_some(Name { text, exact, plain: false, next: j + 1 })
        }
        _ => None,
    }
}

/// Every name `block` writes, wherever it stands, as the server reads it: plain (`PivotF`),
/// bracketed (`['PivotF']`, `['Pivot' 'F']`), each with whether it is read for certain (not
/// when a bracketed one has an escape in it). The one reading of the names a text writes: the
/// MCP client's check refuses a text that writes the name of a saved function anywhere (the
/// server calls one without parameters by its bare name where a value goes too, `where Secret
/// == ScalarF`, the hardening review of 2026-12-03, and which place calls it and which reads a
/// column is not the check's to tell), and an answer to the client names a column the text
/// writes for certain (`assist::KqlNames`).
pub fn written_names(block: &str) -> Vec<Name> {
    written_in(CodeBuf::new(block).code())
}

/// [`written_names`] of a block already read: the gate's names of a text it takes
/// (`super::Analysis::written`).
pub(super) fn written_in(code: Code) -> Vec<Name> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < code.len() {
        match name_at(code, i) {
            Some(n) => {
                i = n.next;
                out.push(n);
            }
            None => i += 1,
        }
    }
    out
}

/// The name `t` of `src` stands for: a word as written, a bracketed name (`['My Table']`,
/// `["a-b"]`, `[@'C:\x']`) without its brackets and quotes and with its escapes read.
pub fn ident_text(src: &str, t: &Token) -> String {
    let text = t.text(src);
    if t.kind != TokenKind::QuotedIdent {
        return text.to_string();
    }
    let inner = text.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(text);
    StringToken::parse(inner).map_or_else(|| inner.to_string(), |s| s.value())
}

/// The table the first tabular statement of `text` (a block) starts from, as the server reads
/// its name: `AppRequests` of `AppRequests | where …`, `My Table` of `['My Table'] | take 5`.
/// The statements are told apart as the gate tells them ([`statement_kind`]), so a `let` named
/// like a statement word is a table here too (`let set = T; set | take 1` starts from `set`).
/// `None` when that statement starts with an operator (`union`, `print`, `range`, `datatable`
/// …), a function (`workspace('…').T`), a parenthesis, or when there is none.
pub fn first_table(text: &str) -> Option<String> {
    let buf = CodeBuf::new(text);
    // A statement word before a word is a statement not yet whole or written wrongly (`set x
    // =`, `declare pattern`, `let x`): a query to the gate, which refuses it, but no table.
    let unfinished = |s: Code| s.word(0, &["let", "set", "declare", "alias", "restrict"]) && (s.len() == 1 || s.kind_is(1, TokenKind::Word));
    let statement = statements(buf.code()).into_iter().find(|s| statement_kind(*s) == Statement::Query && !unfinished(*s))?;
    let first = statement.first()?;
    let called = statement.kind_is(1, TokenKind::OpenParen);
    match first.kind {
        TokenKind::QuotedIdent => Some(ident_text(text, first)),
        TokenKind::Word if !called && ![TABULAR_OPERATORS, DASHED].iter().any(|l| l.contains(&first.text(text))) => Some(first.text(text).to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::lexer::tokenize;
    use super::*;

    #[test]
    fn bracketed_names_read_as_the_server_reads_them() {
        let name = |src: &str| {
            let t = tokenize(src)[0];
            ident_text(src, &t)
        };
        assert_eq!(name("AppRequests"), "AppRequests");
        assert_eq!(name("['My Table']"), "My Table");
        assert_eq!(name("[\"a-b\"]"), "a-b");
        assert_eq!(name("['it\\'s']"), "it's");
        assert_eq!(name("['a\\\\b']"), "a\\b");
        // Escapes as the server reads them, not only `\n`, `\t` and `\r`.
        assert_eq!(name("['a\\x62']"), "ab");
        assert_eq!(name("['a\\u0062c']"), "abc");
        assert_eq!(name("['a\\142']"), "ab");
    }

    /// Every name a block writes, wherever it stands, as the server reads it.
    #[test]
    fn the_names_a_block_writes() {
        let names = written_names("Logins | extend x = ScalarF, y = ['Pivot' 'F'], z = d.Inner | where ['a\\x62'] > 1 // Hidden");
        let got: Vec<(&str, bool)> = names.iter().map(|n| (n.text.as_str(), n.exact)).collect();
        let (escaped, plain) = got.split_last().unwrap();
        assert_eq!(
            plain,
            [
                ("Logins", true),
                ("extend", true),
                ("x", true),
                ("ScalarF", true),
                ("y", true),
                ("PivotF", true),
                ("z", true),
                ("d", true),
                ("Inner", true),
                ("where", true)
            ]
        );
        assert!(!escaped.1, "a name with an escape is not read for certain: {escaped:?}");
        assert_eq!(escaped.0, "ab", "read as the server reads it");
        let plain: Vec<bool> = written_names("take ['take'] [ 'a' ]").iter().map(|n| n.plain).collect();
        assert_eq!(plain, [true, false, false]);
    }

    #[test]
    fn the_table_a_query_starts_from() {
        assert_eq!(first_table("AppRequests\n| where Success == false").as_deref(), Some("AppRequests"));
        assert_eq!(first_table("// failed\nlet n = 5;\nset truncationmaxrecords = 10;\nrequests | take n").as_deref(), Some("requests"));
        assert_eq!(first_table("['Custom Logs_CL'] | take 5").as_deref(), Some("Custom Logs_CL"));
        // The statements as the gate reads them: a `let` named like a statement word is a
        // table, and a `;` inside a function's braces ends no statement of the block.
        assert_eq!(first_table("let set = T;\nset | take 1").as_deref(), Some("set"));
        assert_eq!(first_table("let f = () { T; S };\nf | take 1").as_deref(), Some("f"));
        assert_eq!(first_table("set x = (T);\nS | take 1").as_deref(), Some("S"));
        for none in [
            "union AppRequests, AppTraces", "print x = 1", "range x from 1 to 3 step 1", "workspace('w').AppRequests", "(AppRequests)", "", "let x = 1;",
            "let x", "set query_now = ", "declare pattern ",
        ] {
            assert_eq!(first_table(none), None, "{none}");
        }
    }
}
