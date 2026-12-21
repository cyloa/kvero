//! A connection for each resource or database of a listing (PLAN-AZURE-VIEW section 7): its
//! target and login from the listing, what it inherits from the `[azure.<cloud>]` tables above
//! it, a name unique among every connection, and whether it is open to MCP (section 5's table).

use std::collections::HashMap;

use super::super::model::{ConnField, Connection, DbAuth, McpAccess, Reach, TlsMode};
use super::listing::{AzItem, Entry, ItemKind, Listing, Outcome, PUBLIC_ENDPOINT_PORT, Stamp, SubEntry, public_endpoint};
use super::tables::cloud_key;
use super::tables::{AzField, AzScope, AzSettings, AzValue, CloudConfig, ResourceKey};
use super::{ID_PREFIX, item_id};
use crate::driver::Engine;

/// Where a setting comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Level {
    /// The view's own table: the whole Azure account.
    View,
    Tenant(String),
    Subscription(String),
    /// The SQL server or managed instance, by its host.
    Server(String),
    /// The resource's or database's own table.
    Resource,
}

/// What the listing says of an entry now (section 5's table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryState {
    /// The last answer of its part had it.
    Live,
    /// The last answer did not have it, and was not complete: why.
    Unconfirmed(String),
    /// A complete answer no longer has it, since then.
    Gone(Stamp),
    /// `az account list` no longer has its subscription, since then.
    NotInCli(Option<Stamp>),
    /// `az` is not signed in.
    SignedOut,
}

/// A listed resource or database, as a connection.
#[derive(Clone, Debug, PartialEq)]
pub struct AzConn {
    /// The connection, with its unique name, and the MCP level it is open to (off where it is
    /// not open).
    pub conn: Connection,
    /// Its entry in the listing.
    pub entry: usize,
    pub state: EntryState,
    /// Left out of the tree, the switcher and MCP (`hide`); still built.
    pub hidden: bool,
    /// The profile that names the same target: the row opens it, and the listed connection is
    /// closed to MCP.
    pub saved_as: Option<String>,
    /// Sent to the engine: all but one a profile names that no tab or pin uses.
    pub built: bool,
    /// The MCP level its settings give, open or not, and where that comes from (`None`: nothing
    /// sets it, so off).
    pub mcp_set: McpAccess,
    pub mcp_from: Option<Level>,
    pub env_from: Option<Level>,
    pub ssh_from: Option<Level>,
    pub before_from: Option<Level>,
    /// Where its `before` was set, when that is above it: the user lets the script run there
    /// once for every database under it.
    pub before_scope: Option<ScriptScope>,
    /// The listing vouches for it, its settings open it, and its name is its own.
    pub open_to_mcp: bool,
    /// What its row says is wrong with it.
    pub problem: Option<String>,
}

/// A place in the tree a script before connecting was set (PLAN-AZURE-VIEW section 7): `key`
/// is what the user's word that it may run is kept by (`azure:<cloud>:<server's host>`,
/// `azure:<cloud>:<subscription>`, …), `label` what the question says it runs for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptScope {
    pub key: String,
    pub label: String,
}

/// Where `level`, a level above `item`, sets a script for it; `None` for the item's own table,
/// whose script is let run for its connection alone.
fn script_scope(listing: &Listing, item: &AzItem, sub: &SubEntry, level: &Level) -> Option<ScriptScope> {
    let cloud = cloud_key(listing.cloud);
    let (key, label) = match level {
        Level::Resource => return None,
        Level::View => (format!("azure:{cloud}"), "every SQL database of the Azure view".to_string()),
        Level::Tenant(t) => {
            let name = listing.tenant(t).map_or(t.as_str(), |x| x.label());
            (format!("azure:{cloud}:{t}"), format!("the SQL databases of the tenant {name}"))
        }
        Level::Subscription(s) => (format!("azure:{cloud}:{s}"), format!("the SQL databases of the subscription {}", sub.sub.name)),
        Level::Server(host) => {
            let server = item.server.as_deref().unwrap_or(host);
            (format!("azure:{cloud}:{host}"), format!("the databases of {server}"))
        }
    };
    Some(ScriptScope { key, label })
}

