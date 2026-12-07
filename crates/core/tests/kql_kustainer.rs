//! KQL handling checked with Kustainer, the Kusto engine in a container (PLAN-APPINSIGHTS
//! section 10): the columns completion follows through the pipes ([`kql::block_shape`]) must be
//! the columns, in their order and with their types, that the server's `getschema` gives for a
//! corpus of pipelines over the tables A1 recorded; and every query of the KQL tests, as well as
//! each `getschema` query the check makes of them, must be one the server takes.
//!
//! The corpus keeps to what Azure Monitor Logs and Kusto share: no `workspace()`, `app()`,
//! `resource()`, `adx()`, `arg()`, `cluster()`, `database()` and no plugins. The tables are
//! empty; only the queries' shapes are compared.
//!
//! Needs Docker and the Kustainer image (about 3.5 GB), so it is ignored:
//! `cargo test -p kvero-core --test kql_kustainer -- --ignored --nocapture`. The container is
//! named `kvero-test-kusto-…`, publishes its port on 127.0.0.1 with a port Docker picks, and is
//! removed at the end (`kvero_testkit::Kusto`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use kvero_core::kql::{self, Catalog, Column, TableColumns};
use kvero_testkit::Kusto;
use serde_json::Value;

/// The pipelines whose columns are compared with the server's.
const CORPUS: &[&str] = &[
    "AppRequests",
    "AppRequests | where Success == false | take 10",
    "AppRequests | project TimeGenerated, Name, DurationMs",
    "AppRequests | project Name, d = DurationMs * 2, s = strcat(Name, '-', ResultCode)",
    "AppRequests | project strlen(Name), Name, x = 1, tostring(ItemCount), ItemCount + 1, ItemCount * 2",
    "AppRequests | project ['My col'] = Name, ['a-b'] = 1",
    "AppRequests | extend x = 1, Name = strlen(Name)",
    "AppRequests | extend tostring(ItemCount)",
    "AppRequests | extend Name",
    "AppRequests | extend tostring(Name)",
    "AppRequests | extend a = 1, b = 2.5",
    "AppRequests | extend ItemCount + 1 | extend ItemCount * 2, ItemCount * 3",
    "AppRequests | extend ItemCount + 1 | project-rename x = Column1 | extend ItemCount * 2",
    "AppRequests | project ItemCount + 1 | extend Column1 * 2",
    "AppRequests | project Properties.a, Properties['b'], Properties[0], Properties.a.b",
    "AppRequests | extend Day = startofday(TimeGenerated), Hour = hourofday(TimeGenerated), Took = DurationMs * 1ms",
    "AppRequests | extend ok = iff(Success, 'yes', 'no'), code = toint(ResultCode), at = TimeGenerated + 1h",
    "AppRequests | extend Age = now() - TimeGenerated, Rate = ItemCount / 2, Half = DurationMs / 2, Big = _BilledSize > 10",
    "AppRequests | project getyear(TimeGenerated), getmonth(TimeGenerated), dayofmonth(TimeGenerated), dayofyear(TimeGenerated), \
     monthofyear(TimeGenerated), weekofyear(TimeGenerated), week_of_year(TimeGenerated), hourofday(TimeGenerated), dayofweek(TimeGenerated)",
    "AppRequests | project strlen(Name), toupper(Name), indexof(Name, 'a'), countof(Name, 'a'), array_length(Properties), now(), ago(1h), \
     startofmonth(TimeGenerated), isempty(Name), parse_json(ResultCode), split(Name, '/'), new_guid(), todecimal(DurationMs)",
    "AppRequests | project round(DurationMs, 2), abs(ItemCount), coalesce(Name, 'x'), bin(DurationMs, 10), floor(ItemCount, 2), log(DurationMs), \
     pow(DurationMs, 2), sqrt(DurationMs), case(Success, 1, 2), extract('a', 0, Name), replace_string(Name, 'a', 'b'), substring(Name, 1)",
    "AppRequests | project trim(' ', Name), hash(Name), datetime_diff('day', now(), TimeGenerated), format_datetime(TimeGenerated, 'yyyy'), \
     bag_keys(Properties), pack_array(Name), tolong(ResultCode), todouble(ResultCode), tobool(ResultCode), totimespan(ResultCode)",
    "AppRequests | extend tolong(ResultCode), ItemCount * 2, Rounded = round(DurationMs)",
    "AppRequests | summarize count(), avg(DurationMs) by bin(TimeGenerated, 1h), Name",
    "AppRequests | summarize n = count() by Name | where n > 5 | order by n desc",
    "AppRequests | summarize by Name, Success",
    "AppRequests | summarize by startofweek(TimeGenerated), bin(ItemCount, 10), ItemCount % 2",
    "AppRequests | summarize take_any(Name), any(Name), make_list(Name), make_set(Name), dcount(Name), countif(Success), \
     sumif(DurationMs, Success), arg_max(TimeGenerated, Name), max(TimeGenerated), sum(ItemCount), avg(ItemCount), \
     stdev(DurationMs), sum(DurationMs * 2) by strlen(Name)",
    "AppRequests | summarize arg_max(TimeGenerated, *) by Name",
    "AppRequests | summarize arg_min(TimeGenerated, *) by OperationId, Name",
    "AppRequests | summarize percentiles(DurationMs, 50, 99.9), percentile(ItemCount, 5), x = arg_min(DurationMs, Name, ItemCount)",
    "AppRequests | summarize (t, n) = arg_max(TimeGenerated, Name) by OperationId",
    "AppRequests | summarize min(DurationMs), max(DurationMs), variance(DurationMs), dcountif(UserId, Success), make_bag(Properties), hll(Name)",
    "AppRequests | summarize count() by tostring(Properties.a), ResultCode",
    "AppRequests | summarize sum(ItemCount), sum(_BilledSize), sum(toint(Success)) by Success",
    "AppRequests | summarize hint.strategy=shuffle count() by Name",
    "AppRequests | summarize make_list(Name, 10), make_set_if(Name, Success), count_distinct(Name), take_any(*)",
    "AppRequests | project-away Prop*, ItemCount",
    "AppRequests | project-keep *Id, Name",
    "AppRequests | project-rename Title = Name, Took = DurationMs",
    "AppRequests | project-reorder Success, Name",
    "AppRequests | project-reorder Client* asc",
    "AppRequests | project Name, DurationMs, Id | project-reorder * desc",
    "AppRequests | distinct Name, Success",
    "AppRequests | project Name, Success | distinct *",
    "AppRequests | count",
    "AppRequests | top 5 by DurationMs desc",
    "AppRequests | sort by TimeGenerated asc | take 3",
    "AppRequests | getschema",
    "AppRequests | getschema kind=csl",
    "AppRequests | join kind=inner (AppDependencies) on OperationId",
    "AppRequests | join (AppDependencies | project OperationId, Target) on $left.OperationId == $right.OperationId",
    "AppRequests | join kind=leftsemi AppDependencies on OperationId",
    "AppRequests | join kind=rightanti (Heartbeat) on TimeGenerated",
    "AppRequests | join kind=leftouter (AppTraces | project OperationId, Message) on OperationId | project-away OperationId1",
    "AppRequests | summarize count() by Name | join kind=inner (AppDependencies | summarize count() by Name) on Name",
    "AppRequests | lookup (AppDependencies | project OperationId, Target) on OperationId",
    "AppRequests | lookup kind=leftouter (Heartbeat | project TimeGenerated, Computer) on $left.TimeGenerated == $right.TimeGenerated",
    "union AppRequests, Heartbeat",
    "union withsource=TableName AppRequests, AppTraces",
    "Heartbeat | union AppTraces",
    "union kind=inner AppRequests, AppDependencies",
    "union AppRequests, AppMetrics",
    "union App*",
    "union (AppRequests | project Name), (Heartbeat | project Computer)",
    "union (AppRequests | project X = Name), (AppRequests | project X = ItemCount)",
    "AppRequests | mv-expand Properties",
    "AppRequests | mv-expand with_itemindex=i p = Properties to typeof(string)",
    "AppRequests | mv-expand Properties, Measurements limit 10",
    "AppRequests | parse Name with 'a' x ' b' y:int *",
    "AppRequests | parse-where Url with * '://' host '/' *",
    "AppRequests | parse-kv ResultCode as (a: long, b: string) with (pair_delimiter=',', kv_delimiter='=')",
    "AppRequests | make-series n = count() default = 0 on TimeGenerated step 1h by Name",
    "AppRequests | make-series avg(DurationMs) on TimeGenerated from ago(1d) to now() step 1h",
    "let t = AppRequests | where Success;\nt | project Name",
    "let f = () { AppRequests | project Name };\nf()",
    // A function's columns are made once: both calls have the same `Column1`.
    "let f = () { AppRequests | project n = ItemCount, ItemCount + 1 };\nunion f(), f()",
    "let f = () { AppRequests | project n = ItemCount, ItemCount + 1 };\nunion (f() | extend n * 2), (f() | extend n * 3)",
    "let f = view () { Heartbeat };\nf | count",
    "let n = 5;\nAppRequests | take n | project Name",
    "let k = 2.5;\nAppRequests | project x = k",
    "let t = materialize(Heartbeat);\nt",
    "print 1, x = 2, strlen('a')",
    "range i from 1 to 10 step 1",
    "range t from ago(1d) to now() step 1h",
    "datatable (a: int, ['b c']: string) [1, 'x']",
    "AppRequests | serialize n = row_number()",
    "AppRequests | sample-distinct 5 of Name",
    "AppRequests | as R | where Success",
    "AppRequests | summarize Requests = count() by bin(TimeGenerated, 5m) | render timechart",
    "AppRequests | where TimeGenerated > ago(1h) | summarize avg(DurationMs) by Name, bin(TimeGenerated, 1m) | top 10 by avg_DurationMs",
    "AppRequests | join kind=fullouter (AppDependencies) on OperationId",
    "AppRequests | join kind=rightouter (Heartbeat) on TimeGenerated",
    "AppRequests | join (AppRequests) on Id",
    "AppRequests | project Id, Name | join (AppRequests | project Id, Name) on Id | join (AppRequests | project Id, Name) on Id",
    "AppRequests | project Id, Name, Name1 = 1 | join (AppRequests | project Id, Name) on Id",
    "AppRequests | join kind=inner (AppDependencies) on OperationId, Name",
    "AppRequests | join hint.strategy=broadcast (AppDependencies) on OperationId",
    "AppRequests | lookup AppDependencies on OperationId, Name",
    "AppRequests | lookup kind=inner (AppTraces) on OperationId",
    "datatable (a: int, b: string) [1, 'x'] | join kind=inner (AppRequests) on $left.a == $right.ItemCount",
    "AppRequests | union (AppDependencies | where Success)",
    "let v = view () { AppTraces | project Message };\nunion v, (Heartbeat | project Computer)",
    "AppRequests | mv-expand bagexpansion=array Properties",
    "AppRequests | mv-expand kind=array Properties",
    "AppRequests | parse kind=simple Url with 'https://' Host:string '/' Path",
    "AppRequests | summarize n = count() by Name | extend Name = strlen(Name)",
    "AppRequests | summarize count() by Name, bin(TimeGenerated, 1h), bin(TimeGenerated, 1d)",
    "AppRequests | extend Name1 = 1 | join (AppRequests) on Id",
    "AppRequests | summarize arg_max(TimeGenerated, *) by Name, Id",
    "AppRequests | summarize take_any(*) by Name",
    "AppRequests | distinct Name, tostring(Properties.a)",
    "print x = 1 | extend y = x * 2",
    "range x from 1 to 3 step 1 | extend y = x * 1.5 | summarize sum(y)",
    "AppRequests | extend p = parse_json(tostring(Properties)) | project p.a, p.b.c",
    "AppRequests | project Name | extend Name = 1",
    "AppRequests | summarize count() by Name | project-reorder count_",
    "AppRequests | getschema | project ColumnName",
    "AppRequests | top 3 by DurationMs | count",
    "AppRequests | sample 5 | project Name",
    "AppRequests | where Name startswith 'a' | summarize avg(DurationMs), max(DurationMs) by bin(TimeGenerated, 1h) | extend ratio = max_DurationMs / avg_DurationMs",
    "AppRequests | mv-expand Properties | extend k = tostring(Properties)",
    "AppRequests | extend t = TimeGenerated | summarize min(t), max(t)",
    "AppRequests | make-series kind=nonempty n = count(), avg(DurationMs) on TimeGenerated step 1d by Name, Success",
    "AppRequests | project-rename Title = Name | project-away Title",
    "AppRequests | project a = Name, b = Url | union (AppTraces | project a = Message, c = SeverityLevel)",
    "requests | summarize count() by bin(timestamp, 1h), success",
    "requests | extend Region = tostring(customDimensions.Region) | summarize dcount(user_Id) by Region",
    "traces | where severityLevel >= 3 | project timestamp, message, severityLevel",
    "exceptions | summarize arg_max(timestamp, type, outerMessage) by problemId",
    "dependencies | summarize percentiles(duration, 50, 95) by target",
    // A function's body numbers its unnamed columns on its own, sees the `let`s before it
    // only, and its parameters in place of the names around it.
    "let f = () { AppRequests | project ItemCount + 1 };\nf() | join (f()) on Column1 | extend Column1 * 2",
    "let f = () { Heartbeat | take 1 };\nlet Heartbeat = AppRequests;\nf()",
    "let T2 = AppRequests;\nlet f = () { T2 | project Name };\nlet g = () { let T2 = Heartbeat; f() };\ng()",
    "let f = () { AppRequests | project Name };\nlet g = () { let f = () { Heartbeat }; f() };\ng()",
    "let f = () { AppRequests | extend 1 };\nlet Column1 = 5;\nf() | extend 2",
    "let f = (k:long) { AppRequests | extend k * 2 };\nunion f(1), f(2)",
    "let f = () { Heartbeat | project TimeGenerated + 1h };\nAppRequests | project ItemCount + 1 | union f()",
    "let a = AppRequests | extend 1;\nlet f = () { Heartbeat | extend 2 };\nf()",
    "let f = (T:(*)) { T | extend z = 1 };\nf(Heartbeat)",
    "let n = 5;\nlet f = (n:string) { print v = n };\nf('a')",
    "let Column1 = 5;\nlet f = () { AppRequests | extend 1 };\nf()",
    "let f = (T:(*)) { T | extend z = 1 };\nunion f(Heartbeat), f(AppRequests)",
    "let f = (T:(Name:string)) { T | project Name, x = 1 };\nf(AppRequests)",
    // `parse` into a column the input has replaces it in place.
    "T | parse x with a:long '/' c",
    "T | parse x with c:long '/' c",
    "T | parse x with a '/' a:long",
];

