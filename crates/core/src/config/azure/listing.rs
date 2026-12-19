//! What the Azure view lists (PLAN-AZURE-VIEW section 4), and the listing as it is kept between
//! answers (section 5): the Azure CLI's subscriptions with their tenants and accounts, the
//! resources Azure Resource Graph lists in them, and per subscription and query when it last
//! answered and how.
//!
//! **Checked where it is read.** A host the listing names becomes the host an Entra SQL token is
//! sent to, so a server's name is taken only in its cloud's form (`<name>.database.windows.net`
//! and so on, [`sql_host`]); GUIDs are checked as GUIDs and names as text of the lengths Azure
//! allows. The engine checks what Resource Graph answers, and [`Listing::decode`] checks the cache
//! read from disk the same way: nothing a file could hold reaches a connection unchecked.
//!
//! **A partial answer is not a complete one.** Resource Graph answers for the subscriptions it
//! can read and leaves the others out without an error. Each query also lists the subscriptions
//! it could read (their containers), so a subscription the answer does not name was not read,
//! and its rows stay as they were, unconfirmed ([`Listing::apply`]).

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::super::model::{Cloud, valid_guid};

/// Seconds since the Unix epoch: when something was listed.
pub type Stamp = u64;

/// What kind of account the Azure CLI holds a subscription for (`user.type` in
/// `az account list`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountKind {
    /// A person's sign-in.
    User,
    /// An application's (`az login --service-principal`).
    ServicePrincipal,
    /// A managed identity, which no token claim names: it sets no account to check.
    ManagedIdentity,
}

impl AccountKind {
    fn key(self) -> &'static str {
        match self {
            AccountKind::User => "user",
            AccountKind::ServicePrincipal => "servicePrincipal",
            AccountKind::ManagedIdentity => "managedIdentity",
        }
    }

    fn parse(s: &str) -> Option<AccountKind> {
        [AccountKind::User, AccountKind::ServicePrincipal, AccountKind::ManagedIdentity].into_iter().find(|k| k.key() == s)
    }
}

/// The account the Azure CLI holds a subscription for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AzAccount {
    pub name: String,
    pub kind: AccountKind,
}

impl AzAccount {
    /// What a token for this account has to name: none for a managed identity.
    pub fn checked(&self) -> Option<&str> {
        (self.kind != AccountKind::ManagedIdentity && !self.name.is_empty()).then_some(self.name.as_str())
    }

    /// Whether both are one account. `az` keeps a sign-in name as it was typed at the sign-in,
    /// so another case is no other account.
    pub fn same(&self, other: &AzAccount) -> bool {
        self.kind == other.kind && self.name.to_lowercase() == other.name.to_lowercase()
    }
}

/// A subscription as `az account list` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AzSubscription {
    pub id: String,
    pub name: String,
    /// The tenant whose token listed it (`tenantId`): Resource Manager is asked with it.
    pub tenant: String,
    /// The subscription's own tenant (`homeTenantId`); another than `tenant` under Azure
    /// Lighthouse, where the subscription is *delegated*.
    pub home_tenant: String,
    pub account: AzAccount,
    /// `az`'s default subscription (`isDefault`): `--tenant` answers for its account.
    pub default: bool,
}

impl AzSubscription {
    /// Whether the subscription is delegated (Azure Lighthouse): listed through another tenant
    /// than its own.
    pub fn delegated(&self) -> bool {
        !self.tenant.eq_ignore_ascii_case(&self.home_tenant)
    }
}

/// A tenant the Azure CLI is signed in to, with its name where `az` or Resource Manager gave one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AzTenant {
    pub id: String,
    pub name: Option<String>,
    pub domain: Option<String>,
}

impl AzTenant {
    /// What the view calls it: its name, its domain, else its GUID.
    pub fn label(&self) -> &str {
        self.name.as_deref().or(self.domain.as_deref()).unwrap_or(&self.id)
    }
}

/// What `az account list` gave of one cloud: its subscriptions, and the tenants it named (with
/// their names where `az` has them), those `az` is signed in to without a subscription too.
/// Both empty: `az` is not signed in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AzAccounts {
    pub subscriptions: Vec<AzSubscription>,
    pub tenants: Vec<AzTenant>,
}

/// Which of Resource Graph's two queries a part of the listing comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Query {
    /// App Insights resources and Log Analytics workspaces.
    Monitor,
    /// SQL servers and managed instances with their databases.
    Sql,
}

impl Query {
    pub const ALL: [Query; 2] = [Query::Monitor, Query::Sql];

