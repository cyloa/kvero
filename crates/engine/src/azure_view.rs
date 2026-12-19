//! The Azure view's listing (PLAN-AZURE-VIEW section 4): what the Azure CLI is signed in to, and
//! what Azure Resource Graph lists in it. For the user's view only, as "Find…" is; nothing of
//! an MCP client's starts it.
//!
//! 1. **Subscriptions** from `az account list`, for a listing of everything only: kept are the
//!    entries of the view's cloud, and a tenant `az` signed in to without a subscription is a
//!    tenant, never a subscription sent to Resource Graph. An empty list is "not signed in".
//! 2. **One token per account and tenant.** The subscriptions are grouped by (tenant, account),
//!    and each group's token asked with `--subscription <its lowest subscription ID>`, which
//!    brings its account and tenant; up to [`GROUPS_AT_ONCE`] groups run at once.
//! 3. **Tenant names** from Resource Manager (`GET /tenants`) where `az` has none, once per
//!    account.
//! 4. **Two queries** of Resource Graph per group, each over at most [`BATCH`] of its
//!    subscriptions, which name the subscriptions read too (their containers): an answer that
//!    does not name one may be empty or unread, and removes nothing of it.
//!
//! What a row names is checked where it is read ([`kvero_core::config::azure`]): a SQL server's
//! host only in its cloud's form, GUIDs as GUIDs. The listing goes direct, through `HTTPS_PROXY`
//! when it is set, never through SSH: Resource Manager is public.

use std::collections::HashMap;
use std::rc::Rc;

use kvero_core::config::azure::{
    AccountKind, AzAccount, AzAccounts, AzItem, AzSubscription, AzTenant, ItemKind, PartAnswer, Query, sql_domain, sql_host, text_ok,
};
use kvero_core::config::{Cloud, valid_guid};
use kvero_core::driver::{DbError, Stage};
use serde_json::Value;

use crate::azure_logs::graph::{Graph, Purpose};
use crate::entra::{Resource, TokenFor};
use crate::http::Client;
use crate::session::{ConnectCtx, Route};

/// The most subscriptions one request names: Microsoft's throttling guide asks for batches below
/// that.
pub(crate) const BATCH: usize = 300;

/// The groups of (tenant, account) whose tokens and queries run at once.
pub(crate) const GROUPS_AT_ONCE: usize = 3;

/// The pages read of each query at most: the Monitor query as "Find…"; the SQL query more, as a
/// service with a database per customer has thousands.
const MONITOR_PAGES: usize = 5;
const SQL_PAGES: usize = 20;

/// The subscriptions the account can read, as rows of their own beside the resources: the
/// answer names what it read.
const CONTAINERS: &str = "| union (resourcecontainers | where type =~ 'microsoft.resources/subscriptions' | project id, name, type, subscriptionId)\n";

/// App Insights resources and workspaces, as "Find…" lists them, with the subscriptions read.
const MONITOR_QUERY: &str = "resources\n\
    | where type in~ ('microsoft.insights/components', 'microsoft.operationalinsights/workspaces')\n\
    | project id, name, type, resourceGroup, subscriptionId, location, appId = tostring(properties.AppId), customerId = tostring(properties.customerId), \
    workspaceResourceId = tostring(properties.WorkspaceResourceId)\n";

/// SQL servers and managed instances with their databases, `master` left out by its tier, with
/// the subscriptions read. Ordered by `id`, so a server comes just before its databases.
const SQL_QUERY: &str = "resources\n\
    | where type in~ ('microsoft.sql/servers', 'microsoft.sql/servers/databases', 'microsoft.sql/managedinstances', 'microsoft.sql/managedinstances/databases')\n\
    | where tostring(sku.tier) !~ 'System'\n\
    | project id, name, type, resourceGroup, subscriptionId, location, fqdn = tostring(properties.fullyQualifiedDomainName), \
    publicNetworkAccess = tostring(properties.publicNetworkAccess), publicDataEndpointEnabled = tostring(properties.publicDataEndpointEnabled), \
    status = tostring(properties.status), kind, tier = tostring(sku.tier)\n";

/// What the view asks to list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListScope {
    /// `az account list` first, then everything it lists.
    All,
    /// These subscriptions only (a tenant's, or one), as the view's cache has them.
    Subscriptions(Vec<AzSubscription>),
    /// One SQL server or managed instance of `subscription`, by its Resource Manager ID, with
    /// its databases.
    Server { subscription: AzSubscription, server: String },
}

/// Whether `id` can go into a query as a string as it is: a Resource Manager ID's characters
/// only, none that ends or escapes a string.
fn plain_id(id: &str) -> bool {
    id.starts_with("/subscriptions/") && id.len() <= 512 && id.chars().all(|c| c.is_alphanumeric() || "/-_.()".contains(c))
}

/// Where Resource Manager is: the cloud's, or a test's fake server with its CA.
#[derive(Clone, Debug)]
pub(crate) struct Base {
    pub(crate) url: String,
    pub(crate) tls_ca: Option<String>,
}

