//! One enum over the drivers ([`DriverSession`], which forwards to their [`Driver`] methods), and
//! what every driver needs to connect: the way to the server (an SSH tunnel stream or a plain TCP
//! connection), the user's secrets and the prompt bridge.
//!
//! PostgreSQL and SQL Server talk to [`open_transport`]'s stream directly; MySQL connects to a
//! loopback port of its own that pipes to that stream, as `mysql_async` cannot be given a stream
//! (see [`crate::mysql`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kvero_core::assist::shape::PlanStep;
use kvero_core::config::{self, Connection, DbAuth, JumpError, SshAuth as ConfigAuth};
use kvero_core::driver::{AbsoluteRange, Blocked, CancelHandle, Column, DbError, Engine, HostKeyFailure, Obstacle, Sink, Stage, Summary};
use kvero_core::schema::{ColumnInfo, SchemaPart, SchemaPath, SchemaRequest, TableDetails, TableInfo};
use kvero_core::secrets::{Lookup, Secret, SecretKey, Secrets};
use kvero_core::targets::{Place, Target};
use kvero_ssh::{Cause, Destination, HostKeyError, SshAuth, SshError, SshManager, SshProfile, Unreached, Via};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::azure_logs::AzureLogsSession;
use crate::catalog::{self, Catalog};
use crate::driver::{self, Driver, Rights, Work};
use crate::mssql::MssqlSession;
use crate::mysql::MysqlSession;
use crate::postgres::PgSession;
use crate::prompt::PromptHub;
use crate::sqlite::SqliteSession;

/// What the status bar shows about a connected session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub engine: Engine,
    /// The server's version as it reports it, e.g. `17.2`.
    pub server_version: Option<String>,
    /// The database the session works in.
    pub database: Option<String>,
    /// The schema the session looks unqualified names up in, where the server says and it may
    /// differ from the engine's default: PostgreSQL's after its `search_path`. `None` where the
    /// session does not say, or names none.
    pub schema: Option<String>,
    /// TLS is in use on the connection.
    pub tls: bool,
    /// The TLS is the outdated kind a SQL Server profile with `tls_legacy` allows (through
    /// OpenSSL), which the connection test points out.
    pub legacy_tls: bool,
    /// Whom an Entra ID login signed in as. The token's expiry is not here: an open session
    /// outlives it.
    pub signed_in: Option<SignedIn>,
}

impl SessionInfo {
    /// What a session of `engine` says before its driver adds what it knows: no version, place
    /// or sign-in, and no TLS.
    pub(crate) fn new(engine: Engine) -> SessionInfo {
        SessionInfo { engine, server_version: None, database: None, schema: None, tls: false, legacy_tls: false, signed_in: None }
    }
}

/// Whom an Entra ID login signed in as, as far as its token says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedIn {
    /// The account: a user's sign-in name, a service principal's application id.
    pub account: Option<String>,
    /// The tenant: its GUID.
    pub tenant: Option<String>,
}

impl std::fmt::Display for SignedIn {
    /// "ann@contoso.com (tenant …)", for messages and the connection test.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.account.as_deref().unwrap_or("an account the token does not name"))?;
        match &self.tenant {
            Some(t) => write!(f, " (tenant {t})"),
            None => Ok(()),
        }
    }
}

/// Whether a session has an open transaction, for the status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TxState {
    #[default]
    Idle,
    /// Inside `BEGIN … COMMIT`.
    Open,
    /// Inside a transaction that failed; only `ROLLBACK` helps (PostgreSQL).
    Failed,
}

/// A byte stream to a database server.
pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
pub(crate) type Transport = Box<dyn Stream>;

/// The limits of the settings that a session has to know itself. The settings can change while
/// it is open, so every job that runs a query of the user's hands it the current ones first
/// ([`DriverSession::set_limits`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLimits {
    /// How long the engine keeps a result paused (`None`: for good), for servers that would end
    /// a connection blocked that long themselves (MySQL's `net_write_timeout`).
    pub paused_timeout: Option<Duration>,
    /// The memory a result may take (the setting `memory_budget_mb`), for drivers that read an
    /// answer whole before its rows (Azure Monitor Logs): what it leaves is the most the answer
    /// may inflate to once decompressed.
    pub memory_budget: u64,
}