    fn key(self) -> &'static str {
        match self {
            Query::Monitor => "monitor",
            Query::Sql => "sql",
        }
    }

    fn parse(s: &str) -> Option<Query> {
        Query::ALL.into_iter().find(|q| q.key() == s)
    }
}

/// What a listed resource is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemKind {
    /// An App Insights resource, queried by its Application ID.
    App,
    /// A Log Analytics workspace, by its Workspace ID.
    Workspace,
    /// An Azure SQL Database logical server: it holds databases, and opens nothing itself.
    SqlServer,
    SqlDatabase,
    /// A SQL Managed Instance, which opens on the whole instance.
    ManagedInstance,
    ManagedDatabase,
}

impl ItemKind {
    pub fn query(self) -> Query {
        match self {
            ItemKind::App | ItemKind::Workspace => Query::Monitor,
            _ => Query::Sql,
        }
    }

    /// Whether it is a server or an instance, which holds databases.
    pub fn is_server(self) -> bool {
        matches!(self, ItemKind::SqlServer | ItemKind::ManagedInstance)
    }

    /// Whether a tab opens on it: everything but a logical server.
    pub fn opens(self) -> bool {
        self != ItemKind::SqlServer
    }

    /// Resource Graph's type of it, lower case.
    pub fn graph_type(self) -> &'static str {
        match self {
            ItemKind::App => "microsoft.insights/components",
            ItemKind::Workspace => "microsoft.operationalinsights/workspaces",
            ItemKind::SqlServer => "microsoft.sql/servers",
            ItemKind::SqlDatabase => "microsoft.sql/servers/databases",
            ItemKind::ManagedInstance => "microsoft.sql/managedinstances",
            ItemKind::ManagedDatabase => "microsoft.sql/managedinstances/databases",
        }
    }

    pub fn of_graph_type(t: &str) -> Option<ItemKind> {
        [ItemKind::App, ItemKind::Workspace, ItemKind::SqlServer, ItemKind::SqlDatabase, ItemKind::ManagedInstance, ItemKind::ManagedDatabase]
            .into_iter()
            .find(|k| k.graph_type().eq_ignore_ascii_case(t))
    }

    fn key(self) -> &'static str {
        match self {
            ItemKind::App => "app",
            ItemKind::Workspace => "workspace",
            ItemKind::SqlServer => "sql-server",
            ItemKind::SqlDatabase => "sql-database",
            ItemKind::ManagedInstance => "managed-instance",
            ItemKind::ManagedDatabase => "managed-database",
        }
    }

    fn parse(s: &str) -> Option<ItemKind> {
        [ItemKind::App, ItemKind::Workspace, ItemKind::SqlServer, ItemKind::SqlDatabase, ItemKind::ManagedInstance, ItemKind::ManagedDatabase]
            .into_iter()
            .find(|k| k.key() == s)
    }
}

/// A resource the listing has: an App Insights resource, a workspace, a SQL server or managed
/// instance, or one of their databases. Only the fields of section 4; nothing `az` prints but
/// these, and no token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AzItem {
    pub kind: ItemKind,
    /// Its Resource Manager ID, as Resource Graph writes it.
    pub arm_id: String,
    /// Its own name: a database's is bare, not `server/db`.
    pub name: String,
    pub resource_group: String,
    pub subscription: String,
    pub location: String,
    /// An App Insights resource's Application ID, a workspace's Workspace ID.
    pub target: Option<String>,
    /// A workspace-based App Insights resource's workspace (`WorkspaceResourceId`), by its
    /// Resource Manager ID.
    pub workspace: Option<String>,
    /// A server's or instance's name in its cloud's form ([`sql_host`]); a database's is its
    /// server's.
    pub host: Option<String>,
    /// The server's or instance's own name, from its Resource Manager ID: what keys it.
    pub server: Option<String>,
    /// Whether the server or instance can be reached from outside its network: false for
    /// `publicNetworkAccess` `Disabled` or `SecuredByPerimeter`, or an instance without its
    /// public endpoint. A database's is its server's.
    pub public: Option<bool>,
    /// A database's `status` (`Online`, `Paused`, …), `kind` and `sku.tier`.
    pub status: Option<String>,
    pub db_kind: Option<String>,
    pub tier: Option<String>,
}

impl AzItem {
    /// A blank item of `kind`, for the engine's reader and the tests to fill.
    pub fn new(kind: ItemKind) -> AzItem {
        AzItem {
            kind,
            arm_id: String::new(),
            name: String::new(),
            resource_group: String::new(),
            subscription: String::new(),
            location: String::new(),
            target: None,
            workspace: None,
            host: None,
            server: None,
            public: None,
            status: None,
            db_kind: None,
            tier: None,
        }
    }

