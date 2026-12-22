//! Answers built from what the engine loaded (schema parts, result column metadata, reduced
//! plans) and from the profiles, with the profile's limits applied (PLAN-MCP sections 4 and
//! 9): which connections the client sees, which schemas, and whether the code around a table goes
//! out (`mcp_details`).
//!
//! Also the rules of `describe` the engine follows while it loads: which schemas it looks at,
//! which tables a filter matches, and the window of a page.

use std::collections::HashMap;
use std::ops::Range;

pub use super::kql::{LoadedTables, kql_columns, kql_loads};
use super::{
    CatalogText, ClientNames, ColumnDesc, ColumnShape, ConnectionEntry, Description, ForeignKeyDesc, Ident, IndexDesc, IndexPartDesc, PlanNode, PlanRelation,
    TableDesc,
};
use crate::config::{Connection, McpAccess};
use crate::driver::{Column, Engine};
use crate::schema::{ColumnInfo, IndexPart, KeyKind, SchemaPath, TableDetails, TableInfo, TableKind};

/// Tables per page of the listing (no filter): name, kind and estimate each.
pub const LISTING_PAGE: usize = 500;
/// Tables per page described in full: a table with its columns, keys and indexes takes a few
/// hundred tokens, and a page stays well under 25,000, a usual limit for one tool answer.
pub const DETAIL_PAGE: usize = 15;

/// The connections the client sees: every profile not set to `off`, in the file's order, each with
/// the level in effect ([`Connection::mcp_level`]).
pub fn connections(list: &[Connection]) -> Vec<ConnectionEntry> {
    list.iter()
        .filter(|c| c.mcp != McpAccess::Off)
        .map(|c| ConnectionEntry { name: Ident::profile_name(c), engine: c.engine.key(), env: c.env.map(|e| e.key()), access: c.mcp_level().key() })
        .collect()
}

/// The connection the client means by `name`, among those it sees: the name as written, else the
/// id, else the one name that matches ignoring case.
pub fn find_connection<'a>(list: &'a [Connection], name: &str) -> Option<&'a Connection> {
    let open = || list.iter().filter(|c| c.mcp != McpAccess::Off);
    let name = name.trim();
    open().find(|c| c.name == name).or_else(|| open().find(|c| c.id == name)).or_else(|| {
        let mut it = open().filter(|c| c.name.eq_ignore_ascii_case(name));
        match (it.next(), it.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    })
}

/// What a profile lets the MCP client see of its schema (PLAN-MCP section 4): the schemas
/// (`mcp_schemas`) and whether the code around a table goes out (`mcp_details`). Every answer
/// about a connection's schema goes by one of these, taken from the profile: the engine's
/// `describe` by the one of the request, the answer by the profile as it is then.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchemaLimit {
    /// The schemas the client sees, exactly as written; `None`: every one.
    schemas: Option<Vec<String>>,
    details: bool,
}

impl SchemaLimit {
    pub fn of(conn: &Connection) -> SchemaLimit {
        SchemaLimit { schemas: conn.mcp_schemas.clone(), details: conn.mcp_details }
    }

    /// The stricter of the two, setting by setting: the client sees only what both let it see.
    pub fn and(&self, other: &SchemaLimit) -> SchemaLimit {
        let schemas = match (&self.schemas, &other.schemas) {
            (Some(a), Some(b)) => Some(a.iter().filter(|s| b.contains(s)).cloned().collect()),
            (a, b) => a.as_ref().or(b.as_ref()).cloned(),
        };
        SchemaLimit { schemas, details: self.details && other.details }
    }

    /// Whether both let the client see the same schemas, whatever they say of the details, and in
    /// whatever order and how often they name them. No list is not the same as an empty one.
    pub fn same_schemas(&self, other: &SchemaLimit) -> bool {
        match (&self.schemas, &other.schemas) {
            (Some(a), Some(b)) => a.iter().all(|s| b.contains(s)) && b.iter().all(|s| a.contains(s)),
            (a, b) => a.is_none() && b.is_none(),
        }
    }

    /// Whether the client may see schema `name` (a MySQL database).
    pub fn sees(&self, name: &str) -> bool {
        match &self.schemas {
            None => true,
            // Exactly as written: PostgreSQL's and MySQL's names tell `Acme` from `acme`, and a
            // list that hides too much is seen at once, one that shows too much is not.
            Some(list) => list.iter().any(|s| s == name),
        }
    }

    /// Whether `describe` looks at schema `name`: one the client sees; without a list in the
    /// profile, any but the server's own.
    pub fn lists(&self, engine: Engine, name: &str) -> bool {
        match &self.schemas {
            Some(_) => self.sees(name),
            None => !is_system_schema(engine, name),
        }
    }

