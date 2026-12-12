//! Completion in the editor (PLAN section 6, "SQL lexer" point 4): core works out what fits at
//! the caret ([`completion_context`]) and which names the schema cache holds for it
//! ([`candidates`]); they are ranked here with `ui::fuzzy` against what is typed. What the cache
//! still lacks comes back as requests, so the popup fills in when they arrive and typing never
//! waits.
//!
//! A KQL tab's text goes to core's KQL completion instead ([`kql_candidates`]), which follows
//! the columns through the query's pipes; its candidates are ranked and shown the same way.
//! After `customDimensions.` it offers the keys that the connection's results showed in a
//! `dynamic` column of that name ([`DynamicKeys`]).
//!
//! The popup opens with Ctrl+Space, and by itself after `.`, after `FROM` and `JOIN` (in KQL
//! after `|`, `join`, `lookup` and `union`), and while an identifier is typed.

mod keys;

use std::cell::RefCell;
use std::ops::Range;

pub use keys::DynamicKeys;
use kvero_core::driver::{Engine, Language};
use kvero_core::kql::KeyIndex;
use kvero_core::kql::words::AGGREGATIONS;
use kvero_core::schema::{Candidate, CandidateKind, Completions, SchemaCache, SchemaRequest, candidates, kql_candidates};
use kvero_core::sql::{CompletionCache, CompletionContext, CompletionKind, Dialect};
use kvero_ui::fuzzy;
use kvero_ui::icons::Icon;
use kvero_ui::widgets::editor::{CompletionHeader, CompletionItem};

/// Items shown at most.
const MAX_ITEMS: usize = 200;

/// What the popup offers at a caret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    pub items: Vec<CompletionItem>,
    /// Levels of the schema to load; asked again when they arrive.
    pub missing: Vec<SchemaRequest>,
    /// The caret is somewhere completion has nothing for (a string, a comment, an alias).
    pub nothing_here: bool,
    /// What is typed of the name.
    pub prefix: String,
    /// The bytes a chosen item replaces: the whole name at the caret, from its start or opening
    /// quote to its end or closing quote (the item brings its own quotes), so that completing
    /// inside a name leaves none of it behind.
    pub replace: Range<usize>,
    /// The table whose columns are offered after `alias.`, named once over them.
    pub header: Option<CompletionHeader>,
    /// After `X.` on a KQL `dynamic` column: the column (and keys) whose keys are wanted, to say
    /// why none are offered.
    pub keys_of: Option<String>,
}

/// The icon of a candidate's kind; none for a keyword, a database or a schema.
fn icon(kind: CandidateKind) -> Option<Icon> {
    match kind {
        CandidateKind::Table | CandidateKind::Alias => Some(Icon::Table),
        CandidateKind::View => Some(Icon::View),
        CandidateKind::Column => Some(Icon::Column),
        CandidateKind::Function => Some(Icon::Function),
        CandidateKind::Database
        | CandidateKind::Schema
        | CandidateKind::Keyword
        | CandidateKind::Operator
        | CandidateKind::Builtin
        | CandidateKind::Let
        | CandidateKind::Key => None,
    }
}

/// The popup's right-hand note for a candidate: what it is and what it belongs to, a column by
/// its table and type. Under a header that names the table (`header`), a column of it says only
/// its type.
fn detail(c: &Candidate, header: Option<&str>) -> String {
    let what = match c.kind {
        CandidateKind::Database => "database",
        CandidateKind::Schema => "schema",
        CandidateKind::Table => "table",
        CandidateKind::View => "view",
        CandidateKind::Alias => "alias",
        CandidateKind::Keyword => "keyword",
        CandidateKind::Function => "function",
        CandidateKind::Operator => "operator",
        CandidateKind::Builtin if AGGREGATIONS.contains(&c.label.as_str()) => "aggregation",
        CandidateKind::Builtin => "function",
        CandidateKind::Let => "let",
        CandidateKind::Key => "key",
        CandidateKind::Column => match (c.of.as_deref(), c.ty.as_deref()) {
            (Some(of), Some(ty)) if Some(of) == header => return ty.to_string(),
            (Some(of), Some(ty)) => return format!("{of} · {ty}"),
            (_, Some(ty)) => return ty.to_string(),
            (Some(of), None) => return of.to_string(),
            (None, None) => "column",
        },
    };
    match (&c.of, c.kind) {
        (Some(of), CandidateKind::Table | CandidateKind::View | CandidateKind::Alias | CandidateKind::Key) => format!("{what} · {of}"),
        _ => what.to_string(),
    }
}

