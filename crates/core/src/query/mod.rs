//! The passes over a query tab's text that both of Kvero's languages have, each routed by
//! [`Engine::sql_dialect`] to [`crate::sql`] in that dialect, or to [`crate::kql`] where the
//! engine has none: what "run all" runs and what Ctrl+Enter runs, where a result's statement
//! stands in the text after it ran ([`find_statement`]), the highlighting of a line,
//! masking secrets before the history, the hashes the history keeps a run's texts by, and
//! protect's question. Whatever holds a connection's engine and a text of the user's comes here,
//! so a KQL text never falls into a SQL pass. The passes only SQL has (completion, the MCP
//! statement check, a driver cutting its own SQL) ask `sql_dialect()` where they are called, and
//! say what KQL gets instead.
//!
//! Besides this file:
//!
//! - `statements`: what a text reads and changes, as the questions around a run ask it: whether
//!   it only reads ([`is_plain_read`]) or only begins a transaction or rolls one back
//!   ([`begins_or_rolls_back`]), its `DELETE`s and `UPDATE`s without a `WHERE` ([`unfiltered`]),
//!   the table that names its result ([`first_table`]), what the safety question says it runs
//!   ([`outline`]), what it leaves in the session and the schema ([`changes_session`],
//!   [`changes_schema`], [`may_drop_tables`]), and the statements of a batch that each made a
//!   result ([`statements_if_all_read`]).
//! - `kept`: what of a tab's text the history holds ([`Kept`]), which the close of an untitled
//!   tab asks.
//!
//! Here too is what "a character that does not show" means (`invisible`), and how such a text is
//! shown so that nothing in it hides or acts ([`visible`], [`visible_text`]).
//!
//! A SQL statement's chart hint, which reads its comments, is [`crate::result::chart::Render`]'s.

use std::borrow::Cow;
use std::ops::Range;

use crate::driver::Engine;
use crate::sql::{Batch, Redacted, Span};
use crate::{kql, sql};

mod kept;
pub mod refine;
mod statements;

pub use crate::sql::Unfiltered;
pub use kept::Kept;
pub use statements::{
    Outline, begins_or_rolls_back, changes_schema, changes_session, first_table, is_plain_read, may_drop_tables, outline, statements_if_all_read, unfiltered,
};

/// What "run all" (or a selection) runs, in order: SQL's statements, or for SQL Server what
/// lies between `GO` lines ([`sql::batches`]); KQL's blocks, each sent whole, the server taking
/// a block's `;`-separated statements itself ([`kql::batches`]).
pub fn batches(engine: Engine, text: &str) -> Vec<Batch> {
    match engine.sql_dialect() {
        Some(dialect) => sql::batches(dialect, text),
        None => kql::batches(text),
    }
}

/// What Ctrl+Enter runs for a cursor at byte `cursor`: the statement under it with what the
/// mysql client does before it ([`sql::run_at`]), or the KQL block under it ([`kql::run_at`]).
/// Empty when the text holds nothing to run.
pub fn run_at(engine: Engine, text: &str, cursor: usize) -> Vec<Batch> {
    match engine.sql_dialect() {
        Some(dialect) => sql::run_at(dialect, text, cursor),
        None => kql::run_at(text, cursor),
    }
}

/// The range Ctrl+Enter marks and runs for a cursor at byte `cursor` ([`run_at`]'s last).
pub fn statement_at(engine: Engine, text: &str, cursor: usize) -> Option<Range<usize>> {
    match engine.sql_dialect() {
        Some(dialect) => sql::statement_at(dialect, text, cursor),
        None => kql::block_at(text, cursor),
    }
}