    /// Whether the profile names the schemas the client sees.
    pub fn limited(&self) -> bool {
        self.schemas.is_some()
    }

    /// Whether the code around a table goes out.
    pub fn details(&self) -> bool {
        self.details
    }

    /// A type's name for the client: a schema it does not see does not show in it.
    pub(super) fn type_name(&self, name: &str) -> Ident {
        Ident::type_name(name, self.schemas.as_deref())
    }
}

/// Result columns from the result metadata, as `limit` lets the client see them: a type's name
/// does not give a hidden schema away.
pub fn columns(cols: &[Column], limit: &SchemaLimit) -> Vec<ColumnShape> {
    cols.iter().map(|c| ColumnShape { name: Ident::column_name(c), type_name: limit.type_name(&c.type_name) }).collect()
}

/// The schemas of a server that hold its own catalog, not the user's tables.
pub fn is_system_schema(engine: Engine, name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    match engine {
        Engine::Postgres => n == "pg_catalog" || n == "information_schema" || n.starts_with("pg_toast") || n.starts_with("pg_temp"),
        Engine::Mssql => n == "sys" || n == "information_schema" || n == "guest",
        Engine::Mysql => matches!(n.as_str(), "mysql" | "sys" | "performance_schema" | "information_schema"),
        Engine::Sqlite => n == "temp",
        // Its groups hold the user's tables only.
        Engine::AzureLogs => false,
    }
}

/// What a `describe` call looks at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescribeScope {
    filter: Option<String>,
    pub page: u32,
    /// The profile's limit when the call came: the schemas to list, and whether to load the code
    /// around a table.
    pub limit: SchemaLimit,
}

impl DescribeScope {
    pub fn new(conn: &Connection, filter: Option<&str>, page: u32) -> DescribeScope {
        DescribeScope { filter: filter.map(str::trim).filter(|f| !f.is_empty()).map(str::to_lowercase), page, limit: SchemaLimit::of(conn) }
    }

    /// Tables are described in full (a filter was given), not only listed.
    pub fn full(&self) -> bool {
        self.filter.is_some()
    }

    pub fn page_size(&self) -> usize {
        if self.full() { DETAIL_PAGE } else { LISTING_PAGE }
    }

    /// Whether the table matches the filter (none matches every table). A filter with a dot is
    /// matched against `schema.table`, else against the table's name; `*` and `?` are
    /// wildcards, and without them the name only has to contain the filter. Case does not count.
    pub fn matches(&self, schema: Option<&str>, table: &str) -> bool {
        let Some(f) = &self.filter else { return true };
        let subject = if f.contains('.') { format!("{}.{}", schema.unwrap_or(""), table) } else { table.to_string() };
        let subject = subject.to_lowercase();
        if f.contains(['*', '?']) { glob(f, &subject) } else { subject.contains(f.as_str()) }
    }

    /// The tables of this page among `total` matching ones, and the next page's number.
    pub fn window(&self, total: usize) -> (Range<usize>, Option<u32>) {
        let size = self.page_size();
        let start = (self.page as usize).saturating_mul(size).min(total);
        let end = (start + size).min(total);
        (start..end, (end < total).then_some(self.page + 1))
    }
}

/// A glob with `*` (any run) and `?` (any one character).
fn glob(pattern: &str, s: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// A table as the engine loaded it for `describe`: listed, or with its columns and details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescribedTable {
    pub path: SchemaPath,
    pub info: TableInfo,
    pub columns: Option<Vec<ColumnInfo>>,
    pub details: Option<TableDetails>,
}

/// What the engine loaded for one `describe` page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Described {
    /// This page's tables.
    pub tables: Vec<DescribedTable>,
    /// Tables matching, over all pages.
    pub total: usize,
    pub next_page: Option<u32>,
    /// The schemas the server listed that the profile hides (its own catalog's aside). They stay
    /// in the app: code from the catalog that names one of them is left out of the answer.
    pub hidden: Vec<String>,
}