/// Scalar calls, each projected alone (`AppRequests | project <call>`): the name KQL gives its
/// column and its type.
const CALLS: &[&str] = &[
    "tohex(ItemCount)",
    "todynamic(ResultCode)",
    "toobject(ResultCode)",
    "tolong(ResultCode)",
    "toint(ResultCode)",
    "toreal(ResultCode)",
    "todouble(ResultCode)",
    "todatetime(ResultCode)",
    "totimespan(ResultCode)",
    "totime(ResultCode)",
    "tobool(ResultCode)",
    "toboolean(ResultCode)",
    "todecimal(ResultCode)",
    "toguid(ResultCode)",
    "tostring(ItemCount)",
    "parse_csv(Name)",
    "parsejson(Name)",
    "parse_json(Name)",
    "parse_xml(Name)",
    "format_datetime(TimeGenerated, 'yyyy')",
    "format_timespan(totimespan(ResultCode), 'hh')",
    "startofday(TimeGenerated)",
    "startofweek(TimeGenerated)",
    "startofmonth(TimeGenerated)",
    "startofyear(TimeGenerated)",
    "endofday(TimeGenerated)",
    "bin(DurationMs, 10)",
    "bin(ItemCount, 10)",
    "bin(TimeGenerated, 1h)",
    "floor(DurationMs, 10)",
    "bin_at(TimeGenerated, 1h, now())",
    "binary_and(ItemCount, 1)",
    "binary_or(ItemCount, 1)",
    "binary_xor(ItemCount, 1)",
    "binary_not(ItemCount)",
    "binary_shift_left(ItemCount, 1)",
    "binary_shift_right(ItemCount, 1)",
    "bitset_count_ones(ItemCount)",
    "round(DurationMs)",
    "round(ItemCount, 1)",
    "round(ItemCount)",
    "round(DurationMs, 2)",
    "ceiling(ItemCount)",
    "ceiling(DurationMs)",
    "sqrt(DurationMs)",
    "log(DurationMs)",
    "log2(DurationMs)",
    "log10(DurationMs)",
    "exp(DurationMs)",
    "exp2(DurationMs)",
    "exp10(DurationMs)",
    "cos(DurationMs)",
    "sin(DurationMs)",
    "tan(DurationMs)",
    "acos(DurationMs)",
    "asin(DurationMs)",
    "atan(DurationMs)",
    "atan2(DurationMs, 1.0)",
    "abs(DurationMs)",
    "abs(ItemCount)",
    "gamma(DurationMs)",
    "loggamma(DurationMs)",
    "format_bytes(ItemCount)",
    "pow(DurationMs, 2)",
    "strlen(Name)",
    "string_size(Name)",
    "gettype(Name)",
    "repeat(Name, 2)",
    "treepath(Properties)",
    "column_ifexists('Name', '')",
    "ingestion_time()",
    "strcat(Name, 'x')",
    "strcat_delim('-', Name, Url)",
    "tolower(Name)",
    "trim_end(' ', Name)",
    "replace_regex(Name, 'a', 'b')",
    "url_encode(Name)",
    "url_decode(Name)",
    "base64_encode_tostring(Name)",
    "reverse(Name)",
    "translate('a', 'b', Name)",
    "hash_sha256(Name)",
    "hash_md5(Name)",
    "indexof_regex(Name, 'a')",
    "datetime_add('day', 1, TimeGenerated)",
    "unixtime_seconds_todatetime(ItemCount)",
    "isnotempty(Name)",
    "isnull(ItemCount)",
    "isnotnull(ItemCount)",
    "isnan(DurationMs)",
    "isinf(DurationMs)",
    "isfinite(DurationMs)",
    "not(Success)",
    "ipv4_is_private(ClientIP)",
    "parse_url(Url)",
    "parse_urlquery(Url)",
    "parse_path(Url)",
    "extract_all('(a)', Name)",
    "pack('a', Name)",
    "bag_pack('a', Name)",
    "bag_merge(Properties, Measurements)",
    "array_concat(pack_array(1), pack_array(2))",
    "array_slice(pack_array(1, 2), 0, 1)",
    "zip(pack_array(1), pack_array(2))",
    "set_union(pack_array(1), pack_array(2))",
    "pi()",
    "degrees(DurationMs)",
    "radians(DurationMs)",
    "geo_distance_2points(1.0, 2.0, 3.0, 4.0)",
    "iff(Success, 1, 2)",
    "iff(Success, Name, Url)",
    "case(Success, 'a', 'b')",
    "coalesce(ItemCount, 0)",
    "coalesce(ItemCount, toint(1))",
    "max_of(DurationMs, 1.0)",
    "max_of(ItemCount, 1.5)",
    "min_of(ItemCount, 1)",
    "make_datetime(2026, 12, 3)",
    "make_timespan(1, 2)",
    "dynamic(null)",
    "datetime(2026-12-03)",
    "1.5",
    "'text'",
    "true",
    "1h",
    "ItemCount > 1",
    "Name has 'a'",
    "TimeGenerated - ago(1h)",
    "ItemCount * 1.5",
    "ItemCount % 2",
    "DurationMs / ItemCount",
    "Properties.a.b",
    "Properties['a b']",
    "toint(Properties.a)",
];

