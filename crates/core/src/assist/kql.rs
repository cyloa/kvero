//! The MCP side of KQL (Azure Monitor Logs, PLAN-APPINSIGHTS section 9), in one place: the
//! gate a text of the client's goes through ([`crate::kql::gate`]) with each refusal in the
//! client's words, the check of the tables it reads against the target's metadata, what the
//! schema cache loads for it first, and which of its answer's column names and types may go
//! to the client.

use std::collections::HashSet;

use super::check::Purpose;
use super::{ColumnShape, Ident, refusal};
use crate::driver::Column;
use crate::kql::{self, TableColumns};
use crate::schema::{Lookup, SchemaCache, SchemaRequest, TableInfo, TableKind};

/// The client's KQL `sql` as `run`, `propose` and `check_sql` take it (PLAN-APPINSIGHTS section
/// 9), each as a run (`check_sql` sends the block with `getschema` after it, and a proposal is
/// one the client could run): what [`kql::gate`] lets through, with what it read of the text
/// ([`kql::Analysis`]: its one block, the names it reads tables by, the names it writes), each
/// refusal in the client's words. The check of its tables ([`kql_tables`]) and what is loaded
/// for it ([`kql_loads`]) read on from that reading. `explain` is refused whatever the text:
/// Azure Monitor Logs has no plan API.
pub fn check_kql(sql: &str, purpose: Purpose) -> Result<kql::Analysis, &'static str> {
    if purpose == Purpose::Explain {
        return Err(refusal::NO_PLANS);
    }
    kql::gate(sql).map_err(kql_refusal)
}

/// What the client is told for each of the gate's refusals.
fn kql_refusal(why: kql::Refusal) -> &'static str {
    use kql::Refusal as R;
    match why {
        R::TooLong => refusal::KQL_TOO_LONG,
        R::Characters => refusal::CONTROL_CHARACTERS,
        R::Empty => refusal::KQL_EMPTY,
        R::Blocks => refusal::KQL_BLOCKS,
        R::OpenString => refusal::KQL_OPEN_STRING,
        R::Brackets => refusal::KQL_BRACKETS,
        R::Literal => refusal::KQL_LITERAL,
        R::Name => refusal::KQL_NAME,
        R::Management => refusal::KQL_MANAGEMENT,
        R::ExternalData => refusal::KQL_EXTERNAL_DATA,
        R::OtherResource => refusal::KQL_OTHER_RESOURCES,
        R::Plugin => refusal::KQL_PLUGIN,
        R::Function => refusal::KQL_FUNCTION,
        R::Wildcard => refusal::KQL_WILDCARD,
        R::Batch => refusal::KQL_BATCH,
        R::ForkOrFacet => refusal::KQL_FORK,
        R::Unclear => refusal::KQL_UNCLEAR,
        R::Operator => refusal::KQL_OPERATOR,
    }
}

/// Whether every name the client's KQL reads a table by is a table of the target, as `tables`
/// has the target's metadata ([`super::shape::LoadedTables`]): `Ok(true)` when all of them are,
/// `Ok(false)` while one is still to be loaded ([`super::shape::kql_loads`] says what), and
/// [`refusal::KQL_NOT_A_TABLE`] for a name the metadata has as a function or does not have.
/// `read` is the text as the gate took it ([`check_kql`]); there is none of a text it refuses.
/// The text alone cannot tell a table from a saved function called by its bare name (`PivotF |
/// count`), whose code the check cannot see (PLAN-APPINSIGHTS section 9). Nor can it tell a
/// column from a saved function without parameters where a value goes (`where Secret ==
/// ScalarF`), so a text that writes the name of one of the target's functions anywhere
/// ([`kql::Analysis::written`]) is refused with [`refusal::KQL_FUNCTION_NAME`], once the
/// catalog has them (`Ok(false)` until then); and one with a bracketed name the check cannot
/// read for certain, if the target has any. Not part of [`super::check::check`], which the
/// engine runs on the text alone before it sends a run.
pub fn kql_tables(read: &kql::Analysis, tables: &dyn kql::Catalog) -> Result<bool, &'static str> {
    let mut all = true;
    for name in read.sources() {
        match tables.columns(name) {
            kql::TableColumns::Known(cols) if !cols.is_empty() => {}
            kql::TableColumns::Pending => all = false,
            _ => return Err(refusal::KQL_NOT_A_TABLE),
        }
    }
    match tables.function_names() {
        None => all = false,
        Some(functions) if !functions.is_empty() => {
            // A set: a workspace can have thousands of functions, and a text thousands of names.
            let functions: std::collections::HashSet<&str> = functions.iter().map(String::as_str).collect();
            if read.written().iter().any(|n| !n.exact || functions.contains(n.text.as_str())) {
                return Err(refusal::KQL_FUNCTION_NAME);
            }
        }
        Some(_) => {}
    }
    Ok(all)
}

/// The column names a KQL result may give the client (PLAN-APPINSIGHTS section 9), read once
/// per answer. A KQL query can name columns after values of the data (`evaluate pivot()`,
/// `bag_unpack()`, or a saved function that uses one, which the text does not show), and
/// `getschema` and a run's result would hand them on. So, behind the check's refusal of such
/// plugins, a name goes to the client only when it is one of the target's columns as far as
/// the schema cache holds them, a name the client's text writes (as [`ClientNames`] reads it),
/// or one completion's shape following predicts for the text ([`crate::kql::block_shape`],
/// which agrees with Kusto on the 315 pipelines of PLAN-APPINSIGHTS section 13), or one an
/// allowed plugin the text evaluates makes itself ([`crate::kql::plugin_columns`]): all of
/// them come from the schema, the text and the plugins' documentation, none from the data. Any
/// other name is [`Ident::withheld`].
#[derive(Clone, Debug)]
pub struct KqlNames {
    /// The names the text writes, as the server reads them.
    written: HashSet<String>,
    /// The target's columns as the catalog has them, and the predicted ones.
    known: HashSet<String>,
}