/// The names of the hidden schemas, to find in code from the catalog: with `mcp_details` a view's
/// body, a default or a check goes out as the catalog has it, and a view over every customer's
/// schema would list them all. Case does not count (SQL Server's and MySQL's names may be
/// written either way), and a name counts wherever it stands as a word of its own, also in a
/// string (`nextval('acme_corp.seq')`) or a comment. Each name is filed under its first word, so
/// a text is gone through once, however many schemas there are.
struct HiddenNames {
    by_first_word: HashMap<String, Vec<String>>,
    /// Names that start with something else than a letter, a digit or `_` (`"-old"`).
    other: Vec<String>,
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

impl HiddenNames {
    fn new(hidden: &[String]) -> HiddenNames {
        let mut names = HiddenNames { by_first_word: HashMap::new(), other: Vec::new() };
        for name in hidden.iter().map(|h| h.to_lowercase()).filter(|h| !h.is_empty()) {
            let first: String = name.chars().take_while(|c| word_char(*c)).collect();
            if first.is_empty() {
                names.other.push(name);
            } else {
                names.by_first_word.entry(first).or_default().push(name);
            }
        }
        names
    }

    fn is_empty(&self) -> bool {
        self.by_first_word.is_empty() && self.other.is_empty()
    }

    /// Whether `text` names one of the schemas.
    fn named_in(&self, text: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        let text = text.to_lowercase();
        let ends_at = |end: usize| !text[end..].chars().next().is_some_and(word_char);
        let mut before: Option<char> = None;
        for (i, c) in text.char_indices() {
            let starts = word_char(c) && !before.is_some_and(word_char);
            before = Some(c);
            let rest = &text[i..];
            // Such a name starts a word by itself, whatever stands before it.
            if self.other.iter().any(|n| rest.starts_with(n.as_str()) && ends_at(i + n.len())) {
                return true;
            }
            if !starts {
                continue;
            }
            let word = &rest[..rest.find(|c| !word_char(c)).unwrap_or(rest.len())];
            let found = self
                .by_first_word
                .get(word)
                .is_some_and(|names| names.iter().any(|n| rest.starts_with(n.as_str()) && (n.len() == word.len() || ends_at(i + n.len()))));
            if found {
                return true;
            }
        }
        false
    }

    /// Code from the catalog for the client, unless it names a hidden schema.
    fn code(&self, text: &str) -> Option<CatalogText> {
        (!self.named_in(text)).then(|| CatalogText::from_catalog(text))
    }
}

fn kind_key(k: TableKind) -> &'static str {
    match k {
        TableKind::Table => "table",
        TableKind::View => "view",
        TableKind::MaterializedView => "materialized view",
        TableKind::Function => "function",
        TableKind::Other => "other",
    }
}

fn key_key(k: KeyKind) -> Option<&'static str> {
    match k {
        KeyKind::None => None,
        KeyKind::Primary => Some("primary"),
        KeyKind::Foreign => Some("foreign"),
        KeyKind::Unique => Some("unique"),
    }
}

/// A column type for the client. MySQL writes an enum's or set's values into the type
/// (`enum('active','closed')`); they are values, so only the word goes without the details, or
/// when a value is a hidden schema's name.
fn column_type(engine: Engine, type_name: &str, limit: &SchemaLimit, hidden: &HiddenNames) -> Ident {
    let lower = type_name.trim_start().to_ascii_lowercase();
    if engine == Engine::Mysql && (lower.starts_with("enum(") || lower.starts_with("set(")) && (!limit.details() || hidden.named_in(type_name)) {
        let word = &lower[..lower.find('(').unwrap_or(lower.len())];
        return Ident::from_catalog(word);
    }
    limit.type_name(type_name)
}

