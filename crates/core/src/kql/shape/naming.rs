//! The names KQL gives the columns a query does not name, and the types of values, as tables:
//! which function names its result after what, which types a result has, and how arithmetic
//! and literals are typed.

/// How a function names the column of its result when the query names none.
pub(super) enum Naming {
    /// Its first argument's name after a prefix: `count_`, `avg_x`, `list_x`.
    Prefix(&'static str),
    /// Its first argument's name.
    First,
    /// Its only argument's name.
    Only,
    /// The column its first argument names as a string (`column_ifexists("x", …)`).
    IfColumn,
    /// A name of its own.
    Fixed(&'static str),
    /// No name: `Column1` and so on.
    None,
}

/// The functions that name their result after their first argument, as KQL does. Kustainer
/// names `pow`, `exp10` and `format_bytes` `Column1` instead.
const NAMED_AFTER_FIRST: &[&str] = &[
    "split", "tostring", "tohex", "todynamic", "toobject", "tolong", "toint", "toreal", "todouble", "todatetime", "totimespan", "totime", "tobool",
    "toboolean", "todecimal", "toguid", "parse_csv", "parsejson", "parse_json", "parse_xml", "format_datetime", "format_timespan", "startofday", "bin",
    "floor", "bin_at", "binary_and", "binary_or", "binary_xor", "binary_not", "binary_shift_right", "binary_shift_left", "bitset_count_ones", "series_fir",
    "series_outliers", "series_iir", "series_fill_backward", "series_fill_forward", "series_fill_const", "series_fill_linear", "round", "ceiling", "sqrt",
    "log", "log2", "log10", "exp", "exp2", "cos", "sin", "tan", "acos", "asin", "atan", "atan2", "abs", "rand", "gamma", "loggamma", "erf", "erfc",
    "passthrough", "binary_all_or", "binary_all_and", "binary_all_xor", "take_anyif",
];

/// The functions that name their result with their own name before their first argument's.
const NAMED_AFTER_SELF: &[&str] = &[
    "strlen", "string_size", "percentile_tdigest", "dcount_hll", "repeat", "sum", "sumif", "cnt", "count", "countif", "dcount", "dcountif", "tdigest", "hll",
    "hll_if", "hll_merge", "min", "minif", "max", "maxif", "avg", "avgif", "count_distinct", "count_distinctif", "stdev", "stdevif", "stdevp", "variance",
    "varianceif", "variancep", "variancepif", "covariance", "covarianceif", "covariancep", "covariancepif", "any", "anyif",
];

pub(super) fn naming(f: &str) -> Naming {
    if let Some(own) = NAMED_AFTER_SELF.iter().find(|n| **n == f) {
        return Naming::Prefix(own);
    }
    match f {
        "treepath" => Naming::Prefix("tree"),
        "gettype" => Naming::Prefix("type"),
        "percentiles_array" | "percentilesw_array" => Naming::Prefix("percentiles"),
        "percentiles_array_tdigest" => Naming::Prefix("percentile_tdigest"),
        "tdigest_merge" | "merge_tdigest" => Naming::Prefix("merge_tdigests"),
        "makelist" | "make_list" | "make_list_if" | "make_list_with_nulls" => Naming::Prefix("list"),
        "makeset" | "make_set" | "make_set_if" => Naming::Prefix("set"),
        "make_dictionary" => Naming::Prefix("dictionary"),
        "make_bag" | "make_bag_if" => Naming::Prefix("bag"),
        "buildschema" => Naming::Prefix("schema"),
        "make_datetime" | "make_timespan" => Naming::Only,
        "columnifexists" | "column_ifexists" => Naming::IfColumn,
        "ingestion_time" => Naming::Fixed("$IngestionTime"),
        "row_id" => Naming::Fixed("$RowId"),
        f if NAMED_AFTER_FIRST.contains(&f) => Naming::First,
        _ => Naming::None,
    }
}

/// The aggregations whose result is a row of several columns: `arg_max(t, a, b)` gives `t`,
/// `a` and `b`; `percentiles(x, 50, 95)` gives `percentile_x_50` and `percentile_x_95`.
pub(super) const TUPLES: &[&str] = &["arg_max", "arg_min", "take_any", "percentile", "percentiles", "percentilew", "percentilesw"];

/// A type name as KQL's results name it: `double` is `real`, `boolean` is `bool` and so on.
pub(super) fn type_name(t: &str) -> Option<&'static str> {
    Some(match t {
        "bool" | "boolean" => "bool",
        "datetime" | "date" => "datetime",
        "decimal" => "decimal",
        "real" | "double" | "float" => "real",
        "dynamic" => "dynamic",
        "guid" | "uniqueid" => "guid",
        "int" => "int",
        "long" | "int64" => "long",
        "string" => "string",
        "timespan" | "time" => "timespan",
        _ => return None,
    })
}

/// The type a function's result has, where it does not depend on its arguments.
pub(super) fn result_type(f: &str) -> Option<&'static str> {
    Some(match f {
        "tostring"
        | "strcat"
        | "strcat_delim"
        | "strcat_array"
        | "substring"
        | "tolower"
        | "toupper"
        | "trim"
        | "trim_start"
        | "trim_end"
        | "replace_string"
        | "replace_regex"
        | "replace"
        | "extract"
        | "format_datetime"
        | "format_timespan"
        | "url_encode"
        | "url_decode"
        | "url_encode_component"
        | "base64_encode_tostring"
        | "base64_decode_tostring"
        | "strrep"
        | "reverse"
        | "translate"
        | "tohex"
        | "gettype"
        | "hash_sha256"
        | "hash_md5"
        | "hash_sha1"
        | "format_bytes"
        | "current_principal"
        | "current_database"
        | "parse_version"
        | "ipv4_netmask_suffix" => "string",
        "strlen" | "string_size" | "countof" | "indexof" | "indexof_regex" | "array_length" | "hash" | "datetime_diff" | "binary_and" | "binary_or"
        | "binary_xor" | "binary_not" | "binary_shift_left" | "binary_shift_right" | "bitset_count_ones" | "dcount_hll" | "estimate_data_size"
        | "row_number" | "tolong" | "array_index_of" | "has_any_index" | "count" | "countif" | "dcount" | "dcountif" | "count_distinct"
        | "count_distinctif" | "cnt" => "long",
        "getyear" | "getmonth" | "hourofday" | "dayofmonth" | "dayofyear" | "monthofyear" | "weekofyear" | "week_of_year" => "long",
        "toint" => "int",
        "todouble"
        | "toreal"
        | "sqrt"
        | "log"
        | "log10"
        | "log2"
        | "exp"
        | "exp2"
        | "exp10"
        | "pow"
        | "rand"
        | "sin"
        | "cos"
        | "tan"
        | "acos"
        | "asin"
        | "atan"
        | "atan2"
        | "pi"
        | "degrees"
        | "radians"
        | "gamma"
        | "loggamma"
        | "geo_distance_2points"
        | "stdev"
        | "stdevif"
        | "stdevp"
        | "variance"
        | "varianceif"
        | "variancep"
        | "variancepif"
        | "percentrank_tdigest" => "real",
        "now"
        | "ago"
        | "todatetime"
        | "datetime_add"
        | "startofday"
        | "startofweek"
        | "startofmonth"
        | "startofyear"
        | "endofday"
        | "endofweek"
        | "endofmonth"
        | "endofyear"
        | "make_datetime"
        | "unixtime_seconds_todatetime"
        | "unixtime_milliseconds_todatetime"
        | "unixtime_microseconds_todatetime"
        | "unixtime_nanoseconds_todatetime"
        | "datetime_utc_to_local"
        | "datetime_local_to_utc"
        | "ingestion_time" => "datetime",
        "totimespan" | "totime" | "make_timespan" | "dayofweek" => "timespan",
        "tobool" | "toboolean" | "isempty" | "isnotempty" | "isnull" | "isnotnull" | "isnan" | "isinf" | "isfinite" | "not" | "ipv4_is_private"
        | "ipv4_is_in_range" | "ipv4_is_match" | "ipv6_is_match" | "bag_has_key" | "set_has_element" | "isascii" | "isutf8" => "bool",
        "todynamic"
        | "toobject"
        | "parse_json"
        | "parsejson"
        | "parse_xml"
        | "parse_csv"
        | "parse_url"
        | "parse_urlquery"
        | "parse_path"
        | "parse_user_agent"
        | "split"
        | "extract_all"
        | "pack"
        | "pack_array"
        | "bag_pack"
        | "bag_keys"
        | "bag_merge"
        | "bag_remove_keys"
        | "bag_set_key"
        | "pack_all"
        | "array_concat"
        | "array_slice"
        | "array_sort_asc"
        | "array_sort_desc"
        | "array_reverse"
        | "array_split"
        | "set_union"
        | "set_intersect"
        | "set_difference"
        | "zip"
        | "dynamic"
        | "make_list"
        | "make_list_if"
        | "make_list_with_nulls"
        | "makelist"
        | "make_set"
        | "make_set_if"
        | "makeset"
        | "make_bag"
        | "make_bag_if"
        | "make_dictionary"
        | "buildschema"
        | "hll"
        | "hll_if"
        | "hll_merge"
        | "tdigest"
        | "tdigest_merge"
        | "merge_tdigest"
        | "percentiles_array"
        | "percentilesw_array"
        | "repeat"
        | "treepath" => "dynamic",
        "toguid" | "new_guid" => "guid",
        "todecimal" => "decimal",
        _ => return None,
    })
}

