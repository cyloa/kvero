//! Azure Resource Graph, as the connection form's "Find…" and the Azure view ask it: the token
//! for Azure Resource Manager, pages of rows, the limiter that keeps to the account's quota, and
//! Resource Graph's refusals in words of their own.
//!
//! - **The token** is asked of `az` for the cloud's Resource Manager ([`Resource::resource_manager`])
//!   through the same helper and cache as every other token, so it is kept apart from the query
//!   API's and never sent in its place. It reaches every resource of the account, not only its
//!   logs: it goes to Resource Manager only (or the tests' fake server on this computer), with
//!   nothing but these reads, and into no error or log.
//! - **Pages.** Resource Graph answers up to [`PAGE`] rows at a time, with a `$skipToken` for the
//!   next ones. The caller says how many it reads.
//! - **The quota.** Resource Graph allows a user about 15 queries in 5 seconds, each page
//!   counting, and says what is left in `x-ms-user-quota-remaining` and when it is back in
//!   `x-ms-user-quota-resets-after`. One [`Limiter`] for the engine, shared by "Find…" and the
//!   view, reads those headers and waits as they say; a refusal for the quota (429) waits once
//!   and asks again, and a second one is the error.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use kvero_core::driver::{DbError, Stage};
use serde_json::{Value, json};

use super::{ERROR_LIMIT, Unread, json_of, refuses_token};
use crate::entra::{Entra, Token, TokenFor};
use crate::http::{Client, Request, Response};

/// Resource Graph's query of resources under the base URL, with its current stable version
/// (the newest in `azure-rest-api-specs`' `stable` folder for `Microsoft.ResourceGraph`,
/// 2026-12-10).
pub(crate) const PATH: &str = "/providers/Microsoft.ResourceGraph/resources?api-version=2024-04-01";

/// The rows of a page: the most Resource Graph gives at a time.
pub(crate) const PAGE: u32 = 1000;

/// The most of a page read as it arrives, and once decompressed: a row is a few hundred bytes.
const ANSWER_LIMIT: usize = 8 * 1024 * 1024;
const PAGE_LIMIT: u64 = 32 * 1024 * 1024;

/// How long a page may take. Resource Graph ends a query after 30 s itself.
const PAGE_TIMEOUT: Duration = Duration::from_secs(60);

/// The most of Resource Graph's own words an error passes on.
const SAID_LIMIT: usize = 400;

/// How long a refusal for the quota waits when Resource Graph does not say, and at most.
const QUOTA_WAIT: Duration = Duration::from_secs(5);
const MAX_QUOTA_WAIT: Duration = Duration::from_secs(60);

/// Keeps the engine's requests to Resource Graph within the account's quota: when an answer
/// says none is left, the next request waits until it is back.
#[derive(Debug, Default)]
pub(crate) struct Limiter {
    until: Mutex<Option<Instant>>,
}

impl Limiter {
    /// Waits until the quota is back, if an answer said it was used up.
    async fn wait(&self) {
        let until = *self.until.lock().unwrap();
        if let Some(t) = until {
            tokio::time::sleep_until(t.into()).await;
        }
    }

    /// Notes what `response` says of the quota.
    fn note(&self, response: &Response) {
        let remaining = response.header("x-ms-user-quota-remaining").and_then(|r| r.trim().parse::<u64>().ok());
        let resets = response.header("x-ms-user-quota-resets-after").and_then(duration);
        if remaining == Some(0) {
            self.hold(resets.unwrap_or(QUOTA_WAIT));
        }
    }

    /// No request goes before `d` from now ([`MAX_QUOTA_WAIT`] at most). Of several waits the
    /// longest holds: answers to requests sent at once come in any order, and one with a shorter
    /// wait, or none, does not say that the quota is back for the others.
    fn hold(&self, d: Duration) {
        let t = Instant::now() + d.min(MAX_QUOTA_WAIT);
        let mut until = self.until.lock().unwrap();
        *until = Some(until.map_or(t, |u| u.max(t)));
    }

    /// After a refusal for the quota: how long to wait before the one try more.
    fn refused(&self, response: &Response) -> Duration {
        let d = response.header("x-ms-user-quota-resets-after").and_then(duration).unwrap_or(QUOTA_WAIT).min(MAX_QUOTA_WAIT);
        self.hold(d);
        d
    }
}

/// `hh:mm:ss` as Resource Graph writes the time until the quota is back, its seconds with a
/// fraction perhaps, which counts as a whole one: a request a moment early is refused again.
/// `None` for anything else, also a number too large to be a time.
fn duration(text: &str) -> Option<Duration> {
    let [h, m, s] = text.trim().split(':').collect::<Vec<_>>()[..] else { return None };
    let (s, fraction) = s.split_once('.').unwrap_or((s, "0"));
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let more = u64::from(fraction.bytes().any(|b| b != b'0'));
    let n = |t: &str| t.trim().parse::<u64>().ok();
    let secs = n(h)?.checked_mul(3600)?.checked_add(n(m)?.checked_mul(60)?)?.checked_add(n(s)?)?.checked_add(more)?;
    Some(Duration::from_secs(secs))
}

