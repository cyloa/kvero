//! The Azure Monitor Logs driver (PLAN-APPINSIGHTS sections 3 and 4): KQL queries over HTTPS
//! against the query API of an App Insights resource or a Log Analytics workspace, signed in
//! with a token from the Azure CLI.
//!
//! - **No login.** Connecting gets the token for the target's resource first, then opens the
//!   HTTPS connection (directly, through the proxy of `HTTPS_PROXY` as the engine was given it,
//!   or through the profile's SSH hosts). The connection test proves the target with a
//!   `print 1`. The token goes only to the query API's own hosts, or to this computer for the
//!   tests' fake server: an `endpoint` that names another host is refused before the token is
//!   asked for ([`kvero_core::config::endpoint_problem`]), and so is this computer's behind an
//!   SSH host, whose own it is there.
//! - **A run is one request**: the block, and the time range the run was given
//!   ([`Driver::set_timespan`]), with the server-side timeout and the wish for the
//!   render and the statistics. The token goes with every request and is renewed before it runs
//!   out; one the server refuses for being the token it is gets replaced, and the request goes
//!   once more ([`errors::refuses_token`]). A token `az` hands out again after it was refused is
//!   never sent a second time, and neither is the new token when the server refuses that too.
//! - **The answer is read whole as it arrives** (the HTTP client's [`Body`]) and counted against
//!   the result's memory budget while it is held; a worker thread parses it ([`parse`]) and
//!   hands chunks to the core thread, which hands them to the sink when it wants them. Each
//!   table is a result set of its own; the render goes to the first, the statistics to all.
//! - **Every answer is read up to a size**: as it arrives, up to [`ANSWER_LIMIT`] or the
//!   memory budget, whichever is less; counted decompressed, a result up to what the
//!   memory budget leaves beside the buffer, an error and a `getschema` answer up to
//!   [`ERROR_LIMIT`], the metadata up to [`METADATA_LIMIT`] and on a worker thread. A gzipped
//!   answer of a few kilobytes can inflate to gigabytes, and the core thread must neither
//!   build nor wait for that.
//! - **Cancel drops the request**, or the parse: there is no cancel call. The connection a
//!   dropped request used is closed with it.
//! - **No transactions, no session state.** Each request stands alone, so the session is never
//!   "lost": a connection the server closed is opened again by the next request, and nothing of
//!   the session went with it.

mod errors;
pub(crate) mod graph;
mod parse;
mod schema;
// The targets the account can read, for the connection form's "Find…".
mod targets;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use kvero_core::config::{AzureTarget, Connection};
use kvero_core::driver::{AbsoluteRange, Column, ColumnKind, DbError, Engine, Message, QueryStats, RunNote, Stage, TimeRange};
use kvero_core::result::chart::Render;
use serde_json::{Value, json};

use self::errors::{About, Sent};
use self::parse::Part;
use self::parse::size;
use self::schema::Metadata;
pub(crate) use self::targets::find as find_targets;
pub use self::targets::{AzureResource, AzureResources};
use crate::cancel::Flag;
use crate::delivery::deliver;
use crate::driver::{Driver, Shell, Tally};
use crate::entra::{Entra, Resource, Token, TokenFor};
use crate::http::{Body, Client, Request, Response};
use crate::session::{self, ConnectCtx, SessionInfo, SessionLimits, TxState};

/// The query a connection test proves the target with.
const PROBE: &str = "print 1";

/// The most of an answer read as it arrives, compressed or not: Azure caps a result at 64 MB
/// before compression (A1), so a larger answer is not one of the query API's. A memory budget
/// below it is the limit instead ([`answer_limit`]).
const ANSWER_LIMIT: usize = 64 * 1024 * 1024;

/// The time range a check's `getschema` is sent with: the last minute before it is sent. The
/// columns of a query the check lets through do not depend on the rows, so the range changes
/// no answer; it bounds what the server reads where they would after all (a saved function
/// the text calls can unpack values into columns, PLAN-APPINSIGHTS section 9) and what a check
/// costs on tables billed by the data scanned, and it is the fixed form runs are sent with.
const CHECK_WINDOW: Duration = Duration::from_secs(60);

