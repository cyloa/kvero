//! The `[azure.<cloud>]` tables of `connections.toml` (PLAN-AZURE-VIEW section 8): the view's own
//! settings, and those of its tenants, subscriptions and resources, which what is listed under
//! them inherits (section 10).
//!
//! A table keyed by a host names the tenant it was set for, and applies only to a server listed
//! in that tenant: a deleted server's name can be taken by anyone seven days later, and its
//! settings must not follow the name to a stranger's server. A table with a value that cannot be
//! read is kept as broken: what is listed under it is closed to MCP, as a typo in `mcp` must not
//! inherit a more open level from above. Its other values hold: a typo in one must not take an
//! `env = "prod"` or an SSH host from what is listed under it.
//!
//! A key is matched without case, when a table is read and when one is written to: the file may
//! hold an ID as another program wrote it. Two tables of one ID in different case are a mistake
//! the reader cannot settle: the first is read, closed to MCP, and the second is reported.

use std::time::Duration;

use toml_edit::{Item, Table, TableLike};

use super::super::fields::{Fields, Put, put};
use super::super::model::{Cloud, Env, MAX_WAIT, McpAccess, no_script, no_ssh_profile, valid_guid};
use super::super::{Field, Problem, Severity, Subject};
use super::listing::{sql_domain, text_ok};
use crate::driver::TimeRange;

/// A key of an `[azure.*]` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AzField {
    RefreshAfter,
    McpTenants,
    Name,
    Tenant,
    Hide,
    Env,
    Mcp,
    McpCounts,
    McpDetails,
    McpSchemas,
    Ssh,
    Before,
    Timespan,
    Wait,
}

impl AzField {
    pub const ALL: [AzField; 14] = [
        AzField::RefreshAfter,
        AzField::McpTenants,
        AzField::Name,
        AzField::Tenant,
        AzField::Hide,
        AzField::Env,
        AzField::Mcp,
        AzField::McpCounts,
        AzField::McpDetails,
        AzField::McpSchemas,
        AzField::Ssh,
        AzField::Before,
        AzField::Timespan,
        AzField::Wait,
    ];

    /// The fields that decide what is open to an MCP client, and which runs it is asked about.
    pub const OPENS: [AzField; 5] = [AzField::McpTenants, AzField::Tenant, AzField::Hide, AzField::Env, AzField::Mcp];

    pub fn key(self) -> &'static str {
        match self {
            AzField::RefreshAfter => "refresh_after",
            AzField::McpTenants => "mcp_tenants",
            AzField::Name => "name",
            AzField::Tenant => "tenant",
            AzField::Hide => "hide",
            AzField::Env => "env",
            AzField::Mcp => "mcp",
            AzField::McpCounts => "mcp_counts",
            AzField::McpDetails => "mcp_details",
            AzField::McpSchemas => "mcp_schemas",
            AzField::Ssh => "ssh",
            AzField::Before => "before",
            AzField::Timespan => "timespan",
            AzField::Wait => "wait",
        }
    }

    /// Whether a table of `kind` takes the field.
    fn on(self, kind: TableKind) -> bool {
        use AzField::*;
        match kind {
            TableKind::View => matches!(self, RefreshAfter | McpTenants | Env | Mcp | McpCounts | McpDetails | Ssh | Before | Timespan | Wait),
            TableKind::Tenant | TableKind::Subscription => matches!(self, Hide | Env | Mcp | McpCounts | McpDetails | Ssh | Before | Timespan | Wait),
            TableKind::Target => matches!(self, Name | Hide | Env | Mcp | McpCounts | McpSchemas | Timespan | Wait),
            TableKind::Host => matches!(self, Tenant | Hide | Env | Mcp | McpCounts | McpDetails | McpSchemas | Ssh | Before),
        }
    }
}

impl From<AzField> for Field {
    fn from(f: AzField) -> Field {
        Field::Azure(f)
    }
}

/// What a table is of, which decides the fields it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableKind {
    View,
    Tenant,
    Subscription,
    /// An App Insights resource or workspace, by its Application or Workspace ID.
    Target,
    /// A SQL server, managed instance or database, by its host.
    Host,
}

