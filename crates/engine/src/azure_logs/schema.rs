//! The schema tree of an Azure Monitor Logs target, from its metadata (`GET …/metadata`,
//! PLAN-APPINSIGHTS section 6, "Schema tree"): each table with its columns and types, saved
//! functions as their own kind of entry. The engine's namespace has no group level, so a group
//! takes the schema level of the tree ([`Engine::has_schemas`]).
//!
//! How the tables are grouped: by the metadata's `categories` where it has them; otherwise by
//! its `tableGroups` when at least two of them hold a useful share of the tables; otherwise in
//! one group named after the workspace or application, so the tree still has its level. A
//! workspace's `tableGroups` sort nothing as a rule (A1: one of 662 tables and one of 34), so
//! most workspaces come out in one group.
//!
//! The metadata is read once per session and kept: the schema session of a connection keeps
//! it for the tree, and loading the tree from its top (F5) reads it again. A read that failed
//! (Azure's 429, a 5xx) is the answer for the next 30 s, or as long as its `Retry-After` says,
//! so the tree's and completion's asks meanwhile send nothing; F5 or a new session asks again.
//!
//! A workspace's tree also says which tables received data lately (section 6, "Tables with
//! data"): one query of its `Usage` table, sent when the tree first lists tables after the
//! metadata was read, kept with it, and sent again on F5. An App Insights resource has no
//! `Usage` table and gets no such query. `describe` does not send it.

use std::collections::{BTreeMap, HashMap};

use kvero_core::config::AzureTarget;
use kvero_core::driver::{ColumnKind, DbError, Engine};
use kvero_core::schema::{
    ColumnInfo, ForeignKey, IndexInfo, KeyKind, Recent, RoutineInfo, RoutineKind, SchemaPath, TableExtra, TableInfo, TableKind, TriggerInfo,
};
use serde_json::Value;

use super::{AzureLogsSession, MetadataCache, UsageCache};
use crate::catalog::Catalog;

/// The share of the tables a table group must hold, at least, to be worth a node of its own.
const USEFUL_SHARE: f64 = 0.1;

/// The name of the group the functions go in when the tables are grouped by `tableGroups`,
/// and of the group of what no category names.
const FUNCTIONS: &str = "Functions";
const OTHER: &str = "Other";

/// A table or saved function of the metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub name: String,
    pub kind: TableKind,
    pub columns: Vec<ColumnInfo>,
    /// A table's `timespanColumn`, the column of each row's time.
    pub time_column: Option<String>,
    /// What the metadata says the entry holds, where it says.
    pub description: Option<String>,
}

/// The metadata as the tree shows it: the groups, in order, each with its entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Metadata {
    pub groups: Vec<(String, Vec<Entry>)>,
}

impl Metadata {
    /// Reads the metadata's JSON. What it lacks is left out: a table without a name, a column
    /// without one.
    pub(super) fn read(v: &Value) -> Metadata {
        let list = |k: &str| v.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let str_of = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).map(str::to_string);
        // The tables by their metadata id (`t/AppRequests`), in the metadata's order.
        let mut tables: Vec<(String, Entry, Vec<String>)> = Vec::new();
        for t in list("tables") {
            let Some(name) = str_of(t, "name") else { continue };
            let id = str_of(t, "id").unwrap_or_else(|| name.clone());
            let columns = t.get("columns").and_then(Value::as_array).map(|cs| cs.iter().filter_map(column).collect()).unwrap_or_default();
            let entry = Entry { name, kind: TableKind::Table, columns, time_column: str_of(t, "timespanColumn"), description: description(t) };
            tables.push((id, entry, related(t, "categories")));
        }
        let mut functions: Vec<(String, Entry, Vec<String>)> = Vec::new();
        for f in list("functions") {
            let Some(name) = str_of(f, "name") else { continue };
            let id = str_of(f, "id").unwrap_or_else(|| name.clone());
            let entry = Entry { name, kind: TableKind::Function, columns: Vec::new(), time_column: None, description: description(f) };
            functions.push((id, entry, related(f, "categories")));
        }
        let categories = list("categories");
        let groups = if !categories.is_empty() {
            by_categories(categories, &tables, &functions)
        } else {
            match by_table_groups(list("tableGroups"), &tables) {
                Some(mut groups) => {
                    if !functions.is_empty() {
                        groups.push((FUNCTIONS.to_string(), functions.into_iter().map(|(_, e, _)| e).collect()));
                    }
                    groups
                }
                None => {
                    // One group, named after the workspace or application.
                    let owner = list("workspaces").iter().chain(list("applications")).find_map(|o| str_of(o, "name"));
                    let all = tables.into_iter().chain(functions).map(|(_, e, _)| e).collect();
                    vec![(owner.unwrap_or_else(|| "tables".to_string()), all)]
                }
            }
        };
        Metadata { groups }
    }

    /// The entries of `group`; of every group for none.
    fn entries<'a>(&'a self, group: Option<&'a str>) -> impl Iterator<Item = &'a Entry> {
        self.groups.iter().filter(move |(g, _)| group.is_none_or(|w| w == g)).flat_map(|(_, e)| e)
    }
}