/// Aggregations, each summarized alone (`AppRequests | summarize <aggregation>`).
const AGGREGATES: &[&str] = &[
    "count()",
    "countif(Success)",
    "dcount(Name)",
    "dcountif(Name, Success)",
    "sum(ItemCount)",
    "sum(DurationMs)",
    "sumif(ItemCount, Success)",
    "avg(DurationMs)",
    "avg(ItemCount)",
    "avgif(DurationMs, Success)",
    "min(TimeGenerated)",
    "minif(DurationMs, Success)",
    "max(Name)",
    "maxif(ItemCount, Success)",
    "stdev(DurationMs)",
    "stdevif(DurationMs, Success)",
    "stdevp(DurationMs)",
    "variance(ItemCount)",
    "varianceif(DurationMs, Success)",
    "variancep(DurationMs)",
    "make_list(Name)",
    "make_list_if(Name, Success)",
    "make_list_with_nulls(Name)",
    "make_set(Name)",
    "make_set_if(Name, Success)",
    "make_bag(Properties)",
    "make_bag_if(Properties, Success)",
    "buildschema(Properties)",
    "hll(Name)",
    "hll_if(Name, Success)",
    "tdigest(DurationMs)",
    "percentile(DurationMs, 50)",
    "percentiles(ItemCount, 50, 90)",
    "percentiles_array(DurationMs, 50, 90)",
    "take_any(Name)",
    "take_any(Name, ItemCount)",
    "take_anyif(Name, Success)",
    "any(Name)",
    "binary_all_and(ItemCount)",
    "binary_all_or(ItemCount)",
    "binary_all_xor(ItemCount)",
    "count_distinct(Name)",
    "count_distinctif(Name, Success)",
    "makelist(Name)",
    "makeset(Name)",
    "arg_max(DurationMs, Name)",
    "arg_min(DurationMs, Name, ItemCount * 2)",
    "arg_max(DurationMs + 1, Name)",
    "percentilew(DurationMs, ItemCount, 50)",
    "percentilesw(DurationMs, ItemCount, 50, 90)",
    "percentilesw_array(DurationMs, ItemCount, 50, 90)",
    "count() by bin(TimeGenerated, 1d)",
];