/// The `describe` answer for a page the engine loaded, for `conn` as its profile is now, which
/// may have changed since the call came. Its schema limit is applied again here (foreign keys
/// into hidden schemas go), and the code around a table only goes out with `mcp_details`, and
/// then only the pieces that name no hidden schema.
pub fn description(conn: &Connection, scope: &DescribeScope, d: &Described) -> Description {
    let engine = conn.engine;
    let limit = SchemaLimit::of(conn);
    let details = limit.details();
    let hidden = HiddenNames::new(&d.hidden);
    let text = |s: &Option<String>| s.as_deref().and_then(|t| hidden.code(t));
    let mut tables = Vec::new();
    for t in &d.tables {
        let schema = t.path.schema_name(engine);
        if schema.is_some_and(|s| !limit.sees(s)) {
            continue;
        }
        let mut desc = TableDesc {
            schema: schema.map(Ident::from_catalog),
            name: Ident::from_catalog(&t.info.name),
            kind: kind_key(t.info.kind),
            estimated_rows: t.info.estimated_rows,
            columns: None,
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            comment: None,
            checks: Vec::new(),
            definition: None,
        };
        let extra = t.details.as_ref().and_then(|d| d.extra.as_ref()).filter(|_| details);
        if let Some(cols) = &t.columns {
            desc.columns = Some(
                cols.iter()
                    .map(|c| {
                        let x = extra.and_then(|e| e.columns.iter().find(|x| x.name == c.name));
                        ColumnDesc {
                            name: Ident::from_catalog(&c.name),
                            type_name: column_type(engine, &c.type_name, &limit, &hidden),
                            nullable: c.nullable,
                            key: key_key(c.key),
                            default: x.and_then(|x| text(&x.default)),
                            comment: x.and_then(|x| text(&x.comment)),
                            // All of an enum's values or none: a list with one missing misleads.
                            enum_values: x
                                .filter(|x| !x.enum_values.iter().any(|v| hidden.named_in(v)))
                                .map(|x| x.enum_values.iter().map(|v| CatalogText::from_catalog(v)).collect())
                                .unwrap_or_default(),
                        }
                    })
                    .collect(),
            );
        }
        if let Some(det) = &t.details {
            for fk in &det.foreign_keys {
                let target = fk.target.schema_name(engine).or(schema);
                if target.is_some_and(|s| !limit.sees(s)) {
                    continue;
                }
                desc.foreign_keys.push(ForeignKeyDesc {
                    columns: fk.columns.iter().map(|c| Ident::from_catalog(c)).collect(),
                    target_schema: fk.target.schema_name(engine).map(Ident::from_catalog),
                    target_table: Ident::from_catalog(&fk.target_table),
                    target_columns: fk.target_columns.iter().map(|c| Ident::from_catalog(c)).collect(),
                });
            }
            for ix in &det.indexes {
                desc.indexes.push(IndexDesc {
                    name: Ident::from_catalog(&ix.name),
                    parts: ix
                        .parts
                        .iter()
                        .map(|p| match p {
                            IndexPart::Column(c) => IndexPartDesc::Column(Ident::from_catalog(c)),
                            IndexPart::Expression(e) => IndexPartDesc::Expression(e.as_deref().filter(|_| details).and_then(|e| hidden.code(e))),
                        })
                        .collect(),
                    unique: ix.unique,
                    primary: ix.primary,
                    partial: ix.partial,
                    predicate: ix.predicate.as_deref().filter(|_| details).and_then(|p| hidden.code(p)),
                });
            }
        }
        if let Some(e) = extra {
            desc.comment = text(&e.comment);
            desc.checks = e.checks.iter().filter_map(|c| hidden.code(c)).collect();
            desc.definition = text(&e.definition);
        }
        tables.push(desc);
    }
    Description { tables, total: d.total, page: scope.page, next_page: d.next_page, schemas_limited: limit.limited() }
}

/// A node of a plan as the engine read it from the server, its type already one of the
/// engine's fixed words and everything but the allowed fields dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanStep {
    pub depth: u32,
    pub op: &'static str,
    /// The relation's schema (MySQL: database), when the plan names it.
    pub schema: Option<String>,
    pub relation: Option<String>,
    pub index: Option<String>,
    pub rows: Option<f64>,
    pub cost: Option<f64>,
}

/// The plan for the client as the profile `conn` lets it see it ([`plan_within`]).
pub fn plan(conn: &Connection, sql: &str, edit_kept: bool, steps: &[PlanStep]) -> Vec<PlanNode> {
    plan_within(conn.engine, &SchemaLimit::of(conn), sql, edit_kept, steps)
}