/// What [`build`] gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Built {
    pub conns: Vec<AzConn>,
    /// What the view's header says is wrong.
    pub problems: Vec<String>,
}

impl Built {
    /// The connections sent to the engine.
    pub fn connections(&self) -> impl Iterator<Item = &Connection> {
        self.conns.iter().filter(|c| c.built).map(|c| &c.conn)
    }

    pub fn get(&self, id: &str) -> Option<&AzConn> {
        self.conns.iter().find(|c| c.conn.id == id)
    }

    /// The connection of the listing's entry `entry`, if it has one.
    pub fn of_entry(&self, entry: usize) -> Option<&AzConn> {
        self.conns.iter().find(|c| c.entry == entry)
    }
}

/// The tables a resource inherits from, closest first, with the tenant of the view's `mcp`
/// checked against `mcp_tenants`.
struct Chain<'a> {
    links: Vec<(Level, &'a AzSettings)>,
    /// The view's `mcp` holds for this tenant.
    view_mcp: bool,
}

impl<'a> Chain<'a> {
    /// The closest value `get` finds, and where. A broken table's are among them: what it holds
    /// besides the value that could not be read still counts.
    fn find<T>(&self, get: impl Fn(&'a AzSettings) -> Option<T>) -> Option<(T, Level)> {
        self.links.iter().find_map(|(l, s)| get(s).map(|v| (v, l.clone())))
    }

    /// The MCP level: the closest set, off from a broken table on the way, and the view's only
    /// for the tenants it was set for.
    fn mcp(&self) -> (McpAccess, Option<Level>) {
        for (l, s) in &self.links {
            if s.broken {
                return (McpAccess::Off, Some(l.clone()));
            }
            if *l == Level::View && !self.view_mcp {
                continue;
            }
            if let Some(m) = s.mcp {
                return (m, Some(l.clone()));
            }
        }
        (McpAccess::Off, None)
    }
}

/// The name of `item` before it is made unique: an App Insights resource's or workspace's own
/// (or the one the user gave it), `<server>/<database>` for a database, the instance's for an
/// instance.
pub fn base_name(item: &AzItem, own: Option<&str>) -> String {
    let server = item.server.as_deref().unwrap_or("");
    match item.kind {
        ItemKind::App | ItemKind::Workspace => own.unwrap_or(&item.name).to_string(),
        ItemKind::SqlDatabase | ItemKind::ManagedDatabase => format!("{server}/{}", item.name),
        ItemKind::SqlServer | ItemKind::ManagedInstance => server.to_string(),
    }
}

/// Where a SQL item is reached: a managed instance on its public endpoint when that is on, else
/// its own name; a logical server's database on the server's name.
fn reached(item: &AzItem) -> Option<(String, u16)> {
    let host = item.host.clone()?;
    let managed = matches!(item.kind, ItemKind::ManagedInstance | ItemKind::ManagedDatabase);
    Some(match (managed, item.public) {
        (true, Some(true)) => (public_endpoint(&host)?, PUBLIC_ENDPOINT_PORT),
        _ => (host, 1433),
    })
}

/// The connection of `item`, listed in `sub`, before its settings.
fn connection(listing: &Listing, item: &AzItem, sub: &SubEntry, id: String) -> Option<Connection> {
    let account = sub.sub.account.checked().map(str::to_string);
    let c = match item.kind {
        ItemKind::App | ItemKind::Workspace => {
            let mut c = Connection::new(Engine::AzureLogs);
            let target = item.target.clone()?;
            if item.kind == ItemKind::App {
                c.app_id = Some(target);
            } else {
                c.workspace = Some(target);
            }
            c.tenant = Some(sub.sub.tenant.clone());
            c.subscription = Some(sub.sub.id.clone());
            c.cloud = listing.cloud;
            c.account = account;
            c
        }
        ItemKind::SqlDatabase | ItemKind::ManagedDatabase | ItemKind::ManagedInstance => {
            let mut c = Connection::new(Engine::Mssql);
            let (host, port) = reached(item)?;
            c.host = Some(host);
            c.port = Some(port);
            c.database = (item.kind != ItemKind::ManagedInstance).then(|| item.name.clone());
            c.tls = Some(TlsMode::Verify);
            // A SQL login needs a token of the server's own tenant. Under Azure Lighthouse that
            // is not the tenant it is listed in, and `az` gives it only for `--tenant`, which
            // answers for the default subscription's account: the account is checked.
            c.tenant = Some(sub.sub.home_tenant.clone());
            c.subscription = (!sub.sub.delegated()).then(|| sub.sub.id.clone());
            c.account = account;
            c
        }
        ItemKind::SqlServer => return None,
    };
    let mut c = c;
    c.id = id;
    c.auth = DbAuth::EntraCli;
    Some(c)
}

/// The profile that names what `item` is, if one does: an Azure Monitor Logs profile of the same
/// cloud and target, or a SQL Server profile of the same host and database.
fn named_by<'p>(profiles: &'p [Connection], listing: &Listing, item: &AzItem) -> Option<&'p Connection> {
    let same = |a: &Option<String>, b: &str| a.as_deref().is_some_and(|a| a.trim().eq_ignore_ascii_case(b.trim()));
    match item.kind {
        ItemKind::App | ItemKind::Workspace => {
            let target = item.target.as_deref()?;
            profiles.iter().find(|p| {
                p.engine == Engine::AzureLogs
                    && p.cloud == listing.cloud
                    && if item.kind == ItemKind::App { same(&p.app_id, target) } else { same(&p.workspace, target) }
            })
        }
        ItemKind::SqlServer => None,
        _ => {
            let own = item.host.as_deref()?;
            let reached = reached(item).map(|(h, _)| h);
            let database = (item.kind != ItemKind::ManagedInstance).then_some(item.name.as_str());
            profiles.iter().find(|p| {
                p.engine == Engine::Mssql
                    && (same(&p.host, own) || reached.as_deref().is_some_and(|r| same(&p.host, r)))
                    && match database {
                        Some(d) => same(&p.database, d),
                        None => p.database.as_deref().is_none_or(|d| d.trim().is_empty() || d.trim().eq_ignore_ascii_case("master")),
                    }
            })
        }
    }
}