/// The most of an error answer or a `getschema` answer read, decompressed: Azure's errors are a
/// few kilobytes, and a query's columns as `getschema` lists them take about 100 bytes each.
const ERROR_LIMIT: u64 = 1024 * 1024;

/// The most of the metadata read, decompressed: the largest workspace A1 read sent 1.87 MB for
/// 695 tables.
const METADATA_LIMIT: u64 = 32 * 1024 * 1024;

/// How long a failed read of the metadata stands for the tree's and `describe`'s next asks,
/// unless the answer's `Retry-After` says longer. Expanding a group or a table, a completion
/// that wants columns and `describe` each ask for it: while Azure throttles (429) or fails,
/// each would fetch the whole metadata again (1.87 MB for A1's workspace), a `union *` over
/// its tables once per table. F5 ([`Catalog::schemas`](crate::catalog::Catalog::schemas)) and
/// a new session ask again at once.
const METADATA_RETRY: Duration = Duration::from_secs(30);

/// The most of a compressed query answer read, decompressed, as a ceiling against gzip bombs:
/// Azure's query cap is 64 MB of data, so 128 MB covers any valid JSON answer (including during
/// streaming export, pin, and `--exec` when `memory_budget_mb` is smaller), while `GridSink`
/// enforces `memory_budget_mb` on rows held in memory.
const DECOMPRESS_LIMIT: u64 = 128 * 1024 * 1024;

/// Maximum `Retry-After` backoff accepted from a `/metadata` error response: prevents an
/// unbounded header from overflowing `Instant` or locking out metadata indefinitely.
const MAX_METADATA_RETRY: Duration = Duration::from_secs(600);

/// Client-side timeouts for non-cancellable requests (`probe`, `metadata`, `usage`, `check`).
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const SCHEMA_TIMEOUT: Duration = Duration::from_secs(60);

/// The most of the `Usage` answer read, decompressed: a row per table that received data, about
/// 100 bytes each, so even a workspace whose 695 tables all had data sends far less. It is read
/// on the core thread, so it is kept small.
const USAGE_LIMIT: u64 = 1024 * 1024;

/// A session with an Azure Monitor Logs target.
pub struct AzureLogsSession {
    /// Boxed: the connection with its TLS state is large, and the session is a variant of the
    /// driver sessions' enum.
    client: Box<Client>,
    target: AzureTarget,
    /// Where the token of every request comes from.
    entra: Entra,
    /// The token the requests need: for the target's resource, with the profile's tenant and
    /// account.
    want: TokenFor,
    /// The token the last request went with: whom the session is signed in as.
    token: Token,
    /// The server-side timeout, in seconds (the profile's `wait`).
    wait: u16,
    /// The fixed time range the next runs are sent with; `None` sends none ("set in query").
    timespan: Option<AbsoluteRange>,
    /// The memory a result may take (the setting `memory_budget_mb`): an answer is read up to
    /// what it leaves beside the answer's buffer.
    budget: u64,
    /// Set by the cancel, which drops the request or the parse under way.
    cancel: Arc<Flag>,
    /// The cancel handle, and whether the session was given up (the next run connects again).
    /// Each request stands alone and the client opens a new connection when the server closed
    /// one, so the session is alive until it is given up, and nothing else says it is gone.
    /// Saying otherwise would make the engine drop it and tell of a lost session's temporary
    /// tables and settings, which this one never has.
    shell: Shell,
    /// The metadata, for the schema tree ([`schema`]).
    metadata: MetadataCache,
    /// A workspace's `Usage`, read with the metadata.
    usage: UsageCache,
}

/// The target's metadata as the session has it.
enum MetadataCache {
    /// Not read since the session started or the tree was loaded from its top.
    Unread,
    Read(Metadata),
    /// The last read failed: with what, and until when that answer stands ([`METADATA_RETRY`]).
    /// Boxed, as the session is a variant of the driver sessions' enum.
    Failed {
        error: Box<DbError>,
        until: Instant,
    },
}