thread_local! {
    /// The statement starts earlier completions passed (core's [`CompletionCache`]), so the next
    /// keystroke lexes from the start of the statement it is in. Completion runs on the window's
    /// thread; a tab switch or another dialect only means the starts no longer fit and are found
    /// again.
    static CACHE: RefCell<CompletionCache> = RefCell::default();
}

/// The completion context at `caret`, lexed from the start of the statement around it when an
/// earlier completion found that start.
fn context_at(dialect: Dialect, text: &str, caret: usize) -> CompletionContext {
    CACHE.with(|c| c.borrow_mut().context(dialect, text, caret))
}

/// The indexes of `found`'s items to show, best first: in their order while nothing is typed,
/// else ranked against `prefix`.
fn ranked(found: &Completions, prefix: &str) -> Vec<usize> {
    if prefix.is_empty() {
        (0..found.items.len().min(MAX_ITEMS)).collect()
    } else {
        fuzzy::rank(prefix, found.items.iter().map(|c| c.label.as_str()), MAX_ITEMS).into_iter().map(|(i, _)| i).collect()
    }
}

/// A candidate as the popup shows it.
fn item(c: &Candidate, header: Option<&str>) -> CompletionItem {
    let item = CompletionItem::new(&c.label, &detail(c, header)).with_insert(&c.insert);
    // A primary key's column shows the key, as in the tree.
    match if c.primary { Some(Icon::Key) } else { icon(c.kind) } {
        Some(i) => item.with_icon(i),
        None => item,
    }
}

/// The candidates at byte `caret` of `text`, ranked for what is typed; in KQL after `X.` the
/// keys `keys` has of the `dynamic` column `X`.
pub fn offer(dialect: Engine, text: &str, caret: usize, cache: &SchemaCache, keys: &KeyIndex) -> Offer {
    let Some(sql_dialect) = dialect.sql_dialect() else { return kql_offer(text, caret, cache, keys) };
    let ctx = context_at(sql_dialect, text, caret);
    if ctx.kind == CompletionKind::None {
        return Offer { nothing_here: true, ..Offer::default() };
    }
    let found = candidates(&ctx, cache);
    let ranked = ranked(&found, &ctx.prefix);
    // After `alias.` every item is a column of one table: it is named once over them, and each
    // keeps only its type.
    let header = match &ctx.kind {
        CompletionKind::Member { qualifier } if !found.items.is_empty() && found.items.iter().all(|c| c.kind == CandidateKind::Column) => {
            let q = qualifier.last().map_or("", String::as_str);
            let t = ctx
                .tables
                .iter()
                .find(|t| t.alias.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(q)))
                .or_else(|| ctx.tables.iter().find(|t| t.table().eq_ignore_ascii_case(q)));
            let (title, note) = match t {
                Some(t) => (t.table().to_string(), t.alias.as_ref().map_or(String::new(), |a| format!("as {a}"))),
                None => (q.to_string(), String::new()),
            };
            let n = found.items.len();
            Some((CompletionHeader { icon: Icon::Table, title, note, count: format!("{n} column{}", if n == 1 { "" } else { "s" }) }, q))
        }
        _ => None,
    };
    let items = ranked.into_iter().map(|i| item(&found.items[i], header.as_ref().map(|(_, q)| *q))).collect();
    let replace = ctx.replace.start.min(caret)..ctx.replace.end.max(caret);
    Offer { items, missing: found.missing, nothing_here: false, prefix: ctx.prefix, replace, header: header.map(|(h, _)| h), keys_of: None }
}

/// The KQL candidates at byte `caret` of `text`, ranked for what is typed.
fn kql_offer(text: &str, caret: usize, cache: &SchemaCache, keys: &KeyIndex) -> Offer {
    let at = kql_candidates(text, caret, cache, keys);
    if at.nothing_here {
        return Offer { nothing_here: true, missing: at.found.missing, ..Offer::default() };
    }
    let items = ranked(&at.found, &at.prefix).into_iter().map(|i| item(&at.found.items[i], None)).collect();
    let replace = at.replace.start.min(caret)..at.replace.end.max(caret);
    Offer { items, missing: at.found.missing, nothing_here: false, prefix: at.prefix, replace, header: None, keys_of: at.keys_of }
}

