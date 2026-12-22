//! The Azure view's tree (PLAN-AZURE-VIEW section 3), built from a cloud's listing and the
//! connections built from it: a tenant level only when the listing spans more than one, each
//! subscription with its kinds, a SQL server or managed instance with its databases. Rows under
//! a header are only made while it is open (or the filter shows what matches), so a listing of
//! thousands of databases costs what is open. What the last listing does not vouch for is
//! greyed, with why in its tooltip; a part that failed marks its subscription. SQL rows carry
//! what the listing tells before a connect (section 6): paused, reached only from its network,
//! delegated.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime};

use kvero_core::config::azure::{
    AzConn, AzItem, AzSettings, CloudConfig, Entry, EntryState, ItemKind, Level, Listing, Outcome, Part, Query, ResourceKey, Stamp, SubEntry,
};
use kvero_core::config::{Connection, McpAccess};
use kvero_ui::fuzzy::Matcher;
use kvero_ui::icons::Icon;

use crate::connections::AzureCloud;
use crate::sidebar::{AzKind, AzLook, AzMark, AzNode, AzRow, Message, shared_start};

/// What the view shows of a cloud: its rows with their looks, and the paragraphs over them.
#[derive(Default)]
pub struct AzureTree {
    pub rows: Vec<(AzRow, AzLook)>,
    pub notes: Vec<Message>,
}

/// What the tree is built with besides the listing.
pub struct TreeAsk<'a> {
    pub cfg: Option<&'a CloudConfig>,
    /// A listing of the cloud runs.
    pub listing: bool,
    /// Why the last listing could not run.
    pub failed: Option<&'a str>,
    /// Whether a header is open.
    pub open: &'a dyn Fn(&AzNode) -> bool,
    pub filter: &'a str,
    pub now: SystemTime,
    /// The file's profiles: a resource one of them names shows as that profile.
    pub profiles: &'a [Connection],
    /// How the tree groups and which kinds it shows.
    pub show: AzShow,
}

/// How the tree groups and which kinds it shows, as the header's menu chose (kept in the
/// session): by kind, App Insights and SQL, until the user says otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AzShow {
    pub by_group: bool,
    pub apps: bool,
    pub sql: bool,
    pub workspaces: bool,
}

impl Default for AzShow {
    fn default() -> AzShow {
        AzShow { by_group: false, apps: true, sql: true, workspaces: false }
    }
}

impl AzShow {
    /// The session's line for it.
    pub fn encode(&self) -> String {
        let mut words = vec![if self.by_group { "group" } else { "kind" }];
        for (on, w) in [(self.apps, "apps"), (self.sql, "sql"), (self.workspaces, "workspaces")] {
            if on {
                words.push(w);
            }
        }
        words.join(" ")
    }

    pub fn decode(line: &str) -> AzShow {
        let has = |w: &str| line.split_whitespace().any(|x| x == w);
        AzShow { by_group: has("group"), apps: has("apps"), sql: has("sql"), workspaces: has("workspaces") }
    }
}

/// A resource or database row in the making.
#[derive(Clone, Copy)]
struct Leaf<'a> {
    conn: &'a AzConn,
    item: &'a AzItem,
}

/// A server or managed instance with its databases.
struct ServerNode<'a> {
    host: &'a str,
    name: &'a str,
    /// Its resource group, for the tree by resource group.
    rg: &'a str,
    live: bool,
    /// Whether it can be reached from outside its network, as listed.
    public: Option<bool>,
    instance: Option<&'a AzConn>,
    dbs: Vec<Leaf<'a>>,
}

impl<'a> ServerNode<'a> {
    /// The server of `e`: its own entry, or a database's, which names it.
    fn of(e: &'a Entry, host: &'a str) -> ServerNode<'a> {
        let own = e.item.kind.is_server();
        let name = if own { e.item.name.as_str() } else { e.item.server.as_deref().unwrap_or(host) };
        ServerNode { host, name, rg: &e.item.resource_group, live: !own || e.live, public: e.item.public, instance: None, dbs: Vec::new() }
    }

    /// What it counts for in the headers over it: its databases, an instance without any as
    /// itself, as its row opens.
    fn count(&self) -> usize {
        self.dbs.len().max(usize::from(self.instance.is_some()))
    }
}

/// The servers of a subscription in the making, found by their host.
#[derive(Default)]
struct Servers<'a> {
    nodes: Vec<ServerNode<'a>>,
    by_host: HashMap<&'a str, usize>,
}