/// Why an entry the last answer did not have is shown greyed.
fn unconfirmed(listing: &Listing, e: &Entry) -> String {
    let part = listing.part(&e.item.subscription, e.item.kind.query());
    if let Some(m) = part.and_then(|p| p.server_failure(&e.item.arm_id)) {
        return format!("the last listing of its server failed: {m}");
    }
    match part.map(|p| &p.outcome) {
        Some(Outcome::Failed(m)) => format!("the last listing failed: {m}"),
        Some(Outcome::Cut) => "the last listing was cut before it".into(),
        Some(Outcome::Unnamed) => "the last listing did not answer for its subscription".into(),
        Some(Outcome::Complete) | None => "not listed since the last refresh".into(),
    }
}

/// The tables `item`, listed in `sub`, inherits from, closest first.
fn chain<'a>(cfg: &'a CloudConfig, item: &AzItem, sub: &SubEntry, instance_only: bool) -> Chain<'a> {
    let tenant = sub.sub.tenant.to_ascii_lowercase();
    let host_ok = |s: &AzSettings| s.tenant.as_deref() == Some(tenant.as_str());
    let mut links: Vec<(Level, &AzSettings)> = Vec::new();
    match item.kind {
        ItemKind::App | ItemKind::Workspace => {
            if let Some(t) = item.target.as_deref()
                && let Some(s) = cfg.resource(&ResourceKey::Target(t.to_ascii_lowercase()))
            {
                links.push((Level::Resource, s));
            }
        }
        _ => {
            if let Some(host) = item.host.as_deref().map(str::to_ascii_lowercase) {
                if item.kind.is_server() {
                    if let Some(s) = cfg.resource(&ResourceKey::Server(host.clone())).filter(|s| host_ok(s)) {
                        links.push((Level::Resource, s));
                    }
                } else {
                    let db = cfg.resource(&ResourceKey::Database(host.clone(), item.name.clone()));
                    if let Some(s) = db.filter(|s| host_ok(s) && !instance_only) {
                        links.push((Level::Resource, s));
                    }
                    if let Some(s) = cfg.resource(&ResourceKey::Server(host.clone())).filter(|s| host_ok(s)) {
                        links.push((Level::Server(host), s));
                    }
                }
            }
        }
    }
    if let Some(s) = cfg.subscription(&sub.sub.id) {
        links.push((Level::Subscription(sub.sub.id.to_ascii_lowercase()), s));
    }
    up_from_tenant(cfg, tenant, links)
}

