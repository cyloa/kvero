//! What an answer of Azure Monitor that is not a result says, in the user's words
//! (PLAN-APPINSIGHTS sections 3 and 4): each case its own message, then the server's own text,
//! with what the query hides masked (`h"…"` strings, KQL's `redact`). A syntax error marks its
//! place in the query; a partial result's error becomes a warning after its rows.
//!
//! The token is never in any of it: the answer's headers are not read for a message, and the
//! request's are not at hand here.

use kvero_core::config::AzureTarget;
use kvero_core::driver::{DbError, SqlPosition, Stage};
use serde_json::Value;

/// The codes of an answer that refuses the token itself rather than the account (section 4):
/// none sent or a bad one (A1), and the ones Microsoft's page names. A new token is asked for
/// and the request sent once more.
const TOKEN_CODES: [&str; 5] =
    ["AuthorizationRequiredError", "InvalidTokenError", "AuthenticationFailed", "InvalidAuthenticationToken", "InvalidAuthenticationTokenAudience"];

/// The inner code of the result cap's partial error, and its name in the message (A1).
const RESULT_CAP_CODE: &str = "-2133196797";
const RESULT_CAP_NAME: &str = "E_QUERY_RESULT_SET_TOO_LARGE";

/// Whom and what a request was for, which the messages name.
pub(super) struct About<'a> {
    pub target: &'a AzureTarget,
    pub account: Option<&'a str>,
    /// The server-side timeout the request was sent with, in seconds.
    pub wait: u16,
    /// How the user signs the Azure CLI in again for the target's cloud
    /// ([`AzCli::sign_in`](crate::entra::AzCli::sign_in)).
    pub sign_in: String,
}

impl About<'_> {
    fn account(&self) -> &str {
        self.account.unwrap_or("the account the Azure CLI signs in as")
    }

    fn target(&self) -> String {
        format!("{} {}", self.target.label(), self.target.id())
    }
}

/// The query a failed request sent, for the error's place and for masking what it hides.
pub(super) struct Sent<'a> {
    /// The text that went to the server: a position is counted in it.
    pub query: &'a str,
    /// What the position is mapped into: the query, or the block a `getschema` query was made
    /// of, whose start it is.
    pub block: &'a str,
}

/// Whether an answer with `status` and `body` refuses the token: the request goes again with a
/// new one. A 401 always does; a 403 for one of [`TOKEN_CODES`].
pub(super) fn refuses_token(status: u16, body: Option<&Value>) -> bool {
    match status {
        401 => true,
        403 => code(body).is_some_and(|c| TOKEN_CODES.contains(&c)),
        _ => false,
    }
}

/// The error object's code.
fn code(body: Option<&Value>) -> Option<&str> {
    body?.get("error")?.get("code")?.as_str()
}

/// The error an answer of `status` (not 200 or 204) stands for. `body` is its JSON, if it had
/// any; `retry_after` its `Retry-After`; `sent` the query, for a request that sent one.
pub(super) fn failure(status: u16, body: Option<&Value>, retry_after: Option<&str>, about: &About<'_>, sent: Option<&Sent<'_>>) -> DbError {
    let error = body.and_then(|b| b.get("error"));
    let code = code(body).unwrap_or("");
    // The server's own words, masked where the query hides something.
    let said = |text: &str| -> String {
        match sent {
            Some(s) => kvero_core::kql::redact(s.block).mask_error(text),
            None => text.to_string(),
        }
    };
    let server = error.and_then(|e| e.get("message")).and_then(Value::as_str).map(said);
    let with_server = |mine: String| match &server {
        Some(m) if !m.is_empty() => format!("{mine} Azure Monitor said: {m}"),
        _ => mine,
    };
    match (status, code) {
        (400, _) => {
            if let Some(e) = error.and_then(innermost).filter(|e| e.code.is_some()) {
                let kql = e.code.unwrap_or_default();
                let message = e.message.map(said).unwrap_or_default();
                let syntax = kql.starts_with("SYN");
                let what = if syntax {
                    "Syntax error"
                } else if kql.starts_with("SEM") {
                    "Semantic error"
                } else {
                    "The query was refused"
                };
                let mut err = DbError::new(Stage::Query, format!("{what}: {message}")).with_kql_code(kql);
                if let (Some(sent), Some(line), Some(pos)) = (sent, e.line, e.pos)
                    && let Some(at) = offset(sent.query, line, pos)
                {
                    err = err.with_position(SqlPosition::Offset(at.min(sent.block.len())));
                }
                return err;
            }
            DbError::new(Stage::Query, with_server("Azure Monitor refused the request.".to_string()))
        }
        (401 | 403, _) if refuses_token(status, body) => DbError::new(
            Stage::Query,
            with_server(format!(
                "Azure Monitor did not accept the sign-in token for {}, also after a new one was asked for; sign in again with {}.",
                about.account(),
                about.sign_in
            )),
        ),
        (403, _) => {
            let role = match about.target {
                AzureTarget::Workspace(_) => "Log Analytics Reader on the workspace",
                AzureTarget::App(_) => "Reader on the App Insights resource",
            };
            DbError::new(
                Stage::Query,
                with_server(format!(
                    "{} may not read {}: it needs the role {role}. A role given just now can take up to an hour to apply.",
                    about.account(),
                    about.target()
                )),
            )
        }
        (404, "WorkspaceNotFoundError") => DbError::new(
            Stage::Query,
            format!(
                "There is no Log Analytics workspace {}, or {} cannot see it: check the profile's workspace (the Workspace ID on the workspace's Overview page).",
                about.target.id(),
                about.account()
            ),
        ),
        (404, "ApplicationNotFoundError") => DbError::new(
            Stage::Query,
            format!(
                "There is no App Insights resource with the app_id {}, or {} cannot see it: check the profile's app_id (the Application ID on the resource's API Access page).",
                about.target.id(),
                about.account()
            ),
        ),
        (404, _) => DbError::new(Stage::Query, with_server("The query API was not found there: check the profile's endpoint.".to_string())),
        (429, _) => {
            let wait = retry_after.and_then(|r| r.trim().parse::<u64>().ok());
            let when = wait.map_or("in a moment".to_string(), |s| format!("in {s} s"));
            DbError::new(
                Stage::Query,
                with_server(format!("Azure Monitor is limiting the requests of {} (200 in 30 s, 5 queries at once): try again {when}.", about.account())),
            )
        }
        (504, _) => DbError::new(
            Stage::Query,
            with_server(format!(
                "The query took longer than the server may work on it ({} s). The profile's `wait` raises that, up to 600 s; a shorter time range or a filter on time first makes the query faster.",
                about.wait
            )),
        ),
        _ => DbError::new(Stage::Query, with_server(format!("Azure Monitor answered with HTTP status {status}."))),
    }
}

