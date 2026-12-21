//! KQL text handling for the Azure Monitor Logs engine, the counterpart of [`crate::sql`]: a
//! hand-written lexer, highlighting for the editor, the query blocks that Run and Run all send,
//! the texts the history keeps a run by, masking hidden strings before KQL is kept anywhere,
//! the table a query starts from (which names its result), and the `getschema` query that
//! checks a block without running it. As for SQL, none of that rejects the user's input; what
//! it does not understand goes to the server as typed. The one exception is the MCP client's
//! KQL, which [`gate()`] holds to what it reads for certain and refuses otherwise.
//!
//! It speaks in the SQL module's types: its tokens are [`crate::sql::Token`]s of the same
//! [`crate::sql::TokenKind`]s, its highlighting gives [`crate::sql::Span`]s of
//! [`crate::sql::Class`]es, its blocks are [`crate::sql::Batch`]es and its masking a
//! [`crate::sql::Redacted`]. So the editor draws either language alike, the run paths send a
//! block as they send a statement, and the history masks and hashes a run whichever language it
//! is in; each of them goes through [`crate::query`], which asks [`crate::driver::Engine`] for
//! its SQL dialect only to choose which module to call. Its state between lines is its own
//! ([`LexState`]), which [`crate::query::LineState`] carries for the editor beside SQL's.
//! KQL needs no token kind of its own: a hidden string is a string token that starts with its
//! `h` ([`is_hidden`]), and the multi-line string, the one form that spans lines, is the one
//! state [`LexState`] has besides the normal one.
//!
//! Completion reads the same tokens: what fits at the cursor ([`complete()`]), and the columns a
//! query has at each point of its pipes, followed operator by operator from the tables the schema
//! cache knows ([`block_shape`]); after `customDimensions.` the keys that loaded results showed
//! in a `dynamic` column of that name ([`KeyIndex`]). The MCP client's KQL goes through
//! [`gate()`] (the whole rule, in one place and in order: what it reads for certain, what the
//! `getschema` check takes, and what reaches past the target it is sent to or past what the
//! check can see, a saved function or a wildcard over tables), which gives what it read of a
//! text it takes ([`Analysis`]): among it the names the text reads tables by, which have to be
//! tables the target lists. Every pass
//! reads a text through one reading of its groups (`code`) and of its grammar (`syntax`), so
//! the shape and completion follow a block as the gate approved it.
//!
//! The KQL Kvero writes itself for the telemetry of Azure Monitor Logs, in the names of the
//! target it goes to, is in `telemetry`: the items of one operation, and the starter queries.
//!
//! A semantic error, which has no position, is placed by the name it quotes ([`unresolved`]),
//! with what the user may have meant: a slip of a name the query has there, or a name of App
//! Insights' other naming, which [`classic`] maps and rewrites.

mod blocks;
pub mod classic;
mod code;
mod complete;
mod functions;
mod gate;
mod getschema;
mod highlight;
mod kept;
pub mod keys;
mod lexer;
mod literal;
mod names;
mod plugins;
mod reach;
mod redact;
mod refine;
mod shape;
mod sources;
mod syntax;
mod telemetry;
mod time_filter;
mod types;
pub mod unresolved;
pub mod words;

pub use blocks::{batches, block_at, blocks, run_at};
pub use complete::{Completion, STATEMENT_WORDS, Want, complete, pipe_operators};
pub use functions::called_functions;
pub use gate::{Analysis, MAX_LEN, MAX_NESTING, Refusal, gate};
pub use getschema::getschema_query;
pub use highlight::{class_of, highlight_line};
pub use kept::{kept_hashes, kept_ranges};
pub use keys::{KeyIndex, KeySample, key_insert};
pub use lexer::{LexState, Lexer, is_hidden, tokenize};
pub use literal::string_literal;
pub use names::{Name, first_table, ident_text, written_names};
pub use plugins::plugin_columns;
pub use reach::SAFE_PLUGINS;
pub use redact::redact;
pub use refine::append_operator;
pub use shape::{Catalog, Column, Shape, TableColumns, block_shape};
pub use telemetry::{Starter, dependencies_query, offered_starters, operation_column, operation_query, operation_window, starters, time_column};
pub use time_filter::{InQuery, time_filter, time_filters};
pub use types::is_column_type;
pub use words::is_keyword;

#[cfg(test)]
mod fuzz {
    //! Random text, built from the pieces that make lexing KQL hard, must never panic, must tile
    //! exactly, and must lex the same line by line as in one go; and every pass over it keeps
    //! inside the text.