/// Everything a driver needs to connect.
#[derive(Clone)]
pub(crate) struct ConnectCtx {
    pub ssh: SshManager,
    pub ssh_profiles: Vec<config::SshProfile>,
    pub secrets: Arc<Secrets>,
    pub prompts: Arc<PromptHub>,
    /// What the connect is for: a tab, an MCP tab or a connection test.
    pub purpose: ConnectFor,
    /// The limits the session starts with; a later run hands it the current ones
    /// ([`DriverSession::set_limits`]).
    pub limits: SessionLimits,
    /// How Entra ID logins get their tokens: the tokens kept for the engine's connections, and
    /// the Azure CLI that gives new ones (the setting `[azure] cli`).
    pub entra: crate::entra::Entra,
    /// The proxy a direct HTTPS connection goes through (Azure Monitor Logs).
    pub proxy: Arc<crate::http::ProxyEnv>,
    /// The scripts of `connections.toml`, which connections and SSH profiles name in `before`.
    pub scripts: Vec<config::Script>,
    /// Their runs, shared by every connect of the engine.
    pub script_runs: Arc<crate::script::ScriptRuns>,
    /// Where the Azure view set a built connection's script, by connection id: it is let run
    /// there once for every database under it.
    pub script_scopes: Arc<std::collections::HashMap<String, kvero_core::config::azure::ScriptScope>>,
    /// What keeps the engine's requests to Azure Resource Graph within the account's quota,
    /// shared by "Find…" and the Azure view.
    pub graph: Arc<crate::azure_logs::graph::Limiter>,
    /// For a connection test, how the connection its form was opened from logs in and where it
    /// goes, as it is saved: what is kept for that goes with the test too, to the server the user
    /// typed in the form.
    pub saved_target: Option<(DbAuth, Target)>,
    /// An Azure Monitor Logs endpoint behind an SSH host may be `localhost`
    /// ([`EngineOptions::endpoint_behind_ssh`](crate::EngineOptions::endpoint_behind_ssh)).
    #[cfg(feature = "testing")]
    pub endpoint_behind_ssh: bool,
}

impl ConnectCtx {
    /// Whether a connect of `conn` may start at all ([`kvero_core::config::connect_check`]).
    pub fn check(&self, conn: &Connection) -> Result<(), DbError> {
        // A test's fake query API is behind the test's own SSH server: its endpoint is checked
        // as that of a profile without `ssh`.
        #[cfg(feature = "testing")]
        if self.endpoint_behind_ssh && conn.engine == Engine::AzureLogs {
            return kvero_core::config::connect_check(&Connection { ssh: None, ..conn.clone() });
        }
        kvero_core::config::connect_check(conn)
    }

    /// The connection id what the connect is given or asked for (a password, a pasted token, a
    /// TLS choice) is kept under, and looked up by: none for a connection test with a typed
    /// password, which is the test's alone, nor for a connection without an id.
    pub fn kept_id<'a>(&self, conn: &'a Connection) -> Option<&'a str> {
        (self.purpose.keeps_secrets() && !conn.id.is_empty()).then_some(conn.id.as_str())
    }
}

/// What a connect is for. The three are exclusive, and each changes what the connect keeps,
/// asks and proves.
#[derive(Clone, Default)]
pub(crate) enum ConnectFor {
    /// A query tab's session, or a session of a pin, an export, an upload or the schema's.
    #[default]
    Tab,
    /// An MCP tab's session: a script the user has not let run yet is refused, not asked about
    /// (PLAN-CONNECT-SCRIPT section 7), and so is the Azure CLI the settings name.
    Mcp,
    /// The connection form's test ([`Command::Test`](crate::Command::Test)). `saved` is the id
    /// the form's connection is saved under, which a script's trust is recorded for (`None` for
    /// one not saved yet, whose scripts are asked about each time). `password` is the one typed
    /// in the form, which the test logs in with first instead of the stored one.
    Test { saved: Option<String>, password: Option<Secret> },
}

impl ConnectFor {
    pub fn is_test(&self) -> bool {
        matches!(self, ConnectFor::Test { .. })
    }

    /// The password typed for a connection test.
    pub fn password(&self) -> Option<&Secret> {
        match self {
            ConnectFor::Test { password, .. } => password.as_ref(),
            _ => None,
        }
    }

    /// Whether what the connect is given or asked for is kept for the connection: not when a
    /// test brought a typed password, which is the test's alone, and so is one asked for when
    /// it is refused.
    pub fn keeps_secrets(&self) -> bool {
        self.password().is_none()
    }

    /// Whether an Entra login gets a fresh token, not a kept one: a test always asks the Azure
    /// CLI, so it shows whom `az` signs in as now.
    pub fn fresh_token(&self) -> bool {
        self.is_test()
    }

    /// Whether a script the user has not let run yet is asked about, and the Azure CLI the
    /// settings name: not for an MCP tab, which refuses them.
    pub fn asks_scripts(&self) -> bool {
        !matches!(self, ConnectFor::Mcp)
    }

    /// Whether the user is asked where something kept for a login was given for another server:
    /// not for an MCP tab, which refuses it.
    pub fn asks_moved(&self) -> bool {
        !matches!(self, ConnectFor::Mcp)
    }
}

/// Where a connection's traffic goes, kept by drivers that open a second stream later (cancel).
#[derive(Clone)]
pub(crate) enum Route {
    /// Through the SSH hosts of `profile`. `name` is the connection's, which the SSH questions
    /// on the way show for the database at the end of their chain.
    Ssh {
        manager: SshManager,
        profile: Box<SshProfile>,
        name: String,
    },
    Direct,
}

/// An open database session of any engine.
pub enum DriverSession {
    Postgres(PgSession),
    Mssql(MssqlSession),
    Mysql(MysqlSession),
    Sqlite(SqliteSession),
    AzureLogs(AzureLogsSession),
}