/// The queries of the KQL module's tests (lexer, highlighting, blocks, names, masking), made
/// whole where a test has only a part of one, on the tables of [`EXTRA_TABLES`] and A1's.
const QUERIES: &[&str] = &[
    "requests | where success == false and name !has 'x' | project-away id",
    "T | mv-expand x",
    "T | where b in~ ('a') and b !in~ ('1')",
    "T | where not(a != 1) and b =~ 'z' and b !~ 'w' and a <> 2 and a <= 3 and a >= 4",
    "T | join (U) on $left.a == $right.a",
    "let f = (a: long, b: long) { a + b };\nprint f(1, 2)",
    "T | extend y = x.b, z = x['key']",
    "T | project ['my col'] = a, [\"a-b\"] = b",
    "print dynamic(['a', 'b'])",
    "print a = 1, b = 1.5, c = 1e10, d = 1.5e-3, e = 0x1F, f = 2d, g = 1.5h, h = 5m, i = 30s, j = 100ms, k = 10microsecond, l = 20tick, \
     m = 1hour, n = 2days, o = 3minutes, p = 1millisecond, q = 5microseconds, r = 10ticks, s = 7sec",
    "print datetime(2026-12-01 10:00:00), datetime(null), timespan(1.02:03:04), time(1d), guid(74be27de-1e4e-49d9-b579-fe0b331d3642), todatetime('2026-12-01')",
    "print dynamic({\"a\": [1]})",
    r#"print 'a\'b', "c\"d", 'e', @'a\', @"a""b""#,
    r#"print h'a', H"b", h@'c\', H@"d""#,
    "print ```a\n\nb``` , x = 1",
    "print x = 1 // a comment",
    "requests | take 5",
    "requests | summarize count() by bin(timestamp, 1h) | render timechart",
    "requests\n| render piechart with (title='x | render')",
    "requests | take 5;",
    "requests | take 5 // last words",
    "let n = 5;\nset truncationmaxrecords = 10;\nrequests | take n;\n",
    "union (T | render table), U",
    "// c\nT // x\n| where a == 1 // y",
    "print x = ```a\n\nb```",
    "T | fork (take 1) (take 2)",
    "T | facet by a",
    "T | where ['fork'] == 1",
    "requests | where timestamp > ago(1h) and name has h'k' // c",
    "T | project-away ['a b']",
    "print 'Server=x;Password=abc;Database=d'",
    "print @'https://a/b?sv=1&SIG=xyz%2B&se=2'",
    "print ```\nPassword=multi\n```",
    "requests | where name has 'password' | project password = 1",
    "print h = 1, x = 'h'",
    "T | where sig == 'a'",
    "requests\n| take 5",
    "let x = 1;\ntraces | take x",
    "print x = ```first\n\nthird```\n| take 1",
    "T1\n| take 1",
    "T2 | take 2",
    "T3",
    "dependencies",
    "AppRequests\n| where Success == false",
    "// failed\nlet n = 5;\nset truncationmaxrecords = 10;\nrequests | take n",
    "['Custom Logs_CL'] | take 5",
    "print x = 1",
    "traces\n| take 5",
];