/// A workspace's `Usage` as the session has it: the bytes each table received in the last 30
/// days.
enum UsageCache {
    /// Not asked since the metadata was read.
    NotAsked,
    /// Asked, and the query failed: the tree says so.
    Unknown,
    Read(HashMap<String, u64>),
}

/// Connects: the token, then the HTTPS connection (reporting each stage to `progress`), and for
/// a connection test a query that proves the target.
pub(crate) async fn connect(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<AzureLogsSession, DbError> {
    // A target by a GUID, and an endpoint the token may go to: a connection that reached the
    // engine without the profile's check does not get a token either.
    ctx.check(conn)?;
    let target = conn.azure_target().expect("the check names a target");
    let want = TokenFor::of(conn, Resource::azure_monitor(target.kind(), conn.cloud));
    let token = ctx.entra.token(&want, ctx.purpose.fresh_token()).await?;
    progress(Stage::Token);
    let route = session::route(ctx, conn).await?;
    let mut client = Client::new(&target.base_url(conn.cloud, conn.endpoint.as_deref()), route, conn.tls_ca.as_deref(), &ctx.proxy)?;
    client.connect(progress).await?;
    let cancel = Arc::new(Flag::default());
    let shell = Shell::local(cancel.handle(|| {}));
    let mut s = AzureLogsSession {
        client: Box::new(client),
        target,
        entra: ctx.entra.clone(),
        want,
        token,
        wait: conn.wait(),
        timespan: None,
        budget: ctx.limits.memory_budget,
        cancel,
        shell,
        metadata: MetadataCache::Unread,
        usage: UsageCache::NotAsked,
    };
    if ctx.purpose.is_test() {
        s.probe().await?;
        progress(Stage::Query);
    }
    Ok(s)
}

/// What a request asks for.
enum Ask<'b> {
    /// A query: the JSON body.
    Query(&'b Bytes),
    /// The target's metadata (`GET …/metadata`).
    Metadata,
}

/// The body of a query request: the text, and the time range unless there is none.
fn query_body(query: &str, timespan: Option<AbsoluteRange>) -> Bytes {
    let body = match timespan {
        Some(r) => json!({ "query": query, "timespan": r.iso() }),
        None => json!({ "query": query }),
    };
    Bytes::from(body.to_string())
}

/// Why an answer's body was not read as JSON.
#[derive(Debug)]
enum Unread {
    /// It is larger than the limit it was read with, once decompressed.
    TooLarge,
    /// It is not JSON.
    NotJson,
}

/// An answer's body as JSON, read up to `limit` bytes decompressed.
fn json_of(body: &Body, limit: u64) -> Result<Value, Unread> {
    let mut reader = body.reader(limit);
    let v = serde_json::from_reader(&mut reader);
    v.map_err(|_| if reader.too_large() { Unread::TooLarge } else { Unread::NotJson })
}

/// [`json_of`] for an answer that has to be read: the error at `stage` says why `what` (the
/// answer, as the message names it) was not.
fn json_within(body: &Body, limit: u64, stage: Stage, what: &str) -> Result<Value, DbError> {
    json_of(body, limit).map_err(|why| match why {
        Unread::TooLarge => DbError::new(
            stage,
            format!("{what} is larger than {} once decompressed, far more than Azure Monitor sends for it, so it was not read", size(limit)),
        ),
        Unread::NotJson => DbError::new(stage, format!("{what} could not be read")),
    })
}

/// Whether `response` refuses the token itself ([`errors::refuses_token`]). Only a 401 or 403
/// is read for its code: a result can be 64 MB.
fn refuses_token(response: &Response) -> bool {
    matches!(response.status, 401 | 403) && errors::refuses_token(response.status, json_of(&response.body, ERROR_LIMIT).ok().as_ref())
}

/// The error an answer that is not a result stands for (see [`errors::failure`]), its error
/// text read up to [`ERROR_LIMIT`]: one larger is not read, and the message says so.
fn failure_of(response: &Response, about: &About<'_>, sent: Option<&Sent<'_>>) -> DbError {
    let body = json_of(&response.body, ERROR_LIMIT);
    let mut e = errors::failure(response.status, body.as_ref().ok(), response.header("retry-after"), about, sent);
    if matches!(body, Err(Unread::TooLarge)) {
        e.message.push_str(&format!(" Its error text is larger than {} once decompressed, so it was not read.", size(ERROR_LIMIT)));
    }
    e
}

/// The metadata in `body`, read up to `limit` bytes decompressed: on a worker thread, as
/// reading the metadata of a large workspace takes a while.
fn read_metadata(body: &Body, limit: u64) -> Result<Metadata, DbError> {
    json_within(body, limit, Stage::Schema, "the metadata Azure Monitor sent").map(|v| Metadata::read(&v))
}

impl AzureLogsSession {
    fn about(&self) -> About<'_> {
        About {
            target: &self.target,
            account: self.token.account().or(self.want.account.as_deref()),
            wait: self.wait,
            sign_in: self.entra.cli.sign_in(self.want.resource, self.want.tenant.as_deref()),
        }
    }

    /// The request for `ask` with `token`.
    fn request<'t>(&self, ask: &Ask<'_>, token: &'t kvero_core::secrets::Secret) -> Request<'t> {
        let limit = self.answer_limit();
        let request = match ask {
            Ask::Query(body) => {
                Request::post_json("/query", (*body).clone(), limit).header("Prefer", format!("wait={},include-render=true,include-statistics=true", self.wait))
            }
            Ask::Metadata => Request::get("/metadata", limit),
        };
        request.bearer(token)
    }

    /// The most of an answer read as it arrives: [`ANSWER_LIMIT`], or the memory budget when
    /// that is smaller, as the buffer counts against it while the answer is parsed.
    fn answer_limit(&self) -> usize {
        answer_limit(self.budget)
    }

    /// Sends `ask` with the token for the target (renewed before it runs out). An answer that
    /// refuses the token itself gets a new one, and the request goes once more with it; a token
    /// `az` hands out again after it was refused is not sent again, and the refusal stands. A
    /// new token refused in its turn is not kept either: the next request does not send it.
    async fn ask(&mut self, ask: Ask<'_>) -> Result<Response, DbError> {
        self.token = self.entra.token(&self.want, false).await?;
        let request = self.request(&ask, &self.token.secret);
        let response = self.client.send(&request).await.map_err(|e| too_large(e, self.answer_limit()))?;
        if !refuses_token(&response) {
            return Ok(response);
        }
        let refused = self.token.secret.clone();
        let Some(token) = self.entra.refused(&self.want, &refused).await? else { return Ok(response) };
        self.token = token;
        let request = self.request(&ask, &self.token.secret);
        let response = self.client.send(&request).await.map_err(|e| too_large(e, self.answer_limit()))?;
        if refuses_token(&response) {
            self.entra.refuse(&self.want, &self.token.secret);
        }
        Ok(response)
    }

    /// [`AzureLogsSession::ask`] for a request that is not a run, which no cancel ends: its
    /// answer has to come within `limit`, or the error at `stage` says that Azure Monitor did
    /// not `what` in time.
    async fn ask_within(&mut self, ask: Ask<'_>, limit: Duration, stage: Stage, what: &str) -> Result<Response, DbError> {
        match tokio::time::timeout(limit, self.ask(ask)).await {
            Ok(answer) => answer,
            Err(_) => Err(DbError::new(stage, format!("Azure Monitor did not {what} within {} s", limit.as_secs()))),
        }
    }

    /// The error an answer that is not a result stands for (see [`failure_of`]).
    fn failure(&self, response: &Response, sent: Option<&Sent<'_>>) -> DbError {
        failure_of(response, &self.about(), sent)
    }

    /// The connection test's query: proves the token and the target.
    async fn probe(&mut self) -> Result<(), DbError> {
        let body = query_body(PROBE, None);
        let response = self.ask_within(Ask::Query(&body), PROBE_TIMEOUT, Stage::Query, "answer the connection test").await?;
        match response.status {
            200 | 204 => Ok(()),
            _ => Err(self.failure(&response, Some(&Sent { query: PROBE, block: PROBE }))),
        }
    }

    /// The metadata, read now unless it is kept. A read that failed stands for a while
    /// ([`METADATA_RETRY`], or the answer's `Retry-After` when longer, capped at
    /// [`MAX_METADATA_RETRY`]): every ask meanwhile gets its error without a request.
    async fn metadata(&mut self) -> Result<&Metadata, DbError> {
        match &self.metadata {
            MetadataCache::Read(_) => {}
            MetadataCache::Failed { error, until } if let Some(left) = until.checked_duration_since(Instant::now()) => {
                let mut e = DbError::clone(error);
                e.message.push_str(&format!(" The metadata is asked for again in {} s, or at once with F5.", left.as_secs().max(1)));
                return Err(e);
            }
            MetadataCache::Unread | MetadataCache::Failed { .. } => match self.fetch_metadata().await {
                Ok(m) => self.metadata = MetadataCache::Read(m),
                Err((e, retry_after)) => {
                    let wait = METADATA_RETRY.max(retry_after.min(MAX_METADATA_RETRY));
                    let until = Instant::now().checked_add(wait).unwrap_or_else(Instant::now);
                    self.metadata = MetadataCache::Failed { error: Box::new(e.clone()), until };
                    return Err(e);
                }
            },
        }
        let MetadataCache::Read(m) = &self.metadata else { unreachable!("the metadata was just read") };
        Ok(m)
    }

    /// Fetches and reads the metadata; a failure comes with how long the server asked to wait
    /// before the next request (its `Retry-After` in seconds, capped at [`MAX_METADATA_RETRY`];
    /// zero when it said nothing).
    async fn fetch_metadata(&mut self) -> Result<Metadata, (DbError, Duration)> {
        let response = self.ask_within(Ask::Metadata, SCHEMA_TIMEOUT, Stage::Schema, "return metadata").await.map_err(|e| (e, Duration::ZERO))?;
        if response.status != 200 {
            let retry_after = response
                .header("retry-after")
                .and_then(|r| r.trim().parse::<u64>().ok())
                .map_or(Duration::ZERO, |s| Duration::from_secs(s).min(MAX_METADATA_RETRY));
            return Err((self.failure(&response, None), retry_after));
        }
        let body = response.body;
        let read = tokio::task::spawn_blocking(move || read_metadata(&body, METADATA_LIMIT)).await;
        read.map_err(|e| DbError::new(Stage::Schema, format!("reading the metadata failed: {e}"))).and_then(|r| r).map_err(|e| (e, Duration::ZERO))
    }

    /// The bytes per table the workspace's `Usage` table counts for the last 30 days, read now
    /// unless it is kept. `None` when it could not be read: the tree says so and lists the
    /// tables all the same, so a failure here fails nothing else.
    async fn usage(&mut self) -> Option<&HashMap<String, u64>> {
        if matches!(self.usage, UsageCache::NotAsked) {
            let body = query_body(schema::USAGE, None);
            // Why it failed is not shown: the tree only says that it did.
            self.usage = match self.ask_within(Ask::Query(&body), SCHEMA_TIMEOUT, Stage::Schema, "answer the Usage query").await {
                Ok(r) if r.status == 200 => {
                    json_of(&r.body, USAGE_LIMIT).ok().and_then(|v| schema::read_usage(&v)).map_or(UsageCache::Unknown, UsageCache::Read)
                }
                // No rows at all: no table received data.
                Ok(r) if r.status == 204 => UsageCache::Read(HashMap::new()),
                _ => UsageCache::Unknown,
            };
        }
        match &self.usage {
            UsageCache::Read(usage) => Some(usage),
            UsageCache::NotAsked | UsageCache::Unknown => None,
        }
    }

    /// Hands the parts of an answer to `out` as the worker parses them, and what follows the
    /// rows (the render, the statistics, a partial result's warning) once they are all there.
    /// The answer is read up to `limit` bytes decompressed.
    async fn read(&self, body: Body, limit: u64, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        let mut rx = parse::spawn(body, limit).map_err(|e| DbError::new(Stage::Driver, format!("the answer could not be read: {e}")))?;
        let (mut render, mut stats, mut partial) = (None, None, None);
        loop {
            let part = tokio::select! {
                p = rx.recv() => p,
                () = self.cancel.wait() => {
                    out.cancelled();
                    return Ok(());
                }
            };
            match part {
                None => break,
                Some(Err(why)) => return Err(DbError::new(Stage::Query, format!("The answer of Azure Monitor could not be read: {why}."))),
                Some(Ok(Part::Columns(columns))) => out.columns(&columns),
                Some(Ok(Part::Rows(chunk))) => {
                    // A result the sink stopped (the memory budget) or the user gave up while
                    // paused: the rest of the answer is dropped with the worker.
                    if !deliver(chunk, out).await {
                        out.cancelled();
                        return Ok(());
                    }
                }
                Some(Ok(Part::Render(v))) => render = Some(v),
                Some(Ok(Part::Statistics(v))) => stats = Some(v),
                Some(Ok(Part::Error(v))) => partial = Some(v),
            }
        }
        if let Some(r) = render.as_ref().and_then(Render::from_json) {
            out.note(RunNote::Render(Arc::new(r)));
        }
        if let Some(s) = stats.as_ref().and_then(QueryStats::from_json) {
            out.note(RunNote::Statistics(s));
        }
        if let Some(e) = partial.filter(|e| !e.is_null()) {
            out.incomplete(Message::warning(errors::partial_warning(&e, sql)));
        }
        Ok(())
    }
}

