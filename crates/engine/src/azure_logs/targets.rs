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
//!   ([`resource_graph_base`]; behind an SSH host `localhost` is that host's); an `endpoint` the
//!   profile may not name is refused before `az` is asked. It goes with nothing but the Resource
//!   Graph read below, and into no error or log.
//! - **The way there** is the queries': the profile's SSH host or the proxy of `HTTPS_PROXY`, and
//!   the scripts that run before a connect through its SSH profile.
//! - **Pages.** Resource Graph answers up to [`PAGE`] rows at a time, with a `$skipToken` for the
//!   next ones; at most [`PAGES`] pages are read, and the answer says when the list was cut there
//!   or by Resource Graph itself.
//! - **Errors** are `az`'s own (not installed, not signed in, the folder of another cloud), the
//!   endpoint's, or Resource Graph's refusal in words of their own, which say that it lists only
//!   what the account may read and that the ID can still be typed.

use std::time::Duration;

use bytes::Bytes;
use kvero_core::config::{AzureTargetKind, Connection, endpoint_problem, resource_graph_base, valid_guid};
use kvero_core::driver::{DbError, Stage};
use serde_json::{Value, json};

use super::{ERROR_LIMIT, Unread, json_of, refuses_token};
use crate::SignedIn;
use crate::entra::{Entra, Resource, Token, TokenFor};
use crate::http::{Client, Request, Response};
use crate::session::{self, ConnectCtx};

/// Resource Graph's query of resources under the base URL, with its current stable version
/// (the newest in `azure-rest-api-specs`' `stable` folder for `Microsoft.ResourceGraph`,
/// 2026-12-10).
const PATH: &str = "/providers/Microsoft.ResourceGraph/resources?api-version=2024-04-01";

/// The query: the two kinds of target, with what the list shows of each and the ID a profile
/// names. Ordered, so that a list cut after [`PAGES`] pages is the first ones by name and the
/// pages do not overlap; `id` makes the order total.
const QUERY: &str = "resources\n\
    | where type in~ ('microsoft.insights/components', 'microsoft.operationalinsights/workspaces')\n\
    | project id, name, type, resourceGroup, subscriptionId, location, appId = tostring(properties.AppId), customerId = tostring(properties.customerId)\n\
    | order by name asc, id asc";

/// The rows of a page: the most Resource Graph gives at a time.
pub(crate) const PAGE: u32 = 1000;

/// The pages read at most. Five thousand targets is more than a list chosen from by typing
/// needs; the rest of them can still be typed by their ID.
pub(crate) const PAGES: usize = 5;

/// The most of a page read as it arrives, and once decompressed: a row is a few hundred bytes.
const ANSWER_LIMIT: usize = 8 * 1024 * 1024;
const PAGE_LIMIT: u64 = 32 * 1024 * 1024;

/// How long a page may take. Resource Graph ends a query after 30 s itself.
const PAGE_TIMEOUT: Duration = Duration::from_secs(60);

/// The most of Resource Graph's own words an error passes on.
const SAID_LIMIT: usize = 400;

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
    if let Some(why) = conn.endpoint.as_deref().and_then(|e| endpoint_problem(e, conn.cloud)) {
        return Err(DbError::new(Stage::Tcp, format!("the endpoint cannot be used: {why}")));
    }
    crate::script::before(ctx, conn, &mut |_| {}).await?;
    let want = TokenFor::of(conn, Resource::resource_manager(conn.cloud));
    let token = ctx.entra.token(&want, false).await?;
    let route = session::route(ctx, conn).await?;
    let client = Client::new(&resource_graph_base(conn), route, conn.tls_ca.as_deref(), &ctx.proxy)?;
    let mut graph = Graph { client, entra: ctx.entra.clone(), want, token };
    let (mut resources, mut rows, mut total, mut cut) = (Vec::new(), 0, None, false);
    let mut skip: Option<String> = None;
    for page in 1..=PAGES {
        let p = graph.page(skip.as_deref()).await?;
        rows += p.rows;
        total = total.or(p.total);
        resources.extend(p.resources);
        match p.skip {
            Some(next) if page < PAGES => skip = Some(next),
            Some(_) => cut = true,
            // Resource Graph cut the list itself when it says so, or counted more than it sent,
            // and gave no token for the rest.
            None => {
                cut = p.truncated || total.is_some_and(|t| (rows as u64) < t);
                break;
            }
        }
    }
    resources.sort_by_cached_key(|r| (r.name.to_lowercase(), r.resource_group.to_lowercase(), r.subscription.clone()));
    Ok(AzureResources { resources, cut, total, signed_in: graph.token.signed_in() })
}