/// Texts the check (`getschema_query`) is tested on: the query it makes of each must be one the
/// server takes.
const CHECKED: &[&str] = &[
    "requests | take 5",
    "requests | summarize count() by bin(timestamp, 1h) | render timechart",
    "requests\n| render piechart with (title='x | render')",
    "requests | take 5;",
    "requests | take 5 // last words",
    "let n = 5;\nset truncationmaxrecords = 10;\nrequests | take n;\n",
    "T | take 1; let x = 1",
    "union (T | render table), U",
    "// c\nT // x\n| where a == 1 // y",
    "print x = ```a\n\nb```",
    "T | where ['fork'] == 1",
];

/// Tables the tests' queries name besides A1's, with their columns.
const EXTRA_TABLES: &[(&str, &[(&str, &str)])] = &[
    ("T", &[("a", "long"), ("b", "string"), ("x", "dynamic"), ("fork", "long"), ("sig", "string"), ("a b", "string")]),
    ("U", &[("a", "long")]),
    ("T1", &[("a", "long")]),
    ("T2", &[("a", "long")]),
    ("T3", &[("a", "long")]),
    ("Custom Logs_CL", &[("a", "long")]),
];

/// The tables: A1's recorded metadata of a workspace and of an Application Insights resource,
/// and [`EXTRA_TABLES`], each with its columns' names and types, in order.
fn tables() -> Vec<(String, Vec<(String, String)>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs");
    let mut out = Vec::new();
    for file in ["meta-la-cut.json", "meta-ai.json"] {
        let meta: Value = serde_json::from_slice(&std::fs::read(dir.join(file)).unwrap()).unwrap();
        for t in meta["tables"].as_array().unwrap() {
            let cols = t["columns"].as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap().to_string(), c["type"].as_str().unwrap().to_string()));
            out.push((t["name"].as_str().unwrap().to_string(), cols.collect()));
        }
    }
    for (name, cols) in EXTRA_TABLES {
        out.push((name.to_string(), cols.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect()));
    }
    out
}