    /// Whether a serverless database is paused, or on its way in or out of a pause: the first
    /// connect wakes it.
    pub fn paused(&self) -> bool {
        self.status.as_deref().is_some_and(|s| ["paused", "pausing", "resuming"].iter().any(|p| s.eq_ignore_ascii_case(p)))
    }

    /// What makes it the resource it is wherever it was listed: the Application or Workspace ID;
    /// a logical server's own name and the database (empty for the server itself); a managed
    /// instance's whole host and the database, as an instance may have the name of a logical
    /// server, or of an instance in another zone. Each is lower case, as [`built_id`] takes it
    /// (Azure SQL's database names are matched without case).
    /// A resource moved to another subscription keeps it (section 5, "One entry per resource").
    ///
    /// [`built_id`]: super::built_id
    pub fn identity(&self) -> Option<Vec<String>> {
        let low = |s: &str| s.trim().to_lowercase();
        match self.kind {
            ItemKind::App => Some(vec!["app".into(), low(self.target.as_deref()?)]),
            ItemKind::Workspace => Some(vec!["workspace".into(), low(self.target.as_deref()?)]),
            ItemKind::SqlServer => Some(vec!["sql".into(), low(self.server.as_deref()?), String::new()]),
            ItemKind::SqlDatabase => Some(vec!["sql".into(), low(self.server.as_deref()?), low(&self.name)]),
            ItemKind::ManagedInstance => Some(vec!["mi".into(), low(self.host.as_deref()?), String::new()]),
            ItemKind::ManagedDatabase => Some(vec!["mi".into(), low(self.host.as_deref()?), low(&self.name)]),
        }
    }

    /// Whether the item holds what its kind needs, each part as Azure allows it: the checks the
    /// engine's reader and the cache's make. A server's host in its cloud's form is checked
    /// apart ([`sql_host`]).
    pub fn valid(&self, cloud: Cloud) -> bool {
        let base = text_ok(&self.name, 260) && text_ok(&self.resource_group, 90) && valid_guid(&self.subscription) && self.location.len() <= 64;
        base && match self.kind {
            ItemKind::App | ItemKind::Workspace => self.target.as_deref().is_some_and(valid_guid),
            _ => {
                let (Some(server), Some(host)) = (self.server.as_deref(), self.host.as_deref()) else { return false };
                let managed = matches!(self.kind, ItemKind::ManagedInstance | ItemKind::ManagedDatabase);
                sql_host(cloud, host, server, managed).as_deref() == Some(host)
            }
        }
    }
}

/// Whether `s` is a name Azure could have given: not empty, at most `max` bytes, no control
/// characters.
pub fn text_ok(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

/// Whether `s` is one label of a DNS name as Azure SQL makes them: lower-case letters, digits
/// and `-`, not at an end, at most 63 long.
fn label_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !s.starts_with('-') && !s.ends_with('-')
}

/// The domain Azure SQL's servers are under in `cloud`.
pub fn sql_domain(cloud: Cloud) -> &'static str {
    match cloud {
        Cloud::Global => "database.windows.net",
        Cloud::China => "database.chinacloudapi.cn",
    }
}

/// A server's or managed instance's host as Resource Graph gave it (`fqdn`), lower case, if it
/// is in `cloud`'s form for the server named `server` (its own name, from its Resource Manager
/// ID): `<server>.database.windows.net` for a logical server, `<server>.<zone>.database.windows.net`
/// with one label for the zone for an instance (`database.chinacloudapi.cn` in China). Anything
/// else is `None`: the token for Azure SQL opens every database the account can reach, and goes
/// only to a server of its cloud by its own name.
pub fn sql_host(cloud: Cloud, fqdn: &str, server: &str, managed: bool) -> Option<String> {
    let (fqdn, server) = (fqdn.trim().trim_end_matches('.').to_ascii_lowercase(), server.trim().to_ascii_lowercase());
    if !label_ok(&server) {
        return None;
    }
    let rest = fqdn.strip_prefix(&server)?.strip_prefix('.')?;
    let domain = sql_domain(cloud);
    let ok = if managed { rest.strip_suffix(domain).and_then(|z| z.strip_suffix('.')).is_some_and(label_ok) } else { rest == domain };
    ok.then_some(fqdn)
}

