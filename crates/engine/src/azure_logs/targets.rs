//! The targets an account can read, listed for the connection form's "Find…" (PLAN-APPINSIGHTS
//! section 8): the App Insights resources and Log Analytics workspaces that Azure Resource Graph
//! lists for the Azure CLI's account, each with the ID a profile names, so the user picks one
//! instead of copying its ID out of the portal.
//!
//! - **A token of its own.** Resource Graph is part of Azure Resource Manager, whose token is
//!   asked of `az` for the profile's cloud ([`Resource::resource_manager`]) with the profile's
//!   tenant and account, through the same helper and cache as the query API's (kept by resource
//!   and tenant, so neither token is ever sent in the other's place). That token reaches every
//!   resource of the account, not only its logs, so it goes to the cloud's Resource Manager only,
//!   or, for a profile without SSH, to this computer for the tests' fake server
//!   ([`resource_graph_base`]); an `endpoint` the profile may not name, as `localhost` behind an
//!   SSH host, whose own it is there, is refused before `az` is asked. It goes with nothing but the Resource
//!   Graph read below, and into no error or log.
//! - **The way there** is the queries': the profile's SSH host or the proxy of `HTTPS_PROXY`, and
//!   the scripts that run before a connect through its SSH profile.
//! - **Pages.** Resource Graph answers up to [`PAGE`] rows at a time, with a `$skipToken` for the
//!   next ones; at most [`PAGES`] pages are read, and the answer says when the list was cut there
//!   or by Resource Graph itself.
//! - **Errors** are `az`'s own (not installed, not signed in, the folder of another cloud), the
//!   endpoint's, or Resource Graph's refusal in words of their own, which say that it lists only
//!   what the account may read and that the ID can still be typed.

use kvero_core::config::{AzureTargetKind, Connection, endpoint_problem, resource_graph_base, valid_guid};
use kvero_core::driver::{DbError, Stage};
use serde_json::Value;

use super::graph::{Graph, Purpose};
use crate::SignedIn;
use crate::entra::{Resource, TokenFor};
use crate::http::Client;
use crate::session::{self, ConnectCtx};

/// The query: the two kinds of target, with what the list shows of each and the ID a profile
/// names, and a workspace-based App Insights resource's workspace. Ordered, so that a list cut
/// after [`PAGES`] pages is the first ones by name and the pages do not overlap; `id` makes the
/// order total. The Azure view asks the same of each subscription ([`MONITOR_QUERY`]).
pub(crate) const QUERY: &str = "resources\n\
    | where type in~ ('microsoft.insights/components', 'microsoft.operationalinsights/workspaces')\n\
    | project id, name, type, resourceGroup, subscriptionId, location, appId = tostring(properties.AppId), customerId = tostring(properties.customerId), \
    workspaceResourceId = tostring(properties.WorkspaceResourceId)\n\
    | order by name asc, id asc";

/// The pages read at most. Five thousand targets is more than a list chosen from by typing
/// needs; the rest of them can still be typed by their ID.
pub(crate) const PAGES: usize = 5;

/// An App Insights resource or a Log Analytics workspace the account can read, as Resource Graph
/// lists it: what the form's list shows of it, and the ID a profile names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AzureResource {
    pub name: String,
    pub kind: AzureTargetKind,
    /// The ID a profile names it by: an App Insights resource's Application ID, a workspace's
    /// Workspace ID (its `customerId`).
    pub id: String,
    pub resource_group: String,
    /// The subscription's ID.
    pub subscription: String,
    pub location: String,
}

/// What Resource Graph listed for the account
/// ([`Command::FindAzureTargets`](crate::Command::FindAzureTargets)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AzureResources {
    /// By name, then resource group and subscription. A row without an ID a profile could name
    /// is left out.
    pub resources: Vec<AzureResource>,
    /// Whether there are more than were listed: after five pages of a thousand, or cut by
    /// Resource Graph.
    pub cut: bool,
    /// How many Resource Graph counted, when it said.
    pub total: Option<u64>,
    /// Whom the token listed them for.
    pub signed_in: SignedIn,
}