impl TableKind {
    fn label(self) -> &'static str {
        match self {
            TableKind::View => "the view's table",
            TableKind::Tenant => "a tenant's table",
            TableKind::Subscription => "a subscription's table",
            TableKind::Target => "an App Insights resource's or workspace's table",
            TableKind::Host => "a SQL server's or database's table",
        }
    }
}

/// What a resource's table is keyed by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ResourceKey {
    /// An Application ID or Workspace ID, lower case.
    Target(String),
    /// A SQL server's or managed instance's own host, lower case.
    Server(String),
    /// A database on a server: the host, lower case, and the database as written.
    Database(String, String),
}

impl ResourceKey {
    /// Reads a key of `[azure.<cloud>.resource]`: a GUID, a host, or a host and a database after
    /// `/`. A GUID never reads as a host, so the forms cannot collide.
    pub fn parse(key: &str) -> Option<ResourceKey> {
        let key = key.trim();
        if valid_guid(key) {
            return Some(ResourceKey::Target(key.to_ascii_lowercase()));
        }
        let (host, db) = match key.split_once('/') {
            Some((h, d)) => (h, Some(d.trim())),
            None => (key, None),
        };
        let host = host.trim().to_ascii_lowercase();
        let labels_ok = host.split('.').count() >= 2
            && host.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        if !labels_ok || host.len() > 253 {
            return None;
        }
        match db {
            None => Some(ResourceKey::Server(host)),
            Some(d) if !d.is_empty() && d.len() <= 128 && !d.chars().any(char::is_control) => Some(ResourceKey::Database(host, d.to_string())),
            Some(_) => None,
        }
    }

    /// The key as the file writes it.
    pub fn key(&self) -> String {
        match self {
            ResourceKey::Target(id) | ResourceKey::Server(id) => id.clone(),
            ResourceKey::Database(h, d) => format!("{h}/{d}"),
        }
    }

    fn kind(&self) -> TableKind {
        match self {
            ResourceKey::Target(_) => TableKind::Target,
            _ => TableKind::Host,
        }
    }

    /// Whether both name one resource: a database's name is matched without case, as Azure SQL
    /// matches it (IDs and hosts are lower case already).
    pub fn same(&self, other: &ResourceKey) -> bool {
        match (self, other) {
            (ResourceKey::Database(h, d), ResourceKey::Database(h2, d2)) => h == h2 && d.to_lowercase() == d2.to_lowercase(),
            _ => self == other,
        }
    }

    /// Whether it is a logical server's host in `cloud`, whose name comes right before the
    /// domain; a managed instance's has its zone between them.
    fn is_logical_server(&self, cloud: Cloud) -> bool {
        let ResourceKey::Server(host) = self else { return false };
        host.strip_suffix(sql_domain(cloud)).and_then(|h| h.strip_suffix('.')).is_some_and(|name| !name.contains('.'))
    }
}

/// The settings one table holds, each `None` where the table says nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AzSettings {
    /// The name a resource is shown and offered by (an App Insights resource or workspace).
    pub name: Option<String>,
    /// The tenant a host table was set for, lower case.
    pub tenant: Option<String>,
    pub hide: Option<bool>,
    pub env: Option<Env>,
    pub mcp: Option<McpAccess>,
    pub mcp_counts: Option<bool>,
    pub mcp_details: Option<bool>,
    pub mcp_schemas: Option<Vec<String>>,
    pub ssh: Option<String>,
    pub before: Option<String>,
    pub timespan: Option<TimeRange>,
    pub wait: Option<u16>,
    /// A value of the table could not be read: what is listed under it is closed to MCP. The
    /// values that could be read hold.
    pub broken: bool,
}

/// The `[azure.<cloud>]` table and those under it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudConfig {
    pub cloud: Cloud,
    /// Minutes before a shown view refreshes by itself; 0 refreshes by hand only.
    pub refresh_after: Option<u32>,
    /// The tenants the view's `mcp` was set for, lower case; `None` holds for every tenant.
    pub mcp_tenants: Option<Vec<String>>,
    pub view: AzSettings,
    /// By the tenant's GUID, lower case.
    pub tenants: Vec<(String, AzSettings)>,
    /// By the subscription's GUID, lower case.
    pub subscriptions: Vec<(String, AzSettings)>,
    pub resources: Vec<(ResourceKey, AzSettings)>,
}