/// A managed instance's public endpoint, from its own host: `public.` after the first label,
/// on port 3342 (fixed). Built from the name, not from `dnsZone`, which is an ID and not a
/// domain.
pub fn public_endpoint(host: &str) -> Option<String> {
    let (first, rest) = host.split_once('.')?;
    Some(format!("{first}.public.{rest}"))
}

/// The port of a managed instance's public endpoint.
pub const PUBLIC_ENDPOINT_PORT: u16 = 3342;

/// How the last answer for a part (a subscription and a query) went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every row it has, and it named the subscription: its rows are what it says.
    Complete,
    /// It was cut (past the limit of pages, or Resource Graph's `resultTruncated`): its rows
    /// are some of them.
    Cut,
    /// It answered, but did not name the subscription: it may be empty or unread.
    Unnamed,
    /// It failed, with the message.
    Failed(String),
}

/// A part of the listing: one subscription's answer to one query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub subscription: String,
    pub query: Query,
    pub at: Stamp,
    pub outcome: Outcome,
    /// The SQL servers and managed instances whose own refresh failed since ([`PartAnswer::server`]),
    /// by their Resource Manager IDs, each with the message. Apart from `outcome`, which is the
    /// whole subscription's: a server that answers again clears its own, and an answer for the
    /// subscription clears them all.
    pub servers: Vec<(String, String)>,
}

impl Part {
    /// Why the last refresh of the server that `arm_id` is, or is a database of, failed, if it
    /// did and nothing answered for it since.
    pub fn server_failure(&self, arm_id: &str) -> Option<&str> {
        self.servers.iter().find(|(s, _)| under_server(arm_id, s)).map(|(_, m)| m.as_str())
    }

    /// Whether `failure` is of the sign-in, which signing in again mends: the messages of the
    /// engine name the command to run where it helps, and only there. A refusal to read (403), a
    /// throttled or an unanswered request is none.
    pub fn needs_sign_in(failure: &str) -> bool {
        failure.contains("`az login")
    }

    /// Why the part is marked as failed: its own last answer, else a server's of it.
    pub fn failure(&self) -> Option<&str> {
        match &self.outcome {
            Outcome::Failed(m) => Some(m),
            _ => self.servers.first().map(|(_, m)| m.as_str()),
        }
    }
}

/// A subscription as the listing keeps it: what `az` said of it last, and whether its last
/// account list had it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubEntry {
    pub sub: AzSubscription,
    /// The last account list had it.
    pub listed: bool,
    /// Since when the account lists have no longer had it, and how many complete ones did not.
    pub missing_since: Option<Stamp>,
    pub misses: u32,
    /// The account it had before the last account list gave it another: its grants end
    /// (section 5).
    pub moved_from: Option<AzAccount>,
}

/// A resource as the listing keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub item: AzItem,
    /// The last answer of its part had it: the listing vouches for it.
    pub live: bool,
    /// When an answer last had it.
    pub seen: Stamp,
    /// Since when complete answers of its part no longer have it, and how many did not.
    pub missing_since: Option<Stamp>,
    pub misses: u32,
}

/// What one part of a listing answered ([`Listing::apply`]): the subscriptions asked, those the
/// answer named, its rows, whether it was cut, or why it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartAnswer {
    pub tenant: String,
    pub query: Query,
    pub asked: Vec<String>,
    pub named: Vec<String>,
    pub items: Vec<AzItem>,
    pub cut: bool,
    pub error: Option<String>,
    /// Rows left out for what they held (a host not in the cloud's form), by subscription.
    pub problems: Vec<(String, String)>,
    /// The names of tenants Resource Manager gave (`GET /tenants`) where `az` had none.
    pub tenants: Vec<AzTenant>,
    /// The SQL server or managed instance the answer was limited to, by its Resource Manager
    /// ID: it vouches for that one and its databases only, and leaves the subscription's part
    /// as it was.
    pub server: Option<String>,
}

/// Whether `arm_id` is the server `server`'s, or one of its databases'.
pub fn under_server(arm_id: &str, server: &str) -> bool {
    let (a, s) = (arm_id.to_ascii_lowercase(), server.trim_end_matches('/').to_ascii_lowercase());
    a == s || a.strip_prefix(&s).is_some_and(|rest| rest.starts_with('/'))
}

/// The listing of one cloud as it is kept: shown at once at start, refreshed lazily and by hand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub cloud: Cloud,
    /// When `az account list` last answered.
    pub accounts_at: Option<Stamp>,
    /// Its last answer was empty: `az` is signed out. Nothing is removed for it.
    pub signed_out: bool,
    pub tenants: Vec<AzTenant>,
    pub subscriptions: Vec<SubEntry>,
    pub parts: Vec<Part>,
    pub entries: Vec<Entry>,
    /// Rows the last answers left out, by subscription, with why.
    pub problems: Vec<(String, String)>,
}