/// The tables as completion's catalog sees them, all loaded.
struct Tables(HashMap<String, Vec<Column>>, Vec<String>);

impl Catalog for Tables {
    fn columns(&self, name: &str) -> TableColumns {
        match self.0.get(name) {
            Some(cols) => TableColumns::Known(cols.clone()),
            None => TableColumns::NotATable,
        }
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Some(self.1.clone())
    }
}

/// A name as KQL writes it: bracketed unless it is a plain identifier.
fn quoted(name: &str) -> String {
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain { name.to_string() } else { format!("['{}']", name.replace('\\', "\\\\").replace('\'', "\\'")) }
}

/// The server's error message in an answer it refused.
fn message(err: &str) -> String {
    let json = err.split_once(": ").map_or(err, |(_, b)| b);
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| v["error"]["@message"].as_str().map(str::to_string))
        .unwrap_or_else(|| err.chars().take(300).collect())
}

/// The columns of `query` as the server's `getschema` gives them: name and type.
fn server_columns(kusto: &Kusto, query: &str) -> Result<Vec<(String, String)>, String> {
    let answer = kusto.query(&format!("{query}\n| getschema")).map_err(|e| message(&e))?;
    let v: Value = serde_json::from_str(&answer).map_err(|e| e.to_string())?;
    let rows = v["Tables"][0]["Rows"].as_array().ok_or("no rows")?;
    Ok(rows.iter().map(|r| (r[0].as_str().unwrap_or_default().to_string(), r[3].as_str().unwrap_or_default().to_string())).collect())
}