/// The plan `engine` made, for the client, who knows the statement as `sql`. A relation in a
/// schema that `limit` hides becomes "hidden". So does one whose schema the plan does not name
/// (MySQL and SQLite name the alias, if there is one), unless the client's own `sql` names it, in
/// two cases: with the schemas limited (a view can expand into tables of any schema), and with
/// `edit_kept`, when the plan is of the user's edit that the client is not to see (an alias is a
/// word of that edit).
pub fn plan_within(engine: Engine, limit: &SchemaLimit, sql: &str, edit_kept: bool, steps: &[PlanStep]) -> Vec<PlanNode> {
    let names = ClientNames::of(engine, sql);
    steps
        .iter()
        .map(|s| {
            let relation = s.relation.as_deref().map(|name| {
                let shown = match s.schema.as_deref() {
                    Some(schema) => limit.sees(schema),
                    None => (!limit.limited() && !edit_kept) || names.name(name).is_some(),
                };
                if shown {
                    PlanRelation::Named { schema: s.schema.as_deref().map(Ident::from_catalog), name: Ident::from_catalog(name) }
                } else {
                    PlanRelation::Hidden
                }
            });
            // An index name says which table it is on: it goes with its relation, and with the
            // schemas limited a node that names an index alone (PostgreSQL's Bitmap Index Scan)
            // goes without it.
            let with_index = match &relation {
                Some(PlanRelation::Named { .. }) => true,
                Some(PlanRelation::Hidden) => false,
                None => !limit.limited(),
            };
            PlanNode {
                depth: s.depth,
                op: s.op,
                relation,
                index: s.index.as_deref().filter(|_| with_index).map(Ident::from_catalog),
                rows: s.rows,
                cost: s.cost,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DbAuth;
    use crate::driver::Engine;
    use crate::schema::{ColumnExtra, ForeignKey, IndexInfo, TableExtra};

    fn conn(name: &str, access: McpAccess) -> Connection {
        let mut c = Connection::new(Engine::Postgres);
        c.id = format!("id-{name}");
        c.name = name.into();
        c.mcp = access;
        c
    }

    #[test]
    fn only_opted_in_connections_show() {
        let list = vec![conn("ACME prod", McpAccess::Off), conn("shop", McpAccess::Schema), conn("Shop dev", McpAccess::Run)];
        let entries = connections(&list);
        let shown: Vec<(&str, &str)> = entries.iter().map(|e| (e.name.as_str(), e.access)).collect();
        assert_eq!(shown, [("shop", "schema"), ("Shop dev", "run")]);
        // An Entra ID login on SQL Server never runs, whatever its level says; one on Azure Monitor
        // Logs does, and so does another login on SQL Server.
        let on = |engine, auth| Connection { engine, auth, ..conn("c", McpAccess::Run) };
        let access = |c| connections(&[c])[0].access;
        assert_eq!(access(on(Engine::Mssql, DbAuth::EntraCli)), "schema");
        assert_eq!(access(on(Engine::Mssql, DbAuth::EntraToken)), "schema");
        assert_eq!(access(on(Engine::Mssql, DbAuth::Sql)), "run");
        assert_eq!(access(on(Engine::Mssql, DbAuth::Windows)), "run");
        assert_eq!(access(on(Engine::AzureLogs, DbAuth::EntraCli)), "run");
        assert_eq!(find_connection(&list, "ACME prod"), None, "off is not there at all");
        assert_eq!(find_connection(&list, "id-ACME prod"), None);
        assert_eq!(find_connection(&list, "shop").unwrap().name, "shop");
        assert_eq!(find_connection(&list, "SHOP DEV").unwrap().name, "Shop dev");
        assert_eq!(find_connection(&list, "id-shop").unwrap().name, "shop");
        let twins = vec![conn("a", McpAccess::Schema), conn("A", McpAccess::Schema)];
        assert_eq!(find_connection(&twins, "A").unwrap().id, "id-A", "the exact name first");
        assert_eq!(find_connection(&twins, "  a ").unwrap().id, "id-a");
    }

    #[test]
    fn filters_pages_and_schemas() {
        let mut c = conn("x", McpAccess::Schema);
        let s = DescribeScope::new(&c, None, 0);
        assert!(!s.full() && s.matches(Some("crm"), "anything"));
        assert!(s.limit.lists(Engine::Postgres, "crm") && !s.limit.lists(Engine::Postgres, "pg_catalog"));
        assert!(s.limit.sees("pg_catalog"), "a name the client meets is not hidden without a list");
        let s = DescribeScope::new(&c, Some("Order"), 0);
        assert!(s.full() && s.matches(Some("crm"), "orders") && s.matches(None, "back_orders") && !s.matches(None, "items"));
        let s = DescribeScope::new(&c, Some("crm.ord*"), 0);
        assert!(s.matches(Some("crm"), "orders") && !s.matches(Some("audit"), "orders") && !s.matches(Some("crm"), "x_orders"));
        let s = DescribeScope::new(&c, Some("*_lo?"), 0);
        assert!(s.matches(None, "audit_log") && !s.matches(None, "audit_logs"));
        c.mcp_schemas = Some(vec!["dbo".into()]);
        let s = DescribeScope::new(&c, Some(" "), 2);
        assert!(!s.full() && s.limit.lists(Engine::Mssql, "dbo") && !s.limit.lists(Engine::Mssql, "DBO") && !s.limit.lists(Engine::Mssql, "acme"));
        assert!(s.limit.sees("dbo") && !s.limit.sees("DBO") && !s.limit.sees("acme"), "exactly as written");
        assert_eq!(s.window(1200), (1000..1200, None));
        assert_eq!(DescribeScope::new(&c, None, 0).window(1200), (0..500, Some(1)));
        assert_eq!(DescribeScope::new(&c, Some("o"), 9).window(20), (20..20, None));
        assert!(glob("a*b*c", "axxbyyc") && !glob("a*b", "ab_") && glob("*", "") && glob("a?", "ab"));
    }

    /// Two limits together let the client see what both do: the schemas in both lists, a list
    /// where only one has one, and the details only when neither hides them.
    #[test]
    fn two_limits_together_are_the_stricter() {
        let limit = |schemas: Option<&[&str]>, details: bool| SchemaLimit { schemas: schemas.map(|l| l.iter().map(|s| s.to_string()).collect()), details };
        let (all, crm, both, none) = (limit(None, true), limit(Some(&["crm"]), true), limit(Some(&["crm", "hr"]), false), limit(Some(&[]), true));
        assert_eq!(all.and(&all), all);
        assert_eq!((all.and(&crm), crm.and(&all)), (crm.clone(), crm.clone()));
        assert_eq!((both.and(&crm), crm.and(&both)), (limit(Some(&["crm"]), false), limit(Some(&["crm"]), false)));
        assert_eq!(all.and(&both), both);
        assert_eq!(crm.and(&limit(Some(&["hr"]), true)), none, "lists with nothing in common hide every schema");
        assert!(crm.same_schemas(&limit(Some(&["crm"]), false)) && !crm.same_schemas(&all) && !none.same_schemas(&all));
    }

    /// Two limits show the same schemas whatever order they name them in and however often; the
    /// names count exactly as written, and "every schema" and "none" are not the same.
    #[test]
    fn limits_compare_by_the_schemas_they_show() {
        let limit = |schemas: &[&str]| SchemaLimit { schemas: Some(schemas.iter().map(|s| s.to_string()).collect()), details: false };
        let same = |a: &SchemaLimit, b: &SchemaLimit| {
            assert_eq!(a.same_schemas(b), b.same_schemas(a), "either way round");
            a.same_schemas(b)
        };
        let crm_hr = limit(&["crm", "hr"]);
        assert!(same(&crm_hr, &limit(&["hr", "crm"])), "another order");
        assert!(same(&crm_hr, &limit(&["crm", "hr", "crm"])), "one named twice");
        assert!(same(&crm_hr, &limit(&["hr", "crm", "ops"]).and(&crm_hr)), "two limits together");
        assert!(!same(&crm_hr, &limit(&["crm"])), "one less");
        assert!(!same(&crm_hr, &limit(&["CRM", "hr"])), "another schema by its case");
        let (all, none) = (SchemaLimit::default(), limit(&[]));
        assert!(!same(&all, &none) && !same(&crm_hr, &all) && !same(&crm_hr, &none));
        assert!(same(&all, &SchemaLimit::default()) && same(&none, &limit(&[])));
    }

    fn orders() -> DescribedTable {
        DescribedTable {
            path: SchemaPath::new(None, Some("crm")),
            info: TableInfo { estimated_rows: Some(1200), ..TableInfo::new("orders", TableKind::Table) },
            columns: Some(vec![
                ColumnInfo {
                    name: "id".into(),
                    type_name: "integer".into(),
                    kind: crate::driver::ColumnKind::Integer,
                    nullable: false,
                    key: KeyKind::Primary,
                    description: None,
                },
                ColumnInfo {
                    name: "state".into(),
                    type_name: "enum('open','acme_special')".into(),
                    kind: crate::driver::ColumnKind::Text,
                    nullable: true,
                    key: KeyKind::None,
                    description: None,
                },
            ]),
            details: Some(TableDetails {
                foreign_keys: vec![
                    ForeignKey {
                        name: "fk1".into(),
                        columns: vec!["cust".into()],
                        target: SchemaPath::new(None, Some("crm")),
                        target_table: "customers".into(),
                        target_columns: vec!["id".into()],
                    },
                    ForeignKey {
                        name: "fk2".into(),
                        columns: vec!["tenant".into()],
                        target: SchemaPath::new(None, Some("acme_corp")),
                        target_table: "t".into(),
                        target_columns: vec!["id".into()],
                    },
                ],
                indexes: vec![IndexInfo {
                    name: "ix".into(),
                    parts: vec![IndexPart::Expression(Some("lower(name)".into()))],
                    unique: false,
                    primary: false,
                    partial: true,
                    clustered: false,
                    predicate: Some("state = 'acme_special'".into()),
                }],
                extra: Some(TableExtra {
                    comment: Some("for ACME".into()),
                    columns: vec![ColumnExtra { name: "state".into(), default: Some("'open'".into()), comment: None, enum_values: vec!["open".into()] }],
                    checks: vec!["id > 0".into()],
                    definition: None,
                }),
            }),
        }
    }

    /// Without `mcp_details` the code around a table stays home, MySQL's enum values with it;
    /// foreign keys into hidden schemas go; with details the code is there.
    #[test]
    fn descriptions_follow_the_profile() {
        let mut c = conn("x", McpAccess::Schema);
        c.engine = Engine::Mysql;
        c.mcp_schemas = Some(vec!["crm".into()]);
        let mut t = orders();
        t.path = SchemaPath::new(Some("crm"), None);
        for fk in &mut t.details.as_mut().unwrap().foreign_keys {
            fk.target = SchemaPath::new(Some(fk.target.schema.as_deref().unwrap()), None);
        }
        let d = Described { tables: vec![t.clone()], total: 1, next_page: None, hidden: Vec::new() };
        let scope = DescribeScope::new(&c, Some("orders"), 0);
        let out = description(&c, &scope, &d);
        let td = &out.tables[0];
        assert_eq!(td.schema.as_ref().unwrap().as_str(), "crm");
        let cols = td.columns.as_ref().unwrap();
        assert_eq!(cols[1].type_name.as_str(), "enum");
        assert!(cols[1].default.is_none() && cols[1].enum_values.is_empty());
        assert_eq!(td.foreign_keys.len(), 1, "the key into acme_corp goes");
        assert_eq!(td.indexes[0].parts, [IndexPartDesc::Expression(None)]);
        assert!(td.indexes[0].partial && td.indexes[0].predicate.is_none());
        assert!(td.comment.is_none() && td.checks.is_empty());
        assert!(out.schemas_limited);

        c.mcp_details = true;
        let scope = DescribeScope::new(&c, Some("orders"), 0);
        let out = description(&c, &scope, &d);
        let td = &out.tables[0];
        assert_eq!(td.columns.as_ref().unwrap()[1].type_name.as_str(), "enum('open','acme_special')");
        assert_eq!(td.indexes[0].predicate.as_ref().unwrap().as_str(), "state = 'acme_special'");
        assert_eq!(td.comment.as_ref().unwrap().as_str(), "for ACME");

        // A table in a hidden schema is left out, should the engine have loaded it.
        t.path = SchemaPath::new(Some("acme_corp"), None);
        let d = Described { tables: vec![t], total: 1, next_page: None, hidden: Vec::new() };
        assert!(description(&c, &scope, &d).tables.is_empty());
    }

    /// With `mcp_details` and the schemas limited, a piece of code that names a hidden schema
    /// stays home, however it writes the name; the pieces that name none go out.
    #[test]
    fn code_that_names_a_hidden_schema_stays_home() {
        let mut c = conn("x", McpAccess::Schema);
        c.mcp_schemas = Some(vec!["crm".into()]);
        c.mcp_details = true;
        let mut t = orders();
        let det = t.details.as_mut().unwrap();
        det.indexes.push(IndexInfo {
            name: "ix2".into(),
            parts: vec![IndexPart::Expression(Some("acme_corp.f(name)".into()))],
            unique: false,
            primary: false,
            partial: true,
            clustered: false,
            predicate: Some("tenant = 'Globex Inc'".into()),
        });
        let extra = det.extra.as_mut().unwrap();
        extra.definition = Some("SELECT * FROM crm.orders UNION ALL SELECT * FROM [ACME_CORP].orders".into());
        extra.comment = Some("copied from acme_corp_archive".into());
        extra.checks = vec!["id > 0".into(), "id NOT IN (SELECT id FROM \"Globex Inc\".blocked)".into()];
        extra.columns = vec![
            ColumnExtra {
                name: "id".into(),
                default: Some("nextval('acme_corp.seq'::regclass)".into()),
                comment: Some("the ids of-old".into()),
                enum_values: vec![],
            },
            ColumnExtra { name: "state".into(), default: Some("'open'".into()), comment: None, enum_values: vec!["open".into(), "acme_corp".into()] },
        ];
        let hidden = vec!["acme_corp".to_string(), "Globex Inc".to_string(), "-old".to_string()];
        let d = Described { tables: vec![t.clone()], total: 1, next_page: None, hidden };
        let scope = DescribeScope::new(&c, Some("orders"), 0);
        let out = description(&c, &scope, &d);
        let td = &out.tables[0];
        assert!(td.definition.is_none(), "the view's body names acme_corp");
        assert_eq!(td.comment.as_ref().unwrap().as_str(), "copied from acme_corp_archive", "another word");
        assert_eq!(td.checks.iter().map(|c| c.as_str()).collect::<Vec<_>>(), ["id > 0"]);
        let cols = td.columns.as_ref().unwrap();
        assert!(cols[0].default.is_none() && cols[0].comment.is_none());
        assert_eq!(cols[1].default.as_ref().unwrap().as_str(), "'open'");
        assert!(cols[1].enum_values.is_empty(), "all of an enum's values or none");
        assert_eq!(td.indexes[0].predicate.as_ref().unwrap().as_str(), "state = 'acme_special'");
        assert_eq!(td.indexes[1].parts, [IndexPartDesc::Expression(None)]);
        assert!(td.indexes[1].partial && td.indexes[1].predicate.is_none());

        // MySQL writes an enum's values into the type.
        c.engine = Engine::Mysql;
        t.path = SchemaPath::new(Some("crm"), None);
        t.details.as_mut().unwrap().foreign_keys.clear();
        t.columns.as_mut().unwrap()[1].type_name = "enum('open','acme_corp')".into();
        let d = Described { tables: vec![t], total: 1, next_page: None, hidden: vec!["acme_corp".into()] };
        assert_eq!(description(&c, &scope, &d).tables[0].columns.as_ref().unwrap()[1].type_name.as_str(), "enum");
    }

    #[test]
    fn plans_hide_what_the_profile_hides() {
        let mut c = conn("x", McpAccess::Run);
        let step = |schema: Option<&str>, rel: &str| PlanStep {
            depth: 1,
            op: "Seq Scan",
            schema: schema.map(str::to_string),
            relation: Some(rel.into()),
            index: Some("ix".into()),
            rows: Some(10.0),
            cost: Some(1.5),
        };
        let steps = [step(Some("crm"), "orders"), step(Some("acme_corp"), "t"), step(None, "v_rows"), step(None, "o")];
        let all = plan(&c, "select * from v_rows o", false, &steps);
        assert!(all.iter().all(|n| matches!(n.relation, Some(PlanRelation::Named { .. }))));
        // The plan of an edit the user keeps: an alias shows only if the client wrote it too.
        let kept = plan(&c, "select * from v_rows", true, &steps);
        let shown: Vec<bool> = kept.iter().map(|n| matches!(n.relation, Some(PlanRelation::Named { .. }))).collect();
        assert_eq!(shown, [true, true, true, false]);
        assert!(kept[3].index.is_none());
        c.mcp_schemas = Some(vec!["crm".into()]);
        let limited = plan(&c, "select * from v_rows o", false, &steps);
        let shown: Vec<bool> = limited.iter().map(|n| matches!(n.relation, Some(PlanRelation::Named { .. }))).collect();
        assert_eq!(shown, [true, false, true, true]);
        assert!(limited[1].index.is_none(), "the index of a hidden table is hidden too");
        let unnamed = plan(&c, "select * from v", false, &[step(None, "base_table")]);
        assert_eq!(unnamed[0].relation, Some(PlanRelation::Hidden));
        // An index named without its relation goes too, with the schemas limited.
        let bitmap = PlanStep { relation: None, ..step(None, "x") };
        assert!(plan(&c, "select 1", false, std::slice::from_ref(&bitmap))[0].index.is_none());
        c.mcp_schemas = None;
        assert_eq!(plan(&c, "select 1", false, &[bitmap])[0].index.as_ref().map(|i| i.as_str()), Some("ix"));
    }

    /// A type from a hidden schema keeps its name and loses the schema, however the server
    /// quotes the schema; a dot that qualifies nothing changes nothing.
    #[test]
    fn type_names_lose_hidden_schemas() {
        let limited = ["crm".to_string(), "Crm X".to_string()];
        let name = |type_name: &str, v: Option<&[String]>| {
            let col = Column::new("s", type_name, crate::driver::ColumnKind::Text);
            let limit = SchemaLimit { schemas: v.map(<[String]>::to_vec), details: false };
            columns(&[col], &limit)[0].type_name.as_str().to_string()
        };
        assert_eq!(name("acme_corp.status", None), "acme_corp.status");
        let cases = [
            ("acme_corp.status", "status"),
            ("acme_corp.status[]", "status[]"),
            ("\"Acme Corp\".status", "status"),
            ("\"Acme, Inc. (EU)\".\"Order State\"", "\"Order State\""),
            ("\"we \"\"quote\"\"\".status", "status"),
            ("müller_gmbh.status", "status"),
            ("crm.status", "crm.status"),
            ("\"Crm X\".status", "\"Crm X\".status"),
            ("\"my.type\"", "\"my.type\""),
            ("numeric(10,2)", "numeric(10,2)"),
            ("timestamp(3) with time zone", "timestamp(3) with time zone"),
            ("enum('a.b','c')", "enum('a.b','c')"),
        ];
        for (from, to) in cases {
            assert_eq!(name(from, Some(&limited)), to, "{from}");
        }
    }
}