impl<'a> Servers<'a> {
    /// The server at `e`'s host, made from `e` when there is none yet.
    fn at(&mut self, e: &'a Entry) -> Option<&mut ServerNode<'a>> {
        let host = e.item.host.as_deref()?;
        let i = *self.by_host.entry(host).or_insert_with(|| {
            self.nodes.push(ServerNode::of(e, host));
            self.nodes.len() - 1
        });
        self.nodes.get_mut(i)
    }
}

/// What a subscription holds of the kinds shown, hidden resources left out.
#[derive(Default)]
struct Held<'a> {
    apps: Vec<Leaf<'a>>,
    workspaces: Vec<Leaf<'a>>,
    servers: Vec<ServerNode<'a>>,
    instances: Vec<ServerNode<'a>>,
}

impl<'a> Held<'a> {
    /// What `conns` and `servers` (the entries of the logical servers themselves) come to. A
    /// logical server without a database that shows has no row: it opens nothing.
    fn of(listing: &'a Listing, conns: &[&'a AzConn], servers: &[&'a Entry], show: AzShow) -> Held<'a> {
        let mut held = Held::default();
        let (mut logical, mut instances) = (Servers::default(), Servers::default());
        // The servers first, from their own rows, so their databases find them.
        if show.sql {
            for e in servers {
                logical.at(e);
            }
        }
        for c in conns {
            let Some(e) = listing.entries.get(c.entry) else { continue };
            let leaf = Leaf { conn: c, item: &e.item };
            match e.item.kind {
                ItemKind::App if show.apps => held.apps.push(leaf),
                ItemKind::Workspace if show.workspaces => held.workspaces.push(leaf),
                ItemKind::SqlDatabase if show.sql => {
                    if let Some(n) = logical.at(e) {
                        n.dbs.push(leaf);
                    }
                }
                ItemKind::ManagedInstance if show.sql => {
                    if let Some(n) = instances.at(e) {
                        // A database of it may have come first: its own row says the rest.
                        *n = ServerNode { instance: Some(c), dbs: std::mem::take(&mut n.dbs), ..ServerNode::of(e, n.host) };
                    }
                }
                ItemKind::ManagedDatabase if show.sql => {
                    if let Some(n) = instances.at(e) {
                        n.dbs.push(leaf);
                    }
                }
                _ => {}
            }
        }
        logical.nodes.retain(|n| !n.dbs.is_empty());
        (held.servers, held.instances) = (logical.nodes, instances.nodes);
        held
    }

    /// Keeps what the filter takes: a leaf whose words match, a server whose name does with all
    /// of its databases. `path` is where the subscription is, which every row matches by.
    fn filter(&mut self, path: &str, matches: &mut dyn FnMut(&str) -> bool) {
        let words = |l: &Leaf| format!("{} {} {} {path}", l.conn.conn.name, l.item.server.as_deref().unwrap_or_default(), l.item.resource_group);
        self.apps.retain(|l| matches(&words(l)));
        self.workspaces.retain(|l| matches(&words(l)));
        for servers in [&mut self.servers, &mut self.instances] {
            servers.retain_mut(|n| {
                if matches(&format!("{} {} {} {path}", n.name, n.host, n.rg)) {
                    return true;
                }
                n.dbs.retain(|l| matches(&words(l)));
                !n.dbs.is_empty()
            });
        }
    }

    fn count(&self) -> usize {
        self.apps.len() + self.workspaces.len() + self.servers.iter().chain(&self.instances).map(ServerNode::count).sum::<usize>()
    }

    /// By name, as the rows show them.
    fn sort(&mut self) {
        let by_name = |l: &Leaf| l.conn.conn.name.to_lowercase();
        self.apps.sort_by_cached_key(by_name);
        self.workspaces.sort_by_cached_key(by_name);
        for servers in [&mut self.servers, &mut self.instances] {
            servers.sort_by_cached_key(|n| n.name.to_lowercase());
        }
    }
}

fn since(at: Stamp, now: SystemTime) -> String {
    crate::fmt::ago(SystemTime::UNIX_EPOCH + Duration::from_secs(at), now)
}

/// Why a resource's row is greyed, or nothing when the listing vouches for it.
fn state_tip(state: &EntryState, now: SystemTime) -> Option<String> {
    match state {
        EntryState::Live => None,
        EntryState::Unconfirmed(why) => Some(why.clone()),
        EntryState::Gone(at) => Some(format!("Not listed since {}", since(*at, now))),
        EntryState::NotInCli(Some(at)) => Some(format!("Its subscription is not in the Azure CLI since {}", since(*at, now))),
        EntryState::NotInCli(None) => Some("Its subscription is not in the Azure CLI".to_string()),
        EntryState::SignedOut => Some("The Azure CLI is not signed in".to_string()),
    }
}

/// The failure of a subscription's parts, or of a server listed by itself, if one failed.
fn failure(listing: &Listing, sub: &str) -> Option<String> {
    Query::ALL.iter().find_map(|q| listing.part(sub, *q)?.failure().map(str::to_string))
}

const PAUSED: &str = "Paused when it was listed: the first connect wakes it, which can take a minute";
const PRIVATE: &str =
    "No public access: it is reached only from its own network. Connect from there, or through an SSH host that reaches it, set in its menu or its profile";

/// What a delegated subscription's rows say: their databases log in with a token of their own
/// tenant, which `az` gives only for its default subscription's account.
fn delegated_tip(listing: &Listing, s: &SubEntry) -> String {
    let home = listing.tenant(&s.sub.home_tenant).map_or(s.sub.home_tenant.as_str(), |t| t.label());
    let account = s.sub.account.checked().unwrap_or("its account");
    format!(
        "Delegated to this tenant (Azure Lighthouse)\n\
Its databases log in with a token of their own tenant, {home}, which the Azure CLI gives for the account of its default subscription\n\
If that is not {account}, run `az account set --subscription <one of {account}'s>`"
    )
}

/// The marks of a SQL row, with a line of its tooltip for each: `public` as listed, whether an
/// SSH host is set that reaches it, whether it is a paused database, and its subscription's
/// delegation.
fn sql_marks(public: Option<bool>, ssh: bool, paused: bool, delegated: Option<&str>) -> (Vec<AzMark>, Vec<String>) {
    let mut marks = Vec::new();
    let mut tips = Vec::new();
    if paused {
        marks.push(AzMark::Paused);
        tips.push(PAUSED.to_string());
    }
    if public == Some(false) && !ssh {
        marks.push(AzMark::Private);
        tips.push(PRIVATE.to_string());
    }
    if let Some(d) = delegated {
        marks.push(AzMark::Delegated);
        tips.push(d.to_string());
    }
    (marks, tips)
}

/// `name`, `first` and `more` as one tooltip, a line each: the whole name leads, as the row may
/// have no room for it.
fn tip_of(name: &str, first: Option<String>, more: Vec<String>) -> Option<String> {
    Some(std::iter::once(name.to_string()).chain(first).chain(more).collect::<Vec<_>>().join("\n"))
}

/// Notes in each row that opens something how well `matcher`'s filter matches its name, a
/// database's with its server's: the filter takes what has its letters in order, also far apart,
/// and the cursor goes to the best of it.
fn score_rows(rows: &mut [(AzRow, AzLook)], matcher: &mut Matcher) {
    // The server's row the databases after it are on, with its depth.
    let mut server: Option<(u8, String)> = None;
    for (row, look) in rows {
        server = server.take().filter(|(depth, _)| row.depth > *depth);
        look.matched = match (&row.node, &server) {
            (AzNode::Resource(_), Some((_, s))) => matcher.score(&format!("{s}/{}", look.label)),
            (AzNode::Resource(_), None) => matcher.score(&look.label),
            (AzNode::Server(..), _) if look.conn.is_some() => matcher.score(&look.label),
            _ => None,
        };
        if matches!(row.node, AzNode::Server(..)) {
            server = Some((row.depth, look.label.clone()));
        }
    }
}

/// `text` with a capital first letter: an error's message starts a line here.
pub(crate) fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The command that signs the Azure CLI in to `tenant`.
fn sign_in_to(tenant: &str) -> String {
    format!("az login --tenant {tenant}")
}

/// Notes in each row how much of its name's start the row before or after it under the same
/// header has too: the painter leaves that out first where a name does not fit.
fn share_starts(rows: &mut [(AzRow, AzLook)]) {
    // The last row at each depth, under the headers the pass is in.
    let mut last: Vec<Option<usize>> = Vec::new();
    for i in 0..rows.len() {
        let depth = usize::from(rows[i].0.depth);
        last.resize(depth + 1, None);
        if let Some(before) = last[depth].replace(i)
            && !matches!(rows[i].0.node, AzNode::Kind(..))
        {
            let n = shared_start(&rows[before].1.label, &rows[i].1.label);
            rows[before].1.shared = rows[before].1.shared.max(n);
            rows[i].1.shared = n;
        }
    }
}

/// Where a setting comes from, as a tooltip says it ("from Contoso Prod").
pub(crate) fn from_level(listing: &Listing, level: &Level) -> String {
    match level {
        Level::View => "from the whole account".to_string(),
        Level::Tenant(t) => format!("from {}", listing.tenant(t).map_or(t.as_str(), |x| x.label())),
        Level::Subscription(s) => format!("from {}", listing.subscription(s).map_or(s.as_str(), |x| x.sub.name.as_str())),
        Level::Server(h) => format!("from {}", h.split('.').next().unwrap_or(h)),
        Level::Resource => "set here".to_string(),
    }
}

/// What a resource's tooltip says of its settings: each one in effect and where it comes from,
/// why MCP is closed where it is set but not open, and that a SQL database set to `run` is open as
/// `schema`.
fn settings_lines(listing: &Listing, c: &AzConn, new_tenant: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mcp = match (&c.mcp_from, c.open_to_mcp) {
        (Some(l), true) => {
            let less = if c.conn.mcp_level() == c.conn.mcp { "" } else { ", but as schema: it signs in with Entra ID" };
            format!("MCP: {}, {}{less}", c.mcp_set.key(), from_level(listing, l))
        }
        (Some(l), false) if c.mcp_set != McpAccess::Off => {
            let why = match &c.state {
                EntryState::Live => c.problem.clone().unwrap_or_else(|| "on its instance's row".to_string()),
                _ => "the last listing does not vouch for it".to_string(),
            };
            format!("MCP: {} {}, closed: {why}", c.mcp_set.key(), from_level(listing, l))
        }
        (Some(l), false) => format!("MCP: off, {}", from_level(listing, l)),
        (None, _) if new_tenant => "MCP: off. Its tenant came after MCP was set for the whole account: set it here".to_string(),
        (None, _) => "MCP: off".to_string(),
    };
    lines.push(mcp);
    if let (Some(e), Some(l)) = (c.conn.env, &c.env_from) {
        lines.push(format!("Environment: {}, {}", e.key(), from_level(listing, l)));
    }
    if let (Some(s), Some(l)) = (&c.conn.ssh, &c.ssh_from) {
        lines.push(format!("SSH host: {s}, {}", from_level(listing, l)));
    }
    if let (Some(s), Some(l)) = (&c.conn.before, &c.before_from) {
        lines.push(format!("Script before connecting: {s}, {}", from_level(listing, l)));
    }
    lines
}

/// What a header's tooltip says is set at its own level.
fn set_here(s: Option<&AzSettings>) -> Option<String> {
    let s = s?;
    let mut parts = Vec::new();
    if let Some(e) = s.env {
        parts.push(format!("environment {}", e.key()));
    }
    if let Some(m) = s.mcp {
        parts.push(format!("MCP {}", m.key()));
    }
    if let Some(h) = &s.ssh {
        parts.push(format!("SSH host {h}"));
    }
    if let Some(b) = &s.before {
        parts.push(format!("script {b}"));
    }
    (!parts.is_empty()).then(|| format!("Set here: {}", parts.join(", ")))
}

/// Whether `tenant` came after MCP was set for the whole account, which holds for the tenants it
/// was set for only (PLAN-AZURE-VIEW section 10).
pub(crate) fn new_tenant(cfg: Option<&CloudConfig>, tenant: &str) -> bool {
    cfg.is_some_and(|c| {
        c.view.mcp.is_some_and(|m| m != McpAccess::Off) && c.mcp_tenants.as_ref().is_some_and(|ts| !ts.iter().any(|t| t.eq_ignore_ascii_case(tenant)))
    })
}

/// A host's table, for the tenant the server is listed in.
fn host_table<'c>(cfg: Option<&'c CloudConfig>, host: &str, tenant: &str) -> Option<&'c AzSettings> {
    cfg?.resource(&ResourceKey::Server(host.to_ascii_lowercase())).filter(|s| s.tenant.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(tenant)))
}