#[test]
#[ignore = "needs Docker and the Kustainer image (about 3.5 GB)"]
fn kustainer_agrees_with_the_columns_through_the_pipes() {
    let begun = Instant::now();
    let kusto = Kusto::start();
    eprintln!("Kustainer {} answered {:?} after its start ({:?} with the pull, if any)", kusto.name(), kusto.ready_after, begun.elapsed());

    let tables = tables();
    let created = Instant::now();
    for (name, cols) in &tables {
        let cols: Vec<String> = cols.iter().map(|(n, t)| format!("{}: {t}", quoted(n))).collect();
        let csl = format!(".create table {} ({})", quoted(name), cols.join(", "));
        kusto.mgmt(&csl).unwrap_or_else(|e| panic!("{csl}: {}", message(&e)));
    }
    eprintln!("{} tables created in {:?}", tables.len(), created.elapsed());
    let catalog = Tables(
        tables
            .iter()
            .map(|(n, cols)| (n.clone(), cols.iter().map(|(c, t)| Column { name: c.clone(), ty: Some(t.clone()), table: Some(n.clone()) }).collect()))
            .collect(),
        tables.iter().map(|(n, _)| n.clone()).collect(),
    );

    let mut wrong = Vec::new();
    let mut untyped = Vec::new();
    let calls = CALLS.iter().map(|c| format!("AppRequests | project {c}"));
    let aggregates = AGGREGATES.iter().map(|a| format!("AppRequests | summarize {a}"));
    let pipelines: Vec<String> = CORPUS.iter().map(|q| q.to_string()).chain(calls).chain(aggregates).collect();
    for q in &pipelines {
        let predicted = kql::block_shape(q, &catalog);
        let server = match server_columns(&kusto, q) {
            Ok(s) => s,
            Err(e) => {
                wrong.push(format!("{q}\n  the server refused it: {e}"));
                continue;
            }
        };
        if !predicted.exact {
            wrong.push(format!("{q}\n  predicted not exact"));
        }
        let names: Vec<&str> = predicted.columns.iter().map(|c| c.name.as_str()).collect();
        let theirs: Vec<&str> = server.iter().map(|(n, _)| n.as_str()).collect();
        if names != theirs {
            wrong.push(format!("{q}\n  predicted {names:?}\n  server    {theirs:?}"));
            continue;
        }
        for (c, (_, ty)) in predicted.columns.iter().zip(&server) {
            match &c.ty {
                Some(t) if t != ty => wrong.push(format!("{q}\n  {}: predicted {t}, server {ty}", c.name)),
                Some(_) => {}
                None => untyped.push(format!("{q}: {} ({ty})", c.name)),
            }
        }
    }
    eprintln!("{} pipelines compared; {} columns without a predicted type:", pipelines.len(), untyped.len());
    for u in &untyped {
        eprintln!("  {u}");
    }

    for q in QUERIES {
        if let Err(e) = kusto.query(q) {
            wrong.push(format!("{q}\n  the server refused it: {}", message(&e)));
        }
    }
    for text in CHECKED {
        let Ok(q) = kql::getschema_query(text) else { continue };
        if let Err(e) = kusto.query(&q) {
            wrong.push(format!("{q}\n  (the check of {text:?}) the server refused it: {}", message(&e)));
        }
    }
    eprintln!("{} queries and {} checks run", QUERIES.len(), CHECKED.len());
    assert!(wrong.is_empty(), "{} disagreements:\n{}", wrong.len(), wrong.join("\n"));
}