/// `links` with the tables over a subscription after them: its tenant's and the view's.
fn up_from_tenant<'a>(cfg: &'a CloudConfig, tenant: String, mut links: Vec<(Level, &'a AzSettings)>) -> Chain<'a> {
    if let Some(s) = cfg.tenant(&tenant) {
        links.push((Level::Tenant(tenant.clone()), s));
    }
    links.push((Level::View, &cfg.view));
    let view_mcp = cfg.mcp_tenants.as_ref().is_none_or(|ts| ts.contains(&tenant));
    Chain { links, view_mcp }
}

/// What `field` is at `scope` while its own table does not set it, and where that comes from:
/// what a menu's "Inherit" comes to. `sub` is the subscription `scope` is or is listed in (a
/// tenant has none). `None` when nothing over it sets the field, as for the view's own table,
/// and for a field the menus do not offer.
pub fn inherited(cfg: &CloudConfig, scope: &AzScope, sub: Option<&SubEntry>, field: AzField) -> Option<(AzValue, Level)> {
    let tenant = match scope {
        AzScope::View => return None,
        AzScope::Tenant(_) => None,
        AzScope::Server { tenant, .. } | AzScope::Database { tenant, .. } => Some(tenant.to_ascii_lowercase()),
        AzScope::Subscription(_) | AzScope::Target { .. } => Some(sub?.sub.tenant.to_ascii_lowercase()),
    };
    let mut links = Vec::new();
    if let AzScope::Database { host, tenant, .. } = scope
        && let Some(s) = cfg.resource(&ResourceKey::Server(host.to_ascii_lowercase()))
        && s.tenant.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(tenant))
    {
        links.push((Level::Server(host.to_ascii_lowercase()), s));
    }
    if !matches!(scope, AzScope::Tenant(_) | AzScope::Subscription(_))
        && let Some(id) = sub.map(|s| s.sub.id.to_ascii_lowercase())
        && let Some(s) = cfg.subscription(&id)
    {
        links.push((Level::Subscription(id), s));
    }
    let chain = match (tenant, scope) {
        (Some(t), _) => up_from_tenant(cfg, t, links),
        // Over a tenant there is the view alone, whose MCP level holds for some tenants only.
        (None, AzScope::Tenant(t)) => {
            Chain { links: vec![(Level::View, &cfg.view)], view_mcp: cfg.mcp_tenants.as_ref().is_none_or(|ts| ts.iter().any(|x| x.eq_ignore_ascii_case(t))) }
        }
        (None, _) => return None,
    };
    match field {
        AzField::Env => chain.find(|s| s.env).map(|(v, l)| (AzValue::Env(v), l)),
        AzField::Mcp => match chain.mcp() {
            (m, Some(l)) => Some((AzValue::Mcp(m), l)),
            (_, None) => None,
        },
        AzField::Ssh => chain.find(|s| s.ssh.clone()).map(|(v, l)| (AzValue::Text(v), l)),
        AzField::Before => chain.find(|s| s.before.clone()).map(|(v, l)| (AzValue::Text(v), l)),
        _ => None,
    }
}