/// Whether the subscription or its tenant is hidden: the closer table cannot show what the one
/// over it hides, as with a resource's.
fn is_hidden(cfg: Option<&CloudConfig>, s: &SubEntry) -> bool {
    let hides = |t: Option<&AzSettings>| t.is_some_and(|t| t.hide == Some(true));
    cfg.is_some_and(|c| hides(c.subscription(&s.sub.id)) || hides(c.tenant(&s.sub.tenant)))
}

/// Whether a part of the subscription came back cut.
fn cut(listing: &Listing, sub: &str) -> bool {
    Query::ALL.iter().any(|q| listing.part(sub, *q).is_some_and(|p| p.outcome == Outcome::Cut))
}

/// Builds the tree of `cloud`.
pub fn build(cloud: &AzureCloud, ask: &TreeAsk) -> AzureTree {
    let (listing, built) = (&cloud.listing, &cloud.built);
    let mut out = AzureTree::default();
    if let Some(e) = ask.failed {
        out.notes.push(Message::Failed(e.to_string()));
    }
    if listing.signed_out {
        out.notes.push(Message::NotSignedIn);
    }
    let filtering = !ask.filter.trim().is_empty();
    let mut matcher = Matcher::new(ask.filter);
    let mut matches = |hay: &str| !filtering || matcher.score(hay).is_some();

    // The resources of each subscription, hidden ones left out; one a profile names shows once,
    // as that profile, built or not.
    let mut by_sub: HashMap<String, Vec<&AzConn>> = HashMap::new();
    for c in &built.conns {
        if c.hidden || (!c.built && c.saved_as.is_none()) {
            continue;
        }
        if let Some(e) = listing.entries.get(c.entry) {
            by_sub.entry(e.item.subscription.to_ascii_lowercase()).or_default().push(c);
        }
    }
    let mut servers_by_sub: HashMap<String, Vec<&Entry>> = HashMap::new();
    for e in listing.entries.iter().filter(|e| e.item.kind == ItemKind::SqlServer) {
        servers_by_sub.entry(e.item.subscription.to_ascii_lowercase()).or_default().push(e);
    }
    let mut subs: Vec<&SubEntry> =
        listing.subscriptions.iter().filter(|s| !is_hidden(ask.cfg, s)).filter(|s| s.listed || by_sub.contains_key(&s.sub.id.to_ascii_lowercase())).collect();
    subs.sort_by_cached_key(|s| (s.sub.name.to_lowercase(), s.sub.id.clone()));
    // Azure writes an ID in either case: one tenant has one row.
    let tenant_label = |t: &str| listing.tenant(t).map(|t| t.label().to_string()).unwrap_or_else(|| t.to_string());
    let mut tenants: Vec<String> = Vec::new();
    for s in &subs {
        if !tenants.iter().any(|t| t.eq_ignore_ascii_case(&s.sub.tenant)) {
            tenants.push(s.sub.tenant.clone());
        }
    }
    tenants.sort_by_cached_key(|t| tenant_label(t).to_lowercase());
    let tenant_level = tenants.len() > 1;

    if subs.is_empty() {
        // One that would show if it were not hidden.
        let holds = |s: &SubEntry| s.listed || listing.entries.iter().any(|e| e.item.subscription.eq_ignore_ascii_case(&s.sub.id));
        if listing.subscriptions.iter().any(|s| is_hidden(ask.cfg, s) && holds(s)) {
            out.notes.push(Message::AllHidden);
        } else if out.notes.is_empty() {
            out.notes.push(match listing.accounts_at {
                _ if ask.listing => Message::Listing,
                None => Message::NotListed,
                Some(_) => Message::NothingListed,
            });
        }
        return out;
    }

    for tenant in &tenants {
        let tname = tenant_label(tenant);
        let tenant_node = AzNode::Tenant(tenant.clone());
        // Under a closed tenant the rows are only counted.
        let tenant_open = !tenant_level || filtering || (ask.open)(&tenant_node);
        let mut tenant_rows: Vec<(AzRow, AzLook)> = Vec::new();
        let (mut tenant_count, mut tenant_warn, mut tenant_shows) = (0, false, false);
        let mut tenant_signs_in = false;
        let depth = if tenant_level { 2 } else { 1 };
        for s in subs.iter().filter(|s| s.sub.tenant.eq_ignore_ascii_case(tenant)) {
            let sub_id = s.sub.id.to_ascii_lowercase();
            let servers = servers_by_sub.get(&sub_id).map_or(&[][..], Vec::as_slice);
            let mut held = Held::of(listing, by_sub.get(&sub_id).map_or(&[][..], Vec::as_slice), servers, ask.show);
            if filtering {
                let path = format!("{} {tname}", s.sub.name);
                held.filter(&path, &mut matches);
                if held.count() == 0 && !matches(&path) {
                    continue;
                }
            }
            tenant_shows = true;
            tenant_count += held.count();
            let failed = failure(listing, &sub_id);
            tenant_warn |= failed.is_some();
            tenant_signs_in |= failed.as_deref().is_some_and(Part::needs_sign_in);
            if !tenant_open {
                continue;
            }
            let delegated = s.sub.delegated().then(|| delegated_tip(listing, s));
            let sub = SubRows { listing, ask, sub_id: &sub_id, tenant, delegated: delegated.as_deref(), new: new_tenant(ask.cfg, tenant), filtering };
            tenant_rows.push((AzRow { node: AzNode::Subscription(sub_id.clone()), depth }, sub.header(s, held.count(), failed)));
            if sub.open(&AzNode::Subscription(sub_id.clone())) {
                held.sort();
                if ask.show.by_group {
                    sub.by_group(&held, depth + 1, &mut tenant_rows);
                } else {
                    sub.by_kind(&held, depth + 1, &mut tenant_rows);
                }
            }
        }
        if !tenant_shows {
            continue;
        }
        if tenant_level {
            let env = ask.cfg.and_then(|c| c.tenant(tenant)).and_then(|t| t.env);
            let sign_in = tenant_signs_in.then(|| sign_in_to(tenant));
            let warn_tip = tenant_warn.then(|| match &sign_in {
                Some(c) => format!("A subscription of it could not be listed: sign in again with `{c}`, then Refresh. Its menu copies the command"),
                None => "A subscription of it could not be listed: open it to see which".to_string(),
            });
            let fresh = new_tenant(ask.cfg, tenant).then(|| "New since MCP was set for the whole account: MCP is off here until it is set".to_string());
            let tip = tip_of(&tname, warn_tip, fresh.into_iter().chain(set_here(ask.cfg.and_then(|c| c.tenant(tenant)))).collect());
            out.rows.push((
                AzRow { node: tenant_node, depth: 1 },
                AzLook { label: tname, count: Some(tenant_count), env, warn: tenant_warn, tip, sign_in, ..AzLook::default() },
            ));
        }
        out.rows.extend(tenant_rows);
    }
    if out.rows.is_empty() {
        out.notes.push(Message::NoMatch);
    }
    share_starts(&mut out.rows);
    if filtering {
        score_rows(&mut out.rows, &mut matcher);
    }
    out
}

