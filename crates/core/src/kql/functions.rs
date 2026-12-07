//! The words the gate's walk of a block (`super::sources`) reads a call and a table place by:
//! which functions a block of the MCP client's may call, which words before a group are
//! keywords and no call, and which words start a query or stand between two operands.

use super::words::{AGGREGATIONS, SCALAR_FUNCTIONS, STRING_OPERATORS, TYPES};

/// The functions of KQL's own that the walk lets a block call, beside the lists of
/// [`super::words`]: each is one `.create function` refuses as "reserved" on Kustainer
/// (2026-12-03), so no saved function has its name. Found with Microsoft's list of scalar
/// functions; `kql_kustainer_mcp.rs` asks the server again for every name the walk lets
/// through.
const MORE_FUNCTIONS: &[&str] = &[
    "around",
    "covariance",
    "covarianceif",
    "covariancep",
    "covariancepif",
    "extent_id",
    "extent_tags",
    "geo_closest_point_on_line",
    "geo_closest_point_on_polygon",
    "geo_from_wkt",
    "geo_geohash_neighbors",
    "geo_h3cell_children",
    "geo_h3cell_level",
    "geo_h3cell_neighbors",
    "geo_h3cell_parent",
    "geo_h3cell_rings",
    "geo_info_from_ip_address",
    "geo_intersection_2lines",
    "geo_intersection_2polygons",
    "geo_intersection_line_with_polygon",
    "geo_intersects_2lines",
    "geo_intersects_2polygons",
    "geo_intersects_line_with_polygon",
    "geo_line_buffer",
    "geo_line_centroid",
    "geo_line_densify",
    "geo_line_interpolate_point",
    "geo_line_length",
    "geo_line_locate_point",
    "geo_line_simplify",
    "geo_line_to_s2cells",
    "geo_polygon_buffer",
    "geo_polygon_densify",
    "geo_polygon_perimeter",
    "geo_polygon_simplify",
    "geo_polygon_to_h3cells",
    "geo_polygon_to_s2cells",
    "geo_s2cell_neighbors",
    "geo_simplify_polygons_array",
    "geo_union_lines_array",
    "geo_union_polygons_array",
    "make_string",
    "merge_tdigest",
    "range",
    "rank_tdigest",
    "row_rank",
    "series_product",
    "weekofyear",
];

/// The names in the lists of [`super::words`] that a block may not call over MCP: those that
/// read another resource or what the metadata does not list (`table()` names a table or a
/// saved function by a string, `materialized_view()` and `external_table()` reach objects the
/// metadata does not show), and the names Kustainer lets a saved function take, which on it
/// are no functions of KQL's. `toscalar` and `materialize` are KQL's own as plain words only:
/// `['toscalar'](…)` calls a saved function of that name.
pub(super) const NOT_CALLED: &[&str] = &[
    "table", "workspace", "app", "resource", "adx", "arg", "cluster", "database", "materialized_view", "external_table", "graph", "percentile_array_tdigest",
    "toscalar", "materialize",
];

/// Whether `name` is a function of KQL's own the block may call.
pub(super) fn is_built_in(name: &str) -> bool {
    !NOT_CALLED.contains(&name) && (SCALAR_FUNCTIONS.contains(&name) || AGGREGATIONS.contains(&name) || MORE_FUNCTIONS.contains(&name))
}

/// Every function name the walk lets a block call: what `kql_kustainer_mcp.rs` asks the server
/// about.
pub fn called_functions() -> Vec<&'static str> {
    SCALAR_FUNCTIONS.iter().chain(AGGREGATIONS).chain(MORE_FUNCTIONS).copied().filter(|n| is_built_in(n)).collect()
}

/// Words that, as plain words before `(`, are keywords of an expression and no call: the
/// server reads them so whatever saved function shares the name (it tells to bracket the name
/// to call it). KQL's string operators but `matches` and `regex`, the type names, and the
/// rest checked on Kustainer.
pub(super) fn keyword_before_group(w: &str) -> bool {
    (STRING_OPERATORS.contains(&w) && !matches!(w, "matches" | "regex")) || TYPES.contains(&w) || matches!(w, "by" | "to" | "typeof" | "title" | "kind")
}

/// The operators whose group holds constants or a query: `in (T)` reads table `T`.
pub(super) const IN_LISTS: &[&str] = &["in", "!in", "in~", "!in~", "has_any", "has_all"];

/// The words that start a query as an operator, when more follows them than the end of the
/// query: `union T`, `print 1`. Alone (`evaluate | count`) such a word is a name.
pub(super) const SOURCE_OPERATORS: &[&str] =
    &["print", "range", "datatable", "union", "find", "search", "evaluate", "externaldata", "external_data", "macro-expand"];

/// The plugins whose first argument is a table (the lookup table).
pub(super) const LOOKUP_PLUGINS: &[&str] = &["ipv4_lookup", "ipv6_lookup", "geo_line_lookup", "geo_polygon_lookup"];

/// The words of an expression that stand between two operands, besides KQL's string and set
/// operators ([`STRING_OPERATORS`]): the older spellings Kustainer still takes (2026-12-05).
pub(super) const OPERATOR_WORDS: &[&str] = &["containscs", "notcontains", "notcontainscs", "like", "notlike", "likecs", "notlikecs"];