/// What a page of Resource Graph's answer holds.
pub(crate) struct Page {
    /// Its rows, as objects.
    pub(crate) rows: Vec<Value>,
    pub(crate) total: Option<u64>,
    /// The token of the next page, if there is one.
    pub(crate) skip: Option<String>,
    /// Whether Resource Graph says it left rows out (`resultTruncated`).
    pub(crate) truncated: bool,
}

/// What a refusal says the user can do instead, as the caller has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// The connection form's "Find…": the ID can still be typed.
    Find,
    /// The Azure view: what is listed stays as it was.
    View,
}

/// The way to Resource Graph and the token for it.
pub(crate) struct Graph {
    pub(crate) client: Client,
    pub(crate) entra: Entra,
    pub(crate) want: TokenFor,
    pub(crate) token: Token,
    pub(crate) limiter: std::sync::Arc<Limiter>,
    pub(crate) purpose: Purpose,
}

impl Graph {
    /// The page of `query` after `skip` (the first without it), over `subscriptions` when given
    /// (Resource Graph's whole reach of the account otherwise).
    pub(crate) async fn page(&mut self, query: &str, subscriptions: Option<&[String]>, skip: Option<&str>) -> Result<Page, DbError> {
        let response = self.send(Request::post_json(PATH, page_body(query, subscriptions, skip), ANSWER_LIMIT)).await?;
        if response.status != 200 {
            return Err(self.failure(&response));
        }
        let read = self.read(response).await?;
        read_page(&read).ok_or_else(|| unread("was not in its form (an object with a list of rows under \"data\")"))
    }

    /// The JSON Resource Manager answers a GET of `path` with.
    pub(crate) async fn get(&mut self, path: &str) -> Result<Value, DbError> {
        let response = self.send(Request::get(path, ANSWER_LIMIT)).await?;
        if response.status != 200 {
            return Err(self.failure(&response));
        }
        self.read(response).await
    }

    async fn read(&self, response: Response) -> Result<Value, DbError> {
        let body = response.body;
        match tokio::task::spawn_blocking(move || json_of(&body, PAGE_LIMIT)).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(Unread::TooLarge)) => Err(unread("is larger than Resource Graph sends for a page, so it was not read")),
            Ok(Err(Unread::NotJson)) | Err(_) => Err(unread("could not be read")),
        }
    }

    /// Sends `request` with the token, renewed before it runs out, within the quota. An answer
    /// that refuses the token itself gets a new one, and the request goes once more, as a
    /// query's does: a token `az` hands out again after it was refused is not sent again, and
    /// neither is a new one refused in its turn. A refusal for the quota waits once.
    async fn send(&mut self, request: Request<'static>) -> Result<Response, DbError> {
        let mut quota_waited = false;
        loop {
            self.token = self.entra.token(&self.want, false).await?;
            let mut response = self.post(&request).await?;
            if refuses_token(&response) {
                let refused = self.token.secret.clone();
                let Some(token) = self.entra.refused(&self.want, &refused).await? else { return Ok(response) };
                self.token = token;
                response = self.post(&request).await?;
                if refuses_token(&response) {
                    self.entra.refuse(&self.want, &self.token.secret);
                }
            }
            if response.status == 429 && !quota_waited {
                quota_waited = true;
                tokio::time::sleep(self.limiter.refused(&response)).await;
                continue;
            }
            return Ok(response);
        }
    }

    async fn post(&mut self, request: &Request<'static>) -> Result<Response, DbError> {
        self.limiter.wait().await;
        let request = request.clone().bearer(&self.token.secret);
        let answer = match tokio::time::timeout(PAGE_TIMEOUT, self.client.send(&request)).await {
            Ok(answer) => answer,
            Err(_) => Err(DbError::new(Stage::Query, format!("Azure Resource Graph did not answer within {} s.", PAGE_TIMEOUT.as_secs()))),
        }?;
        self.limiter.note(&answer);
        Ok(answer)
    }

    /// The error an answer that is no page stands for, with Resource Graph's code and words.
    pub(crate) fn failure(&self, response: &Response) -> DbError {
        let body = json_of(&response.body, ERROR_LIMIT).ok();
        let error = body.as_ref().and_then(|b| b.get("error"));
        let code = error.and_then(|e| e.get("code")).and_then(Value::as_str).filter(|c| !c.is_empty());
        let said = said(error);
        let code = code.map(|c| format!(" {c}")).unwrap_or_default();
        let account = self.token.account().or(self.want.account.as_deref()).unwrap_or("the account the Azure CLI signs in as");
        let instead = match self.purpose {
            Purpose::Find => "the ID can still be typed into the form",
            Purpose::View => "what was listed before stays as it was",
        };
        let what = match self.purpose {
            Purpose::Find => "the App Insights resources and workspaces",
            Purpose::View => "the resources",
        };
        let message = match response.status {
            401 | 403 if refuses_token(response) => format!(
                "Azure Resource Manager did not accept the sign-in token for {account} ({}{code}), also after a new one was asked for; sign in again with {}.",
                response.status,
                self.entra.cli.sign_in(self.want.resource, self.want.tenant.as_deref())
            ),
            403 => format!(
                "Azure Resource Graph refused to list what {account} can read ({}{code}). It lists only {what} the account has at least Reader on; {instead}.",
                response.status
            ),
            429 => match self.purpose {
                Purpose::Find => {
                    format!("Azure Resource Graph is throttling the account's requests ({}{code}): try again in a minute, or type the ID.", response.status)
                }
                Purpose::View => format!("Azure Resource Graph is throttling the account's requests ({}{code}): refresh again in a minute.", response.status),
            },
            status => format!("Azure Resource Graph answered {status}{code}; {instead}."),
        };
        let message = if said.is_empty() { message } else { format!("{message} Azure said: {said}") };
        DbError::new(Stage::Query, message)
    }
}