/// Calls the same [`Driver`] method on whichever driver the session is.
macro_rules! dispatch {
    ($session:expr, $s:ident => $call:expr) => {
        match $session {
            DriverSession::Postgres($s) => $call,
            DriverSession::Mssql($s) => $call,
            DriverSession::Mysql($s) => $call,
            DriverSession::Sqlite($s) => $call,
            DriverSession::AzureLogs($s) => $call,
        }
    };
}

impl DriverSession {
    /// Runs one batch; output arrives on `out` in order, ending with exactly one [`Sink::done`].
    /// How it ended, its error included: a cancel the server did not answer ends it as
    /// cancelled, with the session given up (see [`driver::counted`]).
    pub async fn run(&mut self, sql: &str, out: &mut dyn Sink) -> Summary {
        dispatch!(self, s => driver::counted(s, Work::Run(sql), out).await)
    }

    /// Runs one statement of the client's (see [`Driver::run_mcp`]); output and end as from
    /// [`DriverSession::run`].
    pub async fn run_mcp(&mut self, sql: &str, out: &mut dyn Sink) -> Summary {
        dispatch!(self, s => driver::counted(s, Work::Mcp(sql), out).await)
    }

    /// Runs the estimated plan of `stmt`, which the server has proven one statement (see
    /// [`Driver::explain`]); output and end as from [`DriverSession::run`]. Also the plan, read
    /// from that output and reduced to its allowed fields ([`driver::explained`]), or why there
    /// is none.
    pub async fn explain(&mut self, stmt: &str, out: &mut dyn Sink) -> (Summary, Result<Vec<PlanStep>, DbError>) {
        dispatch!(self, s => driver::explained(s, stmt, out).await)
    }

    /// Runs a statement of the engine's own and drops what it returns; a cancelled one is an
    /// error (see [`driver::quiet`]).
    pub async fn quiet(&mut self, sql: &str) -> Result<(), DbError> {
        dispatch!(self, s => driver::quiet(s, sql).await)
    }

    /// The rows of a query of the engine's own, as text, where the session is SQL Server's: what
    /// a watch asks (`runtime/query_watch.rs`).
    pub async fn texts(&mut self, sql: &str) -> Result<Vec<Vec<Option<String>>>, DbError> {
        match self {
            DriverSession::Mssql(s) => s.query_text(sql).await,
            _ => Err(DbError::new(Stage::Driver, "only SQL Server has a Query Store")),
        }
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        dispatch!(self, s => s.cancel_handle())
    }

    /// Copies rows into a table with `sql`, `COPY … FROM STDIN` (see [`Driver::copy_in`]);
    /// output and end as from [`DriverSession::run`].
    pub async fn copy_in(&mut self, sql: &str, copy: &mut driver::CopyIn<'_>, out: &mut dyn Sink) -> Summary {
        dispatch!(self, s => driver::copied(s, sql, copy, out).await)
    }

    /// Loads rows into `table` with SQL Server's bulk load (see [`Driver::load_in`]); output and
    /// end as from [`DriverSession::run`].
    pub async fn load_in(&mut self, table: &str, load: &mut driver::LoadIn<'_>, out: &mut dyn Sink) -> Summary {
        dispatch!(self, s => driver::loaded(s, table, load, out).await)
    }

    /// Loads one level of the schema tree (see [`catalog::answer`]).
    pub async fn schema(&mut self, what: &SchemaRequest) -> Result<SchemaPart, DbError> {
        dispatch!(self, s => catalog::answer(s, what).await)
    }

    /// The schemas of the session's database; in MySQL, its databases.
    pub async fn schemas(&mut self) -> Result<Vec<String>, DbError> {
        dispatch!(self, s => s.schemas(None).await)
    }

    /// The tables and views at `path`.
    pub async fn tables(&mut self, path: &SchemaPath) -> Result<Vec<TableInfo>, DbError> {
        dispatch!(self, s => s.tables(&s.place(path)).await)
    }

    /// The columns of `table` at `path`.
    pub async fn columns(&mut self, path: &SchemaPath, table: &str) -> Result<Vec<ColumnInfo>, DbError> {
        dispatch!(self, s => s.columns(&s.place(path), table).await)
    }

    /// A table's details for `describe`, with `extra` the code around it (see
    /// [`catalog::details`]).
    pub async fn details(&mut self, path: &SchemaPath, table: &str, extra: bool) -> Result<TableDetails, DbError> {
        dispatch!(self, s => catalog::details(s, path, table, extra).await)
    }

    /// The server kind (see [`Driver::ENGINE`]).
    pub fn engine(&self) -> Engine {
        fn of<D: Driver>(_: &D) -> Engine {
            D::ENGINE
        }
        dispatch!(self, s => of(s))
    }

    /// False once the connection to the server is known to be gone; the next run reconnects.
    pub fn is_alive(&self) -> bool {
        dispatch!(self, s => s.is_alive())
    }

    pub fn info(&self) -> SessionInfo {
        dispatch!(self, s => s.info())
    }

    /// The transaction state after the last run.
    pub fn transaction(&self) -> TxState {
        dispatch!(self, s => s.transaction())
    }

    /// The result columns of `sql`, prepared and never run (see [`Driver::check`]).
    pub async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError> {
        dispatch!(self, s => s.check(sql).await)
    }