/// How long a shown view waits before it refreshes by itself, unless `refresh_after` says.
pub const DEFAULT_REFRESH_AFTER: u32 = 60;

impl CloudConfig {
    /// How old a listing may be before a shown view refreshes it; `None` refreshes by hand only.
    pub fn refresh_after(&self) -> Option<Duration> {
        match self.refresh_after.unwrap_or(DEFAULT_REFRESH_AFTER) {
            0 => None,
            m => Some(Duration::from_secs(u64::from(m) * 60)),
        }
    }

    pub fn tenant(&self, id: &str) -> Option<&AzSettings> {
        self.tenants.iter().find(|(k, _)| k.eq_ignore_ascii_case(id)).map(|(_, s)| s)
    }

    pub fn subscription(&self, id: &str) -> Option<&AzSettings> {
        self.subscriptions.iter().find(|(k, _)| k.eq_ignore_ascii_case(id)).map(|(_, s)| s)
    }

    pub fn resource(&self, key: &ResourceKey) -> Option<&AzSettings> {
        self.resources.iter().find(|(k, _)| k.same(key)).map(|(_, s)| s)
    }

    /// Whether these tables may open something to an MCP client that `before` did not, or drop
    /// a production mark, for any resource there may be: the listing may not know it yet. Told
    /// table by table, so it also says yes to some changes that open nothing in the end; what
    /// is really opened, the connections built from both tell.
    pub fn may_open_more_than(&self, before: &CloudConfig) -> bool {
        let none = AzSettings::default();
        let more = |b: Option<&AzSettings>, n: Option<&AzSettings>| n.unwrap_or(&none).may_open_more_than(b.unwrap_or(&none));
        let tenant_more = match (&before.mcp_tenants, &self.mcp_tenants) {
            (Some(b), Some(n)) => n.iter().any(|t| !b.contains(t)),
            (Some(_), None) => true,
            (None, _) => false,
        };
        let ids = |a: &[(String, AzSettings)], b: &[(String, AzSettings)]| a.iter().chain(b).map(|(k, _)| k.clone()).collect::<Vec<_>>();
        tenant_more
            || more(Some(&before.view), Some(&self.view))
            || ids(&before.tenants, &self.tenants).iter().any(|t| more(before.tenant(t), self.tenant(t)))
            || ids(&before.subscriptions, &self.subscriptions).iter().any(|s| more(before.subscription(s), self.subscription(s)))
            || before.resources.iter().chain(&self.resources).any(|(k, _)| more(before.resource(k), self.resource(k)))
    }
}

impl AzSettings {
    /// [`CloudConfig::may_open_more_than`] for one table. A level taken away may open more, as
    /// a table above may say so; an environment other than prod may cover a prod above.
    fn may_open_more_than(&self, before: &AzSettings) -> bool {
        // A broken table is closed.
        let level = |s: &AzSettings| if s.broken { Some(McpAccess::Off) } else { s.mcp };
        let raised = match (level(before), level(self)) {
            (b, n) if b == n => false,
            (_, Some(McpAccess::Off)) => false,
            (Some(b), Some(n)) => n > b,
            _ => true,
        };
        let shown = before.hide == Some(true) && self.hide != Some(true);
        raised || shown || (self.env != before.env && self.env != Some(Env::Prod)) || self.tenant != before.tenant
    }
}

/// Drops from an `[azure]` table, and those in it, every key that opens nothing to an MCP client.
pub(in super::super) fn keep_openings(t: &mut dyn TableLike) {
    let other = |(k, i): (&str, &Item)| (!i.is_table_like() && !AzField::OPENS.iter().any(|f| f.key() == k)).then(|| k.to_string());
    let drop: Vec<String> = t.iter().filter_map(other).collect();
    for k in drop {
        t.remove(&k);
    }
    for (_, item) in t.iter_mut() {
        if let Some(t) = item.as_table_like_mut() {
            keep_openings(t);
        }
    }
}

/// The cloud's key under `[azure]`.
pub fn cloud_key(cloud: Cloud) -> &'static str {
    match cloud {
        Cloud::Global => "global",
        Cloud::China => "china",
    }
}

/// What reading `[azure]` gave: the clouds' tables, the problems, and why the tables cannot be
/// written to, if they cannot.
#[derive(Clone, Debug, Default)]
pub(in super::super) struct AzureRead {
    pub(in super::super) clouds: Vec<CloudConfig>,
    pub(in super::super) problems: Vec<Problem>,
    pub(in super::super) shape: Option<Problem>,
}