impl KqlNames {
    /// The names `text` (the client's query, or what ran and the client knows) may be answered
    /// with, against the target's tables as `tables` has them loaded.
    pub fn of(text: &str, tables: &dyn crate::kql::Catalog) -> KqlNames {
        let written = kql::written_names(text).into_iter().filter(|n| n.exact).map(|n| n.text).collect();
        let mut known: HashSet<String> = crate::kql::block_shape(text, tables).columns.into_iter().map(|c| c.name).collect();
        // The names the allowed plugins the text evaluates make themselves: their words, not
        // the data's.
        known.extend(crate::kql::plugin_columns(text));
        for table in tables.table_names().unwrap_or_default() {
            if let crate::kql::TableColumns::Known(cols) = tables.columns(&table) {
                known.extend(cols.into_iter().map(|c| c.name));
            }
        }
        KqlNames { written, known }
    }

    /// The result column `name` as the client may see it: as it is, exactly as the server
    /// gave it (KQL's names are case sensitive), or withheld.
    pub fn name(&self, name: &str) -> Ident {
        if self.written.contains(name) || self.known.contains(name) { Ident::from_catalog(name) } else { Ident::withheld() }
    }
}

/// Result columns of the MCP client's KQL, from `getschema` (`check_sql`) or a run's result
/// metadata: each name only as [`KqlNames`] lets it go, the others withheld.
pub fn kql_columns(cols: &[Column], names: &KqlNames) -> Vec<ColumnShape> {
    cols.iter()
        .map(|c| ColumnShape {
            name: names.name(&c.name),
            // KQL's types are a dozen words, taken as written; other text is no type, and may
            // be a value. None of them is qualified, so there is no schema in one for the
            // profile's list of schemas to take out.
            type_name: if kql::is_column_type(&c.type_name) { Ident::from_catalog(&c.type_name) } else { Ident::withheld() },
        })
        .collect()
}

/// The target's tables as an Azure Monitor Logs connection's schema cache holds them, for
/// [`KqlNames`]: what is not loaded is [`TableColumns::Pending`], and nothing is asked for here
/// ([`kql_loads`] says what to load). Without a cache, nothing is known.
///
/// A table's columns count even while the table list is not loaded, as [`kql_loads`] asks for
/// the columns of every name the text writes before the list is there: an empty list is the
/// answer for a name that is no table.
pub struct LoadedTables<'c> {
    cache: Option<&'c SchemaCache>,
}

impl<'c> LoadedTables<'c> {
    pub fn new(cache: Option<&'c SchemaCache>) -> LoadedTables<'c> {
        LoadedTables { cache }
    }

    fn list(&self) -> Option<&'c [TableInfo]> {
        let cache = self.cache?;
        match cache.tables(&cache.default_path()) {
            Lookup::Ready(list) => Some(list),
            _ => None,
        }
    }
}

impl kql::Catalog for LoadedTables<'_> {
    fn columns(&self, name: &str) -> TableColumns {
        let Some(cache) = self.cache else { return TableColumns::Pending };
        // A saved function's columns are not in the metadata.
        if let Some(list) = self.list()
            && !list.iter().any(|t| t.name == name && t.kind != TableKind::Function)
        {
            return TableColumns::NotATable;
        }
        match cache.columns(&cache.default_path(), name) {
            Lookup::Ready(cols) if cols.is_empty() && self.list().is_none() => TableColumns::NotATable,
            Lookup::Ready(cols) => TableColumns::Known(
                cols.iter()
                    .map(|c| kql::Column {
                        name: c.name.clone(),
                        ty: Some(c.type_name.to_lowercase()).filter(|t| !t.is_empty()),
                        table: Some(name.to_string()),
                    })
                    .collect(),
            ),
            Lookup::Loading | Lookup::Missing => TableColumns::Pending,
        }
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Some(self.list()?.iter().filter(|t| t.kind != TableKind::Function).map(|t| t.name.clone()).collect())
    }

    /// The target's functions as its metadata lists them, which the engine gives as the
    /// default path's routines ([`kql_loads`] asks for them), and those of the table list
    /// when it is loaded as well.
    fn function_names(&self) -> Option<Vec<String>> {
        let cache = self.cache?;
        let Lookup::Ready(routines) = cache.routines(&cache.default_path()) else { return None };
        let mut names: Vec<String> = routines.iter().map(|r| r.name.clone()).collect();
        names.extend(self.list().into_iter().flatten().filter(|t| t.kind == TableKind::Function).map(|t| t.name.clone()));
        Some(names)
    }
}