    /// Lets the server confirm that `sql` is one statement (see [`Driver::prove_single`]).
    pub async fn prove_single(&mut self, sql: &str) -> Result<(), DbError> {
        dispatch!(self, s => s.prove_single(sql).await)
    }

    /// What the schema says of a result's `columns` where their metadata does not (see
    /// [`Driver::schema_of`]).
    pub async fn schema_of(&mut self, columns: &[Column]) -> Result<Vec<kvero_core::driver::FromSchema>, DbError> {
        dispatch!(self, s => s.schema_of(columns).await)
    }

    /// What only this session can say of a result's `columns` from it: what its own open
    /// transaction made (see [`Driver::schema_in_transaction`]).
    pub async fn schema_in_transaction(&mut self, columns: &[Column]) -> Result<Vec<kvero_core::driver::FromSchema>, DbError> {
        dispatch!(self, s => s.schema_in_transaction(columns).await)
    }

    /// For a session that runs the client's SQL: what its login can do now (see
    /// [`Driver::rights`]).
    pub async fn rights(&mut self, within: Duration) -> Result<Rights, DbError> {
        dispatch!(self, s => s.rights(within).await)
    }

    /// The statements around a statement of the client's (see [`Driver::read_only_tx`]).
    pub fn read_only_tx(&self) -> Option<(&'static str, &'static str)> {
        dispatch!(self, s => s.read_only_tx())
    }

    /// Runs `work` in the transaction a statement of the client's runs in (see
    /// [`Driver::read_only_tx`]), where the session itself is not read-only. A BEGIN that failed,
    /// or was cancelled, fails `work` unrun: it must not run outside the transaction. The
    /// transaction is ended after `work`, also after a BEGIN that failed, which may have opened
    /// it all the same; a session whose transaction could not be ended is given up, as nobody
    /// knows its state. A session that is gone by then (given up for a cancel its server did not
    /// answer) is sent nothing more.
    pub async fn read_only<T>(&mut self, work: impl AsyncFnOnce(&mut DriverSession) -> Result<T, DbError>) -> Result<T, DbError> {
        let Some((begin, end)) = self.read_only_tx() else { return work(self).await };
        let r = match self.quiet(begin).await {
            Ok(()) => work(self).await,
            Err(e) => Err(e),
        };
        if !self.is_alive() || self.quiet(end).await.is_err() {
            self.give_up();
        }
        r
    }

    /// Gives the session up, so the next run connects again: its state is not known.
    pub fn give_up(&mut self) {
        dispatch!(self, s => s.give_up())
    }

    /// The fixed time range the session's next runs are sent with, where the engine has one
    /// (see [`Driver::set_timespan`]).
    pub fn set_timespan(&mut self, timespan: Option<AbsoluteRange>) {
        dispatch!(self, s => s.set_timespan(timespan))
    }

    /// The limits the session's next runs keep to (see [`Driver::set_limits`]).
    pub async fn set_limits(&mut self, limits: SessionLimits) {
        dispatch!(self, s => s.set_limits(limits).await)
    }

    /// Whether a batch's answer says only at its end whether it is complete, and costs nothing
    /// more to read on to there (see [`Driver::answers_whole`]).
    pub fn answers_whole(&self) -> bool {
        dispatch!(self, s => s.answers_whole())
    }

    /// Short server-side waits for the schema session, which also prepares the client's
    /// `check_sql`: preparing takes locks, and must not hang behind an `ALTER` on prod or hold up
    /// completion (PLAN-MCP section 3). A server that refuses one keeps its own.
    pub async fn limit_waits(&mut self) {
        let statements = dispatch!(self, s => s.wait_limits());
        for sql in statements {
            let _ = self.quiet(sql).await;
        }
    }
}