/// Whether typing `typed` just now, leaving `before` in front of the caret, opens the popup by
/// itself: after `.`, after the space following `FROM` or `JOIN` (in KQL `|`, `join`, `lookup`
/// or `union`), and in an identifier.
pub fn opens_by_itself(dialect: Engine, before: &str, typed: &str) -> bool {
    let Some(ch) = typed.chars().last() else { return false };
    if typed.chars().count() != 1 {
        // A paste or an input method's commit: not typing.
        return false;
    }
    if ch == '.' {
        return true;
    }
    if ch == ' ' {
        let rest = before.strip_suffix(' ').unwrap_or(before);
        let word: String = rest.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
        let ends_word = rest.len() == word.len() || !rest[..rest.len() - word.len()].ends_with(['.', '@', '#', '$', '-']);
        if dialect.language() == Language::Kql {
            // KQL's words keep their case: `Join` is a name.
            return rest.ends_with('|') || (ends_word && matches!(word.as_str(), "join" | "lookup" | "union"));
        }
        return ends_word && (word.eq_ignore_ascii_case("from") || word.eq_ignore_ascii_case("join"));
    }
    // In a name: the word before the caret starts with a letter (not a number).
    let word_start = before.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let first = before[word_start.len()..].chars().next();
    (ch.is_alphanumeric() || ch == '_') && first.is_some_and(|c| c.is_alphabetic() || c == '_')
}