fn unread(why: &str) -> DbError {
    DbError::new(Stage::Query, format!("The answer of Azure Resource Graph {why}."))
}

/// Resource Graph's own words in `error`: its message and the first detail's, on one line and
/// cut at [`SAID_LIMIT`].
pub(crate) fn said(error: Option<&Value>) -> String {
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

/// The request's body: the query, a page of rows as objects, after `skip` when given, over
/// `subscriptions` when given.
pub(crate) fn page_body(query: &str, subscriptions: Option<&[String]>, skip: Option<&str>) -> Bytes {
    let mut options = json!({ "$top": PAGE, "resultFormat": "objectArray" });
    if let Some(s) = skip {
        options["$skipToken"] = json!(s);
    }
    let mut body = json!({ "query": query, "options": options });
    if let Some(subs) = subscriptions {
        body["subscriptions"] = json!(subs);
    }
    Bytes::from(body.to_string())
}

/// The page `v` holds: its rows under `data`, `totalRecords`, `resultTruncated` (a string in
/// the API's description, read as a boolean too) and the `$skipToken` of the next.
pub(crate) fn read_page(v: &Value) -> Option<Page> {
    let data = v.get("data")?.as_array()?;
    let skip = v.get("$skipToken").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let truncated = match v.get("resultTruncated") {
        Some(Value::String(t)) => t.eq_ignore_ascii_case("true"),
        Some(Value::Bool(t)) => *t,
        _ => false,
    };
    Some(Page { rows: data.clone(), total: v.get("totalRecords").and_then(Value::as_u64), skip, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first page names no skip token; the next ones pass on the one given; subscriptions
    /// only when named.
    #[test]
    fn the_body_asks_for_a_page_of_objects() {
        let first: Value = serde_json::from_slice(&page_body("resources", None, None)).unwrap();
        assert_eq!(first, json!({"query": "resources", "options": {"$top": 1000, "resultFormat": "objectArray"}}));
        let next: Value = serde_json::from_slice(&page_body("resources", Some(&["s-1".into()]), Some("tok"))).unwrap();
        assert_eq!(next["options"]["$skipToken"], "tok");
        assert_eq!(next["subscriptions"], json!(["s-1"]));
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

    #[test]
    fn the_quota_reset_is_read() {
        assert_eq!(duration("00:00:03"), Some(Duration::from_secs(3)));
        assert_eq!(duration("01:02:03.5"), Some(Duration::from_secs(3724)));
        assert_eq!(duration("00:00:03.0000000"), Some(Duration::from_secs(3)));
        let most = u64::MAX;
        for bad in
            ["3", "a:b:c", "1.5:00:00", "00:00:03.x", "00:00", "00:00:00:03", &format!("{most}:00:00"), &format!("00:{most}:00"), &format!("00:01:{most}")]
        {
            assert_eq!(duration(bad), None, "{bad}");
        }
    }

    /// Answers to requests sent at once come in any order: a shorter wait after a longer one
    /// does not let the next request go early, and no wait is longer than the most.
    #[test]
    fn the_longest_wait_holds() {
        let l = Limiter::default();
        let left = |l: &Limiter| l.until.lock().unwrap().unwrap().saturating_duration_since(Instant::now()).as_secs_f64();
        l.hold(Duration::from_secs(30));
        l.hold(Duration::from_secs(2));
        assert!((28.0..=30.0).contains(&left(&l)), "{}", left(&l));
        l.hold(Duration::from_secs(10_000));
        assert!((58.0..=60.0).contains(&left(&l)), "{}", left(&l));
    }

    #[test]
    fn a_page_is_read() {
        let p = read_page(&json!({"totalRecords": 7, "resultTruncated": "true", "$skipToken": "next", "data": [{"id": "/x"}]})).unwrap();
        assert_eq!((p.rows.len(), p.total, p.skip.as_deref(), p.truncated), (1, Some(7), Some("next"), true));
        assert!(read_page(&json!({"data": {"columns": [], "rows": []}})).is_none(), "the table form is not the one asked for");
    }
}