    use super::*;
    use crate::sql::TokenKind;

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
        "requests", " ", "\n", "\n\n", "\r\n", "\t", "|", ";", "'", "\"", "```", "`", "@", "@'", "@\"", "h", "H", "h'", "H@\"", "//", "/", "\\", "\\'", "[",
        "['", "]", "'']", "(", ")", ",", ".", "..", "=", "==", "!", "!has", "!in~", "in~", "~", "-", "project-away", "project-", "mv-expand", "1", "1.5h",
        "10microsecond", "20ticks", "2d", "0x1F", "1e", "datetime(", "guid(", "timespan(1d)", "dynamic({\"a\":[1]})", "$left", "$", "let x = ", "set a = 1",
        "| render timechart", "| fork ", "| getschema", "password=", "sig=", "AccountKey=", "ä", "€", "😀", "\u{0}", "\u{feff}", "\r", "\u{a0}", "\u{200b}",
        "\u{3000}", "\u{2028}", "\u{2029}", "\u{b}", "~~~", "~~", "h~~~", "@```", "äh'", "ß", "١", "Password='", "\\\"", "''", "\\t", ";", "&",
    ];

    /// What the lexer takes for white space, which a block never starts or ends with.
    const BLANKS: [char; 13] = ['\u{feff}', ' ', '\t', '\n', '\r', '\u{b}', '\u{c}', '\u{a0}', '\u{200b}', '\u{3000}', '\u{2028}', '\u{2029}', '\u{2000}'];

    fn random_text(rng: &mut Rng) -> String {
        let n = rng.below(40);
        let mut s = String::new();
        for _ in 0..n {
            s.push_str(PIECES[rng.below(PIECES.len())]);
        }
        s
    }

    #[test]
    fn lexing_and_blocks_never_lose_a_byte() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..6000 {
            let text = random_text(&mut rng);

            // Tokens tile the text.
            let toks = tokenize(&text);
            let mut at = 0;
            for t in &toks {
                assert_eq!(t.start, at, "round {round}: gap in {text:?}");
                assert!(t.end > t.start && text.is_char_boundary(t.end));
                at = t.end;
            }
            assert_eq!(at, text.len(), "round {round}: {text:?}");

            // Line by line gives every byte (but the line breaks, which the line-wise lexer
            // never sees) the same token kind as the whole text, and highlighting covers the
            // line's tokens in order.
            let mut whole = vec![None; text.len()];
            for t in &toks {
                whole[t.start..t.end].fill(Some(t.kind));
            }
            let mut by_line = vec![None; text.len()];
            let mut state = LexState::default();
            let mut offset = 0;
            for line in text.split('\n') {
                let mut spans = Vec::new();
                let after = highlight_line(line, state, &mut spans);
                assert!(spans.windows(2).all(|w| w[0].end <= w[1].start) && spans.last().is_none_or(|s| s.end <= line.len()));
                let mut lx = Lexer::with_state(line, state);
                for t in lx.by_ref() {
                    by_line[offset + t.start..offset + t.end].fill(Some(t.kind));
                }
                state = lx.into_state();
                assert_eq!(state, after, "round {round}: {text:?}");
                offset += line.len() + 1;
            }
            for (i, b) in text.bytes().enumerate() {
                if b != b'\n' {
                    assert_eq!(whole[i], by_line[i], "round {round}, byte {i}: {text:?}");
                }
            }

            // Blocks lie in the text in order, start and end on a token, and never start or
            // end with white space.
            let all = blocks(&text);
            for w in all.windows(2) {
                assert!(w[0].end < w[1].start, "round {round}: {text:?}");
            }
            for r in &all {
                let s = text.get(r.clone()).unwrap_or_else(|| panic!("round {round}: {r:?} in {text:?}"));
                assert!(!s.is_empty() && s.trim_start_matches(BLANKS).len() == s.len(), "round {round}: {s:?}");
                assert!(toks.iter().any(|t| t.start == r.start) && toks.iter().any(|t| t.end == r.end));
            }
            let runs = batches(&text);
            assert!(runs.iter().all(|b| all.contains(&b.sql)));
            for cursor in [0, text.len() / 3, text.len() / 2, text.len() * 2 / 3, text.len()] {
                if let Some(r) = block_at(&text, cursor) {
                    assert!(runs.iter().any(|b| b.sql == r));
                }
                assert!(run_at(&text, cursor).len() <= 1);
            }
            for r in kept_ranges(&text) {
                assert!(text.get(r).is_some());
            }
            let _ = kept_hashes(&text);

            // Masking never panics, and leaves no hidden string behind.
            let red = redact(&text);
            let _ = red.mask_error(&text);
            for t in tokenize(&red.text).iter().filter(|t| is_hidden(t, &red.text)) {
                let s = t.text(&red.text);
                assert!(s.len() == 6 && s.ends_with("'***'"), "round {round}: {s:?} in {:?} from {text:?}", red.text);
            }
            assert_eq!(red.changed(), red.text != text || toks.iter().any(|t| is_hidden(t, &text)), "round {round}: {text:?}");

            // The check's query, when there is one, ends in the getschema it added; and the
            // gate's reading of any text, its brackets paired or not, keeps inside it.
            for b in &runs {
                let block = &text[b.sql.clone()];
                if let Ok(q) = getschema_query(block) {
                    assert!(q.ends_with("\n| getschema"));
                }
                let walked = sources::walk(code::CodeBuf::new(block).code());
                let _ =
                    (walked, written_names(block), plugin_columns(block), first_table(block), block_shape(block, &shape::tests::Tables), time_filter(block));
            }
            if let Ok(a) = gate(&text) {
                assert!(runs.iter().any(|b| b.sql == a.block()), "round {round}: {text:?}");
                assert_eq!(a.written(), written_names(&text), "round {round}: {text:?}");
            }
            assert!(toks.iter().all(|t| t.kind != TokenKind::BlockComment));
        }
    }
}