/// The most of an answer read as it arrives with the memory budget `budget`:
/// [`ANSWER_LIMIT`], or the budget when that is smaller.
fn answer_limit(budget: u64) -> usize {
    ANSWER_LIMIT.min(usize::try_from(budget).unwrap_or(usize::MAX))
}

/// The client's error for an answer past `limit` ([`answer_limit`]), in this API's words: past
/// what Azure Monitor sends, or past what the memory budget allows when that is less.
fn too_large(e: DbError, limit: usize) -> DbError {
    // The only error the client gives at the query stage is for an answer too large.
    if e.stage != Stage::Query {
        return e;
    }
    let why = match limit < ANSWER_LIMIT {
        true => "more than the result's memory budget (memory_budget_mb) leaves room for",
        false => "more than Azure Monitor sends for one result",
    };
    DbError::new(
        Stage::Query,
        format!(
            "The answer is larger than {} as it arrived, {why}, so it was not read. Ask for less: project the columns needed, summarize, or a shorter time range.",
            size(limit as u64)
        ),
    )
}

impl Driver for AzureLogsSession {
    const ENGINE: Engine = Engine::AzureLogs;

    /// A local shell: a cancel drops the request or the parse in this process, which always
    /// answers.
    fn shell(&self) -> &Shell {
        &self.shell
    }

    fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        self.cancel.reset();
        let body = query_body(sql, self.timespan);
        let cancel = self.cancel.clone();
        let response = tokio::select! {
            r = self.ask(Ask::Query(&body)) => r?,
            () = cancel.wait() => {
                out.cancelled();
                return Ok(());
            }
        };
        match response.status {
            200 => {
                // The buffer counts against the result's memory budget until it is parsed.
                // Uncompressed bodies are already bounded by `answer_limit` and allocate no
                // extra memory to read; compressed bodies are bounded against gzip bombs by
                // `DECOMPRESS_LIMIT` (or `self.budget` if larger) while `GridSink` enforces
                // `memory_budget_mb` on rows kept in memory.
                let Response { body, .. } = response;
                out.note(RunNote::Holding(body.len() as u64));
                let limit = if body.is_compressed() { self.budget.max(DECOMPRESS_LIMIT) } else { body.len() as u64 };
                let r = self.read(body, limit, sql, out).await;
                out.note(RunNote::Holding(0));
                r
            }
            204 => {
                out.message(Message::info("Azure Monitor answered without a result: there is no data for this query."));
                Ok(())
            }
            _ => Err(self.failure(&response, Some(&Sent { query: sql, block: sql }))),
        }
    }

    /// The columns `sql` would give, from a `getschema` query (PLAN-APPINSIGHTS section 6,
    /// "Check"), which reads no data, over the last minute ([`CHECK_WINDOW`]). Its errors are
    /// those of the query, with their place.
    async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError> {
        let query = kvero_core::kql::getschema_query(sql).map_err(|r| DbError::new(Stage::Query, r.message()).at_prepare())?;
        let body = query_body(&query, TimeRange::Last(CHECK_WINDOW).absolute(SystemTime::now()));
        let response = self.ask_within(Ask::Query(&body), SCHEMA_TIMEOUT, Stage::Query, "answer getschema").await.map_err(DbError::at_prepare)?;
        if response.status != 200 {
            return Err(self.failure(&response, Some(&Sent { query: &query, block: sql })).at_prepare());
        }
        let v = json_within(&response.body, ERROR_LIMIT, Stage::Query, "the answer of Azure Monitor to getschema")?;
        // Nothing of an answer not in its form is shown: its values could be rows of a query
        // the text hid in front of the one checked.
        getschema_columns(&v).ok_or_else(|| {
            DbError::new(
                Stage::Query,
                "the answer of Azure Monitor to getschema was not in its form (one table of ColumnName, ColumnOrdinal, DataType and ColumnType); \
                 a text that holds more than one query gives more than one table",
            )
        })
    }

    fn transaction(&self) -> TxState {
        TxState::Idle
    }

    /// The target as the session's place, and whom the token signs in as.
    fn info(&self) -> SessionInfo {
        SessionInfo {
            database: Some(format!("{} {}", self.target.label(), self.target.id())),
            tls: true,
            signed_in: Some(self.token.signed_in()),
            ..SessionInfo::new(Engine::AzureLogs)
        }
    }

    /// The time range the next runs are sent with: the run's, fixed when it started (`None`:
    /// "set in query").
    fn set_timespan(&mut self, timespan: Option<AbsoluteRange>) {
        self.timespan = timespan;
    }

    async fn set_limits(&mut self, limits: SessionLimits) {
        self.budget = limits.memory_budget;
    }

    /// The answer is read whole before it is parsed, and its `PartialError` comes after all its
    /// tables.
    fn answers_whole(&self) -> bool {
        true
    }
}