/// Names unique among every connection's, case ignored (section 7, "Suffixed until unique"): a
/// base name another built connection or a `taken` name has gets ` ·` and the first four
/// characters of its id after it, all of that name alike; a suffixed name that still meets
/// another gets one more character, up to the whole id. The second value says that a name is
/// taken even so.
fn unique_names(bases: &[(String, &str)], taken: &[String]) -> Vec<(String, bool)> {
    let low = |s: &str| s.to_lowercase();
    let taken: std::collections::HashSet<String> = taken.iter().map(|t| low(t)).collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for (b, _) in bases {
        *count.entry(low(b)).or_default() += 1;
    }
    let body = |id: &str| id.strip_prefix(ID_PREFIX).unwrap_or(id).to_string();
    let mut len: Vec<usize> = bases.iter().map(|(b, _)| if count[&low(b)] > 1 || taken.contains(&low(b)) { 4 } else { 0 }).collect();
    let name = |i: usize, len: &[usize]| {
        let (b, id) = &bases[i];
        let body = body(id);
        if len[i] == 0 { b.clone() } else { format!("{b} ·{}", &body[..len[i].min(body.len())]) }
    };
    loop {
        let names: Vec<String> = (0..bases.len()).map(|i| name(i, &len)).collect();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for n in &names {
            *seen.entry(low(n)).or_default() += 1;
        }
        let meets = |n: &str| seen[&low(n)] > 1 || taken.contains(&low(n));
        let mut changed = false;
        for i in 0..bases.len() {
            if len[i] > 0 && len[i] < body(bases[i].1).len() && meets(&names[i]) {
                len[i] += 1;
                changed = true;
            }
        }
        if !changed {
            return names.iter().map(|n| (n.clone(), meets(n))).collect();
        }
    }
}