/// The type of `a op b` for an arithmetic `op`, as far as the operands' types tell it.
pub(super) fn arithmetic(op: &str, a: &str, b: &str) -> Option<&'static str> {
    let number = |t: &str| matches!(t, "int" | "long" | "real" | "decimal");
    Some(match (a, b) {
        ("datetime", "datetime") if op == "-" => "timespan",
        ("datetime", "timespan") | ("timespan", "datetime") if matches!(op, "+" | "-") => "datetime",
        ("timespan", "timespan") if op == "/" => "real",
        ("timespan", "timespan") => "timespan",
        ("timespan", n) | (n, "timespan") if number(n) && matches!(op, "*" | "/") => "timespan",
        (x, y) if number(x) && number(y) => {
            if x == "real" || y == "real" {
                "real"
            } else if x == "decimal" || y == "decimal" {
                "decimal"
            } else if x == "long" || y == "long" {
                "long"
            } else {
                "int"
            }
        }
        _ => return None,
    })
}

/// The words and operators that make an expression a condition.
pub(super) const CONDITIONS: &[&str] = &[
    "==", "!=", "<>", "<", ">", "<=", ">=", "=~", "!~", "and", "or", "between", "!between", "contains", "!contains", "contains_cs", "!contains_cs", "endswith",
    "!endswith", "endswith_cs", "!endswith_cs", "has", "!has", "has_cs", "!has_cs", "has_all", "has_any", "hasprefix", "!hasprefix", "hasprefix_cs",
    "!hasprefix_cs", "hassuffix", "!hassuffix", "hassuffix_cs", "!hassuffix_cs", "in", "!in", "in~", "!in~", "matches", "startswith", "!startswith",
    "startswith_cs", "!startswith_cs",
];

/// The type of a number token: a typed literal (`datetime(…)`, `long(…)`, `bool(…)` …) has the
/// type it names, a number with a unit is a timespan, one with a point or an exponent a real,
/// else a `long`.
pub(super) fn number_type(text: &str) -> &'static str {
    // The lexer makes a number token of a typed literal's word only ([`crate::kql::lexer::LITERALS`]).
    if let Some(t) = text.split_once('(').and_then(|(word, _)| type_name(word)) {
        return t;
    }
    if text.starts_with("0x") || text.starts_with("0X") {
        "long"
    } else if text.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.').chars().next().is_some_and(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
        || text.ends_with(|c: char| c.is_ascii_alphabetic())
    {
        "timespan"
    } else if text.contains(['.', 'e', 'E']) {
        "real"
    } else {
        "long"
    }
}