/// What a subscription's rows are made with.
struct SubRows<'a> {
    listing: &'a Listing,
    ask: &'a TreeAsk<'a>,
    sub_id: &'a str,
    tenant: &'a str,
    delegated: Option<&'a str>,
    new: bool,
    filtering: bool,
}

impl SubRows<'_> {
    /// Whether the rows under the header `node` show.
    fn open(&self, node: &AzNode) -> bool {
        self.filtering || (self.ask.open)(node)
    }

    /// How the subscription's own row looks, with `count` under it and what `failed` of it.
    fn header(&self, s: &SubEntry, count: usize, failed: Option<String>) -> AzLook {
        let (listing, ask, tenant) = (self.listing, self.ask, self.tenant);
        let own = ask.cfg.and_then(|c| c.subscription(self.sub_id));
        let env = own.and_then(|s| s.env).or_else(|| ask.cfg.and_then(|c| c.tenant(tenant)).and_then(|t| t.env));
        let warn = failed.is_some();
        // Signing in again helps only where that is what failed: not where the account may not
        // read, or Azure did not answer.
        let sign_in = failed.as_deref().is_some_and(Part::needs_sign_in).then(|| sign_in_to(tenant));
        let tip = match (failed, s.listed) {
            (Some(e), _) => Some(match &sign_in {
                // What failed names the command.
                Some(_) => format!("{}\nIts menu copies the command; then Refresh", sentence(&e)),
                None => sentence(&e),
            }),
            (None, false) => Some(match s.missing_since {
                Some(at) => format!("Not in the Azure CLI since {}", since(at, ask.now)),
                None => "Not in the Azure CLI".to_string(),
            }),
            (None, true) if cut(listing, self.sub_id) => {
                Some("The list was cut: it holds more than Kvero reads at once. The filter finds within what was read".to_string())
            }
            (None, true) => None,
        };
        AzLook {
            label: s.sub.name.clone(),
            count: Some(count),
            env,
            greyed: !s.listed || listing.signed_out,
            warn,
            sign_in,
            tip: tip_of(&s.sub.name, tip, self.delegated.map(str::to_string).into_iter().chain(set_here(own)).collect()),
            marks: self.delegated.iter().map(|_| AzMark::Delegated).collect(),
            ..AzLook::default()
        }
    }

    /// The rows by kind, each kind that holds something under its heading.
    fn by_kind(&self, held: &Held, depth: u8, out: &mut Vec<(AzRow, AzLook)>) {
        for kind in [AzKind::Apps, AzKind::SqlServers, AzKind::ManagedInstances, AzKind::Workspaces] {
            let (leaves, servers): (&[Leaf], &[ServerNode]) = match kind {
                AzKind::Apps => (&held.apps, &[]),
                AzKind::Workspaces => (&held.workspaces, &[]),
                AzKind::SqlServers => (&[], &held.servers),
                AzKind::ManagedInstances => (&[], &held.instances),
            };
            let n = leaves.len() + servers.iter().map(ServerNode::count).sum::<usize>();
            if n == 0 {
                continue;
            }
            let node = AzNode::Kind(self.sub_id.to_string(), kind);
            let open = self.open(&node);
            out.push((AzRow { node, depth }, AzLook { label: kind.label().to_string(), count: Some(n), ..AzLook::default() }));
            if open {
                out.extend(leaves.iter().map(|l| self.leaf(l, depth + 1)));
                for n in servers {
                    self.server(n, depth + 1, out);
                }
            }
        }
    }

    /// The rows by resource group: each group with every kind in it, the kind told by the icon.
    fn by_group(&self, held: &Held, depth: u8, out: &mut Vec<(AzRow, AzLook)>) {
        /// A group's name as Azure writes it, its resources and its servers.
        type Of<'a, 'h> = (&'a str, Vec<&'h Leaf<'a>>, Vec<&'h ServerNode<'a>>);
        let mut groups: BTreeMap<String, Of> = BTreeMap::new();
        for l in held.apps.iter().chain(&held.workspaces) {
            let rg = l.item.resource_group.as_str();
            groups.entry(rg.to_lowercase()).or_insert_with(|| (rg, Vec::new(), Vec::new())).1.push(l);
        }
        for n in held.servers.iter().chain(&held.instances) {
            groups.entry(n.rg.to_lowercase()).or_insert_with(|| (n.rg, Vec::new(), Vec::new())).2.push(n);
        }
        for (key, (rg, leaves, servers)) in groups {
            let n = leaves.len() + servers.iter().map(|n| n.count()).sum::<usize>();
            let node = AzNode::Group(self.sub_id.to_string(), key);
            let open = self.open(&node);
            out.push((
                AzRow { node, depth },
                AzLook { label: rg.to_string(), count: Some(n), icon: Some(Icon::Folder), tip: tip_of(rg, None, Vec::new()), ..AzLook::default() },
            ));
            if open {
                out.extend(leaves.iter().map(|l| self.leaf(l, depth + 1)));
                for n in servers {
                    self.server(n, depth + 1, out);
                }
            }
        }
    }

    fn leaf(&self, l: &Leaf, depth: u8) -> (AzRow, AzLook) {
        let (row, mut look) = leaf_row(self.listing, self.ask.profiles, l, depth, self.ask.now, self.delegated, self.new);
        // What it is shows only where kinds stand side by side: else the heading says it.
        look.kind = look.kind.filter(|_| self.ask.show.by_group);
        (row, look)
    }

    /// A server's or managed instance's row at `depth`, with its databases under it while it
    /// is open.
    fn server(&self, n: &ServerNode, depth: u8, out: &mut Vec<(AzRow, AzLook)>) {
        let (listing, ask) = (self.listing, self.ask);
        let node = AzNode::Server(self.sub_id.to_string(), n.host.to_string());
        let greyed = !n.live || n.instance.is_some_and(|i| i.state != EntryState::Live);
        let state = n.instance.and_then(|i| state_tip(&i.state, ask.now)).or_else(|| (!n.live).then(|| "Not in the last listing".to_string()));
        // Reached through SSH when it opens something, and all of it goes through a host.
        let mut under = n.instance.into_iter().chain(n.dbs.iter().map(|l| l.conn)).map(|c| opened(ask.profiles, c)).peekable();
        let ssh = under.peek().is_some() && under.all(|c| c.ssh.is_some());
        let (mut marks, mut more) = sql_marks(n.public, ssh, false, self.delegated);
        // A managed instance's row also opens, on the whole instance: as the profile that names
        // the instance, if one does, whose settings are its own.
        let saved = n.instance.and_then(|i| profile_of(ask.profiles, i));
        match (n.instance, saved) {
            (_, Some(p)) => {
                marks.push(AzMark::Saved);
                more.push(format!("Saved as the connection {}: the row opens it, and the Azure view's settings here apply to its databases only", p.name));
            }
            (Some(i), None) => more.extend(settings_lines(listing, i, self.new)),
            (None, None) => more.extend(set_here(host_table(ask.cfg, n.host, self.tenant))),
        }
        let look = AzLook {
            label: n.name.to_string(),
            count: Some(n.dbs.len()),
            icon: Some(Icon::Server),
            greyed,
            tip: tip_of(n.host, state.or_else(|| n.instance.and_then(|i| i.problem.clone())), more),
            conn: saved.or(n.instance.map(|i| &i.conn)).cloned(),
            marks,
            ..AzLook::default()
        };
        let open = self.open(&node);
        out.push((AzRow { node, depth }, look));
        if open {
            let mut dbs: Vec<&Leaf> = n.dbs.iter().collect();
            dbs.sort_by_cached_key(|l| l.conn.conn.name.to_lowercase());
            out.extend(dbs.into_iter().map(|l| self.leaf(l, depth + 1)));
        }
    }
}