/// Builds the listing's connections with `cfg`'s settings (none: the defaults). `profiles` are
/// the file's and `reserved` the other names in use (Local), which the names are kept apart
/// from; `used` says which ids a tab or pin uses, which keeps the connection of a resource a
/// profile names built.
pub fn build(listing: &Listing, cfg: Option<&CloudConfig>, profiles: &[Connection], reserved: &[&str], used: &dyn Fn(&str) -> bool) -> Built {
    let blank = CloudConfig { cloud: listing.cloud, ..CloudConfig::default() };
    let cfg = cfg.unwrap_or(&blank);
    let mut out = Built::default();
    for (i, e) in listing.entries.iter().enumerate() {
        let item = &e.item;
        if !item.kind.opens() || !item.valid(listing.cloud) {
            continue;
        }
        let (Some(sub), Some(id)) = (listing.subscription(&item.subscription), item_id(listing.cloud, item)) else { continue };
        let Some(mut c) = connection(listing, item, sub, id) else { continue };
        let ch = chain(cfg, item, sub, false);
        let managed_db = item.kind == ItemKind::ManagedDatabase;
        // A managed instance's databases take its access: a session on one can read the others
        // by three-part names, so it is one connection to MCP.
        let (mcp_set, mcp_from) = if managed_db { chain(cfg, item, sub, true).mcp() } else { ch.mcp() };
        let uses = |f: ConnField| c.engine.uses(f);
        let env = ch.find(|s| s.env);
        // An SSH host set above is for the SQL servers under it; what Azure Monitor Logs queries
        // is asked over HTTPS, whichever table holds the host.
        let server = matches!(c.engine.reach(), Reach::Server { .. });
        let ssh = (server && uses(ConnField::Ssh)).then(|| ch.find(|s| s.ssh.clone())).flatten();
        let before = uses(ConnField::Before).then(|| ch.find(|s| s.before.clone())).flatten();
        let before_scope = before.as_ref().and_then(|(_, l)| script_scope(listing, item, sub, l));
        let (env_v, ssh_v, before_v) = (env.as_ref().map(|(v, _)| *v), ssh.as_ref().map(|(v, _)| v.clone()), before.as_ref().map(|(v, _)| v.clone()));
        c.env = env_v;
        c.ssh = ssh_v;
        c.before = before_v;
        if let Some((v, _)) = ch.find(|s| s.mcp_counts) {
            c.mcp_counts = v;
        }
        if uses(ConnField::McpDetails)
            && let Some((v, _)) = ch.find(|s| s.mcp_details)
        {
            c.mcp_details = v;
        }
        if uses(ConnField::Timespan) {
            c.timespan = ch.find(|s| s.timespan).map(|(v, _)| v);
        }
        if uses(ConnField::Wait) {
            c.wait = ch.find(|s| s.wait).map(|(v, _)| v);
        }
        // The resource's or database's own only; an instance's is its host table's.
        let own = ch.links.first().filter(|(l, _)| *l == Level::Resource).map(|(_, s)| *s);
        c.mcp_schemas = own.and_then(|s| s.mcp_schemas.clone());
        // Hidden by any table above it: the tree leaves a hidden tenant or subscription out with
        // all that is in it, so `hide = false` under one cannot show a row, and what has no row
        // is not offered to MCP either.
        let hidden = ch.links.iter().any(|(_, s)| s.hide == Some(true));
        let own_name = own.and_then(|s| s.name.clone()).filter(|_| matches!(item.kind, ItemKind::App | ItemKind::Workspace));
        c.name = base_name(item, own_name.as_deref());

        let state = if listing.signed_out {
            EntryState::SignedOut
        } else if !sub.listed {
            EntryState::NotInCli(sub.missing_since)
        } else if e.live {
            EntryState::Live
        } else if let Some(since) = e.missing_since {
            EntryState::Gone(since)
        } else {
            EntryState::Unconfirmed(unconfirmed(listing, e))
        };
        let saved_as = named_by(profiles, listing, item).map(|p| p.id.clone());
        let built = saved_as.is_none() || used(&c.id);
        out.conns.push(AzConn {
            conn: c,
            entry: i,
            state,
            hidden,
            saved_as,
            built,
            mcp_set,
            mcp_from,
            env_from: env.map(|(_, l)| l),
            ssh_from: ssh.map(|(_, l)| l),
            before_from: before.map(|(_, l)| l),
            before_scope,
            open_to_mcp: false,
            problem: None,
        });
    }

    // Two entries with one id are a collision only a crafted pair could give: both go.
    let mut ids: HashMap<String, usize> = HashMap::new();
    for c in &out.conns {
        *ids.entry(c.conn.id.clone()).or_default() += 1;
    }
    let twice: Vec<String> = ids.into_iter().filter(|(_, n)| *n > 1).map(|(id, _)| id).collect();
    if !twice.is_empty() {
        out.conns.retain(|c| !twice.contains(&c.conn.id));
        out.problems.push(format!("{} listed resources share an id with another and are left out", twice.len() * 2));
    }

    let mut taken: Vec<String> = profiles.iter().map(|p| p.name.clone()).collect();
    taken.extend(reserved.iter().map(|r| r.to_string()));
    let bases: Vec<(String, &str)> = out.conns.iter().map(|c| (c.conn.name.clone(), c.conn.id.as_str())).collect();
    let names = unique_names(&bases, &taken);
    for (c, (name, clash)) in out.conns.iter_mut().zip(names) {
        c.conn.name = name;
        if clash {
            c.problem = Some("its name is taken by another connection even with its whole id, so it is closed to MCP".into());
        }
        let managed_db = listing.entries[c.entry].item.kind == ItemKind::ManagedDatabase;
        c.open_to_mcp = c.state == EntryState::Live && !c.hidden && c.saved_as.is_none() && !clash && !managed_db && c.mcp_set != McpAccess::Off;
        c.conn.mcp = if c.open_to_mcp { c.mcp_set } else { McpAccess::Off };
    }
    out
}