/// What a page of Resource Graph's answer holds.
struct Page {
    resources: Vec<AzureResource>,
    /// Its rows, those left out included.
    rows: usize,
    total: Option<u64>,
    /// The token of the next page, if there is one.
    skip: Option<String>,
    /// Whether Resource Graph says it left rows out (`resultTruncated`).
    truncated: bool,
}

/// The way to Resource Graph and the token for it.
struct Graph {
    client: Client,
    entra: Entra,
    want: TokenFor,
    token: Token,
}

impl Graph {
    /// The page after `skip` (the first without it).
    async fn page(&mut self, skip: Option<&str>) -> Result<Page, DbError> {
        let response = self.send(&page_body(skip)).await?;
        if response.status != 200 {
            return Err(self.failure(&response));
        }
        let body = response.body;
        let read = tokio::task::spawn_blocking(move || json_of(&body, PAGE_LIMIT)).await;
        let unread = |why: &str| DbError::new(Stage::Query, format!("The answer of Azure Resource Graph {why}."));
        match read {
            Ok(Ok(v)) => read_page(&v).ok_or_else(|| unread("was not in its form (an object with a list of rows under \"data\")")),
            Ok(Err(Unread::TooLarge)) => Err(unread("is larger than Resource Graph sends for a page, so it was not read")),
            Ok(Err(Unread::NotJson)) | Err(_) => Err(unread("could not be read")),
        }
    }

    /// Posts `body` with the token, renewed before it runs out. An answer that refuses the
    /// token itself gets a new one, and the request goes once more, as a query's does
    /// ([`AzureLogsSession::ask`](super::AzureLogsSession)): a token `az` hands out again after
    /// it was refused is not sent again, and neither is a new one refused in its turn.
    async fn send(&mut self, body: &Bytes) -> Result<Response, DbError> {
        self.token = self.entra.token(&self.want, false).await?;
        let response = self.post(body).await?;
        if !refuses_token(&response) {
            return Ok(response);
        }
        let refused = self.token.secret.clone();
        let Some(token) = self.entra.refused(&self.want, &refused).await? else { return Ok(response) };
        self.token = token;
        let response = self.post(body).await?;
        if refuses_token(&response) {
            self.entra.refuse(&self.want, &self.token.secret);
        }
        Ok(response)
    }

    async fn post(&mut self, body: &Bytes) -> Result<Response, DbError> {
        let request = Request::post_json(PATH, body.clone(), ANSWER_LIMIT).bearer(&self.token.secret);
        match tokio::time::timeout(PAGE_TIMEOUT, self.client.send(&request)).await {
            Ok(answer) => answer,
            Err(_) => Err(DbError::new(Stage::Query, format!("Azure Resource Graph did not answer within {} s.", PAGE_TIMEOUT.as_secs()))),
        }
    }

    /// The error an answer that is no page stands for, with Resource Graph's code and words.
    fn failure(&self, response: &Response) -> DbError {
        let body = json_of(&response.body, ERROR_LIMIT).ok();
        let error = body.as_ref().and_then(|b| b.get("error"));
        let code = error.and_then(|e| e.get("code")).and_then(Value::as_str).filter(|c| !c.is_empty());
        let said = said(error);
        let code = code.map(|c| format!(" {c}")).unwrap_or_default();
        let account = self.token.account().or(self.want.account.as_deref()).unwrap_or("the account the Azure CLI signs in as");
        let typed = "the ID can still be typed into the form";
        let message = match response.status {
            401 | 403 if refuses_token(response) => format!(
                "Azure Resource Manager did not accept the sign-in token for {account} ({}{code}), also after a new one was asked for; sign in again with {}.",
                response.status,
                self.entra.cli.sign_in(self.want.resource, self.want.tenant.as_deref())
            ),
            403 => format!(
                "Azure Resource Graph refused to list what {account} can read ({}{code}). It lists only the App Insights resources and \
                 workspaces the account has at least Reader on; {typed}.",
                response.status
            ),
            429 => format!("Azure Resource Graph is throttling the account's requests ({}{code}): try again in a minute, or type the ID.", response.status),
            status => format!("Azure Resource Graph answered {status}{code}; {typed}."),
        };
        let message = if said.is_empty() { message } else { format!("{message} Azure said: {said}") };
        DbError::new(Stage::Query, message)
    }
}