/// Where `sql`, the statement or batch a run's result came from, stands in `text` as one of the
/// text's own: a batch "run all" sends, a statement as Ctrl+Enter runs it (in SQL Server with
/// its `;`), or a statement of a SQL Server batch, which a result the app tells apart came from.
/// Each without the blanks around it, as a result keeps its SQL. `near`, where the result came
/// from, decides where it stands more than once. None where it stands so nowhere (it changed
/// since, or stands inside a string or a comment only, as when pasted into a literal), or more
/// than once and not at `near`.
pub fn find_statement(engine: Engine, text: &str, sql: &str, near: Option<Range<usize>>) -> Option<Range<usize>> {
    let places: Vec<Range<usize>> = match engine.sql_dialect() {
        Some(dialect) => {
            let script = sql::Script::new(dialect, text);
            let batches = sql::batches_of(&script).into_iter().filter(|b| b.command.is_none()).map(|b| b.sql);
            let statements = script.statements().flat_map(|s| [s.range(), s.range().start..s.reach()]);
            batches.chain(statements).collect()
        }
        None => kql::batches(text).into_iter().map(|b| b.sql).collect(),
    };
    let trimmed = |r: Range<usize>| {
        let s = text.get(r.clone()).unwrap_or("");
        let start = r.start + (s.len() - s.trim_start().len());
        start..(r.start + s.trim_end().len()).max(start)
    };
    let mut places: Vec<Range<usize>> = places.into_iter().map(trimmed).filter(|r| text.get(r.clone()) == Some(sql)).collect();
    places.sort_by_key(|r| (r.start, r.end));
    places.dedup();
    match places.as_slice() {
        [one] => Some(one.clone()),
        many => near.filter(|n| many.contains(n)),
    }
}

/// Where the editor's lexer stands at the end of a line, in the tab's language: what the next
/// line is lexed from. SQL's lexer carries comments, strings, dollar quotes and the MySQL
/// delimiter from line to line ([`sql::LexState`]), KQL's only its multi-line strings
/// ([`kql::LexState`]). Two equal states lex what follows identically, which is what lets the
/// editor stop relexing at the first line that ends as it did before an edit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LineState {
    Sql(sql::LexState),
    Kql(kql::LexState),
}

impl LineState {
    /// The state a text of `engine`'s starts in.
    pub fn start(engine: Engine) -> LineState {
        match engine.sql_dialect() {
            Some(_) => LineState::Sql(sql::LexState::default()),
            None => LineState::Kql(kql::LexState::default()),
        }
    }
}

/// Lexes one line of editor text (without its line break) from `state`, appending its spans to
/// `out`, and returns the state at its end. A state of the other language than `engine`'s, which
/// only a tab whose engine changed under it could hand over, lexes the line from the start.
pub fn highlight_line(engine: Engine, line: &str, state: LineState, out: &mut Vec<Span>) -> LineState {
    match (engine.sql_dialect(), state) {
        (Some(dialect), LineState::Sql(state)) => LineState::Sql(sql::highlight_line(dialect, line, state, out)),
        (None, LineState::Kql(state)) => LineState::Kql(kql::highlight_line(line, state, out)),
        _ => highlight_line(engine, line, LineState::start(engine), out),
    }
}

/// `text` with its secrets masked before it is kept (the history, a log): SQL's passwords and
/// keys ([`sql::redact`]), KQL's hidden strings and the keys in its strings ([`kql::redact`]).
/// [`Redacted::mask_error`] masks the same in an error kept beside it.
pub fn redact(engine: Engine, text: &str) -> Redacted {
    match engine.sql_dialect() {
        Some(dialect) => sql::redact(dialect, text),
        None => kql::redact(text),
    }
}

/// The hashes of the texts a run of `text` keeps in the history: the whole of it and each of
/// the parts the language cuts it into ([`sql::kept_hashes`], [`kql::kept_hashes`]).
pub fn kept_hashes(engine: Engine, text: &str) -> Vec<u64> {
    match engine.sql_dialect() {
        Some(dialect) => sql::kept_hashes(dialect, text),
        None => kql::kept_hashes(text),
    }
}

/// Whether `text` holds characters a server may read as a line break where a lexer does not, or
/// that have no business in a query from an MCP client: control characters other than tab and
/// line feed, a carriage return not followed by a line feed (PostgreSQL and Kusto end a line
/// comment there), and the Unicode line and paragraph separators. Shared by SQL's MCP check and
/// KQL's gate so neither language lets a text through that the server could read otherwise.
///
/// Also the characters that change how the text looks without being seen: bidi overrides and
/// isolates, which reorder what the request card shows, and zero-width and other invisible
/// format characters. The user approves what the card shows, so it has to be what runs.
pub(crate) fn unclear_characters(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let bad = match c {
            '\t' | '\n' => false,
            '\r' => chars.peek() != Some(&'\n'),
            '\u{85}' | '\u{2028}' | '\u{2029}' => true,
            c if invisible(c) => true,
            c => c.is_control(),
        };
        if bad {
            return true;
        }
    }
    false
}