/// Reads the `azure` entry at the top of the file.
pub(in super::super) fn read_azure(item: &Item) -> AzureRead {
    let mut out = AzureRead::default();
    let Some(t) = item.as_table_like() else {
        let p = Problem::at(
            &Subject::File,
            Field::Other("azure".into()),
            "expected [azure.<cloud>] tables; the Azure view's settings can't be saved until it is fixed",
            Severity::Skipped,
        );
        out.problems.push(p.clone());
        out.shape = Some(p);
        return out;
    };
    for (key, item) in t.iter() {
        let cloud = match key {
            "global" => Cloud::Global,
            other => {
                // Listed but not shown, its connections would be offered to MCP and the switcher
                // with no row that says so.
                let why = if other == cloud_key(Cloud::China) {
                    "the Azure view does not show Azure China yet; ignored"
                } else {
                    "not a cloud the Azure view shows (global); ignored"
                };
                out.problems.push(Problem::at(&Subject::File, Field::Other(format!("azure.{other}")), why, Severity::Warning));
                continue;
            }
        };
        let path = format!("azure.{key}");
        let Some(ct) = item.as_table_like() else {
            let p =
                Problem::new(&Subject::Azure(path), None, "expected a table; the Azure view's settings can't be saved until it is fixed", Severity::Skipped);
            out.problems.push(p.clone());
            out.shape.get_or_insert(p);
            continue;
        };
        out.clouds.push(read_cloud(cloud, &path, ct, &mut out.problems, &mut out.shape));
    }
    out
}