/// Opens a session for `conn`, calling `progress` with each stage that passed (for the staged
/// connection test): the scripts before connecting, SSH authentication, the channel or TCP
/// connection, TLS, the login. A connect that fails where an allow list stops it runs the
/// scripts concerned again and tries once more ([`crate::script::retry`]).
pub(crate) async fn connect(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<DriverSession, DbError> {
    ctx.check(conn)?;
    let noted = crate::script::before(ctx, conn, progress).await?;
    let e = match open(ctx, conn, progress).await {
        Ok(s) => return Ok(s),
        Err(e) => e,
    };
    let retry = crate::script::retry(ctx, conn, &noted, &e).await?;
    if !retry.again {
        return Err(retry.told(e));
    }
    open(ctx, conn, progress).await.map_err(|e| retry.told(e))
}

/// [`connect`] after its scripts: the driver's own connect.
async fn open(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<DriverSession, DbError> {
    match conn.engine {
        Engine::Postgres => crate::postgres::connect(ctx, conn, progress).await.map(DriverSession::Postgres),
        Engine::Sqlite => crate::sqlite::connect(conn, progress).await.map(DriverSession::Sqlite),
        Engine::Mssql => crate::mssql::connect(ctx, conn, progress).await.map(DriverSession::Mssql),
        Engine::Mysql => crate::mysql::connect(ctx, conn, progress).await.map(DriverSession::Mysql),
        Engine::AzureLogs => crate::azure_logs::connect(ctx, conn, progress).await.map(DriverSession::AzureLogs),
    }
}

/// Opens a session for MCP runs (PLAN-MCP section 7): read-only on the server whatever
/// the profile says (PostgreSQL's `default_transaction_read_only`, MySQL's `SET SESSION
/// TRANSACTION READ ONLY`), a SQLite file opened read-only. SQL Server has no such session; its
/// login is checked instead.
pub(crate) async fn connect_read_only(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<DriverSession, DbError> {
    let mut conn = conn.clone();
    conn.read_only = true;
    connect(ctx, &conn, progress).await
}

/// Opens the scratch database of Local: a SQLite session with Local's options.
pub(crate) async fn open_local(path: PathBuf) -> Result<DriverSession, DbError> {
    Ok(DriverSession::Sqlite(SqliteSession::open_with(path, crate::local::OPTIONS).await?))
}

/// A failed SSH step in the driver interface's terms: its stage, its text, and for a host key
/// the SSH layer did not trust, why, typed, so that the app never reads the text back. The
/// system ssh says why only in its own words, so its host key failures carry the text alone.
/// A host that could not be reached is named for the scripts before connecting, and why, for the
/// user to be told what to check.
pub(crate) fn ssh_error(e: SshError) -> DbError {
    use kvero_ssh::Stage as S;
    let stage = match e.stage() {
        S::Dns => Stage::Dns,
        S::Config | S::Tcp | S::Session => Stage::SshTcp,
        S::HostKey => Stage::HostKey,
        S::Auth | S::Cancelled => Stage::SshAuth,
        S::Channel => Stage::Channel,
    };
    let obstacle = e.cause().map(|c| match c {
        Cause::Refused => Obstacle::Refused,
        Cause::NoAnswer => Obstacle::NoAnswer,
        Cause::UnknownName => Obstacle::UnknownName,
    });
    let mut error = DbError::new(stage, e.to_string()).with_obstacle(obstacle);
    match e.unreached() {
        Some(Unreached::Ssh(profile)) => error = error.with_blocked(Blocked::Ssh(profile)),
        Some(Unreached::Target) => error = error.with_blocked(Blocked::Database),
        None => {}
    }
    match e {
        SshError::HostKey(h) => match host_key_failure(*h) {
            Some(failure) => error.with_host_key(failure),
            None => error,
        },
        _ => error,
    }
}

/// Why a host key was not accepted, typed; `None` for the system ssh's, which is in its words,
/// for a refused host certificate, whose message says which check refused it, for a key that
/// ssh_config's `RevokedHostKeys` file revokes, whose message says how, and for a key that
/// cannot be encoded to be checked at all.
fn host_key_failure(e: HostKeyError) -> Option<HostKeyFailure> {
    Some(match e {
        HostKeyError::Changed { host, key_type, fingerprint, trusted, trusted_added, known_hosts, line } => {
            HostKeyFailure::Changed { host, key_type, fingerprint, trusted, trusted_added, known_hosts, line }
        }
        HostKeyError::Revoked { host, fingerprint, known_hosts, line } => HostKeyFailure::Revoked { host, fingerprint, known_hosts, line },
        HostKeyError::Rejected { host, fingerprint } => HostKeyFailure::Rejected { host, fingerprint },
        HostKeyError::File { known_hosts, reason } => HostKeyFailure::File { known_hosts, reason },
        HostKeyError::Unverified { .. } | HostKeyError::CertificateRefused { .. } | HostKeyError::RevokedByFile { .. } | HostKeyError::Unencodable { .. } => {
            return None;
        }
    })
}

/// Looks up a secret for a login that goes to `target` ([`Secrets::lookup`]), off the core
/// thread: the keyring talks D-Bus and may block. Secrets are kept only through the prompt
/// bridge and the queue of the secrets' changes ([`crate::secret_queue`]), which keeps them in
/// order.
pub(crate) async fn lookup_secret(secrets: &Arc<Secrets>, key: SecretKey, target: Target) -> Lookup {
    let secrets = secrets.clone();
    tokio::task::spawn_blocking(move || secrets.lookup(&key, &target)).await.unwrap_or(Lookup::Nothing)
}

/// The refusal of a connect that asks nothing (an MCP tab's), where the user would be asked
/// because what is kept for the login was given for another server ([`Place::moved`]).
pub(crate) fn given_elsewhere(stage: Stage, place: &Place, what: &str) -> DbError {
    let why = place.moved_text(what).unwrap_or_default();
    DbError::new(stage, format!("{why} Open the connection in Kvero once to log in there.")).with_obstacle(Some(Obstacle::GivenElsewhere))
}

/// The configured profiles a connection through the one named `name` goes through, `name`
/// first (see [`config::jump_chain`]). A chain that cannot be followed fails at the stage of
/// the SSH connection, before anything connects. How long a chain may be is the SSH layer's to
/// say: it sees the hops ssh_config adds too.
fn jump_chain<'p>(profiles: &'p [config::SshProfile], name: &str) -> Result<Vec<&'p config::SshProfile>, DbError> {
    config::jump_chain(profiles, name).map_err(|e| {
        let text = match e {
            JumpError::Missing(_) => e.to_string(),
            JumpError::Loop(_) => format!("SSH profile \"{name}\": {e}"),
        };
        DbError::new(Stage::SshTcp, text)
    })
}

/// The SSH layer's profile for the configured one named `name`, with stored secrets filled in
/// and the jump chain resolved. The SSH layer takes the same [`Secret`] type, so a stored one
/// goes in as the store handed it out. A stored password that was given for another host stays
/// here: the SSH layer asks for one, and hands the question the place the profile goes to
/// (its `note`), which says so.
pub(crate) async fn ssh_profile(ctx: &ConnectCtx, name: &str) -> Result<SshProfile, DbError> {
    let chain = jump_chain(&ctx.ssh_profiles, name)?;
    let mut built: Option<SshProfile> = None;
    for p in chain.into_iter().rev() {
        let mut note = None;
        let auth = match p.auth {
            ConfigAuth::Agent => SshAuth::Agent,
            ConfigAuth::Key => match &p.key {
                Some(k) => SshAuth::KeyFile {
                    path: kvero_platform::paths::expand_tilde(k),
                    passphrase: match lookup_secret(&ctx.secrets, SecretKey::key_passphrase(&p.name), Target::default()).await {
                        Lookup::Fits(phrase) => Some(phrase),
                        _ => None,
                    },
                },
                // No file named: what `ssh` would do. The agent, ssh_config's IdentityFile or
                // else the default key files, then keyboard-interactive and a password, which
                // ask through the prompter.
                None => SshAuth::Default,
            },
            ConfigAuth::Password => {
                let target = Target::ssh(&ctx.ssh_profiles, &p.name);
                let (password, moved) = match lookup_secret(&ctx.secrets, SecretKey::ssh_password(&p.name), target.clone()).await {
                    Lookup::Fits(password) => (Some(password), None),
                    Lookup::Moved(m) => (None, Some(m)),
                    Lookup::Nothing => (None, None),
                };
                let place = Place { target, moved };
                // A session the user logged in to is there for an MCP tab too.
                if place.moved.is_some() && !ctx.purpose.asks_moved() && p.via == config::SshVia::Builtin && !ctx.ssh.is_open(&p.name).await {
                    return Err(given_elsewhere(Stage::SshAuth, &place, "saved SSH password"));
                }
                note = Some(place.to_note());
                SshAuth::Password { password }
            }
        };
        let mut sp = SshProfile::new(p.name.clone(), p.host.clone(), auth);
        sp.port = p.port;
        sp.user = p.user.clone();
        sp.via = match p.via {
            config::SshVia::Builtin => Via::Builtin,
            config::SshVia::System => Via::System,
        };
        sp.jump = built.take().map(Box::new);
        sp.note = note;
        built = Some(sp);
    }
    built.ok_or_else(|| DbError::new(Stage::SshTcp, kvero_core::config::no_ssh_profile(name)))
}

/// The route for `conn`: through its SSH profile or straight to the host.
pub(crate) async fn route(ctx: &ConnectCtx, conn: &Connection) -> Result<Route, DbError> {
    match &conn.ssh {
        Some(ssh) => Ok(Route::Ssh { manager: ctx.ssh.clone(), profile: Box::new(ssh_profile(ctx, ssh).await?), name: conn.name.clone() }),
        None => Ok(Route::Direct),
    }
}

/// A stream to `host:port` along `route`.
pub(crate) async fn open_stream(route: &Route, host: &str, port: u16) -> Result<Transport, DbError> {
    match route {
        Route::Ssh { manager, profile, name } => Ok(Box::new(manager.open_stream_to(profile, &Destination::new(host, port, name)).await.map_err(ssh_error)?)),
        Route::Direct => Ok(Box::new(tcp(host.to_string(), port).await?)),
    }
}

/// [`open_stream`] for a new session, reporting each stage that passed. The SSH session is
/// opened on its own first, so a staged test can tell "SSH login worked" from "channel failed".
pub(crate) async fn open_transport(route: &Route, host: &str, port: u16, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Transport, DbError> {
    match route {
        Route::Ssh { manager, profile, name } => {
            // The logins ask before the channel opens, and show where it goes all the same.
            let to = Destination::new(host, port, name);
            if manager.connect(profile, Some(&to)).await.map_err(ssh_error)? {
                progress(Stage::SshAuth);
            }
            let s = manager.open_stream_to(profile, &to).await.map_err(ssh_error)?;
            progress(Stage::Channel);
            Ok(Box::new(s))
        }
        Route::Direct => {
            let s = tcp(host.to_string(), port).await?;
            progress(Stage::Tcp);
            Ok(Box::new(s))
        }
    }
}

/// TCP straight to the database, trying each address of the name.
async fn tcp(host: String, port: u16) -> Result<tokio::net::TcpStream, DbError> {
    let name = host.clone();
    let addrs: Vec<std::net::SocketAddr> = tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        (name.as_str(), port).to_socket_addrs().map(Iterator::collect)
    })
    .await
    .map_err(|e| DbError::new(Stage::Dns, e.to_string()))?
    .map_err(|e| unknown_name(&host, &e))?;
    if addrs.is_empty() {
        return Err(DbError::new(Stage::Dns, format!("{host} has no address")).with_obstacle(Some(Obstacle::UnknownName)));
    }
    let (mut last, mut obstacle) = (None, None);
    for a in addrs {
        match tokio::time::timeout(std::time::Duration::from_secs(15), tokio::net::TcpStream::connect(a)).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                // A network that dies under the connection is noticed by the system, which then
                // ends it, instead of a run waiting for good.
                let _ = kvero_platform::net::keep_alive(&s);
                return Ok(s);
            }
            Ok(Err(e)) => (last, obstacle) = (Some(e.to_string()), obstacle_of(e.kind())),
            Err(_) => (last, obstacle) = (Some("timed out".to_string()), Some(Obstacle::NoAnswer)),
        }
    }
    // Refused, reset or not answered: what an allow list in front of the server does.
    Err(DbError::new(Stage::Tcp, format!("cannot connect to {host}:{port}: {}", last.unwrap_or_default()))
        .with_blocked(Blocked::Database)
        .with_obstacle(obstacle))
}