/// The innermost error of an error object, where a syntax or semantic error keeps its code,
/// message and place.
struct Inner<'a> {
    code: Option<&'a str>,
    message: Option<&'a str>,
    line: Option<u64>,
    pos: Option<u64>,
}

fn innermost(e: &Value) -> Option<Inner<'_>> {
    let mut at = e;
    while let Some(next) = at.get("innererror").filter(|n| n.is_object()) {
        at = next;
    }
    let code = at.get("code").and_then(Value::as_str);
    // Only KQL's own codes (`SYN0002`, `SEM0100`): an outer code such as `BadArgumentError`
    // says nothing more than the status.
    let code = code.filter(|c| kvero_core::driver::KqlCode::parse(c).is_some());
    let number = |k: &str| at.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())));
    Some(Inner { code, message: at.get("message").and_then(Value::as_str), line: number("line"), pos: number("pos") })
}

/// The byte offset in `text` of 1-based `line` and `pos`, where `pos` counts UTF-16 code units
/// as Azure does (A1: an emoji counts two). A position past its line's end is the line's end.
pub(super) fn offset(text: &str, line: u64, pos: u64) -> Option<usize> {
    let mut start = 0;
    for _ in 1..line {
        start += text[start..].find('\n')? + 1;
    }
    let line_text = &text[start..text[start..].find('\n').map_or(text.len(), |e| start + e)];
    let want = pos.saturating_sub(1);
    let mut units = 0u64;
    for (i, c) in line_text.char_indices() {
        if units >= want {
            return Some(start + i);
        }
        units += c.len_utf16() as u64;
    }
    Some(start + line_text.len())
}

/// The warning a partial result ends with: its rows came, but not all of them. The result cap
/// says that Azure cut it and how to ask for less.
pub(super) fn partial_warning(error: &Value, block: &str) -> String {
    let details = error.get("details").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let inner: Vec<(&str, &str)> = details
        .iter()
        .chain(std::iter::once(error))
        .filter_map(|d| {
            let mut at = d;
            while let Some(next) = at.get("innererror").filter(|n| n.is_object()) {
                at = next;
            }
            Some((at.get("code").and_then(Value::as_str).unwrap_or(""), at.get("message").and_then(Value::as_str)?))
        })
        .collect();
    if let Some((_, message)) = inner.iter().find(|(c, m)| *c == RESULT_CAP_CODE || m.contains(RESULT_CAP_NAME)) {
        let limit = if message.contains("bytes") { "64 MB of data" } else { "500,000 rows" };
        return format!(
            "Azure cut the result at its limit of {limit}: these are not all the rows. Ask for less: project the columns needed, summarize, or a shorter time range."
        );
    }
    let said = inner.first().map(|(_, m)| kvero_core::kql::redact(block).mask_error(m));
    match said {
        Some(m) => format!("The result may be incomplete: Azure Monitor reported an error while it answered: {m}"),
        None => "The result may be incomplete: Azure Monitor reported an error while it answered.".to_string(),
    }
}