fn read_cloud(cloud: Cloud, path: &str, t: &dyn TableLike, problems: &mut Vec<Problem>, shape: &mut Option<Problem>) -> CloudConfig {
    let subject = Subject::Azure(path.to_string());
    let mut f: Fields<AzField> = Fields::new(t, subject.clone());
    let refresh_after = read_minutes(&mut f, t);
    let mcp_tenants = f.strings(AzField::McpTenants).map(|ts| {
        let (ok, bad): (Vec<String>, Vec<String>) = ts.into_iter().partition(|t| valid_guid(t));
        if !bad.is_empty() {
            f.error(AzField::McpTenants, "a list of tenant IDs (GUIDs)");
        }
        ok.into_iter().map(|t| t.to_ascii_lowercase()).collect()
    });
    let mut view = read_settings(&mut f, TableKind::View);
    let unknown = f.unknown();
    let (_, mut probs) = f.finish(());
    view.broken = probs.iter().any(|p| p.severity == Severity::Skipped);
    // `tenant`, `subscription` and `resource` hold the tables under the view.
    probs.extend(unknown.into_iter().filter(|p| !matches!(p.field(), Some("tenant" | "subscription" | "resource"))).map(|p| unused(p, TableKind::View)));
    problems.extend(probs);

    let mut cfg = CloudConfig { cloud, refresh_after, mcp_tenants, view, ..CloudConfig::default() };
    for (sub, kind) in [("tenant", TableKind::Tenant), ("subscription", TableKind::Subscription), ("resource", TableKind::Target)] {
        let Some(item) = t.get(sub) else { continue };
        let sub_path = format!("{path}.{sub}");
        let Some(st) = item.as_table_like() else {
            let p = Problem::new(
                &Subject::Azure(sub_path),
                None,
                format!("expected [{path}.{sub}.<key>] tables; they can't be saved until it is fixed"),
                Severity::Skipped,
            );
            problems.push(p.clone());
            shape.get_or_insert(p);
            continue;
        };
        for (key, item) in st.iter() {
            let table_path = format!("{sub_path}.{}", quoted(key));
            let tsubject = Subject::Azure(table_path.clone());
            let Some(tt) = item.as_table_like() else {
                problems.push(Problem::new(&tsubject, None, "expected a table; ignored", Severity::Skipped));
                continue;
            };
            let (kind, rkey) = match kind {
                TableKind::Target => match ResourceKey::parse(key) {
                    Some(k) => (k.kind(), Some(k)),
                    None => {
                        let m = "expected an Application ID or Workspace ID, a server's host, or a host and a database after /; ignored";
                        problems.push(Problem::new(&tsubject, None, m, Severity::Skipped));
                        continue;
                    }
                },
                _ if !valid_guid(key) => {
                    let what = if kind == TableKind::Tenant { "a tenant's ID" } else { "a subscription's ID" };
                    problems.push(Problem::new(&tsubject, None, format!("expected {what} (a GUID); ignored"), Severity::Skipped));
                    continue;
                }
                _ => (kind, None),
            };
            let mut f: Fields<AzField> = Fields::new(tt, tsubject.clone());
            let mut s = read_settings(&mut f, kind);
            let unknown = f.unknown();
            let (_, mut probs) = f.finish(());
            s.broken = probs.iter().any(|p| p.severity == Severity::Skipped);
            probs.extend(unknown.into_iter().map(|p| unused(p, kind)));
            if kind == TableKind::Host && s.tenant.is_none() {
                let m = "names no tenant: a table keyed by a host applies only to a server in the tenant it was set for, so it applies to nothing";
                probs.push(Problem::at(&tsubject, AzField::Tenant, m, Severity::Skipped));
                problems.extend(probs);
                continue;
            }
            if s.mcp_schemas.is_some() && rkey.as_ref().is_some_and(|k| k.is_logical_server(cloud)) {
                let m = "not used on a server's table: its databases don't take it, set it in each database's own table; ignored";
                probs.push(Problem::at(&tsubject, AzField::McpSchemas, m, Severity::Warning));
            }
            problems.extend(probs);
            let id = key.to_ascii_lowercase();
            let first = match (kind, &rkey) {
                (TableKind::Tenant, _) => cfg.tenants.iter_mut().find(|(k, _)| *k == id).map(|(_, s)| s),
                (TableKind::Subscription, _) => cfg.subscriptions.iter_mut().find(|(k, _)| *k == id).map(|(_, s)| s),
                (_, Some(r)) => cfg.resources.iter_mut().find(|(k, _)| k.same(r)).map(|(_, s)| s),
                _ => None,
            };
            if let Some(first) = first {
                // Which of the two was meant is not the reader's to guess: one may close what the
                // other opens.
                first.broken = true;
                let m = "a table above has the same key in another case; this one is ignored, and what is under them is closed to MCP until there is one";
                problems.push(Problem::new(&tsubject, None, m, Severity::Skipped));
                continue;
            }
            match (kind, rkey) {
                (TableKind::Tenant, _) => cfg.tenants.push((id, s)),
                (TableKind::Subscription, _) => cfg.subscriptions.push((id, s)),
                (_, Some(k)) => cfg.resources.push((k, s)),
                _ => {}
            }
        }
    }
    cfg
}

/// `refresh_after`, whole minutes from 0.
fn read_minutes(f: &mut Fields<AzField>, t: &dyn TableLike) -> Option<u32> {
    t.get(AzField::RefreshAfter.key())?;
    // A wrong number is the reader's error, which leaves -1.
    let v = f.number(AzField::RefreshAfter, 0.0..=10_080.0, -1.0);
    if v < 0.0 {
        return None;
    }
    if v.fract() != 0.0 {
        f.error(AzField::RefreshAfter, "expected whole minutes from 0 (by hand only) to 10080 (a week)");
        return None;
    }
    Some(v as u32)
}

/// An unknown key's warning, saying so where the key is one of another kind of table.
fn unused(p: Problem, kind: TableKind) -> Problem {
    let known = AzField::ALL.into_iter().find(|f| Some(f.key()) == p.field());
    match known {
        Some(field) => Problem::at(&p.subject, field, format!("not used on {}; ignored", kind.label()), Severity::Warning),
        None => p,
    }
}

/// The longest name a resource's table gives, in bytes: what Azure's own may have.
const MAX_NAME: usize = 260;