/// How many complete answers without an entry, over at least how long, drop it for good (unless
/// a tab or pin uses it).
pub const DROP_AFTER_MISSES: u32 = 2;
pub const DROP_AFTER_SECS: u64 = 7 * 24 * 3600;

impl Listing {
    pub fn new(cloud: Cloud) -> Listing {
        Listing { cloud, ..Listing::default() }
    }

    /// The subscription with ID `id`, without case.
    pub fn subscription(&self, id: &str) -> Option<&SubEntry> {
        self.subscriptions.iter().find(|s| s.sub.id.eq_ignore_ascii_case(id))
    }

    pub fn tenant(&self, id: &str) -> Option<&AzTenant> {
        self.tenants.iter().find(|t| t.id.eq_ignore_ascii_case(id))
    }

    /// The part of `subscription` for `query`, if it answered.
    pub fn part(&self, subscription: &str, query: Query) -> Option<&Part> {
        self.parts.iter().find(|p| p.query == query && p.subscription.eq_ignore_ascii_case(subscription))
    }

    /// When the oldest part of `subscription` answered last, or, for `None`, of every
    /// subscription and the account list; `None` when one never did. The account list is not a
    /// subscription's: a refresh of one does not ask it, so its age would leave the subscription
    /// stale however often it was listed.
    pub fn oldest(&self, subscription: Option<&str>) -> Option<Stamp> {
        let (subs, mut oldest): (Vec<&str>, Option<Stamp>) = match subscription {
            Some(s) => (vec![s], Some(Stamp::MAX)),
            None => (self.subscriptions.iter().filter(|s| s.listed).map(|s| s.sub.id.as_str()).collect(), self.accounts_at),
        };
        for s in subs {
            for q in Query::ALL {
                let at = self.part(s, q).map(|p| p.at);
                oldest = match (oldest, at) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    _ => None,
                };
            }
        }
        oldest
    }

    /// `az account list` answered `subs` at `now`, with the tenants it named. An empty list is
    /// "not signed in", and changes nothing else. Otherwise the subscriptions are its own: one
    /// it no longer has is kept, not listed, counting toward the drop; one that names another
    /// account than before says so ([`SubEntry::moved_from`]). Another cloud's entries and the
    /// tenant-level ones (no subscription) are the caller's to have left out.
    pub fn apply_accounts(&mut self, accounts: AzAccounts, now: Stamp) {
        let AzAccounts { subscriptions: subs, tenants } = accounts;
        self.accounts_at = Some(now);
        if subs.is_empty() && tenants.is_empty() {
            self.signed_out = true;
            return;
        }
        self.signed_out = false;
        for e in &mut self.subscriptions {
            if !subs.iter().any(|s| s.id.eq_ignore_ascii_case(&e.sub.id)) {
                if e.listed || e.missing_since.is_none() {
                    e.missing_since.get_or_insert(now);
                }
                e.listed = false;
                e.misses = e.misses.saturating_add(1);
            }
        }
        for s in subs {
            match self.subscriptions.iter_mut().find(|e| e.sub.id.eq_ignore_ascii_case(&s.id)) {
                Some(e) => {
                    e.moved_from = (!e.sub.account.same(&s.account)).then(|| e.sub.account.clone());
                    e.sub = s;
                    e.listed = true;
                    e.missing_since = None;
                    e.misses = 0;
                }
                None => self.subscriptions.push(SubEntry { sub: s, listed: true, missing_since: None, misses: 0, moved_from: None }),
            }
        }
        self.name_tenants(tenants);
    }

    /// Takes the names of `tenants`, adding those not known yet.
    fn name_tenants(&mut self, tenants: Vec<AzTenant>) {
        for t in tenants {
            match self.tenants.iter_mut().find(|k| k.id.eq_ignore_ascii_case(&t.id)) {
                Some(k) => {
                    k.name = t.name.or(k.name.take());
                    k.domain = t.domain.or(k.domain.take());
                }
                None => self.tenants.push(t),
            }
        }
    }

    /// One part of a listing answered at `now`. For each subscription asked: an error fails its
    /// part, which keeps its rows unconfirmed; a complete answer that named it replaces its rows,
    /// those it no longer has kept as gone; a cut one keeps the rows it did not have
    /// unconfirmed; one that did not name it keeps them all unconfirmed. Then the entries are
    /// made one per resource ([`Listing::reconcile`]).
    pub fn apply(&mut self, answer: PartAnswer, now: Stamp) {
        let q = answer.query;
        self.name_tenants(answer.tenants.clone());
        // A server's answer leaves the subscription's problems: it read one server's rows.
        if answer.server.is_none() {
            self.problems.retain(|(s, _)| !answer.asked.iter().any(|a| a.eq_ignore_ascii_case(s)));
        }
        for p in &answer.problems {
            if !self.problems.contains(p) {
                self.problems.push(p.clone());
            }
        }
        let key = |arm_id: &str| arm_id.to_ascii_lowercase();
        // Where each entry is, the first of one ID: a listing can hold tens of thousands.
        let mut at: HashMap<String, usize> = HashMap::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            at.entry(key(&e.item.arm_id)).or_insert(i);
        }
        for sub in &answer.asked {
            let named = answer.named.iter().any(|n| n.eq_ignore_ascii_case(sub));
            let outcome = match (&answer.error, named, answer.cut) {
                (Some(e), _, _) => Outcome::Failed(e.clone()),
                (None, false, _) => Outcome::Unnamed,
                (None, true, true) => Outcome::Cut,
                (None, true, false) => Outcome::Complete,
            };
            // An answer for one server says nothing of the subscription's other rows.
            let within = |i: &AzItem| answer.server.as_deref().is_none_or(|s| under_server(&i.arm_id, s));
            let rows: Vec<&AzItem> = answer.items.iter().filter(|i| i.kind.query() == q && i.subscription.eq_ignore_ascii_case(sub) && within(i)).collect();
            let had: HashSet<String> = rows.iter().map(|r| key(&r.arm_id)).collect();
            for e in self.entries.iter_mut().filter(|e| e.item.kind.query() == q && e.item.subscription.eq_ignore_ascii_case(sub) && within(&e.item)) {
                if had.contains(&key(&e.item.arm_id)) {
                    continue;
                }
                e.live = false;
                if outcome == Outcome::Complete {
                    e.missing_since.get_or_insert(now);
                    e.misses = e.misses.saturating_add(1);
                }
            }
            for r in rows {
                let fresh = Entry { item: r.clone(), live: true, seen: now, missing_since: None, misses: 0 };
                let next = self.entries.len();
                match *at.entry(key(&r.arm_id)).or_insert(next) {
                    i if i < next => self.entries[i] = fresh,
                    _ => self.entries.push(fresh),
                }
            }
            let kept = self.parts.iter_mut().find(|p| p.query == q && p.subscription.eq_ignore_ascii_case(sub));
            let Some(server) = answer.server.as_deref() else {
                let part = Part { subscription: sub.clone(), query: q, at: now, outcome, servers: Vec::new() };
                match kept {
                    Some(p) => *p = part,
                    None => self.parts.push(part),
                }
                continue;
            };
            // A server's answer leaves the subscription's part as old as it was and as it went:
            // a failure is noted for that server, until it or the subscription answers.
            let failed = match outcome {
                Outcome::Failed(m) => Some((server.to_string(), m)),
                _ => None,
            };
            match kept {
                Some(p) => {
                    p.servers.retain(|(s, _)| !under_server(server, s));
                    p.servers.extend(failed);
                }
                // The subscription itself never answered: as old as can be.
                None if failed.is_some() => {
                    self.parts.push(Part { subscription: sub.clone(), query: q, at: 0, outcome: Outcome::Unnamed, servers: failed.into_iter().collect() });
                }
                None => {}
            }
        }
        self.reconcile();
    }

    /// Makes the entries one per resource, by what the resource is ([`AzItem::identity`]): a
    /// resource moved from one subscription to another is one entry, where it is now. An entry
    /// the last answer of its part had supersedes one that is gone or unconfirmed, and of two
    /// such, the one an answer had later wins. The order of the rest is kept.
    pub fn reconcile(&mut self) {
        let mut keep = vec![true; self.entries.len()];
        // The entry kept so far of each resource.
        let mut best: HashMap<Vec<String>, usize> = HashMap::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            let Some(id) = e.item.identity() else { continue };
            let kept = best.entry(id).or_insert(i);
            if *kept == i {
                continue;
            }
            let rank = |e: &Entry| (e.live, e.seen);
            let out = if rank(e) > rank(&self.entries[*kept]) { std::mem::replace(kept, i) } else { i };
            keep[out] = false;
        }
        let mut k = keep.into_iter();
        self.entries.retain(|_| k.next().unwrap_or(true));
    }

    /// Drops for good what complete answers have not had [`DROP_AFTER_MISSES`] times over at
    /// least [`DROP_AFTER_SECS`], unless `used` says a tab or pin uses its connection (by the
    /// entry). Subscriptions are dropped the same way, by complete account lists, once nothing
    /// of theirs is left.
    pub fn drop_gone(&mut self, now: Stamp, used: impl Fn(&Entry) -> bool) {
        let due = |since: Option<Stamp>, misses: u32| since.is_some_and(|s| now.saturating_sub(s) >= DROP_AFTER_SECS) && misses >= DROP_AFTER_MISSES;
        let gone_subs: Vec<String> = self.subscriptions.iter().filter(|s| due(s.missing_since, s.misses)).map(|s| s.sub.id.to_ascii_lowercase()).collect();
        self.entries.retain(|e| {
            let sub_gone = gone_subs.contains(&e.item.subscription.to_ascii_lowercase());
            !((due(e.missing_since, e.misses) || sub_gone) && !used(e))
        });
        let entries = &self.entries;
        self.subscriptions.retain(|s| !(due(s.missing_since, s.misses) && !entries.iter().any(|e| e.item.subscription.eq_ignore_ascii_case(&s.sub.id))));
        let subs = &self.subscriptions;
        self.parts.retain(|p| subs.iter().any(|s| s.sub.id.eq_ignore_ascii_case(&p.subscription)));
    }

    /// The listing as the cache file holds it: JSON, with nothing but the fields above.
    pub fn encode(&self) -> String {
        let account = |a: &AzAccount| json!({ "name": a.name, "type": a.kind.key() });
        let subs: Vec<Value> = self
            .subscriptions
            .iter()
            .map(|e| {
                json!({
                    "id": e.sub.id, "name": e.sub.name, "tenant": e.sub.tenant, "home_tenant": e.sub.home_tenant,
                    "account": account(&e.sub.account), "default": e.sub.default, "listed": e.listed,
                    "missing_since": e.missing_since, "misses": e.misses, "moved_from": e.moved_from.as_ref().map(account),
                })
            })
            .collect();
        let tenants: Vec<Value> = self.tenants.iter().map(|t| json!({ "id": t.id, "name": t.name, "domain": t.domain })).collect();
        let parts: Vec<Value> = self
            .parts
            .iter()
            .map(|p| {
                let (outcome, error) = match &p.outcome {
                    Outcome::Complete => ("complete", None),
                    Outcome::Cut => ("cut", None),
                    Outcome::Unnamed => ("unnamed", None),
                    Outcome::Failed(e) => ("failed", Some(e.as_str())),
                };
                let servers: Vec<Value> = p.servers.iter().map(|(s, m)| json!([s, m])).collect();
                json!({ "subscription": p.subscription, "query": p.query.key(), "at": p.at, "outcome": outcome, "error": error, "servers": servers })
            })
            .collect();
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|e| {
                let i = &e.item;
                json!({
                    "kind": i.kind.key(), "arm_id": i.arm_id, "name": i.name, "resource_group": i.resource_group,
                    "subscription": i.subscription, "location": i.location, "target": i.target, "workspace": i.workspace,
                    "host": i.host, "server": i.server, "public": i.public, "status": i.status, "db_kind": i.db_kind, "tier": i.tier,
                    "live": e.live, "seen": e.seen, "missing_since": e.missing_since, "misses": e.misses,
                })
            })
            .collect();
        let problems: Vec<Value> = self.problems.iter().map(|(s, m)| json!([s, m])).collect();
        let cloud = match self.cloud {
            Cloud::Global => "global",
            Cloud::China => "china",
        };
        json!({
            "kvero_azure_listing": 1, "cloud": cloud, "accounts_at": self.accounts_at, "signed_out": self.signed_out,
            "tenants": tenants, "subscriptions": subs, "parts": parts, "entries": entries, "problems": problems,
        })
        .to_string()
    }

    /// Reads a cache of `cloud` back, checking each part as an answer is checked: an entry, a
    /// subscription or a tenant that does not pass is left out. One that is not a cache of this
    /// format and cloud reads as an empty listing.
    pub fn decode(text: &str, cloud: Cloud) -> Listing {
        let mut l = Listing::new(cloud);
        let Ok(v) = serde_json::from_str::<Value>(text) else { return l };
        let cloud_key = match cloud {
            Cloud::Global => "global",
            Cloud::China => "china",
        };
        if v.get("kvero_azure_listing").and_then(Value::as_u64) != Some(1) || v.get("cloud").and_then(Value::as_str) != Some(cloud_key) {
            return l;
        }
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
        let b = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool);
        let misses = |v: &Value| n(v, "misses").map_or(0, |m| u32::try_from(m).unwrap_or(u32::MAX));
        let pair = |p: &Value| Some((p.get(0)?.as_str()?.to_string(), p.get(1)?.as_str().filter(|m| m.len() <= 2000)?.to_string()));
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        l.accounts_at = n(&v, "accounts_at");
        l.signed_out = b(&v, "signed_out").unwrap_or(false);
        for t in list("tenants") {
            let Some(id) = s(&t, "id").filter(|i| valid_guid(i)) else { continue };
            let name = s(&t, "name").filter(|n| text_ok(n, 256));
            let domain = s(&t, "domain").filter(|d| super::super::model::valid_tenant(d));
            l.tenants.push(AzTenant { id, name, domain });
        }
        let account = |a: Option<&Value>| {
            let a = a?;
            Some(AzAccount { name: s(a, "name").filter(|n| n.len() <= 256 && !n.chars().any(char::is_control))?, kind: AccountKind::parse(&s(a, "type")?)? })
        };
        for e in list("subscriptions") {
            let (Some(id), Some(tenant), Some(home)) = (s(&e, "id"), s(&e, "tenant"), s(&e, "home_tenant")) else { continue };
            let (Some(name), Some(acc)) = (s(&e, "name").filter(|n| text_ok(n, 256)), account(e.get("account"))) else { continue };
            if !(valid_guid(&id) && valid_guid(&tenant) && valid_guid(&home)) {
                continue;
            }
            l.subscriptions.push(SubEntry {
                sub: AzSubscription { id, name, tenant, home_tenant: home, account: acc, default: b(&e, "default").unwrap_or(false) },
                listed: b(&e, "listed").unwrap_or(false),
                missing_since: n(&e, "missing_since"),
                misses: misses(&e),
                moved_from: account(e.get("moved_from")),
            });
        }
        for p in list("parts") {
            let (Some(sub), Some(q), Some(at)) = (s(&p, "subscription").filter(|x| valid_guid(x)), s(&p, "query").and_then(|q| Query::parse(&q)), n(&p, "at"))
            else {
                continue;
            };
            let outcome = match s(&p, "outcome").as_deref() {
                Some("complete") => Outcome::Complete,
                Some("cut") => Outcome::Cut,
                Some("unnamed") => Outcome::Unnamed,
                Some("failed") => Outcome::Failed(s(&p, "error").filter(|e| e.len() <= 2000).unwrap_or_default()),
                _ => continue,
            };
            let servers = p.get("servers").and_then(Value::as_array).map(|a| a.iter().filter_map(pair).filter(|(s, _)| text_ok(s, 1024)).collect());
            l.parts.push(Part { subscription: sub, query: q, at, outcome, servers: servers.unwrap_or_default() });
        }
        for e in list("entries") {
            let Some(kind) = s(&e, "kind").and_then(|k| ItemKind::parse(&k)) else { continue };
            let opt = |k: &str, max: usize| s(&e, k).filter(|x| text_ok(x, max));
            let item = AzItem {
                kind,
                arm_id: opt("arm_id", 1024).unwrap_or_default(),
                name: opt("name", 260).unwrap_or_default(),
                resource_group: opt("resource_group", 90).unwrap_or_default(),
                subscription: s(&e, "subscription").unwrap_or_default(),
                location: s(&e, "location").filter(|x| x.len() <= 64 && !x.chars().any(char::is_control)).unwrap_or_default(),
                target: s(&e, "target").filter(|x| valid_guid(x)),
                workspace: opt("workspace", 1024),
                host: s(&e, "host"),
                server: s(&e, "server"),
                public: b(&e, "public"),
                status: opt("status", 64),
                db_kind: opt("db_kind", 256),
                tier: opt("tier", 64),
            };
            if item.arm_id.is_empty() || !item.valid(cloud) {
                continue;
            }
            l.entries.push(Entry {
                item,
                live: b(&e, "live").unwrap_or(false),
                seen: n(&e, "seen").unwrap_or(0),
                missing_since: n(&e, "missing_since"),
                misses: misses(&e),
            });
        }
        for p in list("problems") {
            if let Some((sub, m)) = pair(&p).filter(|(sub, _)| valid_guid(sub)) {
                l.problems.push((sub, m));
            }
        }
        l.reconcile();
        l
    }
}