/// The columns `getschema` answers with, in any order (A1's `q-schema.json`).
const GETSCHEMA_COLUMNS: [&str; 4] = ["ColumnName", "ColumnOrdinal", "DataType", "ColumnType"];

/// The columns a `getschema` answer lists: a row per column with its `ColumnName`,
/// `ColumnOrdinal` and `ColumnType`, put in their order. The answer has exactly one table, of
/// exactly the columns of [`GETSCHEMA_COLUMNS`], or it is not one: a text that hides a second
/// query in front of the one checked (`let p = T | project ColumnName=Url, ColumnType=Url;
/// p; print 1`) makes the server answer that query's rows first, and their values must not
/// come back as column names and types.
fn getschema_columns(v: &Value) -> Option<Vec<Column>> {
    let [table] = v.get("tables")?.as_array()?.as_slice() else { return None };
    let names: Vec<&str> = table.get("columns")?.as_array()?.iter().map(|c| c.get("name").and_then(Value::as_str)).collect::<Option<_>>()?;
    if names.len() != GETSCHEMA_COLUMNS.len() || !GETSCHEMA_COLUMNS.iter().all(|n| names.contains(n)) {
        return None;
    }
    let at = |n: &str| names.iter().position(|c| *c == n).expect("checked above");
    let (name, ordinal, ty) = (at("ColumnName"), at("ColumnOrdinal"), at("ColumnType"));
    let mut columns: Vec<(i64, Column)> = Vec::new();
    for row in table.get("rows")?.as_array()? {
        let row = row.as_array().filter(|r| r.len() == names.len())?;
        let order = row[ordinal].as_i64().or_else(|| row[ordinal].as_str()?.parse().ok())?;
        let (name, ty) = (row[name].as_str()?, row[ty].as_str()?);
        columns.push((order, Column::new(name, ty, ColumnKind::from_type_name(Engine::AzureLogs, ty))));
    }
    columns.sort_by_key(|(o, _)| *o);
    Some(columns.into_iter().map(|(_, c)| c).collect())
}