/// Reads the fields `kind` takes; the others are left for the unknown keys' warnings.
fn read_settings(f: &mut Fields<AzField>, kind: TableKind) -> AzSettings {
    let mut s = AzSettings::default();
    for field in AzField::ALL.into_iter().filter(|x| x.on(kind)) {
        match field {
            AzField::RefreshAfter | AzField::McpTenants => {}
            AzField::Name => {
                s.name = f.string(field).filter(|n| {
                    let ok = text_ok(n, MAX_NAME);
                    if !ok {
                        f.error(field, format!("a name of at most {MAX_NAME} bytes without control characters"));
                    }
                    ok
                })
            }
            AzField::Tenant => {
                s.tenant = f.string(field).and_then(|t| {
                    if valid_guid(&t) {
                        Some(t.to_ascii_lowercase())
                    } else {
                        f.error(field, "the tenant's ID, a GUID");
                        None
                    }
                })
            }
            AzField::Hide => s.hide = f.bool(field),
            AzField::Env => s.env = f.keyword(field),
            AzField::Mcp => s.mcp = f.keyword(field),
            AzField::McpCounts => s.mcp_counts = f.bool(field),
            AzField::McpDetails => s.mcp_details = f.bool(field),
            AzField::McpSchemas => s.mcp_schemas = f.strings(field),
            AzField::Ssh => s.ssh = f.string(field),
            AzField::Before => s.before = f.string(field),
            AzField::Timespan => s.timespan = f.time_range(field),
            AzField::Wait => s.wait = f.seconds(field, MAX_WAIT),
        }
    }
    s
}

/// A key as a table's path writes it: quoted unless it is a bare key.
fn quoted(key: &str) -> String {
    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') { key.to_string() } else { format!("\"{key}\"") }
}

/// Where a menu writes a setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AzScope {
    /// The view's own table, `[azure.<cloud>]`.
    View,
    Tenant(String),
    Subscription(String),
    /// An App Insights resource or workspace, by its Application or Workspace ID; `name` is
    /// Azure's, written when the table is made.
    Target {
        id: String,
        name: String,
    },
    /// A SQL server or managed instance by its own host, and the tenant it is listed in.
    Server {
        host: String,
        tenant: String,
    },
    /// A database on a server.
    Database {
        host: String,
        database: String,
        tenant: String,
    },
}

/// A value a menu writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AzValue {
    Bool(bool),
    Text(String),
    Env(Env),
    Mcp(McpAccess),
    Minutes(u32),
    Seconds(u16),
    Time(TimeRange),
    List(Vec<String>),
}

impl AzValue {
    fn put(&self, t: &mut dyn TableLike, field: AzField) {
        fn p<V: Put>(t: &mut dyn TableLike, field: AzField, v: &V) {
            put(t, field, Some(v));
        }
        match self {
            AzValue::Bool(b) => p(t, field, b),
            AzValue::Text(s) => p(t, field, s),
            AzValue::Env(e) => p(t, field, e),
            AzValue::Mcp(m) => p(t, field, m),
            AzValue::Minutes(m) => p(t, field, m),
            AzValue::Seconds(s) => p(t, field, s),
            AzValue::Time(r) => p(t, field, r),
            AzValue::List(l) => p(t, field, l),
        }
    }
}

/// Makes the view's own table, `[azure.<cloud>]`, where there is none.
pub(in super::super) fn make_view(root: &mut dyn TableLike, cloud: Cloud) -> Result<(), Problem> {
    let azure = table_in(root, "azure", false);
    azure.and_then(|a| table_in(a, cloud_key(cloud), true)).map(|_| ()).ok_or_else(|| not_a_table("azure".into()))
}

/// The refusal to write to what `path` names, which holds something other than a table.
fn not_a_table(path: String) -> Problem {
    Problem::new(&Subject::Azure(path), None, "expected a table; the Azure view's settings can't be saved until it is fixed", Severity::Skipped)
}

/// A table made under another, without a header of its own unless `explicit`. One written inline
/// (`azure = {}`) becomes a table with headers, as what is written under it has.
fn table_in<'t>(parent: &'t mut dyn TableLike, key: &str, explicit: bool) -> Option<&'t mut dyn TableLike> {
    let item = parent.entry(key).or_insert_with(|| {
        let mut t = Table::new();
        t.set_implicit(!explicit);
        Item::Table(t)
    });
    if item.is_inline_table() {
        let old = std::mem::take(item);
        *item = match old.into_table() {
            Ok(mut t) => {
                // Only a header with something of its own under it is worth writing.
                t.set_implicit(!explicit);
                Item::Table(t)
            }
            Err(old) => old,
        };
    }
    item.as_table_like_mut()
}