/// The error of looking up `host`, which failed for `e`.
pub(crate) fn unknown_name(host: &str, e: &std::io::Error) -> DbError {
    DbError::new(Stage::Dns, format!("cannot resolve {host}: {e}")).with_obstacle(Some(Obstacle::UnknownName))
}

/// What a TCP connection that failed with an error of this kind ran into.
fn obstacle_of(kind: std::io::ErrorKind) -> Option<Obstacle> {
    use std::io::ErrorKind as K;
    match kind {
        K::ConnectionRefused => Some(Obstacle::Refused),
        K::TimedOut | K::HostUnreachable | K::NetworkUnreachable => Some(Obstacle::NoAnswer),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a direct connect ran into is read from the kind of the system's error, a port
    /// nothing listens on tried for real; what one through SSH did, from the SSH layer's cause,
    /// told apart from a channel the SSH server does not allow.
    #[tokio::test]
    async fn a_connect_says_what_it_ran_into() {
        // Bound and let go of again: nothing listens there.
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let e = tcp("127.0.0.1".into(), port).await.unwrap_err();
        assert_eq!((e.stage, e.obstacle), (Stage::Tcp, Some(Obstacle::Refused)), "{e:?}");
        use std::io::ErrorKind as K;
        assert_eq!(obstacle_of(K::TimedOut), Some(Obstacle::NoAnswer));
        assert_eq!(obstacle_of(K::HostUnreachable), Some(Obstacle::NoAnswer));
        assert_eq!(obstacle_of(K::ConnectionReset), None);
        let e = unknown_name("db", &std::io::Error::other("Name or service not known"));
        assert_eq!((e.stage, e.obstacle, e.message.as_str()), (Stage::Dns, Some(Obstacle::UnknownName), "cannot resolve db: Name or service not known"));

        let channel = |reason: &str, unreached| SshError::Channel { ssh_host: "me@jump:22".into(), target: "db:1".into(), reason: reason.into(), unreached };
        let e = ssh_error(channel("connect failed: Connection refused", Some(Unreached::Target)));
        assert_eq!((e.stage, e.obstacle, e.blocked.as_deref()), (Stage::Channel, Some(Obstacle::Refused), Some(&Blocked::Database)));
        let e = ssh_error(channel("administratively prohibited", None));
        assert_eq!((e.obstacle, e.blocked), (None, None));
    }

    /// Q13: what a connect through a broken jump chain says, before it connects anywhere: a
    /// profile that jumps through itself or a ring names the profile connected through and
    /// where the chain comes round; a missing profile, the first or a jump, is named. A long
    /// chain without a loop is followed to its end, for the SSH layer to judge its length.
    #[test]
    fn a_broken_jump_chain_is_refused_before_connecting() {
        let hop = |name: &str, jump: Option<&str>| config::SshProfile {
            name: name.into(),
            host: format!("{name}.example"),
            jump: jump.map(Into::into),
            ..config::SshProfile::default()
        };
        let profiles = [hop("self", Some("self")), hop("a", Some("b")), hop("b", Some("a")), hop("gap", Some("gone"))];
        for (name, said) in [
            ("self", "SSH profile \"self\": jump hosts loop through \"self\""),
            ("a", "SSH profile \"a\": jump hosts loop through \"a\""),
            ("gap", "no SSH profile \"gone\""),
            ("nowhere", "no SSH profile \"nowhere\""),
        ] {
            let e = jump_chain(&profiles, name).unwrap_err();
            assert_eq!((e.stage, e.message.as_str()), (Stage::SshTcp, said), "{name}");
        }
        let long: Vec<config::SshProfile> = (1..=12).map(|i| hop(&format!("p{i}"), (i < 12).then(|| format!("p{}", i + 1)).as_deref())).collect();
        assert_eq!(jump_chain(&long, "p1").unwrap().len(), 12);
    }

    /// Q11: a host key the built-in client did not trust reaches the app typed, each kind with
    /// its fields, so that the host key dialog never reads the message back; the message is the
    /// SSH layer's text, as before. Other SSH errors carry none.
    #[test]
    fn a_host_key_failure_arrives_typed() {
        let changed = HostKeyError::Changed {
            host: "[127.0.0.1]:2222".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:Zm9vYmFy/YmF6+cXV4".into(),
            trusted: Some("SHA256:b2xka2V5".into()),
            trusted_added: Some(1_764_633_600),
            known_hosts: PathBuf::from("/home/a b/.ssh/known_hosts"),
            line: 3,
        };
        let revoked = HostKeyError::Revoked {
            host: "jump.acme.example".into(),
            fingerprint: "SHA256:abc".into(),
            known_hosts: PathBuf::from("/home/u/.ssh/known_hosts"),
            line: 12,
        };
        let rejected = HostKeyError::Rejected { host: "jump".into(), fingerprint: "SHA256:abc".into() };
        let file = HostKeyError::File { known_hosts: PathBuf::from("/x/known_hosts"), reason: "permission denied".into() };
        let expected = [
            HostKeyFailure::Changed {
                host: "[127.0.0.1]:2222".into(),
                key_type: "ssh-ed25519".into(),
                fingerprint: "SHA256:Zm9vYmFy/YmF6+cXV4".into(),
                trusted: Some("SHA256:b2xka2V5".into()),
                trusted_added: Some(1_764_633_600),
                known_hosts: PathBuf::from("/home/a b/.ssh/known_hosts"),
                line: 3,
            },
            HostKeyFailure::Revoked {
                host: "jump.acme.example".into(),
                fingerprint: "SHA256:abc".into(),
                known_hosts: PathBuf::from("/home/u/.ssh/known_hosts"),
                line: 12,
            },
            HostKeyFailure::Rejected { host: "jump".into(), fingerprint: "SHA256:abc".into() },
            HostKeyFailure::File { known_hosts: PathBuf::from("/x/known_hosts"), reason: "permission denied".into() },
        ];
        for (h, expected) in [changed, revoked, rejected, file].into_iter().zip(expected) {
            let text = SshError::HostKey(Box::new(h.clone())).to_string();
            let e = ssh_error(SshError::HostKey(Box::new(h)));
            assert_eq!(e.stage, Stage::HostKey, "{text}");
            assert_eq!(e.message, text);
            assert_eq!(e.host_key.as_deref(), Some(&expected), "{text}");
        }
        let e = ssh_error(SshError::Channel { ssh_host: "me@h:22".into(), target: "db:5432".into(), reason: "refused".into(), unreached: None });
        assert_eq!((e.stage, e.host_key, e.blocked), (Stage::Channel, None, None));
    }

    /// PLAN-CONNECT-SCRIPT section 4: a host the SSH layer could not reach is named for the
    /// scripts before connecting, the SSH host by its profile, the target as the database.
    #[test]
    fn an_unreached_hop_is_blocked() {
        let channel = |unreached| SshError::Channel { ssh_host: "me@h:22".into(), target: "db:5432".into(), reason: "connect failed".into(), unreached };
        let tcp = SshError::Tcp { host: "h".into(), port: 22, reason: "refused".into(), profile: "jump".into(), cause: Some(Cause::Refused) };
        for (e, blocked) in [
            (channel(Some(Unreached::Target)), Some(Blocked::Database)),
            (channel(Some(Unreached::Ssh("inner".into()))), Some(Blocked::Ssh("inner".into()))),
            (tcp, Some(Blocked::Ssh("jump".into()))),
            (SshError::Dns { host: "h".into(), reason: "no such host".into() }, None),
        ] {
            assert_eq!(ssh_error(e).blocked.map(|b| *b), blocked);
        }
    }

    /// B4, Q24: the system ssh (`via = "system"`) says that a host key failed only in its own
    /// words, as a [`HostKeyError::Unverified`]. It is still the host key stage: the app shows
    /// its host key dialog for that stage alone, with ssh's text, as no failure is typed, and MCP
    /// then says that the user has to look at the key. ssh's own texts for an unknown key in
    /// batch mode, a changed key, and a jump host's key.
    #[test]
    fn a_host_key_failure_of_the_system_ssh_is_the_host_key_stage() {
        let system = |reason: &str| SshError::from(HostKeyError::Unverified { ssh_host: "tester@127.0.0.1:32768".into(), reason: reason.into() });
        for reason in [
            "No ED25519 host key is known for [127.0.0.1]:32768 and you have requested strict checking.\n\
             Host key verification failed.",
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
             @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
             @@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
             Host key for [127.0.0.1]:32768 has changed and you have requested strict checking.\n\
             Host key verification failed.",
            "Host key verification failed.\nConnection closed by UNKNOWN port 65535",
        ] {
            let e = ssh_error(system(reason));
            assert_eq!(e.stage, Stage::HostKey, "{}", e.message);
            assert_eq!(e.message, format!("Host key: the system ssh to tester@127.0.0.1:32768 did not accept a host key: {reason}"));
            assert_eq!(e.host_key, None, "{}", e.message);
        }
    }
}