/// Whether an offer made by itself is not worth showing: nothing, or only the word as typed.
pub fn not_worth_showing(o: &Offer) -> bool {
    match o.items.as_slice() {
        [] => true,
        [only] => only.label.eq_ignore_ascii_case(&o.prefix),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::ColumnKind;
    use kvero_core::schema::{Arrival, ColumnInfo, KeyKind, SchemaPart, SchemaPath, TableInfo, TableKind};

    fn at(cache: &SchemaCache, marked: &str) -> Offer {
        let caret = marked.find('|').unwrap();
        offer(cache.engine(), &marked.replacen('|', "", 1), caret, cache, &KeyIndex::default())
    }

    #[test]
    fn ranks_quotes_and_asks() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        let public = SchemaPath::new(None, Some("public"));
        let o = at(&cache, "select * from |");
        assert!(o.items.is_empty() && !o.missing.is_empty());
        let tables = SchemaPart::Tables(vec![TableInfo::new("orders", TableKind::Table), TableInfo::new("OrderLines", TableKind::Table)]);
        assert_eq!(cache.apply(&SchemaRequest::Tables { path: public.clone() }, tables), Arrival::Taken);
        let o = at(&cache, "select * from ordl|");
        assert_eq!(o.items[0].label, "OrderLines");
        assert_eq!(o.items[0].insert, "\"OrderLines\"", "mixed case needs quotes in PostgreSQL");
        assert_eq!(o.items[0].detail, "table · public");
        let o = at(&cache, "select * from or|");
        assert_eq!(o.items.iter().find(|i| i.label == "orders").unwrap().insert, "orders", "no quotes where none are needed");
        // An alias's columns.
        let col =
            |n: &str| ColumnInfo { name: n.into(), type_name: "int".into(), kind: ColumnKind::Integer, nullable: true, key: KeyKind::None, description: None };
        let orders = SchemaRequest::Columns { path: public.clone(), table: "orders".into() };
        let columns = SchemaPart::Columns(vec![col("id"), col("customer_id")]);
        assert_eq!(cache.apply(&orders, columns), Arrival::Taken);
        let o = at(&cache, "select o.cu| from orders o");
        assert_eq!(o.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["customer_id"]);
        // The table is named once over its columns, each with only its type.
        assert_eq!(o.items[0].detail, "int");
        let h = o.header.as_ref().expect("a header");
        assert_eq!((h.title.as_str(), h.note.as_str()), ("orders", "as o"));
        assert!(at(&cache, "select 'x|'").nothing_here);
    }

    /// A name typed after an opening quote completes, and the item replaces the quote too. With
    /// no closing quote, the item replaces up to the caret: the lines after it stay. Inside a
    /// quoted name it replaces the whole name, the closing quote too (bug B73).
    #[test]
    fn after_an_opening_quote() {
        for (d, open, close) in [(Engine::Postgres, '"', '"'), (Engine::Sqlite, '"', '"'), (Engine::Mssql, '[', ']'), (Engine::Mysql, '`', '`')] {
            let mut cache = SchemaCache::new(d);
            let path = cache.default_path();
            let req = SchemaRequest::Tables { path: path.clone() };
            let tables = SchemaPart::Tables(vec![TableInfo::new("Order Lines", TableKind::Table), TableInfo::new("x", TableKind::Table)]);
            assert_eq!(cache.apply(&req, tables), Arrival::Taken);
            let start = "select * from ".len();
            for text in [format!("select * from {open}Ord|"), format!("select * from {open}Ord|\nwhere 1 = 1")] {
                let o = at(&cache, &text);
                assert!(!o.nothing_here, "{d:?}: {text}");
                assert_eq!(o.items.first().map(|i| i.label.as_str()), Some("Order Lines"), "{d:?}: {text}: {o:?}");
                assert_eq!(o.replace, start..text.find('|').unwrap(), "{d:?}: {text}");
                assert_eq!(o.prefix, "Ord");
            }
            let text = format!("select * from {open}Ord|er Lines{close} where 1 = 1");
            let o = at(&cache, &text);
            assert_eq!(o.replace, start..start + "_Order Lines_".len(), "{d:?}: {text}");
            assert!(opens_by_itself(d, &format!("select * from {open}O"), "O"));
        }
    }

    /// L21: once a completion has passed the start of the caret's statement, the next one
    /// lexes from there, and gives what lexing the whole text gives, also after edits before the
    /// statement, on its line, or in another dialect.
    #[test]
    fn completion_lexes_from_the_statement_start() {
        use kvero_core::sql::completion_context;
        let base = "select 1;\nselect 2 from a;\nselect * from ";
        let steps = [
            (Dialect::Postgres, base.to_string()),
            (Dialect::Postgres, format!("{base}o")),
            (Dialect::Postgres, format!("{base}or")),
            // A quote before the statement makes the rest one string.
            (Dialect::Postgres, base.replacen("select 2", "select '2", 1) + "or"),
            (Dialect::Postgres, format!("{base}or")),
            // A statement ends on the caret's line, and another starts after it.
            (Dialect::Postgres, format!("{base}or; select * from x where ")),
            (Dialect::Postgres, "select 1;\nselect * from ".to_string()),
            (Dialect::Mysql, format!("DELIMITER //\n{base}")),
            (Dialect::Mysql, format!("DELIMITER //\n{base}x//\nselect ")),
        ];
        for (d, text) in &steps {
            for caret in [text.len(), text.len() - 3, text.len() / 2, 9, 0] {
                assert_eq!(context_at(*d, text, caret), completion_context(*d, text, caret), "{d:?} caret {caret}: {text:?}");
            }
        }
        // In a long script the next keystroke lexes only from the last statement's start.
        let text = format!("{}select * from ", "select 1 from t;\n".repeat(10_000));
        let start = text.len() - "\nselect * from ".len();
        context_at(Dialect::Postgres, &text, text.len());
        let typed = format!("{text}o");
        let from = CACHE.with(|c| c.borrow_mut().lexes_from(Dialect::Postgres, &typed, typed.len()));
        assert_eq!(from, start);
        assert_eq!(context_at(Dialect::Postgres, &typed, typed.len()), completion_context(Dialect::Postgres, &typed, typed.len()));
    }

    #[test]
    fn when_it_opens_by_itself() {
        let pg = Engine::Postgres;
        assert!(opens_by_itself(pg, "select o.", "."));
        assert!(opens_by_itself(pg, "select * from ", " "));
        assert!(opens_by_itself(pg, "SELECT * FROM a JOIN ", " "));
        assert!(!opens_by_itself(pg, "select * from a ", " "));
        assert!(!opens_by_itself(pg, "select fromage ", " "));
        assert!(opens_by_itself(pg, "select cu", "u"));
        assert!(!opens_by_itself(pg, "select 1 ", " "));
        assert!(!opens_by_itself(pg, "select 12", "2"), "a number is no name");
        assert!(opens_by_itself(pg, "select t1", "1"));
        assert!(!opens_by_itself(pg, "select abc", "abc"), "a paste");
        assert!(!opens_by_itself(pg, "select 1 | ", " "));
        let kql = Engine::AzureLogs;
        assert!(opens_by_itself(kql, "AppRequests | ", " "));
        assert!(opens_by_itself(kql, "AppRequests\n| ", " "));
        assert!(opens_by_itself(kql, "AppRequests | join ", " "));
        assert!(opens_by_itself(kql, "union ", " "));
        assert!(opens_by_itself(kql, "T | lookup ", " "));
        assert!(!opens_by_itself(kql, "T | Join ", " "), "KQL keeps the case of its words");
        assert!(!opens_by_itself(kql, "T | where from ", " "));
        assert!(!opens_by_itself(kql, "T | where x ", " "));
        assert!(opens_by_itself(kql, "T | project-a", "a"));
        assert!(opens_by_itself(kql, "T | project ['N", "N"));
        let o = Offer { items: vec![CompletionItem::new("SELECT", "keyword")], prefix: "select".into(), ..Offer::default() };
        assert!(not_worth_showing(&o));
    }
}