/// The tenant a host's table names, lower case, if it names one.
fn tenant_of(t: &dyn TableLike) -> Option<String> {
    t.get(AzField::Tenant.key()).and_then(Item::as_str).map(|s| s.trim().to_ascii_lowercase()).filter(|t| valid_guid(t))
}

/// The key `list` has the table of `key` under, as the file writes it: matched as the reader
/// matches it, and of several the one the reader takes, the first (a host's: the first that
/// names a tenant).
fn written_key(list: &dyn TableLike, key: &str, host: bool) -> Option<String> {
    let wanted = ResourceKey::parse(key);
    let same = |k: &str| k.eq_ignore_ascii_case(key) || wanted.as_ref().is_some_and(|w| ResourceKey::parse(k).is_some_and(|k| k.same(w)));
    let read = |i: &Item| i.as_table_like().is_some_and(|t| !host || tenant_of(t).is_some());
    let all: Vec<(&str, &Item)> = list.iter().filter(|(k, _)| same(k)).collect();
    all.iter().find(|(_, i)| read(i)).or(all.first()).map(|(k, _)| k.to_string())
}

/// Writes `field` = `value` (or removes it, for `None`) at `scope` under `[azure.<cloud>]`,
/// making the tables on the way. A host's table is written with its tenant, and one that was
/// set for another tenant is set afresh; one that names no tenant is refused, as it applied to
/// nothing until now and naming one would put everything else it says into force. An App
/// Insights resource's is written with Azure's name. A table under the view that is left with
/// nothing but what the writer put there itself (its tenant, Azure's name) is removed; a name
/// the user chose stays. Removing what is not set changes nothing in the file.
pub(in super::super) fn write_azure(root: &mut dyn TableLike, cloud: Cloud, scope: &AzScope, field: AzField, value: Option<&AzValue>) -> Result<(), Problem> {
    let path = format!("azure.{}", cloud_key(cloud));
    let refused = not_a_table;
    let (sub, key, tenant, name) = match scope {
        AzScope::View => {
            if value.is_none() && !is_set(root, cloud, None, field) {
                return Ok(());
            }
            let azure = table_in(root, "azure", false).ok_or_else(|| refused("azure".into()))?;
            let view = table_in(azure, cloud_key(cloud), true).ok_or_else(|| refused(path))?;
            match value {
                Some(v) => v.put(view, field),
                None => {
                    view.remove(field.key());
                }
            }
            return Ok(());
        }
        AzScope::Tenant(id) => ("tenant", id.to_ascii_lowercase(), None, None),
        AzScope::Subscription(id) => ("subscription", id.to_ascii_lowercase(), None, None),
        AzScope::Target { id, name } => ("resource", id.to_ascii_lowercase(), None, Some(name.as_str())),
        AzScope::Server { host, tenant } => ("resource", host.to_ascii_lowercase(), Some(tenant.to_ascii_lowercase()), None),
        AzScope::Database { host, database, tenant } => {
            ("resource", format!("{}/{database}", host.to_ascii_lowercase()), Some(tenant.to_ascii_lowercase()), None)
        }
    };
    if value.is_none() && !is_set(root, cloud, Some((sub, &key, tenant.is_some())), field) {
        return Ok(());
    }
    let azure = table_in(root, "azure", false).ok_or_else(|| refused("azure".into()))?;
    let view = table_in(azure, cloud_key(cloud), true).ok_or_else(|| refused(path.clone()))?;
    let list = table_in(view, sub, false).ok_or_else(|| refused(format!("{path}.{sub}")))?;
    let written = written_key(list, &key, tenant.is_some());
    let made = written.is_none();
    let key = written.unwrap_or(key);
    let t = table_in(list, &key, true).ok_or_else(|| refused(format!("{path}.{sub}.{}", quoted(&key))))?;
    if let Some(tenant) = &tenant {
        let set_for = tenant_of(t);
        if set_for.is_none() && !t.is_empty() {
            let at = Subject::Azure(format!("{path}.{sub}.{}", quoted(&key)));
            let m = format!("names no tenant, so it applies to nothing: add tenant = \"{tenant}\" if it is meant for this server, or remove the table");
            return Err(Problem::at(&at, AzField::Tenant, m, Severity::Skipped));
        }
        if set_for.as_deref() != Some(tenant.as_str()) {
            // Nothing is set for this tenant, so there is nothing to remove: another's stays.
            if value.is_none() && set_for.is_some() {
                return Ok(());
            }
            t.clear();
            put(t, AzField::Tenant, Some(tenant));
        }
    }
    if made && let Some(name) = name.filter(|n| !n.trim().is_empty()) {
        put(t, AzField::Name, Some(&name.to_string()));
    }
    match value {
        Some(v) => v.put(t, field),
        None => {
            t.remove(field.key());
        }
    }
    let own =
        |k: &str, i: &Item| k == AzField::Tenant.key() || (k == AzField::Name.key() && name.is_some() && i.as_str().map(str::trim) == name.map(str::trim));
    if t.iter().all(|(k, i)| own(k, i)) {
        list.remove(&key);
    }
    Ok(())
}