/// Resource Graph's own words in `error`: its message and the first detail's, on one line and
/// cut at [`SAID_LIMIT`].
fn said(error: Option<&Value>) -> String {
    fn text(v: Option<&Value>) -> Option<&str> {
        v.and_then(|e| e.get("message")).and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty())
    }
    let detail = error.and_then(|e| e.get("details")).and_then(Value::as_array).and_then(|d| d.first());
    let mut said: Vec<&str> = text(error).into_iter().collect();
    if let Some(d) = text(detail).filter(|d| !said.contains(d)) {
        said.push(d);
    }
    let said = said.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
    match said.char_indices().nth(SAID_LIMIT) {
        Some((at, _)) => format!("{}…", &said[..at]),
        None => said,
    }
}

/// The request's body: the query, a page of rows as objects, after `skip` when given.
fn page_body(skip: Option<&str>) -> Bytes {
    let mut options = json!({ "$top": PAGE, "resultFormat": "objectArray" });
    if let Some(s) = skip {
        options["$skipToken"] = json!(s);
    }
    Bytes::from(json!({ "query": QUERY, "options": options }).to_string())
}

/// The page `v` holds: its rows under `data`, `totalRecords`, `resultTruncated` (a string in
/// the API's description, read as a boolean too) and the `$skipToken` of the next.
fn read_page(v: &Value) -> Option<Page> {
    let data = v.get("data")?.as_array()?;
    let skip = v.get("$skipToken").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let truncated = match v.get("resultTruncated") {
        Some(Value::String(t)) => t.eq_ignore_ascii_case("true"),
        Some(Value::Bool(t)) => *t,
        _ => false,
    };
    Some(Page {
        resources: data.iter().filter_map(resource).collect(),
        rows: data.len(),
        total: v.get("totalRecords").and_then(Value::as_u64),
        skip,
        truncated,
    })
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

    /// A row is a target by its type in any case, with the ID of its kind; one without a GUID
    /// there, or of another type, is left out. The skip token and the count are read.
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
        assert_eq!((p.rows, p.total, p.skip.as_deref(), p.truncated), (4, Some(7), Some("next"), false));
        assert!(read_page(&json!({"resultTruncated": "true", "data": []})).unwrap().truncated);
        let got: Vec<(&str, AzureTargetKind, &str)> = p.resources.iter().map(|r| (r.name.as_str(), r.kind, r.id.as_str())).collect();
        assert_eq!(
            got,
            [
                ("shop-ai", AzureTargetKind::App, "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"),
                ("shop-ws", AzureTargetKind::Workspace, "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb")
            ]
        );
        assert_eq!(
            (p.resources[1].resource_group.as_str(), p.resources[1].subscription.as_str(), p.resources[1].location.as_str()),
            ("shop", "s-1", "westeurope")
        );
        assert!(read_page(&json!({"data": {"columns": [], "rows": []}})).is_none(), "the table form is not the one asked for");
    }

    /// The first page names no skip token; the next ones pass on the one given.
    #[test]
    fn the_body_asks_for_a_page_of_objects() {
        let first: Value = serde_json::from_slice(&page_body(None)).unwrap();
        assert_eq!(first, json!({"query": QUERY, "options": {"$top": 1000, "resultFormat": "objectArray"}}));
        let next: Value = serde_json::from_slice(&page_body(Some("tok"))).unwrap();
        assert_eq!(next["options"]["$skipToken"], "tok");
    }

    /// Resource Graph's words come on one line, the first detail after the message, cut long.
    #[test]
    fn what_resource_graph_said() {
        let e = json!({"code": "BadRequest", "message": "Please provide\nbelow info", "details": [{"code": "InvalidQuery", "message": "Query is invalid."}]});
        assert_eq!(said(Some(&e)), "Please provide below info Query is invalid.");
        let long = json!({"message": "x".repeat(1000)});
        assert_eq!(said(Some(&long)).chars().count(), SAID_LIMIT + 1);
        assert_eq!(said(None), "");
    }
}