/// What a listing tells as it goes.
pub(crate) enum Listed {
    Accounts(Result<AzAccounts, DbError>),
    Part(PartAnswer),
}

/// The query's text with the containers' rows and its order; limited to the server `server`
/// and its databases when one is named ([`plain_id`]).
fn query_text(q: Query, server: Option<&str>) -> String {
    let (body, order) = match q {
        Query::Monitor => (MONITOR_QUERY, "| order by id asc"),
        Query::Sql => (SQL_QUERY, "| order by id asc"),
    };
    let only = server.map(|s| format!("| where id =~ '{s}' or id startswith '{s}/'\n")).unwrap_or_default();
    format!("{body}{only}{CONTAINERS}{order}")
}

/// `az account list --output json` as `az` 2.90 writes it, the entries of `cloud` only.
pub(crate) fn read_accounts(stdout: &[u8], cloud: Cloud) -> Result<AzAccounts, DbError> {
    let unexpected = || DbError::new(Stage::Token, "the Azure CLI's list of subscriptions is not the JSON expected (a list of objects)");
    let v: Value = serde_json::from_slice(stdout).map_err(|_| unexpected())?;
    let list = v.as_array().ok_or_else(unexpected)?;
    let cloud_name = match cloud {
        Cloud::Global => "AzureCloud",
        Cloud::China => "AzureChinaCloud",
    };
    let mut out = AzAccounts::default();
    for e in list {
        let text = |k: &str| e.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        if text("cloudName").is_some_and(|c| !c.eq_ignore_ascii_case(cloud_name)) {
            continue;
        }
        let (Some(id), Some(tenant)) = (text("id").filter(|i| valid_guid(i)), text("tenantId").filter(|t| valid_guid(t))) else { continue };
        let tenant_entry = AzTenant {
            id: tenant.to_ascii_lowercase(),
            name: text("tenantDisplayName").filter(|n| text_ok(n, 256)).map(str::to_owned),
            domain: text("tenantDefaultDomain").filter(|d| kvero_core::config::valid_tenant(d)).map(str::to_owned),
        };
        // Not every entry of a tenant names it: what one leaves out, another may say.
        match out.tenants.iter_mut().find(|t| t.id == tenant_entry.id) {
            Some(t) => {
                t.name = t.name.take().or(tenant_entry.name);
                t.domain = t.domain.take().or(tenant_entry.domain);
            }
            None => out.tenants.push(tenant_entry),
        }
        // A tenant signed in to without a subscription.
        if text("name") == Some("N/A(tenant level account)") || id.eq_ignore_ascii_case(tenant) {
            continue;
        }
        if text("state").is_some_and(|s| !s.eq_ignore_ascii_case("Enabled")) {
            continue;
        }
        let user = e.get("user");
        let user_text = |k: &str| user.and_then(|u| u.get(k)).and_then(Value::as_str).map(str::trim).unwrap_or("");
        let name = user_text("name");
        // A managed identity is listed as a service principal named so, which no token claim
        // carries.
        let kind = match user_text("type") {
            _ if name == "systemAssignedIdentity" || name == "userAssignedIdentity" => AccountKind::ManagedIdentity,
            "servicePrincipal" => AccountKind::ServicePrincipal,
            _ => AccountKind::User,
        };
        if name.len() > 256 || name.chars().any(char::is_control) {
            continue;
        }
        let home = text("homeTenantId").filter(|h| valid_guid(h)).unwrap_or(tenant);
        out.subscriptions.push(AzSubscription {
            id: id.to_ascii_lowercase(),
            name: text("name").filter(|n| text_ok(n, 256)).unwrap_or(id).to_string(),
            tenant: tenant.to_ascii_lowercase(),
            home_tenant: home.to_ascii_lowercase(),
            account: AzAccount { name: name.to_string(), kind },
            default: e.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    Ok(out)
}

/// The subscriptions of one tenant and account, whose token they share.
struct Group {
    tenant: String,
    account: AzAccount,
    /// By ID.
    subs: Vec<AzSubscription>,
}

fn groups(subs: &[AzSubscription]) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for s in subs {
        match out.iter_mut().find(|g| g.tenant.eq_ignore_ascii_case(&s.tenant) && g.account.same(&s.account)) {
            Some(g) => g.subs.push(s.clone()),
            None => out.push(Group { tenant: s.tenant.to_ascii_lowercase(), account: s.account.clone(), subs: vec![s.clone()] }),
        }
    }
    for g in &mut out {
        g.subs.sort_by_key(|s| s.id.to_ascii_lowercase());
    }
    out
}

/// Lists `scope` of `cloud`, telling each part through `tell` as it answers.
pub(crate) async fn list(ctx: &ConnectCtx, cloud: Cloud, scope: ListScope, base: Base, tell: Rc<dyn Fn(Listed)>) {
    let (subs, named_tenants) = match scope {
        ListScope::All => match ctx.entra.cli.accounts(cloud).await {
            Ok(a) => {
                let (subs, tenants) = (a.subscriptions.clone(), a.tenants.clone());
                tell(Listed::Accounts(Ok(a)));
                (subs, tenants)
            }
            Err(e) => return tell(Listed::Accounts(Err(e))),
        },
        ListScope::Subscriptions(s) => (s, Vec::new()),
        // An ID that could not go into the query as it is: its subscription instead.
        ListScope::Server { subscription, server } if !plain_id(&server) => (vec![subscription], Vec::new()),
        ListScope::Server { subscription, server } => {
            let server = server.trim_end_matches('/').to_string();
            let Some(g) = groups(std::slice::from_ref(&subscription)).pop() else { return };
            return list_group(ctx, cloud, g, &base, false, Some(&server), &*tell).await;
        }
    };
    let mut named_accounts: Vec<AzAccount> = Vec::new();
    let mut set = tokio::task::JoinSet::new();
    for g in groups(&subs) {
        // Tenant names once per account, where `az` has none (a listing of everything only).
        let names = !named_tenants.is_empty()
            && named_tenants.iter().any(|t| t.id == g.tenant && t.name.is_none())
            && !named_accounts.iter().any(|a| a.same(&g.account))
            && {
                named_accounts.push(g.account.clone());
                true
            };
        while set.len() >= GROUPS_AT_ONCE {
            set.join_next().await;
        }
        let (ctx, base, tell) = (ctx.clone(), base.clone(), tell.clone());
        set.spawn_local(async move { list_group(&ctx, cloud, g, &base, names, None, &*tell).await });
    }
    while set.join_next().await.is_some() {}
}

/// The parts of one group: its token, then each query over each batch of its subscriptions;
/// for `server`, the SQL query limited to it alone.
async fn list_group(ctx: &ConnectCtx, cloud: Cloud, g: Group, base: &Base, names: bool, server: Option<&str>, tell: &dyn Fn(Listed)) {
    let queries: &[Query] = if server.is_some() { &[Query::Sql] } else { &Query::ALL };
    let want = TokenFor {
        resource: Resource::resource_manager(cloud),
        tenant: Some(g.tenant.clone()),
        account: g.account.checked().map(str::to_owned),
        subscription: Some(g.subs[0].id.clone()),
    };
    let ids: Vec<String> = g.subs.iter().map(|s| s.id.clone()).collect();
    let fail = |e: &DbError| {
        for q in queries {
            for batch in ids.chunks(BATCH) {
                let mut a = answer_of(&g.tenant, *q, batch, Some(e.message.clone()));
                a.server = server.map(str::to_string);
                tell(Listed::Part(a));
            }
        }
    };
    let graph = async {
        let token = ctx.entra.token(&want, false).await?;
        let client = Client::new(&base.url, Route::Direct, base.tls_ca.as_deref(), &ctx.proxy)?;
        Ok::<Graph, DbError>(Graph { client, entra: ctx.entra.clone(), want: want.clone(), token, limiter: ctx.graph.clone(), purpose: Purpose::View })
    };
    let mut graph = match graph.await {
        Ok(g) => g,
        Err(e) => return fail(&e),
    };
    let mut tenants = Vec::new();
    if names && let Ok(v) = graph.get("/tenants?api-version=2022-12-01").await {
        tenants = read_tenants(&v);
    }
    for q in queries {
        for batch in ids.chunks(BATCH) {
            let mut a = read_part(&mut graph, cloud, &g.tenant, *q, batch, server).await;
            a.tenants = std::mem::take(&mut tenants);
            tell(Listed::Part(a));
        }
    }
}

/// An answer for `batch` with nothing in it yet, or failed with `error`.
fn answer_of(tenant: &str, query: Query, batch: &[String], error: Option<String>) -> PartAnswer {
    PartAnswer {
        tenant: tenant.to_string(),
        query,
        asked: batch.to_vec(),
        named: Vec::new(),
        items: Vec::new(),
        cut: false,
        error,
        problems: Vec::new(),
        tenants: Vec::new(),
        server: None,
    }
}

/// The tenants `GET /tenants` names, with their names.
fn read_tenants(v: &Value) -> Vec<AzTenant> {
    let Some(list) = v.get("value").and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter_map(|t| {
            let text = |k: &str| t.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let id = text("tenantId").filter(|i| valid_guid(i))?.to_ascii_lowercase();
            let name = text("displayName").filter(|n| text_ok(n, 256)).map(str::to_owned);
            let domain = text("defaultDomain").filter(|d| kvero_core::config::valid_tenant(d)).map(str::to_owned);
            Some(AzTenant { id, name, domain })
        })
        .collect()
}

/// One query over `batch`: its pages up to the query's limit, its rows read and checked. It is
/// cut when pages are left, when any page said so, and when Resource Graph counted more rows
/// than it sent: what a cut answer does not have is not gone.
async fn read_part(graph: &mut Graph, cloud: Cloud, tenant: &str, q: Query, batch: &[String], server: Option<&str>) -> PartAnswer {
    let mut a = answer_of(tenant, q, batch, None);
    a.server = server.map(str::to_string);
    let text = query_text(q, server);
    let pages = if q == Query::Monitor { MONITOR_PAGES } else { SQL_PAGES };
    let mut rows = Rows::new(cloud);
    let mut skip: Option<String> = None;
    let (mut read, mut total) = (0u64, None);
    for page in 1..=pages {
        let p = match graph.page(&text, Some(batch), skip.as_deref()).await {
            Ok(p) => p,
            Err(e) => {
                a.error = Some(e.message);
                return a;
            }
        };
        for row in &p.rows {
            rows.row(row);
        }
        read += p.rows.len() as u64;
        total = total.max(p.total);
        a.cut |= p.truncated;
        match p.skip {
            Some(next) if page < pages => skip = Some(next),
            Some(_) => {
                a.cut = true;
                break;
            }
            None => break,
        }
    }
    a.cut |= total.is_some_and(|t| read < t);
    let in_batch = |s: &str| batch.iter().any(|b| b.eq_ignore_ascii_case(s));
    rows.place_databases();
    a.items = rows.items.into_iter().filter(|i| in_batch(&i.subscription)).collect();
    let mut named: Vec<String> = rows.named.into_iter().filter(|s| in_batch(s)).collect();
    named.extend(a.items.iter().map(|i| i.subscription.clone()));
    named.sort();
    named.dedup();
    a.named = named;
    a.problems = rows.problems;
    a
}

/// The rows of a part, read into items: servers kept by their Resource Manager ID, so their
/// databases, on whatever row and page they come, take their host
/// ([`Rows::place_databases`]).
struct Rows {
    cloud: Cloud,
    items: Vec<AzItem>,
    /// Subscriptions the answer read, from their containers' rows.
    named: Vec<String>,
    /// By the server's or instance's Resource Manager ID, lower case: its host and whether it is
    /// reached from outside its network.
    servers: HashMap<String, (String, Option<bool>)>,
    /// The IDs of the servers left out for their host, lower case, which `problems` says.
    refused: Vec<String>,
    problems: Vec<(String, String)>,
}

impl Rows {
    fn new(cloud: Cloud) -> Rows {
        Rows { cloud, items: Vec::new(), named: Vec::new(), servers: HashMap::new(), refused: Vec::new(), problems: Vec::new() }
    }

    fn row(&mut self, row: &Value) {
        let text = |k: &str| row.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
        let kind = text("type");
        let sub = text("subscriptionId").to_ascii_lowercase();
        if kind.eq_ignore_ascii_case("microsoft.resources/subscriptions") {
            if valid_guid(&sub) {
                self.named.push(sub);
            }
            return;
        }
        let Some(kind) = ItemKind::of_graph_type(&kind) else { return };
        let mut item = AzItem::new(kind);
        item.arm_id = text("id");
        if !text_ok(&item.arm_id, 1024) {
            return;
        }
        item.name = text("name");
        item.resource_group = text("resourceGroup");
        item.subscription = sub.clone();
        item.location = text("location");
        let opt = |k: &str| Some(text(k)).filter(|s| !s.is_empty());
        match kind {
            ItemKind::App => {
                item.target = opt("appId").map(|t| t.to_ascii_lowercase());
                item.workspace = opt("workspaceResourceId").filter(|w| text_ok(w, 1024));
            }
            ItemKind::Workspace => item.target = opt("customerId").map(|t| t.to_ascii_lowercase()),
            _ => {
                let Some(SqlId { managed, server, server_id, database }) = sql_parts(&item.arm_id) else { return };
                // What the ID names and the type the row gives are one thing, or the row is none
                // of Resource Graph's.
                if managed != matches!(kind, ItemKind::ManagedInstance | ItemKind::ManagedDatabase) || database.is_some() == kind.is_server() {
                    return;
                }
                item.server = Some(server.to_ascii_lowercase());
                if kind.is_server() {
                    let fqdn = text("fqdn");
                    let Some(host) = sql_host(self.cloud, &fqdn, &server, managed) else {
                        let shown: String = fqdn.chars().filter(|c| !c.is_control()).take(120).collect();
                        let what = if managed { "managed instance" } else { "server" };
                        self.refused.push(server_id);
                        self.problems.push((sub, format!("the {what} {server} is left out: its host \"{shown}\" is not Azure SQL's in this cloud")));
                        return;
                    };
                    let access = text("publicNetworkAccess");
                    let open = |a: &str| match a {
                        "" => None,
                        a => Some(a.eq_ignore_ascii_case("Enabled")),
                    };
                    let public = if managed {
                        let endpoint = text("publicDataEndpointEnabled").eq_ignore_ascii_case("true");
                        Some(endpoint && open(&access) != Some(false))
                    } else {
                        open(&access)
                    };
                    self.servers.insert(server_id, (host.clone(), public));
                    item.host = Some(host);
                    item.public = public;
                } else {
                    item.name = database.unwrap_or_default();
                    item.status = opt("status");
                    item.db_kind = opt("kind");
                    item.tier = opt("tier");
                    // Its host comes once every row is read, and with it the check.
                    self.items.push(item);
                    return;
                }
            }
        }
        if item.valid(self.cloud) {
            self.items.push(item);
        }
    }

    /// Every row is read: the databases take their servers' hosts. Not row by row, as a
    /// database can come before its server: the rows are ordered by their IDs, whose case
    /// Azure does not keep the same between the two. A database of an instance that has no row
    /// is left out, which the listing says, and so is one of a server left out for its host: a
    /// host made of that server's name would send the token where its own row was not trusted.
    fn place_databases(&mut self) {
        let Rows { cloud, items, servers, problems, refused, .. } = self;
        items.retain_mut(|item| {
            if !matches!(item.kind, ItemKind::SqlDatabase | ItemKind::ManagedDatabase) {
                return true;
            }
            let Some(SqlId { server, server_id: id, .. }) = sql_parts(&item.arm_id) else { return false };
            if refused.contains(&id) {
                return false;
            }
            match servers.get(&id) {
                Some((host, public)) => {
                    item.host = Some(host.clone());
                    item.public = *public;
                }
                // A logical server's host follows from its name; an instance's has its zone,
                // which only its own row gives.
                None if item.kind == ItemKind::SqlDatabase => item.host = Some(format!("{}.{}", server.to_ascii_lowercase(), sql_domain(*cloud))),
                None => {
                    let why = format!("the databases of the managed instance {server} are left out: the instance itself was not listed");
                    let said = (item.subscription.clone(), why);
                    if !problems.contains(&said) {
                        problems.push(said);
                    }
                    return false;
                }
            }
            item.valid(*cloud)
        });
    }
}

/// What a SQL resource's Resource Manager ID names.
struct SqlId {
    /// Of a managed instance, not a logical server.
    managed: bool,
    /// The server's or instance's own name.
    server: String,
    /// The server's or instance's own ID, lower case: the ID itself, or the part before the
    /// database.
    server_id: String,
    database: Option<String>,
}

/// Reads the ID of a server, an instance or one of their databases:
/// `…/providers/Microsoft.Sql/<type>/<server>`, then nothing or `/databases/<database>`. The
/// provider is taken where an ID has it, after `providers`, as a resource group may be named
/// `microsoft.sql` or `databases` too.
fn sql_parts(id: &str) -> Option<SqlId> {
    let parts: Vec<&str> = id.split('/').collect();
    let at = parts.windows(2).position(|w| w[0].eq_ignore_ascii_case("providers") && w[1].eq_ignore_ascii_case("microsoft.sql"))? + 1;
    let (kind, server, database) = match parts[at + 1..] {
        [kind, server] => (kind, server, None),
        [kind, server, d, name] if d.eq_ignore_ascii_case("databases") && !name.is_empty() => (kind, server, Some(name.to_string())),
        _ => return None,
    };
    let managed = match kind {
        t if t.eq_ignore_ascii_case("servers") => false,
        t if t.eq_ignore_ascii_case("managedInstances") => true,
        _ => return None,
    };
    let server_id = parts[..=at + 2].join("/").to_ascii_lowercase();
    (!server.is_empty()).then(|| SqlId { managed, server: server.to_string(), server_id, database })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const T1: &str = "11111111-1111-4111-8111-111111111111";
    const S1: &str = "22222222-2222-4222-8222-222222222222";

    /// `az account list`: the cloud's entries, tenant-level ones as tenants, the account and its
    /// kind, a managed identity naming no account to check.
    #[test]
    fn the_account_list_is_read() {
        let list = json!([
            {"id": S1, "name": "Prod", "state": "Enabled", "tenantId": T1, "homeTenantId": "33333333-3333-4333-8333-333333333333",
             "isDefault": true, "cloudName": "AzureCloud", "tenantDisplayName": "Contoso", "tenantDefaultDomain": "contoso.onmicrosoft.com",
             "user": {"name": "ann@contoso.com", "type": "user"}},
            {"id": "44444444-4444-4444-8444-444444444444", "name": "China", "state": "Enabled", "tenantId": T1, "cloudName": "AzureChinaCloud",
             "user": {"name": "ann@contoso.com", "type": "user"}},
            {"id": "55555555-5555-4555-8555-555555555555", "name": "N/A(tenant level account)", "state": "Enabled",
             "tenantId": "55555555-5555-4555-8555-555555555555", "cloudName": "AzureCloud", "user": {"name": "ann@contoso.com", "type": "user"}},
            {"id": "66666666-6666-4666-8666-666666666666", "name": "Robot", "state": "Enabled", "tenantId": T1, "cloudName": "AzureCloud",
             "user": {"name": "dddddddd-4444-4444-8444-dddddddddddd", "type": "servicePrincipal"}},
            {"id": "77777777-7777-4777-8777-777777777777", "name": "VM", "state": "Enabled", "tenantId": T1, "cloudName": "AzureCloud",
             "user": {"name": "systemAssignedIdentity", "type": "servicePrincipal"}},
            {"id": "not-a-guid", "name": "x", "tenantId": T1, "cloudName": "AzureCloud"},
            {"id": "88888888-8888-4888-8888-888888888888", "name": "Off", "state": "Disabled", "tenantId": T1, "cloudName": "AzureCloud",
             "user": {"name": "ann@contoso.com", "type": "user"}}
        ]);
        let a = read_accounts(list.to_string().as_bytes(), Cloud::Global).unwrap();
        let ids: Vec<&str> = a.subscriptions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, [S1, "66666666-6666-4666-8666-666666666666", "77777777-7777-4777-8777-777777777777"]);
        let s = &a.subscriptions[0];
        assert!(s.delegated() && s.default && s.account == AzAccount { name: "ann@contoso.com".into(), kind: AccountKind::User });
        assert_eq!(a.subscriptions[1].account.kind, AccountKind::ServicePrincipal);
        assert_eq!(a.subscriptions[2].account.checked(), None);
        let tenants: Vec<(&str, Option<&str>)> = a.tenants.iter().map(|t| (t.id.as_str(), t.name.as_deref())).collect();
        assert_eq!(tenants, [(T1, Some("Contoso")), ("55555555-5555-4555-8555-555555555555", None)]);
        assert_eq!(read_accounts(b"[]", Cloud::Global).unwrap(), AzAccounts::default());
        assert!(read_accounts(b"{\"no\": 1}", Cloud::Global).is_err());
        let china = read_accounts(list.to_string().as_bytes(), Cloud::China).unwrap();
        assert_eq!(china.subscriptions.len(), 1);
    }

    /// `az` names a tenant on some of its entries only: the name and domain are taken from
    /// whichever says them, and the first one said stays.
    #[test]
    fn a_tenant_is_named_by_any_of_its_entries() {
        let entry = |id: &str, name: Option<&str>, domain: Option<&str>| {
            json!({"id": id, "name": "x", "state": "Enabled", "tenantId": T1, "cloudName": "AzureCloud", "tenantDisplayName": name, "tenantDefaultDomain": domain,
                   "user": {"name": "ann@contoso.com", "type": "user"}})
        };
        let list = json!([
            entry(S1, None, None),
            entry("44444444-4444-4444-8444-444444444444", Some("Contoso"), None),
            entry("55555555-5555-4555-8555-555555555555", Some("Other"), Some("contoso.com"))
        ]);
        let a = read_accounts(list.to_string().as_bytes(), Cloud::Global).unwrap();
        assert_eq!(a.tenants, [AzTenant { id: T1.into(), name: Some("Contoso".into()), domain: Some("contoso.com".into()) }]);
    }

    /// Groups by tenant and account; the lowest ID first, which asks for the group's token.
    #[test]
    fn subscriptions_are_grouped_by_tenant_and_account() {
        let sub = |id: &str, tenant: &str, who: &str| AzSubscription {
            id: id.into(),
            name: id.into(),
            tenant: tenant.into(),
            home_tenant: tenant.into(),
            account: AzAccount { name: who.into(), kind: AccountKind::User },
            default: false,
        };
        let subs = [sub("b", T1, "ann"), sub("a", T1, "Ann"), sub("c", T1, "bob"), sub("d", "t2", "ann")];
        let g = groups(&subs);
        let got: Vec<(&str, &str, Vec<&str>)> =
            g.iter().map(|g| (g.tenant.as_str(), g.account.name.as_str(), g.subs.iter().map(|s| s.id.as_str()).collect())).collect();
        assert_eq!(got, [(T1, "ann", vec!["a", "b"]), (T1, "bob", vec!["c"]), ("t2", "ann", vec!["d"])]);
    }

    /// SQL rows: servers in their cloud's form, databases matched to their server across rows
    /// (or by name for a logical server not listed), an instance's databases only with it, and
    /// the subscriptions read named by their containers.
    #[test]
    fn sql_rows_are_read_and_checked() {
        let base = format!("/subscriptions/{S1}/resourceGroups/rg/providers/Microsoft.Sql");
        let mut r = Rows::new(Cloud::Global);
        for row in [
            json!({"id": format!("/subscriptions/{S1}"), "type": "microsoft.resources/subscriptions", "subscriptionId": S1}),
            json!({"id": format!("{base}/servers/shop-sql"), "name": "shop-sql", "type": "microsoft.sql/servers", "resourceGroup": "rg", "subscriptionId": S1,
                   "location": "westeurope", "fqdn": "shop-sql.database.windows.net", "publicNetworkAccess": "Disabled"}),
            json!({"id": format!("{base}/servers/shop-sql/databases/orders"), "name": "orders", "type": "microsoft.sql/servers/databases", "resourceGroup": "rg",
                   "subscriptionId": S1, "location": "westeurope", "status": "Paused", "kind": "v12.0,user,vcore,serverless", "tier": "GeneralPurpose"}),
            json!({"id": format!("{base}/servers/evil"), "name": "evil", "type": "microsoft.sql/servers", "resourceGroup": "rg", "subscriptionId": S1,
                   "location": "westeurope", "fqdn": "evil.attacker.example"}),
            json!({"id": format!("{base}/servers/evil/databases/bait"), "name": "bait", "type": "microsoft.sql/servers/databases", "resourceGroup": "rg",
                   "subscriptionId": S1, "location": "westeurope"}),
            json!({"id": format!("{base}/servers/other/databases/stock"), "name": "stock", "type": "microsoft.sql/servers/databases", "resourceGroup": "rg",
                   "subscriptionId": S1, "location": "westeurope"}),
            json!({"id": format!("{base}/managedInstances/mi1"), "name": "mi1", "type": "microsoft.sql/managedinstances", "resourceGroup": "rg",
                   "subscriptionId": S1, "location": "westeurope", "fqdn": "mi1.abc123.database.windows.net", "publicDataEndpointEnabled": "true",
                   "publicNetworkAccess": ""}),
            json!({"id": format!("{base}/managedInstances/mi1/databases/sales"), "name": "sales", "type": "microsoft.sql/managedinstances/databases",
                   "resourceGroup": "rg", "subscriptionId": S1, "location": "westeurope"}),
            json!({"id": format!("{base}/managedInstances/mi2/databases/lost"), "name": "lost", "type": "microsoft.sql/managedinstances/databases",
                   "resourceGroup": "rg", "subscriptionId": S1, "location": "westeurope"}),
        ] {
            r.row(&row);
        }
        r.place_databases();
        assert_eq!(r.named, [S1]);
        let got: Vec<(ItemKind, &str, Option<&str>, Option<bool>)> = r.items.iter().map(|i| (i.kind, i.name.as_str(), i.host.as_deref(), i.public)).collect();
        assert_eq!(
            got,
            [
                (ItemKind::SqlServer, "shop-sql", Some("shop-sql.database.windows.net"), Some(false)),
                (ItemKind::SqlDatabase, "orders", Some("shop-sql.database.windows.net"), Some(false)),
                (ItemKind::SqlDatabase, "stock", Some("other.database.windows.net"), None),
                (ItemKind::ManagedInstance, "mi1", Some("mi1.abc123.database.windows.net"), Some(true)),
                (ItemKind::ManagedDatabase, "sales", Some("mi1.abc123.database.windows.net"), Some(true)),
            ]
        );
        assert!(r.items[1].paused());
        assert!(
            matches!(r.problems.as_slice(), [(_, evil), (_, mi2)] if evil.contains("the server evil is left out") && mi2.contains("managed instance mi2 are left out")),
            "{:?}",
            r.problems
        );
    }

    /// A database read before its server, whose ID is written in another case, is kept with the
    /// server's host and what is known of its access.
    #[test]
    fn a_database_takes_its_server_from_a_later_row() {
        let mut r = Rows::new(Cloud::Global);
        let row = |of: &str, rg: &str, name: &str, kind: &str, more: Value| {
            let mut v = json!({"id": format!("/subscriptions/{S1}/resourceGroups/{rg}/providers/Microsoft.Sql/{of}"), "name": name, "type": kind,
                               "resourceGroup": rg, "subscriptionId": S1, "location": "westeurope"});
            v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            v
        };
        r.row(&row("managedInstances/mi1/databases/sales", "SHOP-RG", "sales", "microsoft.sql/managedinstances/databases", json!({})));
        r.row(&row("servers/shop-sql/databases/orders", "SHOP-RG", "orders", "microsoft.sql/servers/databases", json!({})));
        let mi = json!({"fqdn": "mi1.abc123.database.windows.net", "publicDataEndpointEnabled": "true", "publicNetworkAccess": ""});
        r.row(&row("managedInstances/mi1", "shop-rg", "mi1", "microsoft.sql/managedinstances", mi));
        let shop = json!({"fqdn": "shop-sql.database.windows.net", "publicNetworkAccess": "Disabled"});
        r.row(&row("servers/shop-sql", "shop-rg", "shop-sql", "microsoft.sql/servers", shop));
        r.place_databases();
        let got: Vec<(&str, Option<&str>, Option<bool>)> = r.items.iter().map(|i| (i.name.as_str(), i.host.as_deref(), i.public)).collect();
        assert_eq!(got[..2], [("sales", Some("mi1.abc123.database.windows.net"), Some(true)), ("orders", Some("shop-sql.database.windows.net"), Some(false))]);
        assert!(got.len() == 4 && r.problems.is_empty(), "{:?}", r.problems);
    }

    /// An ID is read by its form, whatever its parts are called: a resource group may have the
    /// provider's name, or `databases`.
    #[test]
    fn a_sql_id_is_read_by_its_form() {
        let of = |id: &str| sql_parts(id).map(|p| (p.managed, p.server, p.server_id, p.database));
        for rg in ["rg", "microsoft.sql", "databases", "providers", "servers"] {
            let server = format!("/subscriptions/{S1}/resourceGroups/{rg}/providers/Microsoft.Sql/servers/Shop");
            let id = server.to_ascii_lowercase();
            assert_eq!(of(&server), Some((false, "Shop".into(), id.clone(), None)), "{rg}");
            assert_eq!(of(&format!("{server}/databases/Orders")), Some((false, "Shop".into(), id, Some("Orders".into()))), "{rg}");
        }
        let base = format!("/subscriptions/{S1}/resourceGroups/rg/providers");
        let mi = format!("{base}/Microsoft.Sql/managedInstances/mi1/databases/databases");
        assert_eq!(of(&mi), Some((true, "mi1".into(), format!("{base}/microsoft.sql/managedinstances/mi1").to_ascii_lowercase(), Some("databases".into()))));
        for bad in [
            "Microsoft.Sql/servers",
            "Microsoft.Sql/servers/",
            "Microsoft.Sql/servers/a/",
            "Microsoft.Sql/servers/a/databases",
            "Microsoft.Sql/servers/a/databases/",
            "Microsoft.Sql/servers/a/databases/b/c",
            "Microsoft.Sql/servers/a/jobs/b",
            "Microsoft.Sql/pools/a",
            "Microsoft.Web/microsoft.sql/servers/a",
        ] {
            assert_eq!(of(&format!("{base}/{bad}")), None, "{bad}");
        }
    }

    /// A row whose type is not what its ID names, or whose ID no Azure resource has, is left
    /// out: an instance's access counts for its databases, a server's does not.
    #[test]
    fn a_row_is_what_its_id_names() {
        let base = format!("/subscriptions/{S1}/resourceGroups/rg/providers/Microsoft.Sql");
        let mut r = Rows::new(Cloud::Global);
        let long = format!("{base}/servers/shop/databases/{}", "x".repeat(1024));
        for (id, kind) in [
            (format!("{base}/servers/shop"), "microsoft.sql/managedinstances"),
            (format!("{base}/servers/shop"), "microsoft.sql/servers/databases"),
            (format!("{base}/servers/shop/databases/a"), "microsoft.sql/servers"),
            (format!("{base}/servers/shop/databases/a"), "microsoft.sql/managedinstances/databases"),
            (format!("{base}/managedInstances/shop/databases/a"), "microsoft.sql/servers/databases"),
            (long, "microsoft.sql/servers/databases"),
        ] {
            r.row(&json!({"id": id, "name": "a", "type": kind, "resourceGroup": "rg", "subscriptionId": S1, "location": "westeurope",
                          "fqdn": "shop.database.windows.net"}));
        }
        r.place_databases();
        assert!(r.items.is_empty() && r.problems.is_empty(), "{:?} {:?}", r.items, r.problems);
    }

    #[test]
    fn monitor_rows_are_read() {
        let mut r = Rows::new(Cloud::Global);
        r.row(&json!({"id": "/subscriptions/s/x", "name": "shop-ai", "type": "Microsoft.Insights/components", "resourceGroup": "rg", "subscriptionId": S1,
                      "location": "westeurope", "appId": "AAAAAAAA-1111-4111-8111-AAAAAAAAAAAA", "workspaceResourceId": "/subscriptions/s/ws"}));
        r.row(&json!({"id": "/subscriptions/s/y", "name": "no-id", "type": "microsoft.insights/components", "resourceGroup": "rg", "subscriptionId": S1, "appId": ""}));
        assert_eq!(r.items.len(), 1);
        assert_eq!(
            (r.items[0].target.as_deref(), r.items[0].workspace.as_deref()),
            (Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"), Some("/subscriptions/s/ws"))
        );
    }

    #[test]
    fn the_queries_name_the_subscriptions_read() {
        for q in Query::ALL {
            let t = query_text(q, None);
            assert!(t.contains("resourcecontainers") && t.ends_with("| order by id asc"), "{t}");
        }
        assert!(query_text(Query::Sql, None).contains("!~ 'System'"));
        // One server's rows, before the containers are added.
        let id = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Sql/servers/shop-sql";
        let t = query_text(Query::Sql, Some(id));
        assert!(t.contains(&format!("| where id =~ '{id}' or id startswith '{id}/'\n| union")), "{t}");
    }

    /// Only an ID with a Resource Manager ID's characters goes into a query.
    #[test]
    fn only_a_plain_id_goes_into_a_query() {
        assert!(plain_id("/subscriptions/s/resourceGroups/rg_(1).x/providers/Microsoft.Sql/servers/shop-sql"));
        assert!(plain_id("/subscriptions/s/resourceGroups/Grüße/providers/Microsoft.Sql/servers/a"));
        for bad in ["/subscriptions/s/x' or 1==1 or id == '", "/subscriptions/s/a\\b", "/subscriptions/s/a b", "servers/a", "/subscriptions/s/a\nb"] {
            assert!(!plain_id(bad), "{bad}");
        }
    }
}
