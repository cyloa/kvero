//! SQL text handling without a parser: one hand-written lexer driven by each dialect's facts, and above it
//! one statement model ([`Script`], [`Stmt`], [`Head`]) that every pass reads: splitting into
//! statements, the statement under the cursor, completion context, the "protect" check, the
//! client's statement check and masking secrets before SQL is kept in the history. The editor's
//! highlighting reads the lexer alone. Nothing here rejects input; what it does not understand
//! goes to the server as typed. The statements Kvero writes itself put a text in as a literal
//! of the dialect ([`string_literal`]).
//!
//! Only SQL comes here: every pass takes the [`Dialect`] it reads, which only a SQL engine has
//! ([`Engine::sql_dialect`](crate::driver::Engine::sql_dialect)). A text of a connection's comes
//! through [`crate::query`], which hands KQL to [`crate::kql`]; the passes only SQL has are
//! called with the dialect their caller asked the engine for.

mod classify;
mod code;
mod command;
mod complete;
mod decode;
mod dialect;
mod head;
mod highlight;
mod kept;
mod keywords;
mod lexer;
mod literals;
mod protect;
mod quote;
mod redact;
mod refine;
mod script;
mod split;
mod transaction;
mod tsql;
mod unfiltered;

pub(crate) use classify::{changes_schema, changes_session, first_table, may_drop_tables, named_tables, statements_if_all_read};
pub(crate) use code::Code;
pub use command::{ClientCommand, NotSent};
pub use complete::{CompletionCache, CompletionContext, CompletionKind, TableRef, completion_context, table_refs};
pub use decode::{ident_text, string_text, string_texts};
pub use dialect::Dialect;
pub use head::{Explain, Head};
pub use highlight::{Class, Span, class_of, highlight_line};
pub use kept::{kept_hashes, kept_parts, kept_ranges, text_hash};
pub use keywords::{is_keyword, is_reserved, keywords, reserved_words};
pub use lexer::{LexPoint, LexState, Lexer, Quoting, Token, TokenKind, tokenize};
pub use literals::{Quoted, quote_inexact_numbers};
pub(crate) use protect::script_reads;
pub use protect::{Tally, is_plain_read, tally};
pub(crate) use quote::hex_string;
pub use quote::{Backslash, string_literal, write_string_literal};
pub use redact::{MASK, Redacted, redact};
pub use refine::{Filtered, Refusal as FilterRefusal, add_filter};
pub use script::{Command, Piece, PieceKind, Role, Script, Splitter, Stmt};
pub(crate) use split::batches_of;
pub use split::{Batch, batches, run_at, split, statement_at};
pub use transaction::begins_or_rolls_back;
pub use unfiltered::Unfiltered;
pub(crate) use unfiltered::unfiltered;

#[cfg(test)]
mod fuzz {
    //! Random text, built from the pieces that make lexing hard, must never panic, must tile
    //! exactly, and must lex the same line by line as in one go.

    use super::Dialect;
    use super::complete::completion_context_from;
    use super::*;
    use crate::query;