/// Characters that do not show as what they are: all of Unicode's format characters (category
/// Cf, as of Unicode 15.1: soft hyphen, the Arabic number signs and letter mark, zero-width
/// space and joiners, the directional marks, embeddings, overrides and isolates, the invisible
/// operators, the byte order mark, the interlinear annotation marks, the Egyptian, Brahmi,
/// shorthand and musical format controls, and the tag characters); others that show nothing
/// (the combining grapheme joiner, the Hangul fillers, the Khmer inherent vowels, the
/// variation selectors, the blank braille pattern); and the spaces other than the plain one,
/// which a server does not read as a space.
pub(crate) fn invisible(c: char) -> bool {
    matches!(c,
        // Cf
        '\u{AD}' | '\u{600}'..='\u{605}' | '\u{61C}' | '\u{6DD}' | '\u{70F}' | '\u{890}'..='\u{891}' | '\u{8E2}'
        | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}'
        // Blank, though not Cf
        | '\u{34F}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{2800}' | '\u{3164}' | '\u{FFA0}'
        | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}'
        // Spaces other than U+0020
        | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}')
}

/// `text` on one line, each character of it that would hide or do something instead of showing
/// spelled out (`\n`, `\u{1b}`, `\u{202e}`): control characters, which a terminal obeys, the line
/// and paragraph separators, and all that is `invisible`, the odd spaces among it. For a name
/// or a program's arguments from a file, in a question the user answers by what it shows.
///
/// A backslash stays as it is: a reader who has to tell a spelled-out character from one typed
/// that way needs the text's own backslashes doubled, as a script's command line has them.
pub fn visible(text: &str) -> Cow<'_, str> {
    spelled_out(text, |_, _| false)
}

/// [`visible`] for prose of several lines, such as a server's message: its line breaks and tabs
/// stay, and so do the spaces of other widths, which French and Japanese are written with and
/// which show as the gap they are.
pub fn visible_text(text: &str) -> Cow<'_, str> {
    spelled_out(text, |c, next| match c {
        '\n' | '\t' => true,
        '\r' => next == Some('\n'),
        '\u{2028}' | '\u{2029}' => false,
        c => c.is_whitespace() && !c.is_control(),
    })
}