/// Lists the targets the Azure CLI's account can read for `conn`, an Azure Monitor Logs profile
/// that need not name a target yet: its cloud, tenant, account, SSH host and endpoint count.
pub(crate) async fn find(ctx: &ConnectCtx, conn: &Connection) -> Result<AzureResources, DbError> {
    if let Some(why) = conn.endpoint.as_deref().and_then(|e| endpoint_problem(e, conn.cloud, conn.ssh.as_deref())) {
        return Err(DbError::new(Stage::Tcp, format!("the endpoint cannot be used: {why}")));
    }
    crate::script::before(ctx, conn, &mut |_| {}).await?;
    let want = TokenFor::of(conn, Resource::resource_manager(conn.cloud));
    let token = ctx.entra.token(&want, false).await?;
    let route = session::route(ctx, conn).await?;
    let client = Client::new(&resource_graph_base(conn), route, conn.tls_ca.as_deref(), &ctx.proxy)?;
    let mut graph = Graph { client, entra: ctx.entra.clone(), want, token, limiter: ctx.graph.clone(), purpose: Purpose::Find };
    let (mut resources, mut rows, mut total, mut truncated, mut cut) = (Vec::new(), 0, None, false, false);
    let mut skip: Option<String> = None;
    for page in 1..=PAGES {
        let p = graph.page(QUERY, None, skip.as_deref()).await?;
        rows += p.rows.len();
        total = total.max(p.total);
        truncated |= p.truncated;
        resources.extend(p.rows.iter().filter_map(resource));
        match p.skip {
            Some(next) if page < PAGES => skip = Some(next),
            Some(_) => cut = true,
            // Resource Graph cut the list itself when it says so on any page, or counted more
            // than it sent, and gave no token for the rest.
            None => {
                cut = truncated || total.is_some_and(|t| (rows as u64) < t);
                break;
            }
        }
    }
    resources.sort_by_cached_key(|r| (r.name.to_lowercase(), r.resource_group.to_lowercase(), r.subscription.clone()));
    Ok(AzureResources { resources, cut, total, signed_in: graph.token.signed_in() })
}

/// The target a row of [`QUERY`]'s stands for, unless it has no ID a profile could name.
fn resource(row: &Value) -> Option<AzureResource> {
    let text = |k: &str| row.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
    let kind = match row.get("type")?.as_str()? {
        t if t.eq_ignore_ascii_case("microsoft.insights/components") => AzureTargetKind::App,
        t if t.eq_ignore_ascii_case("microsoft.operationalinsights/workspaces") => AzureTargetKind::Workspace,
        _ => return None,
    };
    let id = text(match kind {
        AzureTargetKind::App => "appId",
        AzureTargetKind::Workspace => "customerId",
    });
    valid_guid(&id).then(|| AzureResource {
        name: text("name"),
        kind,
        id,
        resource_group: text("resourceGroup"),
        subscription: text("subscriptionId"),
        location: text("location"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::azure_logs::graph::read_page;
    use serde_json::json;

    /// A row is a target by its type in any case, with the ID of its kind; one without a GUID
    /// there, or of another type, is left out.
    #[test]
    fn rows_become_targets() {
        let page = json!({
            "totalRecords": 7, "count": 4, "resultTruncated": "false", "$skipToken": "next",
            "data": [
                {"id": "/x/a", "name": "shop-ai", "type": "Microsoft.Insights/components", "resourceGroup": "shop", "subscriptionId": "s-1",
                 "location": "westeurope", "appId": "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa", "customerId": ""},
                {"id": "/x/b", "name": "shop-ws", "type": "microsoft.operationalinsights/workspaces", "resourceGroup": "shop", "subscriptionId": "s-1",
                 "location": "westeurope", "appId": "", "customerId": "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb"},
                {"id": "/x/c", "name": "no-id", "type": "microsoft.insights/components", "appId": "", "customerId": ""},
                {"id": "/x/d", "name": "vm", "type": "microsoft.compute/virtualmachines"}
            ]
        });
        let p = read_page(&page).unwrap();
        let resources: Vec<AzureResource> = p.rows.iter().filter_map(resource).collect();
        let got: Vec<(&str, AzureTargetKind, &str)> = resources.iter().map(|r| (r.name.as_str(), r.kind, r.id.as_str())).collect();
        assert_eq!(
            got,
            [
                ("shop-ai", AzureTargetKind::App, "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"),
                ("shop-ws", AzureTargetKind::Workspace, "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb")
            ]
        );
        assert_eq!((resources[1].resource_group.as_str(), resources[1].subscription.as_str(), resources[1].location.as_str()), ("shop", "s-1", "westeurope"));
    }
}