    /// A small xorshift generator, so the test needs no dependency and is reproducible.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    const PIECES: &[&str] = &[
        "select",
        " ",
        "\n",
        "\r\n",
        "\t",
        ";",
        "'",
        "''",
        "\"",
        "`",
        "[",
        "]",
        "--",
        "-",
        "/*",
        "*/",
        "*",
        "/",
        "$",
        "$$",
        "$a$",
        "$1",
        "#",
        "@",
        "@@",
        "?",
        ":",
        "\\",
        "E'",
        "N'",
        "U&'",
        "x",
        "0x1F",
        "1.5e",
        ".",
        ",",
        "(",
        ")",
        "GO",
        "go 2",
        "DELIMITER //",
        "DELIMITER ;",
        "//",
        "ä",
        "€",
        "😀",
        "\u{0}",
        "from",
        "t.",
        "password",
        "IDENTIFIED",
        " BY ",
        "with",
        "for",
        "=",
        "/*!",
        "/*M!5",
        "\u{feff}",
        "create trigger ",
        " begin ",
        " atomic ",
        " case ",
        " end",
        "GO\n",
        "\nuse ",
        "USE db",
        "\\g",
        "\\G",
        "\nsource it's",
        "\\u db",
        "\\. f",
        "\\W",
        "\\d //",
        "\nstatus",
        "status x",
        "tee /a -- b",
        "exit\n",
        "IF ",
        " ELSE ",
        "WHILE ",
        "BEGIN TRY ",
        " END TRY",
        "BEGIN CATCH",
        "EXISTS",
        "DECLARE @pp nvarchar(9) = ",
        "SET @pp := ",
        " INTO @pp",
        "AES_DECRYPT(x, @pp)",
        "PREPARE s FROM ",
        "EXECUTE s USING @pp",
        "EXECUTE IMMEDIATE ",
        "pgp_sym_decrypt(x, current_setting('a.b'))",
        "set_config('a.b', ",
        "SET a.b = ",
        "+",
        "EXPLAIN QUERY PLAN ",
        "PRAGMA ",
        "E'\\x4",
        "\\u00e",
        "U&'\\+0",
        "OPENROWSET(",
        "RECEIVE ",
        "create or alter proc ",
        "delete ",
        " from t",
        "update t set a = 1",
        " where ",
        "do $$",
        "COPY (",
        "ANALYZE FORMAT ",
        "SET STATEMENT ",
    ];

    fn random_text(rng: &mut Rng) -> String {
        let n = rng.below(40);
        let mut s = String::new();
        for _ in 0..n {
            s.push_str(PIECES[rng.below(PIECES.len())]);
        }
        s
    }

    #[test]
    fn lexing_and_splitting_never_lose_a_byte() {
        let dialects = [Dialect::Postgres, Dialect::Mssql, Dialect::Mysql, Dialect::Sqlite];
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..4000 {
            let text = random_text(&mut rng);
            for d in dialects {
                // Tokens tile the text.
                let toks = tokenize(d, &text);
                let mut at = 0;
                for t in &toks {
                    assert_eq!(t.start, at, "{d:?} round {round}: gap in {text:?}");
                    assert!(t.end > t.start);
                    at = t.end;
                }
                assert_eq!(at, text.len(), "{d:?} round {round}: {text:?}");

                // Pieces tile the text; statement ranges lie inside their pieces.
                let pieces = split(d, &text);
                let joined: String = pieces.iter().map(|p| &text[p.range.clone()]).collect();
                assert_eq!(joined, text, "{d:?} round {round}");
                for p in &pieces {
                    assert!(p.range.start <= p.sql.start && p.sql.end <= p.range.end);
                }
                for b in batches(d, &text) {
                    assert!(text.get(b.sql).is_some());
                }

                // A statement's tokens lie in its range, which lies in the text, its head and
                // verdict read and the statements it holds come out without panicking, the
                // safety question counts them, and every literal decodes.
                let script = Script::new(d, &text);
                let _ = tally(&script);
                for s in script.statements() {
                    let r = s.range();
                    assert!(r.start < r.end && r.end <= s.reach() && text.get(r.clone()).is_some(), "{d:?} round {round}: {text:?}");
                    assert!(s.tokens().iter().all(|t| r.start <= t.start && t.end <= r.end), "{d:?} round {round}: {text:?}");
                    let h = s.head();
                    let _ = (h.first(), h.verb(), h.object(), h.words().count(), h.explain(), s.reads());
                    for held in s.held() {
                        assert!(r.start <= held.range().start && held.range().end <= r.end, "{d:?} round {round}: {text:?}");
                        let _ = (held.head().verb(), held.held().len());
                    }
                }
                for t in script.tokens().iter().filter(|t| t.kind == TokenKind::String) {
                    let _ = string_texts(&text, t);
                }

                // Masking secrets never panics.
                let _ = redact(d, &text).mask_error(&text);

                // Line by line gives every byte (but the line breaks, which the line-wise lexer
                // never sees) the same token kind as the whole text.
                let mut whole = vec![None; text.len()];
                for t in &toks {
                    whole[t.start..t.end].fill(Some(t.kind));
                }
                let mut by_line = vec![None; text.len()];
                let mut state = LexState::default();
                let mut offset = 0;
                for line in text.split('\n') {
                    let mut lx = Lexer::with_state(d, line, state);
                    for t in lx.by_ref() {
                        by_line[offset + t.start..offset + t.end].fill(Some(t.kind));
                    }
                    state = lx.into_state();
                    offset += line.len() + 1;
                }
                for (i, b) in text.bytes().enumerate() {
                    if b != b'\n' {
                        assert_eq!(whole[i], by_line[i], "{d:?} round {round}, byte {i}: {text:?}");
                    }
                }

                // Completion lexing from a statement start an earlier call found gives what
                // lexing from the start gives.
                let mut starts = Vec::new();
                let _ = completion_context_from(d, &text, text.len(), &LexPoint::start(), &mut starts);
                for cursor in [0, text.len() / 3, text.len() / 2, text.len() * 2 / 3, text.len()] {
                    if let Some(r) = statement_at(d, &text, cursor) {
                        assert!(r.start < r.end && text.get(r).is_some(), "{d:?} round {round}: {text:?}");
                    }
                    let whole = completion_context(d, &text, cursor);
                    let from = starts.iter().rev().find(|p| p.offset() <= cursor).cloned().unwrap_or_else(LexPoint::start);
                    let resumed = completion_context_from(d, &text, cursor, &from, &mut Vec::new());
                    assert_eq!(whole, resumed, "{d:?} round {round}, cursor {cursor}: {text:?}");
                }
                let _ = is_plain_read(d, &text);

                // The questions asked of a text around its run never panic, and what they name
                // lies in the text.
                let e = d.engine();
                let _ = (query::first_table(e, &text), query::changes_session(e, &text), query::changes_schema(e, &text), query::may_drop_tables(e, &text));
                let _ = query::begins_or_rolls_back(e, &text, true);
                assert!(query::unfiltered(e, &text).iter().all(|u| text.get(u.range.clone()).is_some()), "{d:?} round {round}: {text:?}");
                let outline = query::outline(e, &text);
                assert!(outline.ranges.iter().all(|r| text.get(r.clone()).is_some()), "{d:?} round {round}: {text:?}");
                if let Some(ranges) = query::statements_if_all_read(e, &text) {
                    assert!(ranges.iter().all(|r| text.get(r.clone()).is_some()), "{d:?} round {round}: {text:?}");
                }
            }
        }
    }
}