/// Whether `field` is set in the view's table or, for `under` (`tenant`, `subscription` or
/// `resource`, the key, and whether that is a host's), in the table of that key. What is there
/// and is no table counts as set, for the writer to refuse.
fn is_set(root: &dyn TableLike, cloud: Cloud, under: Option<(&str, &str, bool)>, field: AzField) -> bool {
    // `Err(true)`: there, and no table; `Err(false)`: not there.
    fn down<'t>(t: &'t dyn TableLike, key: &str) -> Result<&'t dyn TableLike, bool> {
        t.get(key).ok_or(false)?.as_table_like().ok_or(true)
    }
    let find = || -> Result<bool, bool> {
        let view = down(down(root, "azure")?, cloud_key(cloud))?;
        let Some((sub, key, host)) = under else { return Ok(view.contains_key(field.key())) };
        let list = down(view, sub)?;
        let written = written_key(list, key, host).ok_or(false)?;
        Ok(down(list, &written)?.contains_key(field.key()))
    };
    find().unwrap_or_else(|no_table| no_table)
}

/// Follows a rename of an SSH profile or a script into every `[azure.*]` table that names it in
/// `field` (`ssh` or `before`), those of a cloud the view does not show among them.
pub(in super::super) fn rename_azure(root: &mut dyn TableLike, field: AzField, old: &str, new: &str) {
    fn rename(t: &mut dyn TableLike, field: AzField, old: &str, new: &str) {
        if t.get(field.key()).and_then(Item::as_str).is_some_and(|s| s.trim() == old) {
            put(t, field, Some(&new.to_string()));
        }
    }
    let Some(azure) = root.get_mut("azure").and_then(Item::as_table_like_mut) else { return };
    for (_, view) in azure.iter_mut() {
        let Some(view) = view.as_table_like_mut() else { continue };
        rename(view, field, old, new);
        for sub in ["tenant", "subscription", "resource"] {
            let Some(tables) = view.get_mut(sub).and_then(Item::as_table_like_mut) else { continue };
            for (_, t) in tables.iter_mut() {
                if let Some(t) = t.as_table_like_mut() {
                    rename(t, field, old, new);
                }
            }
        }
    }
}

/// Problems with the names `[azure.*]` gives of SSH profiles and scripts, as a profile's are.
pub(in super::super) fn missing_names(clouds: &[CloudConfig], ssh: &[&str], scripts: &[&str]) -> Vec<Problem> {
    let mut out = Vec::new();
    for c in clouds {
        let base = format!("azure.{}", cloud_key(c.cloud));
        let tables = std::iter::once((base.clone(), &c.view))
            .chain(c.tenants.iter().map(|(k, s)| (format!("{base}.tenant.{k}"), s)))
            .chain(c.subscriptions.iter().map(|(k, s)| (format!("{base}.subscription.{k}"), s)))
            .chain(c.resources.iter().map(|(k, s)| (format!("{base}.resource.{}", quoted(&k.key())), s)));
        for (path, s) in tables {
            if let Some(n) = &s.ssh
                && !ssh.contains(&n.as_str())
            {
                out.push(Problem::at(&Subject::Azure(path.clone()), AzField::Ssh, no_ssh_profile(n), Severity::Warning));
            }
            if let Some(n) = &s.before
                && !scripts.contains(&n.as_str())
            {
                out.push(Problem::at(&Subject::Azure(path), AzField::Before, no_script(n), Severity::Warning));
            }
        }
    }
    out
}