/// `text` with the characters that do not show spelled out, but for those `keep` leaves, which
/// is asked with the character after each.
fn spelled_out(text: &str, keep: impl Fn(char, Option<char>) -> bool) -> Cow<'_, str> {
    let hides = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || invisible(c);
    if !text.contains(hides) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if hides(c) && !keep(c, chars.peek().copied()) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A SQL engine gets SQL's answer in its dialect unchanged; Azure Monitor Logs gets KQL's,
    /// never SQL's.
    #[test]
    fn each_language_goes_its_own_way() {
        let text = "SELECT 1;\nSELECT 2";
        for d in sql::Dialect::ALL {
            let e = d.engine();
            assert_eq!(batches(e, text), sql::batches(d, text), "{e:?}");
            assert_eq!(run_at(e, text, 3), sql::run_at(d, text, 3), "{e:?}");
            assert_eq!(statement_at(e, text, 12), sql::statement_at(d, text, 12), "{e:?}");
            assert_eq!(kept_hashes(e, text), sql::kept_hashes(d, text), "{e:?}");
            assert_eq!(redact(e, text).text, sql::redact(d, text).text, "{e:?}");
            assert_eq!(is_plain_read(e, "DELETE FROM t"), sql::is_plain_read(d, "DELETE FROM t"), "{e:?}");
            let (mut ours, mut theirs) = (Vec::new(), Vec::new());
            assert_eq!(
                highlight_line(e, "SELECT /* open", LineState::start(e), &mut ours),
                LineState::Sql(sql::highlight_line(d, "SELECT /* open", sql::LexState::default(), &mut theirs))
            );
            assert_eq!(ours, theirs, "{e:?}");
        }
        let kql = "AppRequests\n| take 5\n\nAppTraces | count";
        let e = Engine::AzureLogs;
        assert_eq!(batches(e, kql), kql::batches(kql));
        assert_eq!(run_at(e, kql, 3), kql::run_at(kql, 3));
        assert_eq!(statement_at(e, kql, 30), kql::block_at(kql, 30));
        assert_eq!(kept_hashes(e, kql), kql::kept_hashes(kql));
        assert_eq!(redact(e, kql).text, kql::redact(kql).text);
        assert!(is_plain_read(e, ".drop table T"), "protect has nothing to ask of KQL");
        let (mut ours, mut theirs) = (Vec::new(), Vec::new());
        assert_eq!(
            highlight_line(e, "T | where x == ```a", LineState::start(e), &mut ours),
            LineState::Kql(kql::highlight_line("T | where x == ```a", kql::LexState::default(), &mut theirs))
        );
        assert_eq!(ours, theirs);
    }

    /// A result's statement is found among the text's own statements and batches, by its text,
    /// where it ran when it stands there more than once; never inside a string or a comment,
    /// where its text was found when it was looked for as text.
    #[test]
    fn a_results_statement_is_found_among_the_texts_own() {
        let pg = Engine::Postgres;
        let text = "select 1;\nselect region, n from a;\nselect 1;";
        assert_eq!(find_statement(pg, text, "select region, n from a", None), Some(10..33));
        assert_eq!(find_statement(pg, text, "select 1", None), None, "twice, and no place to tell");
        assert_eq!(find_statement(pg, text, "select 1", Some(35..43)), Some(35..43));
        assert_eq!(find_statement(pg, text, "select 1", Some(36..44)), None, "not where it stands");
        let pasted = "insert into q values ('select region, n from a');";
        assert_eq!(find_statement(pg, pasted, "select region, n from a", None), None);
        assert_eq!(find_statement(pg, "/* select 1 */ select 2", "select 1", None), None);
        // SQL Server: a batch, a statement of it, and one as Ctrl+Enter runs it.
        let ms = Engine::Mssql;
        let text = "SELECT a FROM t;\nSELECT b FROM u\nGO\nSELECT c";
        assert_eq!(find_statement(ms, text, "SELECT a FROM t;\nSELECT b FROM u", None), Some(0..32));
        assert_eq!(find_statement(ms, text, "SELECT a FROM t", None), Some(0..15));
        assert_eq!(find_statement(ms, text, "SELECT a FROM t;", None), Some(0..16));
        assert_eq!(find_statement(ms, text, "SELECT b", None), None, "a statement's start is no statement");
        // A batch without the blank lines before its `GO`.
        let text = "SELECT a FROM t\n\n  \nGO\nSELECT a FROM t\n";
        assert_eq!(find_statement(ms, text, "SELECT a FROM t", Some(23..38)), Some(23..38));
    }

    /// What would act on a terminal, turn the text around or not show at all is spelled out, on
    /// one line for a name. A message keeps its line breaks, tabs and wide or unbreakable
    /// spaces, but no lone carriage return, which would write over the line before it.
    #[test]
    fn what_does_not_show_is_spelled_out() {
        for (text, name, message) in [
            ("ERP Zürich 東京 \\n", "ERP Zürich 東京 \\n", "ERP Zürich 東京 \\n"),
            ("\x1b[2Ja\x07\x7f\0", "\\u{1b}[2Ja\\u{7}\\u{7f}\\u{0}", "\\u{1b}[2Ja\\u{7}\\u{7f}\\u{0}"),
            ("a\u{9b}31m\u{85}b", "a\\u{9b}31m\\u{85}b", "a\\u{9b}31m\\u{85}b"),
            ("vpn\u{202e}pu\u{2066}\u{200b}", "vpn\\u{202e}pu\\u{2066}\\u{200b}", "vpn\\u{202e}pu\\u{2066}\\u{200b}"),
            ("a\n\tb\r\nc\rd", "a\\n\\tb\\r\\nc\\rd", "a\n\tb\r\nc\\rd"),
            ("a\u{2028}b\u{2029}", "a\\u{2028}b\\u{2029}", "a\\u{2028}b\\u{2029}"),
            ("«\u{a0}t\u{202f}»\u{3000}", "«\\u{a0}t\\u{202f}»\\u{3000}", "«\u{a0}t\u{202f}»\u{3000}"),
        ] {
            assert_eq!(visible(text), name, "{text:?}");
            assert_eq!(visible_text(text), message, "{text:?}");
            assert_eq!(visible(&visible(text)), name, "shown twice is shown once: {text:?}");
        }
        assert!(matches!(visible("a plain name"), Cow::Borrowed(_)));
    }

    /// A state of the other language lexes the line from the start of the engine's own.
    #[test]
    fn a_state_of_the_other_language_starts_over() {
        let sql_open = highlight_line(Engine::Postgres, "SELECT /* open", LineState::start(Engine::Postgres), &mut Vec::new());
        let (mut ours, mut fresh) = (Vec::new(), Vec::new());
        let after = highlight_line(Engine::AzureLogs, "T // c */", sql_open, &mut ours);
        assert_eq!(after, highlight_line(Engine::AzureLogs, "T // c */", LineState::start(Engine::AzureLogs), &mut fresh));
        assert_eq!(ours, fresh);
    }
}
