use super::super::code::CodeBuf;
use super::*;

/// What `block` reaches past its target, as the gate reads it.
fn reached(block: &str) -> Option<Refusal> {
    reach(CodeBuf::new(block).code()).refusal
}

/// What reaches past the target is found from the tokens: in any statement, in any case,
/// with space before the parenthesis; not in strings, comments or as a column's name.
#[test]
fn what_reaches_past_the_target() {
    let cases: &[(&str, Option<Refusal>)] = &[
        (".show tables", Some(Refusal::Management)),
        ("  // first a comment\n.drop table T", Some(Refusal::Management)),
        ("let x = 1;\n.set-or-append T <| print 1", Some(Refusal::Management)),
        ("externaldata (a:string) [h@'https://x/y?sig=k'] | take 1", Some(Refusal::ExternalData)),
        ("T | join (external_data (a:string) ['u']) on a", Some(Refusal::ExternalData)),
        // It reads URLs as `externaldata` does, and after a `|` its groups would pass for calls
        // of the block's own functions.
        ("inline_external_table (a:string) kind=storage dataformat=csv (h@'https://x/y')", Some(Refusal::ExternalData)),
        ("let csv = (x:string) { x }; T | inline_external_table (a:string) kind=storage dataformat=csv (h@'https://x/y')", Some(Refusal::ExternalData)),
        ("workspace('other').AppRequests | take 1", Some(Refusal::OtherResource)),
        ("union T, app ('x').requests", Some(Refusal::OtherResource)),
        ("Resource(\"/subscriptions/x\").T", Some(Refusal::OtherResource)),
        ("adx('https://help.kusto.windows.net/Samples').StormEvents", Some(Refusal::OtherResource)),
        ("arg('').Resources | take 1", Some(Refusal::OtherResource)),
        ("cluster('c').database('d').T", Some(Refusal::OtherResource)),
        ("evaluate http_request('https://example.com')", Some(Refusal::Plugin)),
        ("T | evaluate sql_request('Server=x', 'select 1')", Some(Refusal::Plugin)),
        ("AppRequests | where Name == 'workspace(1)' // externaldata", None),
        ("T | project app = AppRoleName, workspace | where app == 'x'", None),
        ("T | extend d = todouble(.5)", None),
        ("print x = 1.5", None),
    ];
    for (block, want) in cases {
        assert_eq!(reached(block), *want, "{block}");
    }
}