/// The query of a workspace's tables with data: the megabytes each received in the last 30 days
/// ([`Recent::DAYS`]), by table and by whether it is billed (A1: 0.36 s for the five `App*`
/// tables of the test workspace).
pub(super) const USAGE: &str = "Usage | where TimeGenerated > ago(30d) | summarize mb=sum(Quantity), seen=max(TimeGenerated) by DataType, IsBillable";

/// The bytes per table of a `Usage` answer, each table's rows summed over both `IsBillable`
/// values. `None` when the answer is not in the query's form.
pub(super) fn read_usage(v: &Value) -> Option<HashMap<String, u64>> {
    let table = v.get("tables")?.as_array()?.first()?;
    let names: Vec<&str> = table.get("columns")?.as_array()?.iter().map(|c| c.get("name").and_then(Value::as_str).unwrap_or("")).collect();
    let at = |n: &str| names.iter().position(|c| *c == n);
    let (name, mb) = (at("DataType")?, at("mb")?);
    let mut out: HashMap<String, u64> = HashMap::new();
    for row in table.get("rows")?.as_array()? {
        let row = row.as_array()?;
        let Some(table) = row.get(name).and_then(Value::as_str) else { continue };
        // A real comes as a number, or as a string for NaN and the infinities (A1).
        let mb = row.get(mb).and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok())).filter(|m| m.is_finite() && *m > 0.0).unwrap_or(0.0);
        *out.entry(table.to_string()).or_default() += (mb * 1e6).round() as u64;
    }
    Some(out)
}

/// A column of the metadata: its name, type and description.
fn column(c: &Value) -> Option<ColumnInfo> {
    let name = c.get("name")?.as_str()?.to_string();
    let type_name = c.get("type").and_then(Value::as_str).unwrap_or("").to_string();
    let kind = ColumnKind::from_type_name(Engine::AzureLogs, &type_name);
    Some(ColumnInfo { name, type_name, kind, nullable: true, key: KeyKind::None, description: description(c) })
}

/// An entry's `description`, unless it is blank.
fn description(e: &Value) -> Option<String> {
    e.get("description").and_then(Value::as_str).map(str::trim).filter(|d| !d.is_empty()).map(str::to_string)
}

/// The ids an entry names under `related.<what>`.
fn related(e: &Value, what: &str) -> Vec<String> {
    e.get("related")
        .and_then(|r| r.get(what))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The groups of the metadata's categories: each category with the tables and functions it
/// names, or that name it; what none names in a group of its own at the end.
fn by_categories(categories: &[Value], tables: &[(String, Entry, Vec<String>)], functions: &[(String, Entry, Vec<String>)]) -> Vec<(String, Vec<Entry>)> {
    let mut groups: Vec<(String, Vec<Entry>)> = Vec::new();
    let mut placed = vec![false; tables.len() + functions.len()];
    let entries: Vec<&(String, Entry, Vec<String>)> = tables.iter().chain(functions).collect();
    for c in categories {
        let Some(id) = c.get("id").and_then(Value::as_str) else { continue };
        let name = c.get("displayName").or_else(|| c.get("name")).and_then(Value::as_str).unwrap_or(id).to_string();
        let names: Vec<String> = [related(c, "tables"), related(c, "functions")].concat();
        let mut members = Vec::new();
        for (i, (eid, entry, cats)) in entries.iter().enumerate() {
            if names.contains(eid) || cats.iter().any(|x| x == id) {
                members.push(entry.clone());
                placed[i] = true;
            }
        }
        if !members.is_empty() {
            groups.push((name, members));
        }
    }
    let rest: Vec<Entry> = entries.iter().zip(&placed).filter(|(_, p)| !**p).map(|((_, e, _), _)| e.clone()).collect();
    if !rest.is_empty() {
        groups.push((OTHER.to_string(), rest));
    }
    groups
}

/// The groups of the metadata's `tableGroups`, when at least two of them hold [`USEFUL_SHARE`]
/// of the tables each; a table in no group goes in a group of its own at the end. `None`
/// otherwise: they would sort nothing.
fn by_table_groups(groups: &[Value], tables: &[(String, Entry, Vec<String>)]) -> Option<Vec<(String, Vec<Entry>)>> {
    let index: HashMap<&str, usize> = tables.iter().enumerate().map(|(i, (id, _, _))| (id.as_str(), i)).collect();
    let mut placed = vec![false; tables.len()];
    let mut out: Vec<(String, Vec<Entry>)> = Vec::new();
    for g in groups {
        let Some(name) = g.get("name").or_else(|| g.get("id")).and_then(Value::as_str) else { continue };
        let members: Vec<usize> = related_list(g).iter().filter_map(|id| index.get(id.as_str()).copied()).collect();
        if members.is_empty() {
            continue;
        }
        for &i in &members {
            placed[i] = true;
        }
        out.push((name.to_string(), members.into_iter().map(|i| tables[i].1.clone()).collect()));
    }
    let useful = out.iter().filter(|(_, m)| m.len() as f64 >= USEFUL_SHARE * tables.len() as f64).count();
    if useful < 2 {
        return None;
    }
    let rest: Vec<Entry> = tables.iter().zip(&placed).filter(|(_, p)| !**p).map(|((_, e, _), _)| e.clone()).collect();
    if !rest.is_empty() {
        out.push((OTHER.to_string(), rest));
    }
    Some(out)
}

/// A table group's tables: `tables`, or `related.tables`.
fn related_list(g: &Value) -> Vec<String> {
    match g.get("tables").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        None => related(g, "tables"),
    }
}