/// The profile `c` was saved as, or that names its resource.
fn profile_of<'p>(profiles: &'p [Connection], c: &AzConn) -> Option<&'p Connection> {
    let id = c.saved_as.as_ref()?;
    profiles.iter().find(|p| p.id == *id)
}

/// The connection `c`'s row opens: the profile that names its resource, or the listed one.
fn opened<'p>(profiles: &'p [Connection], c: &'p AzConn) -> &'p Connection {
    profile_of(profiles, c).unwrap_or(&c.conn)
}

/// A resource's or database's row; `delegated` is what a delegated subscription's SQL rows say,
/// `new_tenant` whether its tenant came after MCP was set for the whole account.
fn leaf_row(listing: &Listing, profiles: &[Connection], leaf: &Leaf, depth: u8, now: SystemTime, delegated: Option<&str>, new_tenant: bool) -> (AzRow, AzLook) {
    let Leaf { conn: c, item } = *leaf;
    let kind = match item.kind {
        ItemKind::App => Some("insights"),
        ItemKind::Workspace => Some("workspace"),
        _ => None,
    };
    // What the listing tells of it holds for the profile's connection as well, which may go
    // through an SSH host of its own; the token a delegated subscription needs concerns only a
    // login through `az`.
    let saved = profile_of(profiles, c);
    let conn = saved.unwrap_or(&c.conn);
    let (mut marks, mut more) = match item.kind {
        ItemKind::SqlDatabase | ItemKind::ManagedDatabase => {
            sql_marks(item.public, conn.ssh.is_some(), item.paused(), delegated.filter(|_| conn.auth().is_entra()))
        }
        _ => (Vec::new(), Vec::new()),
    };
    // A database says at once which server it is on.
    let on = item.server.as_ref().and(item.host.as_ref()).map(|h| format!("on {h}"));
    let state = [on, state_tip(&c.state, now)].into_iter().flatten().reduce(|a, b| format!("{a}\n{b}"));
    // Saved as a profile: the row is that profile's, which has its own settings.
    if let Some(p) = saved {
        marks.push(AzMark::Saved);
        more.insert(0, format!("Saved as the connection {}: the row opens it, and the Azure view's settings do not apply to it", p.name));
        let look = AzLook {
            label: item.name.clone(),
            greyed: c.state != EntryState::Live,
            tip: tip_of(&item.name, state, more),
            conn: Some(p.clone()),
            marks,
            kind,
            ..AzLook::default()
        };
        return (AzRow { node: AzNode::Resource(p.id.clone()), depth }, look);
    }
    more.extend(settings_lines(listing, c, new_tenant));
    // Under its server a database is its own name; its connection's is the server's and its.
    let label = item.server.as_deref().and_then(|s| c.conn.name.strip_prefix(&format!("{s}/"))).unwrap_or(&c.conn.name).to_string();
    if c.state == EntryState::Live
        && let Some(p) = &c.problem
    {
        more.insert(0, p.clone());
    }
    let look =
        AzLook { greyed: c.state != EntryState::Live, tip: tip_of(&label, state, more), label, conn: Some(c.conn.clone()), marks, kind, ..AzLook::default() };
    (AzRow { node: AzNode::Resource(c.conn.id.clone()), depth }, look)
}