/// What the schema cache of an Azure Monitor Logs connection is to load, sent before the
/// MCP client's KQL is checked or run, so that its answer can name the columns that come from
/// the target's tables ([`KqlNames`]): the columns of each name the text writes that may be a
/// table (all of them but KQL's own words while the table list is not loaded; the tables among
/// them once it is), where they are not loaded or on their way. `read` is the text as the gate
/// took it ([`check_kql`]). The table list itself is not asked for: on a workspace it brings a
/// query of `Usage` with it, which the tree asks for when it is opened. The engine reads the
/// target's metadata once per session and answers the rest from it.
///
/// The names the text reads tables by ([`kql::Analysis::sources`]) are loaded too, a word of
/// KQL's among them (`take | count`): [`super::check::kql_tables`] waits for each to tell a
/// table from a saved function. So are the target's functions (the default path's routines,
/// which bring no `Usage` query with them): `kql_tables` refuses a text that writes the name of
/// one anywhere, as the server calls a function without parameters by its bare name also where
/// a value goes (`where Secret == ScalarF`).
pub fn kql_loads(read: &kql::Analysis, cache: &SchemaCache) -> Vec<SchemaRequest> {
    let path = cache.default_path();
    let list = LoadedTables::new(Some(cache)).list();
    let listed = |name: &str| list.is_some_and(|list| list.iter().any(|x| x.name == name && x.kind != TableKind::Function));
    let mut names: Vec<&str> = Vec::new();
    for name in read.written().iter().filter(|n| n.exact) {
        let candidate = match list {
            Some(_) => listed(&name.text),
            None => !name.plain || !kql::is_keyword(&name.text),
        };
        if candidate {
            names.push(&name.text);
        }
    }
    names.extend(read.sources().iter().map(String::as_str).filter(|n| list.is_none() || listed(n)));
    let mut out: Vec<SchemaRequest> = Vec::new();
    for name in names {
        let req = SchemaRequest::Columns { path: path.clone(), table: name.to_string() };
        if matches!(cache.lookup(&req), Lookup::Missing) && !out.contains(&req) {
            out.push(req);
        }
    }
    // After the columns: where the metadata cannot be read at all, a request is refused for
    // its tables first, the more telling reason.
    let functions = SchemaRequest::Routines { path };
    if matches!(cache.lookup(&functions), Lookup::Missing) {
        out.push(functions);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::check::{check, check_batches, one_statement};
    use super::*;
    use crate::driver::Engine;
    use crate::schema::{ColumnInfo, KeyKind};

    /// `text` as the gate takes it for a run.
    fn read(text: &str) -> kql::Analysis {
        check_kql(text, Purpose::Run).unwrap_or_else(|why| panic!("{text}: {why}"))
    }

    /// KQL's checks (PLAN-APPINSIGHTS section 9): one block that the `getschema` check takes
    /// and that reaches nothing past the target, the same for `run` and `check_sql`; `explain`
    /// is refused whatever the text, as the engine has no plans. None of it cuts the text as
    /// SQL.
    #[test]
    fn kql_takes_one_block_that_stays_on_its_target() {
        let cases: &[(&str, Result<(), &str>)] = &[
            ("AppRequests | take 1", Ok(())),
            ("// why\nlet n = 5;\nAppRequests\n| take n\n| render timechart;", Ok(())),
            ("print s = 'a; b'", Ok(())),
            // Read as KQL, not cut as SQL: a name with more after it, where only a query goes.
            ("select 1", Err(refusal::KQL_UNCLEAR)),
            ("", Err(refusal::KQL_EMPTY)),
            ("// only a comment", Err(refusal::KQL_EMPTY)),
            ("let x = 1;", Err(refusal::KQL_EMPTY)),
            ("AppRequests | take 1\n\nAppTraces | take 1", Err(refusal::KQL_BLOCKS)),
            ("AppRequests | take 1; AppTraces | take 1", Err(refusal::KQL_BATCH)),
            ("AppRequests | fork (take 1) (count)", Err(refusal::KQL_FORK)),
            ("AppRequests | facet by Name", Err(refusal::KQL_FORK)),
            (".show tables", Err(refusal::KQL_MANAGEMENT)),
            (".set-or-append T <| print 1", Err(refusal::KQL_MANAGEMENT)),
            ("externaldata (a:string) [h@'https://x/y'] | take 1", Err(refusal::KQL_EXTERNAL_DATA)),
            ("workspace('w').AppRequests | take 1", Err(refusal::KQL_OTHER_RESOURCES)),
            ("union AppRequests, app('a').requests", Err(refusal::KQL_OTHER_RESOURCES)),
            ("resource('/subscriptions/x').T", Err(refusal::KQL_OTHER_RESOURCES)),
            ("adx('https://c/db').T", Err(refusal::KQL_OTHER_RESOURCES)),
            ("arg('').Resources", Err(refusal::KQL_OTHER_RESOURCES)),
            ("AppRequests | where Name == 'workspace(\"x\")'", Ok(())),
            ("AppRequests\r| take 1", Err(refusal::CONTROL_CHARACTERS)),
            ("AppRequests | where Name == 'a\u{202E}b'", Err(refusal::CONTROL_CHARACTERS)),
        ];
        for (text, want) in cases {
            assert_eq!(check(Engine::AzureLogs, text, Purpose::Run).map(|_| ()), *want, "run: {text:?}");
            assert_eq!(one_statement(Engine::AzureLogs, text).map(|_| ()), *want, "check_sql: {text:?}");
            assert_eq!(check(Engine::AzureLogs, text, Purpose::Explain), Err(refusal::NO_PLANS), "explain: {text:?}");
            // The app's one reading of a request's text gives the same verdicts.
            assert_eq!(check_kql(text, Purpose::Run).map(|_| ()), *want, "read: {text:?}");
            assert_eq!(check_kql(text, Purpose::Explain), Err(refusal::NO_PLANS), "read for explain: {text:?}");
        }
        // The block is what runs: without the blank lines and comment-only blocks around it.
        let text = "// notes\n\n  AppRequests\n  | take 5\n\n";
        let b = check_batches(Engine::AzureLogs, text, Purpose::Run).unwrap();
        assert_eq!(b.iter().map(|b| &text[b.sql.clone()]).collect::<Vec<_>>(), ["AppRequests\n  | take 5"]);
        assert_eq!(one_statement(Engine::AzureLogs, text).unwrap(), b[0]);
        assert_eq!(read(text).block(), b[0].sql);
    }

    /// What the review of the MCP client's KQL checks found (2026-12-03), refused for `run`,
    /// `propose` and `check_sql` alike: a function called by its bracketed name, a plugin
    /// behind a hint, the plugins that call out under other names than `…_request`, and those
    /// that name their columns after values of the data.
    #[test]
    fn kql_reaches_nothing_by_other_spellings_or_plugins() {
        let cases: &[(&str, &str)] = &[
            ("evaluate hint.distribution = single http_request('https://example.com/')", refusal::KQL_PLUGIN),
            ("T | evaluate hint.remote = local sql_request('Server=tcp:x.database.windows.net;Database=d', 'select 1')", refusal::KQL_PLUGIN),
            (
                "T | evaluate ai_embeddings(Secret, 'https://x.openai.azure.com/openai/deployments/e/embeddings?api-version=2024-06-01;managed_identity=system')",
                refusal::KQL_PLUGIN,
            ),
            (
                "T | evaluate ai_chat_completion_prompt(Secret, 'https://x.openai.azure.com/openai/deployments/c/chat/completions?api-version=2024-06-01;managed_identity=system')",
                refusal::KQL_PLUGIN,
            ),
            ("T | evaluate ai_chat_completion(Chat, 'https://x.openai.azure.com/')", refusal::KQL_PLUGIN),
            ("evaluate infer_storage_schema(dynamic({'StorageContainers': ['https://x.blob.core.windows.net/c']}))", refusal::KQL_PLUGIN),
            ("T | evaluate python(typeof(*), 'result = df')", refusal::KQL_PLUGIN),
            ("T | evaluate r(typeof(*), 'result <- df')", refusal::KQL_PLUGIN),
            ("T | evaluate pivot(Secret)", refusal::KQL_PLUGIN),
            ("T | summarize b = make_bag(bag_pack(Secret, 1)) | evaluate bag_unpack(b)", refusal::KQL_PLUGIN),
            ("evaluate ['http_request']('http://127.0.0.1:9/')", refusal::KQL_PLUGIN),
            ("['workspace']('other-workspace').AppRequests | take 1", refusal::KQL_OTHER_RESOURCES),
            ("['cluster']('https://help.kusto.windows.net').['database']('Samples').StormEvents | take 1", refusal::KQL_OTHER_RESOURCES),
            ("[\"database\"]('NetDefaultDB').T | count", refusal::KQL_OTHER_RESOURCES),
        ];
        for (text, why) in cases {
            assert_eq!(check(Engine::AzureLogs, text, Purpose::Run).map(|_| ()), Err(*why), "run and propose: {text:?}");
            assert_eq!(one_statement(Engine::AzureLogs, text).map(|_| ()), Err(*why), "check_sql: {text:?}");
        }
        for text in ["T | evaluate narrow()", "T | evaluate hint.distribution = per_node autocluster(0.6)"] {
            assert!(check(Engine::AzureLogs, text, Purpose::Run).is_ok() && one_statement(Engine::AzureLogs, text).is_ok(), "{text:?}");
        }
    }

    /// The hardening review of 2026-12-03 (`docs/dev/plans/PLAN-APPINSIGHTS.md`, section 9): the
    /// client's KQL is held to what the check and the server read
    /// alike, and its size to what the check reads quickly; each refusal says which, for `run`,
    /// `propose` and `check_sql` alike.
    #[test]
    fn kql_the_server_could_read_otherwise_is_refused() {
        let cases: &[(&str, &str)] = &[
            ("print a = datetime('2020-01-01) | extend s = 1 // ')", refusal::KQL_LITERAL),
            ("print a = 'abc", refusal::KQL_OPEN_STRING),
            ("AppRequests | where (Name == 'a'", refusal::KQL_BRACKETS),
            ("print a = 1.5x", refusal::KQL_NAME),
            ("union kind=foo(1) PivotF", refusal::KQL_UNCLEAR),
            ("([1]) PivotF", refusal::KQL_UNCLEAR),
        ];
        for (text, why) in cases {
            assert_eq!(check(Engine::AzureLogs, text, Purpose::Run).map(|_| ()), Err(*why), "run: {text:?}");
            assert_eq!(one_statement(Engine::AzureLogs, text).map(|_| ()), Err(*why), "check_sql: {text:?}");
        }
        // A string open where its block ends is refused, whatever the text after it.
        assert_eq!(one_statement(Engine::AzureLogs, "print a = ```x\n\nAppRequests").map(|_| ()), Err(refusal::KQL_OPEN_STRING));
        let long = format!("AppRequests | where Name in ({})", vec!["'a'"; super::super::MAX_KQL / 4].join(", "));
        assert!(long.len() > super::super::MAX_KQL);
        assert_eq!(one_statement(Engine::AzureLogs, &long).map(|_| ()), Err(refusal::KQL_TOO_LONG));
        let fits = format!("{})", long[..super::super::MAX_KQL - 100].rsplit_once(',').unwrap().0);
        assert_eq!(one_statement(Engine::AzureLogs, &fits).map(|_| ()), Ok(()));
    }

    /// A catalog of one table, `AppRequests`, and the target's functions as `functions` has them.
    struct Target {
        functions: Option<Vec<String>>,
    }

    impl kql::Catalog for Target {
        fn columns(&self, name: &str) -> kql::TableColumns {
            if name != "AppRequests" {
                return kql::TableColumns::NotATable;
            }
            kql::TableColumns::Known(vec![kql::Column { name: "Name".into(), ty: Some("string".into()), table: Some(name.into()) }])
        }

        fn table_names(&self) -> Option<Vec<String>> {
            Some(vec!["AppRequests".into()])
        }

        fn function_names(&self) -> Option<Vec<String>> {
            self.functions.clone()
        }
    }

    /// The hardening review of 2026-12-03 (F4): the server calls a saved function without
    /// parameters by its bare name where a value goes (`where Secret == ScalarF`), which the
    /// text cannot tell from a column. The check
    /// waits for the target's functions, and refuses a text that writes the name of one
    /// anywhere, or a bracketed name it cannot read for certain if there are any.
    #[test]
    fn kql_that_names_a_saved_function_anywhere_is_refused() {
        let none = Target { functions: Some(Vec::new()) };
        let some = Target { functions: Some(vec!["ScalarF".into(), "NumF".into()]) };
        let unknown = Target { functions: None };
        let kql_tables = |text: &str, target: &Target| kql_tables(&read(text), target);
        assert_eq!(kql_tables("AppRequests | take 1", &none), Ok(true));
        assert_eq!(kql_tables("AppRequests | take 1", &some), Ok(true));
        assert_eq!(kql_tables("AppRequests | take 1", &unknown), Ok(false), "waits for the functions");
        for text in [
            "print x = ScalarF",
            "AppRequests | extend x = NumF + 1",
            "AppRequests | where Name == ['ScalarF']",
            "AppRequests | project x = ['Scalar' 'F']",
            "AppRequests | project x = d.ScalarF",
            "let ScalarF = 1; print x = ScalarF",
            "AppRequests | where ['a\\x62'] == 'x'",
        ] {
            assert_eq!(kql_tables(text, &some), Err(refusal::KQL_FUNCTION_NAME), "{text}");
        }
        // Not in a string or a comment, nor with another case: names are case sensitive.
        assert_eq!(kql_tables("AppRequests | where Name == 'ScalarF' // ScalarF", &some), Ok(true));
        assert_eq!(kql_tables("AppRequests | extend scalarf = 1", &some), Ok(true));
        assert_eq!(kql_tables("AppRequests | where ['a\\x62'] == 'x'", &none), Ok(true));
        // A name in a table place that is no table is refused first, as before.
        assert_eq!(kql_tables("ScalarF | take 1", &some), Err(refusal::KQL_NOT_A_TABLE));
    }

    /// What the review of 2026-12-03 found slow, at the longest text the check reads: each
    /// check costs about the text's length (each of these took milliseconds in a release
    /// build; 3,000 joins took a second, 100 KB of `[` seven). The bound is generous for a slow
    /// machine and a debug build (each took well under half a second in one), and a form is
    /// timed at its fastest of three runs, so that a busy machine does not fail it.
    #[test]
    fn kql_checks_cost_about_the_texts_length() {
        /// A form of text, made `n` times as long.
        type Form = Box<dyn Fn(usize) -> String>;
        let forms: Vec<(&str, Form)> = vec![
            ("open brackets", Box::new(|n| format!("AppRequests | where Name == {}", "[".repeat(n)))),
            ("evaluate ...", Box::new(|n| format!("AppRequests | {} narrow()", "evaluate ".repeat(n)))),
            ("hints", Box::new(|n| format!("AppRequests | evaluate {} narrow()", "hint.a = b ".repeat(n)))),
            ("joins", Box::new(|n| format!("AppRequests{}", " | join (AppRequests) on Name".repeat(n)))),
            (
                "project-away",
                Box::new(|n| {
                    format!(
                        "AppRequests | extend {}{}",
                        (0..n).map(|i| format!("c{i} = 1")).collect::<Vec<_>>().join(", "),
                        (0..n).map(|i| format!(" | project-away c{i}")).collect::<String>()
                    )
                }),
            ),
            ("union sources", Box::new(|n| format!("union {}", (0..n).map(|i| format!("T{i}")).collect::<Vec<_>>().join(", ")))),
            ("nested", Box::new(|n| format!("print a = {}", "toscalar(".repeat(n / 10 + 1) + "1" + &")".repeat(n / 10 + 1)))),
            ("names", Box::new(|n| format!("AppRequests | project {}", (0..n).map(|i| format!("['c{i}']")).collect::<Vec<_>>().join(", ")))),
        ];
        let target = Target { functions: Some(vec!["ScalarF".into()]) };
        for (label, make) in &forms {
            // The largest text of the form within the cap.
            let fits = |n: usize| make(n).len() <= super::super::MAX_KQL;
            let (mut lo, mut hi) = (1, 2);
            while fits(hi) {
                (lo, hi) = (hi, hi * 2);
            }
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if fits(mid) { lo = mid } else { hi = mid }
            }
            let text = make(lo);
            // The fastest of three: a moment when another process had the processor does not
            // count against the check.
            let took = (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    // What the app reads of a request: the gate once, then its tables.
                    if let Ok(read) = check_kql(&text, Purpose::Run) {
                        let _ = kql_tables(&read, &target);
                    }
                    let _ = super::super::KqlNames::of(&text, &target);
                    started.elapsed()
                })
                .min()
                .unwrap();
            assert!(took < std::time::Duration::from_secs(5), "{label}: {} bytes took {took:?}", text.len());
        }
    }

    /// The second review of 2026-12-03: a `let` may bind a name that is one of the words that
    /// start other statements (`pattern`, `alias`, `restrict`, `declare`, even `let`), and a
    /// statement made of that name is a query the server runs in full before the one the
    /// `getschema` is added to, its rows first in the answer (Kustainer answers each of these
    /// with two tables, `kql_kustainer_mcp.rs`). A statement is told by its grammar, not its
    /// first word.
    #[test]
    fn a_let_named_like_a_statement_word_is_a_query_of_its_own() {
        for w in ["pattern", "alias", "restrict", "declare", "let", "query_parameters", "access", "database", "view"] {
            let kql = format!("let {w} = Logins | project ColumnName = 'N', ColumnType = Secret;\n{w};\nprint x = 1");
            assert_eq!(one_statement(Engine::AzureLogs, &kql).map(|_| ()), Err(refusal::KQL_BATCH), "check_sql: {kql}");
            assert_eq!(check(Engine::AzureLogs, &kql, Purpose::Run).map(|_| ()), Err(refusal::KQL_BATCH), "run: {kql}");
            let alone = format!("let {w} = Logins | project N;\n{w} | take 1");
            assert_eq!(one_statement(Engine::AzureLogs, &alone).map(|_| ()), Ok(()), "{alone}");
        }
        // The statements that are no query, each in the form Kustainer takes, beside one query.
        for kql in [
            "set querytrace;\nLogins | take 1",
            "set truncationmaxrecords = 10;\nLogins | take 1",
            "set query_now = datetime(2026-01-01);\nprint now()",
            "declare query_parameters (p:string = 'a');\nprint p",
            "declare pattern P;\nprint 1",
            "declare pattern P = (x:string)[y:string] { ('a').['b'] = { Logins | project N }; };\nP('a').['b'] | count",
            "restrict access to (Logins);\nLogins | count",
            "let f = (x:long) { let y = x * 2; y + 1 };\nLogins | extend z = f(N)",
        ] {
            assert_eq!(one_statement(Engine::AzureLogs, kql).map(|_| ()), Ok(()), "{kql}");
        }
        // Anything else is a query: a word alone, or a statement word not in its form.
        for kql in ["let x = 1;\nx;\nprint 1", "set;\nprint 1", "set x = Logins | take 1;\nprint 1", "declare query_parameters;\nprint 1", "restrict;\nprint 1"]
        {
            assert_eq!(one_statement(Engine::AzureLogs, kql).map(|_| ()), Err(refusal::KQL_BATCH), "{kql}");
        }
    }

    /// An Azure Monitor Logs connection's schema cache with `tables`, each with its columns
    /// (all `string`); the table list only when `listed`.
    /// A target without saved functions, its functions loaded; `tables` with their columns
    /// loaded, and listed if `listed`.
    fn logs_cache(tables: &[(&str, &[&str])], listed: bool) -> SchemaCache {
        let mut cache = SchemaCache::new(Engine::AzureLogs);
        let path = cache.default_path();
        let _ = cache.apply(&SchemaRequest::Routines { path: path.clone() }, crate::schema::SchemaPart::Routines(Vec::new()));
        if listed {
            let list = tables.iter().map(|(t, _)| TableInfo::new(*t, TableKind::Table)).collect();
            let _ = cache.apply(&SchemaRequest::Tables { path: path.clone() }, crate::schema::SchemaPart::Tables(list));
        }
        for (t, cols) in tables {
            let cols = cols
                .iter()
                .map(|c| ColumnInfo {
                    name: c.to_string(),
                    type_name: "string".into(),
                    kind: crate::driver::ColumnKind::Text,
                    nullable: true,
                    key: KeyKind::None,
                    description: None,
                })
                .collect();
            let _ = cache.apply(&SchemaRequest::Columns { path: path.clone(), table: t.to_string() }, crate::schema::SchemaPart::Columns(cols));
        }
        cache
    }

    /// The names a KQL answer gives for server columns `cols` of `text`, with `cache`.
    fn kql_names(text: &str, cache: Option<&SchemaCache>, cols: &[&str]) -> Vec<String> {
        let names = KqlNames::of(text, &LoadedTables::new(cache));
        let cols: Vec<Column> = cols.iter().map(|c| Column::new(*c, "long", crate::driver::ColumnKind::Integer)).collect();
        kql_columns(&cols, &names).into_iter().map(|c| c.name.as_str().to_string()).collect()
    }

    /// The review of 2026-12-03 showed `getschema` and a run naming columns after values
    /// (`evaluate pivot(Secret)` on Kustainer gives `alice@example.com` and `hunter2`). Should
    /// such a query get past the check (a saved function can hold one), a name goes only when
    /// it is one of the target's columns, written in the client's text, or predicted from the
    /// text and the schema; the values are withheld.
    #[test]
    fn kql_answers_name_no_column_after_a_value() {
        let cache = logs_cache(&[("T", &["Secret", "N", "Ts", "Id"]), ("AppRequests", &["TimeGenerated", "Name", "DurationMs"])], true);
        let pivot = ["N", "Ts", "Id", "alice@example.com", "hunter2"];
        assert_eq!(kql_names("T | evaluate pivot(Secret)", Some(&cache), &pivot), ["N", "Ts", "Id", "(withheld)", "(withheld)"]);
        assert_eq!(kql_names("T | evaluate pivot(Secret)", None, &pivot), ["(withheld)", "(withheld)", "(withheld)", "(withheld)", "(withheld)"]);
        let unpacked = ["alice@example.com", "hunter2"];
        assert_eq!(
            kql_names("T | summarize b = make_bag(bag_pack(Secret, 1)) | evaluate bag_unpack(b)", Some(&cache), &unpacked),
            ["(withheld)", "(withheld)"]
        );
        // A value the client guessed and wrote as a name is its own word; one in a string is not.
        assert_eq!(kql_names("T | where Secret != 'hunter2' | project ['alice@example.com'] = 1", None, &unpacked), ["alice@example.com", "(withheld)"]);
        // KQL's names are case sensitive.
        assert_eq!(kql_names("T | project secret = 1", Some(&cache), &["Secret", "SECRET"]), ["Secret", "(withheld)"]);

        // Ordinary queries answer with their real names: predicted without the schema, and
        // from it.
        let summarize = "AppRequests | summarize count() by bin(TimeGenerated, 1h)";
        assert_eq!(kql_names(summarize, None, &["TimeGenerated", "count_"]), ["TimeGenerated", "count_"]);
        assert_eq!(kql_names(summarize, Some(&cache), &["TimeGenerated", "count_"]), ["TimeGenerated", "count_"]);
        let avg = "AppRequests | summarize avg(DurationMs), n = dcount(Name) by Name | extend strlen(Name)";
        assert_eq!(kql_names(avg, None, &["Name", "avg_DurationMs", "n", "strlen_Name"]), ["Name", "avg_DurationMs", "n", "strlen_Name"]);
        assert_eq!(kql_names("AppRequests | take 5", Some(&cache), &["TimeGenerated", "Name", "DurationMs"]), ["TimeGenerated", "Name", "DurationMs"]);
        assert_eq!(kql_names("AppRequests | take 5", None, &["TimeGenerated", "Name"]), ["(withheld)", "(withheld)"], "nothing loaded");
        // Without the table list the columns of the tables the text names still count.
        let unlisted = logs_cache(&[("AppRequests", &["TimeGenerated", "Name", "DurationMs"]), ("Name", &[])], false);
        assert_eq!(kql_names("AppRequests | take 5", Some(&unlisted), &["TimeGenerated", "Name"]), ["TimeGenerated", "Name"]);
        // What the target's metadata knows passes however the query came to it.
        assert_eq!(kql_names("search 'x' | take 1", Some(&cache), &["$table", "Secret", "DurationMs"]), ["(withheld)", "Secret", "DurationMs"]);
        assert_eq!(kql_names("print x = 1, Column1 = 2", None, &["x", "Column1"]), ["x", "Column1"]);
        // An allowed plugin's own names, from its documentation, only where the text evaluates
        // it; a value beside them stays withheld.
        let narrow = ["Row", "Column", "Value", "hunter2"];
        assert_eq!(kql_names("T | evaluate narrow()", Some(&cache), &narrow), ["Row", "Column", "Value", "(withheld)"]);
        assert_eq!(kql_names("T | take 1", Some(&cache), &narrow), ["(withheld)", "(withheld)", "(withheld)", "(withheld)"]);
        let seq = "T | evaluate sequence_detect(Ts, 5d, 10d, a = N == 1, b = N == 2, Id)";
        assert_eq!(kql_names(seq, Some(&cache), &["Id", "a_Ts", "b_Ts", "Duration", "c_Ts"]), ["Id", "a_Ts", "b_Ts", "Duration", "(withheld)"]);
    }

    /// The second review of 2026-12-03: a KQL answer's type is one of a dozen words, but the
    /// text the server gives went to the client as it was, and where it is a value (a hidden
    /// query's rows read as `getschema`'s) the value went with it. Only KQL's own type names
    /// pass, as written. The .NET names of `getschema`'s `DataType` column do not: the check
    /// reads its `ColumnType`, and no answer the client is given has them.
    #[test]
    fn kql_types_are_kqls_own_words() {
        let names = KqlNames::of("Logins | project N", &LoadedTables::new(None));
        let col = |ty: &str| Column::new("N", ty, crate::driver::ColumnKind::Other);
        let types = |tys: &[&str]| -> Vec<String> {
            let cols: Vec<Column> = tys.iter().map(|t| col(t)).collect();
            kql_columns(&cols, &names).into_iter().map(|c| c.type_name.as_str().to_string()).collect()
        };
        let own = ["bool", "datetime", "dynamic", "guid", "int", "long", "real", "string", "timespan", "decimal", "int64", "boolean"];
        assert_eq!(types(&own), own);
        assert_eq!(types(&["alice@example.com", "hunter2", "Long", "long ", ""]), ["(withheld)"; 5]);
        assert_eq!(types(&["System.Int64", "System.Object", "System.Data.SqlTypes.SqlDecimal"]), ["(withheld)"; 3]);
    }

    /// Before the client's KQL is checked or run, the cache loads the target's functions and the
    /// columns of what its text names: every name but KQL's own words while the table list is
    /// not there, only the tables once it is; nothing loaded or on its way twice.
    #[test]
    fn kql_loads_what_the_answer_names_from() {
        let text = "AppRequests | where Name == 'x' | summarize count() by bin(TimeGenerated, 1h) | join (['My Logs'] | take 1) on Name";
        let mut cache = SchemaCache::new(Engine::AzureLogs);
        let path = cache.default_path();
        let cols = |t: &str| SchemaRequest::Columns { path: path.clone(), table: t.into() };
        let functions = SchemaRequest::Routines { path: path.clone() };
        let kql_loads = |text: &str, cache: &SchemaCache| kql_loads(&read(text), cache);
        let loads = kql_loads(text, &cache);
        assert_eq!(loads, [cols("AppRequests"), cols("Name"), cols("TimeGenerated"), cols("My Logs"), functions.clone()]);
        assert!(cache.mark_loading(&loads[0]) && cache.mark_loading(&loads[4]));
        assert!(!kql_loads(text, &cache).iter().any(|l| *l == loads[0] || *l == loads[4]), "on their way");
        let cache = logs_cache(&[("AppRequests", &[]), ("My Logs", &[]), ("Other", &[])], true);
        let mut listed = SchemaCache::new(Engine::AzureLogs);
        let list = vec![TableInfo::new("AppRequests", TableKind::Table), TableInfo::new("My Logs", TableKind::Table), TableInfo::new("f", TableKind::Function)];
        let _ = listed.apply(&SchemaRequest::Tables { path: path.clone() }, crate::schema::SchemaPart::Tables(list));
        // A name the list has as a function is no table to load.
        assert_eq!(kql_loads(&format!("{text} | extend y = f"), &listed), [cols("AppRequests"), cols("My Logs"), functions]);
        assert!(kql_loads(text, &cache).is_empty(), "all loaded");
    }

    /// The second review of 2026-12-03: a saved function is read by its bare name where a
    /// table goes (`PivotF | count`), which the text cannot tell from a table. Each name in a
    /// table's place has to be a table of the target's metadata: a function in the list, a name
    /// not in it, or one whose columns came empty (the engine's answer for anything but a
    /// table) is refused; one not loaded yet waits, and is among what is loaded.
    #[test]
    fn kql_tables_are_the_targets_tables() {
        use crate::assist::check::kql_tables;
        use crate::assist::refusal::KQL_NOT_A_TABLE;
        let unlisted = logs_cache(&[("AppRequests", &["Name"]), ("PivotF", &[])], false);
        let tables = |text: &str, cache: &SchemaCache| kql_tables(&read(text), &LoadedTables::new(Some(cache)));
        assert_eq!(tables("AppRequests | take 1", &unlisted), Ok(true));
        assert_eq!(tables("let t = AppRequests; t | union (print x = 1) | as R | join (R) on Name", &unlisted), Ok(true));
        assert_eq!(tables("PivotF | count", &unlisted), Err(KQL_NOT_A_TABLE));
        assert_eq!(tables("AppRequests | where Name in (PivotF)", &unlisted), Err(KQL_NOT_A_TABLE));
        assert_eq!(tables("AppTraces | count", &unlisted), Ok(false), "not loaded yet");
        assert_eq!(tables("AppTraces | union PivotF", &unlisted), Err(KQL_NOT_A_TABLE), "refused without waiting");

        let mut listed = logs_cache(&[("AppRequests", &["Name"])], false);
        let path = listed.default_path();
        let list =
            vec![TableInfo::new("AppRequests", TableKind::Table), TableInfo::new("PivotF", TableKind::Function), TableInfo::new("AppTraces", TableKind::Table)];
        let _ = listed.apply(&SchemaRequest::Tables { path: path.clone() }, crate::schema::SchemaPart::Tables(list));
        assert_eq!(tables("AppRequests | join (PivotF) on Name", &listed), Err(KQL_NOT_A_TABLE));
        assert_eq!(tables("Nope | count", &listed), Err(KQL_NOT_A_TABLE));
        assert_eq!(tables("AppRequests | lookup AppTraces on Name", &listed), Ok(false));
        assert_eq!(tables("print x = 1", &listed), Ok(true));

        // A name the target has as a function, written anywhere, from its functions or its table
        // list (the hardening review of 2026-12-03, F4); and nothing is told before its
        // functions are loaded.
        use crate::assist::refusal::KQL_FUNCTION_NAME;
        assert_eq!(tables("AppRequests | where Name == PivotF", &listed), Err(KQL_FUNCTION_NAME));
        let mut with_functions = logs_cache(&[("AppRequests", &["Name"])], false);
        let scalar = crate::schema::RoutineInfo { name: "ScalarF".into(), kind: crate::schema::RoutineKind::Function, arguments: None };
        let _ = with_functions.apply(&SchemaRequest::Routines { path: path.clone() }, crate::schema::SchemaPart::Routines(vec![scalar]));
        assert_eq!(tables("AppRequests | where Name == ScalarF", &with_functions), Err(KQL_FUNCTION_NAME));
        assert_eq!(tables("AppRequests | where Name == 'ScalarF'", &with_functions), Ok(true));
        let mut unloaded = SchemaCache::new(Engine::AzureLogs);
        let _ = unloaded.apply(&SchemaRequest::Columns { path: path.clone(), table: "AppRequests".into() }, crate::schema::SchemaPart::Columns(Vec::new()));
        assert_eq!(tables("print x = 1", &unloaded), Ok(false), "waits for the functions");

        // What is loaded first: the functions, and every name in a table's place, a word of
        // KQL's among them.
        let cols = |t: &str| SchemaRequest::Columns { path: path.clone(), table: t.into() };
        let loads = |text: &str, cache: &SchemaCache| kql_loads(&read(text), cache);
        assert_eq!(loads("take | count", &SchemaCache::new(Engine::AzureLogs)), [cols("take"), SchemaRequest::Routines { path: path.clone() }]);
        assert_eq!(loads("AppRequests | lookup AppTraces on Name", &listed), [cols("AppTraces")]);
    }
}