impl Catalog for AzureLogsSession {
    /// The group: the tree's schema level.
    type Place = Option<String>;

    fn place(&self, path: &SchemaPath) -> Option<String> {
        path.schema.clone()
    }

    async fn databases(&mut self) -> Result<Vec<String>, DbError> {
        Ok(Vec::new())
    }

    /// The groups, reusing cached metadata and respecting backoff (`describe`).
    async fn schemas(&mut self, _: Option<&str>) -> Result<Vec<String>, DbError> {
        Ok(self.metadata().await?.groups.iter().map(|(g, _)| g.clone()).collect())
    }

    /// The groups as the tree loads them from its top, also on F5: the metadata is read again
    /// then, also when the last read failed a moment ago.
    async fn tree_schemas(&mut self, database: Option<&str>) -> Result<Vec<String>, DbError> {
        self.metadata = MetadataCache::Unread;
        self.usage = UsageCache::NotAsked;
        self.schemas(database).await
    }

    /// The tables, and on a workspace what each received in the last 30 days: the volume from
    /// `Usage`, nothing for a table it does not list, unread for all when it failed.
    async fn tree_tables(&mut self, at: &Option<String>) -> Result<Vec<TableInfo>, DbError> {
        let mut tables = self.tables(at).await?;
        if !matches!(self.target, AzureTarget::Workspace(_)) {
            return Ok(tables);
        }
        let usage = self.usage().await;
        for t in tables.iter_mut().filter(|t| t.kind == TableKind::Table) {
            t.recent = match usage {
                None => Recent::Unread,
                Some(u) => match u.get(&t.name) {
                    Some(&b) if b > 0 => Recent::Bytes(b),
                    _ => Recent::Nothing,
                },
            };
        }
        Ok(tables)
    }

    async fn tables(&mut self, at: &Option<String>) -> Result<Vec<TableInfo>, DbError> {
        let m = self.metadata().await?;
        // A table in two categories is listed in each, but once in a group.
        let mut seen = BTreeMap::new();
        for e in m.entries(at.as_deref()) {
            seen.entry((e.kind == TableKind::Function, e.name.clone())).or_insert_with(|| TableInfo {
                time_column: e.time_column.clone(),
                description: e.description.clone(),
                ..TableInfo::new(&e.name, e.kind)
            });
        }
        let mut out: Vec<TableInfo> = seen.into_values().collect();
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    /// The columns of `table`, its name with its case, as KQL's names are.
    async fn columns(&mut self, at: &Option<String>, table: &str) -> Result<Vec<ColumnInfo>, DbError> {
        let m = self.metadata().await?;
        Ok(m.entries(at.as_deref()).find(|e| e.name == table).map(|e| e.columns.clone()).unwrap_or_default())
    }

    /// The saved functions of `at` (of the whole target for `None`), from the metadata alone:
    /// the MCP client's check refuses a query that writes the name of one, and asks for them
    /// without the table list, which brings a `Usage` query along. The tree shows them among
    /// the tables, and does not ask for routines of this engine.
    async fn routines(&mut self, at: &Option<String>) -> Result<Vec<RoutineInfo>, DbError> {
        let m = self.metadata().await?;
        let mut names: Vec<String> = m.entries(at.as_deref()).filter(|e| e.kind == TableKind::Function).map(|e| e.name.clone()).collect();
        names.sort();
        names.dedup();
        Ok(names.into_iter().map(|name| RoutineInfo { name, kind: RoutineKind::Function, arguments: None }).collect())
    }

    async fn foreign_keys(&mut self, _: &Option<String>, _: &str) -> Result<Vec<ForeignKey>, DbError> {
        Ok(Vec::new())
    }

    async fn indexes(&mut self, _: &Option<String>, _: &str, _: bool) -> Result<Vec<IndexInfo>, DbError> {
        Ok(Vec::new())
    }

    async fn triggers(&mut self, _: &Option<String>, _: &str) -> Result<Vec<TriggerInfo>, DbError> {
        Ok(Vec::new())
    }

    async fn extra(&mut self, _: &Option<String>, _: &str) -> Result<TableExtra, DbError> {
        Ok(TableExtra::default())
    }
}