/// What the review of the MCP client's KQL checks found (2026-12-03), each shown against
/// Kustainer: a function called by its bracketed name is the function (Kustainer runs
/// `['database']('NetDefaultDB').T | count`, and the other spellings of a bracketed name
/// below), and so is a bracketed plugin; a hint before the plugin hid it; `_request` missed
/// the plugins that call out under other names; and `pivot` and `bag_unpack` name their
/// columns after values, which `getschema` and a run's columns pass on.
#[test]
fn what_the_review_of_the_kql_checks_found() {
    let cases: &[(&str, Option<Refusal>)] = &[
        ("['workspace']('other-workspace').AppRequests | take 1", Some(Refusal::OtherResource)),
        ("['cluster']('https://help.kusto.windows.net').['database']('Samples').StormEvents | take 1", Some(Refusal::OtherResource)),
        ("[\"database\"]('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("union T, ['app'] ('x').requests", Some(Refusal::OtherResource)),
        ("[@'adx']('https://c/db').T", Some(Refusal::OtherResource)),
        // More that Kustainer takes as `database`: space in the brackets, verbatim, hidden,
        // multi-line and joined strings, and an escape.
        ("[ 'database' ]('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("[ h@'database' ]('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("[H'database']('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("['data' \"base\"]('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("[```database```]('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("[~~~database~~~]('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("['datab\\x61se']('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("['data\\u0062ase']('NetDefaultDB').T | count", Some(Refusal::OtherResource)),
        ("T | evaluate [@'pivot'](Secret)", Some(Refusal::Plugin)),
        ("T | evaluate [ 'piv' 'ot' ](Secret)", Some(Refusal::Plugin)),
        ("T | evaluate ['narr\\x6fw']()", Some(Refusal::Plugin)),
        ("['externaldata'] (a: string) [@'https://127.0.0.1:9/x.csv'] | take 1", Some(Refusal::ExternalData)),
        ("evaluate ['http_request']('http://127.0.0.1:9/')", Some(Refusal::Plugin)),
        ("T | evaluate ['pivot'](Secret)", Some(Refusal::Plugin)),
        ("evaluate hint.distribution = single http_request('https://example.com/')", Some(Refusal::Plugin)),
        ("T | evaluate hint.remote = local sql_request('Server=tcp:x.database.windows.net;Database=d', 'select 1')", Some(Refusal::Plugin)),
        ("T | evaluate hint.pass_filters = true hint.pass_filters_column = Name ['pivot'](Name)", Some(Refusal::Plugin)),
        ("T | evaluate ai_embeddings(Secret, 'https://x.openai.azure.com/openai/deployments/e/embeddings?api-version=2024-06-01')", Some(Refusal::Plugin)),
        ("T | evaluate ai_chat_completion(Prompt, 'https://x.openai.azure.com/')", Some(Refusal::Plugin)),
        ("T | evaluate ai_chat_completion_prompt(Secret, 'https://x.openai.azure.com/')", Some(Refusal::Plugin)),
        ("evaluate infer_storage_schema(dynamic({'StorageContainers': ['https://x.blob.core.windows.net/c']}))", Some(Refusal::Plugin)),
        ("T | evaluate python(typeof(*), 'result = df')", Some(Refusal::Plugin)),
        ("T | evaluate r(typeof(*), 'result <- df')", Some(Refusal::Plugin)),
        ("T | evaluate pivot(Secret)", Some(Refusal::Plugin)),
        ("T | summarize b = make_bag(bag_pack(Secret, 1)) | evaluate bag_unpack(b)", Some(Refusal::Plugin)),
        ("T | evaluate bag_unpack(Properties)", Some(Refusal::Plugin)),
        ("T | evaluate preview(5)", Some(Refusal::Plugin)),
        ("T | evaluate rolling_percentile(N, 50, Ts, 1d, ago(7d), now(), 1d)", Some(Refusal::Plugin)),
        ("T | evaluate PIVOT(Secret)", Some(Refusal::Plugin)),
        // A plugin that cannot be told is refused too.
        ("T | evaluate", Some(Refusal::Plugin)),
        ("T | evaluate hint.distribution = single | take 1", Some(Refusal::Plugin)),
        ("let f = () { T | evaluate pivot(Secret) }; f()", Some(Refusal::Plugin)),
        // The plugins whose columns come from the query and the schema, and that call
        // nothing outside, with or without hints and brackets.
        ("T | evaluate narrow()", None),
        ("T | evaluate hint.distribution = per_node autocluster()", None),
        ("T | evaluate ['basket'](0.2) | take 5", None),
        ("T | evaluate diffpatterns(Success, 'true', 'false')", None),
        ("T | evaluate ipv4_lookup(Ranges, Ip, Network)", None),
        ("T | evaluate session_count(Id, Ts, ago(7d), now(), 1d, 1d, 1d) | render timechart", None),
        // A column named `evaluate` is taken for the operator, and refused, unless it is
        // bracketed.
        ("T | project evaluate = 1", Some(Refusal::Plugin)),
        ("T | project ['evaluate'] = strlen(Name)", None),
        // Strings in brackets that are not called stay names, and a dynamic's index is none.
        ("T | project ['a\\tb'] = 1, d = Properties['database']", None),
        ("T | extend x = dynamic({'a': 1})['a']", None),
        // Fourth review: literal desync, hidden/verbatim multi-line bracketed names, and
        // escaped bracketed table names.
        ("Logins | extend time = Id | partition by time( // ) ```\n take 1\n) | evaluate pivot(Secret)", Some(Refusal::Plugin)),
        ("Logins | extend time = Id | partition by time(union *)", Some(Refusal::Wildcard)),
        ("[h```database```]('NetDefaultDB').Logins | count", Some(Refusal::OtherResource)),
        ("[H~~~workspace~~~]('other').AppRequests | take 1", Some(Refusal::OtherResource)),
        ("[h@```cluster```]('https://c').[h@```database```]('d').T | take 1", Some(Refusal::OtherResource)),
        ("[h```externaldata```] (a:string) ['https://example.invalid/x.csv'] | take 1", Some(Refusal::ExternalData)),
        ("[h```PivotF```]() | project-keep ['hun*']", Some(Refusal::Function)),
        ("['data' h```base```]('NetDefaultDB').Logins | count", Some(Refusal::OtherResource)),
        ("let ['Pivx6ftF'] = print 1; ['Piv\\x6ftF'] | project-keep ['hun*']", Some(Refusal::Function)),
        ("let [@'Piv\\x6ftF'] = print 1; [ 'Piv\\x6ftF' ] | project-keep ['hun*']", Some(Refusal::Function)),
        // `evaluate` must have only options before the plugin call and nothing after it.
        ("T | evaluate (table('PivotF')) narrow()", Some(Refusal::Plugin)),
        ("T | evaluate { union * } narrow()", Some(Refusal::Plugin)),
        ("T | evaluate (PivotF | count) narrow()", Some(Refusal::Plugin)),
        ("T | evaluate hint.distribution = narrow() pivot(Secret)", Some(Refusal::Plugin)),
        ("T | evaluate narrow() pivot(Secret)", Some(Refusal::Plugin)),
    ];
    for (block, want) in cases {
        assert_eq!(reached(block), *want, "{block}");
    }
    assert!(SAFE_PLUGINS.iter().all(|p| *p == p.to_ascii_lowercase() && !p.contains("request") && !p.starts_with("ai_")));
}
