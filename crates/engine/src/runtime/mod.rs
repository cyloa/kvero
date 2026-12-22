//! The core thread (PLAN section 6): one tokio current-thread runtime, [`Command`]s in over a
//! channel, [`Event`]s out over a channel plus a wake callback.
//!
//! Every query tab owns one database session, run by its own task, so temp tables, `SET` and open
//! transactions behave as in a terminal client. Schema browsing uses a separate session per
//! connection, opened on the first request. Pins, refreshes and full exports use short-lived
//! sessions of their own (a pin from a tab runs on that tab's session). All sessions behind one
//! SSH profile share its SSH session through the [`SshManager`](kvero_ssh::SshManager).
//!
//! The application numbers what it asks for and the engine numbers nothing: a run carries the
//! application's [`RunId`], a tab's session its [`SessionId`], a refresh its [`RefreshId`], and
//! every event about one of them carries that number back. Events of a tab come as
//! [`Event::Tab`], those of a run inside it as [`TabEvent::Run`], so the application pairs each
//! event with what it sent by its number, never by the order things arrive in.
//!
//! Rows cross to the UI as finished chunks ([`RunEvent::Rows`]). A result pauses after a page of
//! rows ([`Settings::row_page`]) and goes on with [`Command::FetchMore`]; a paused result is
//! cancelled after [`Settings::paused_timeout`], and a result stops at the memory budget.
//!
//! The client's SQL (PLAN-MCP sections 6 and 7) runs in MCP tabs ([`Command::OpenMcp`]),
//! whose sessions open read-only on the server. Each statement is checked, proven a single
//! statement by the server's own parser where it can (a prepare), and run inside a read-only
//! transaction that is rolled back. `explain` runs the plan statement instead and hands over
//! the plan reduced to its allowed fields ([`RunEvent::Explained`]). `check_sql` and `describe`
//! run on the schema session, which waits only briefly for locks.
//!
//! The parts: `protocol` is what the application sees; `core` takes the commands in and hands
//! them on; `tab` is a query tab's task and what it is doing; `run` carries out the runs of both
//! kinds, the user's and the client's, with `grid` taking their output to the UI; `schema` is
//! the schema session's task; `pins` pins results into Local and refreshes them; `export` writes
//! results into files; `upload` sends the rows of a Local query into a temporary table of a
//! server tab's session; `query_watch` looks once a second who runs the queries of a SQL Server
//! database, while the user has it watch. `job` is what those jobs share: the ticket that cancels one, how one
//! stops and ends ([`JobEnd`]), its progress, and the sessions of their own.

mod core;
mod export;
mod grid;
mod job;
mod pins;
mod protocol;
mod query_watch;
mod run;
mod schema;
mod tab;
mod upload;

use std::io;
#[cfg(any(test, feature = "testing"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use kvero_core::config::{self, Connection, Settings};
use kvero_core::driver::{DbError, Stage};
use kvero_core::secrets::Secrets;
use kvero_ssh::SshEnv;
use tokio::sync::mpsc;

use crate::history::{History, HistoryLimits};
use crate::http::ProxyEnv;

pub use protocol::{
    Command, Delivery, Estimate, Event, ExportId, ExportSource, JobEnd, PinRequest, PinStage, RefreshId, Refusal, RunEvent, RunId, SessionId, Split, TabEvent,
    TabId, TabState, TargetColumn, TemporaryEvent, UploadEvent, UploadId, UploadPrepared, UploadSource, UploadSpec, UploadStage, Uploaded, Wake, WatchEnd,
    WatchEvent, WatchId, WatchRequest,
};

/// How to start the engine.
pub struct EngineOptions {
    pub connections: Vec<Connection>,
    pub ssh: Vec<config::SshProfile>,
    /// The scripts before connecting (PLAN-CONNECT-SCRIPT).
    pub scripts: Vec<config::Script>,
    /// Variables set for every script on top of the app's environment; a test's own `HOME`
    /// and folders, so that no script it runs sees the user's.
    pub script_env: Vec<(String, std::ffi::OsString)>,
    /// The record of the scripts the user let run, and of the Azure CLI the settings name
    /// (`trusted-scripts` in the state folder); `None` keeps none, and asks every time.
    pub trusted_scripts: Option<PathBuf>,
    /// The record of the servers the kept passwords and logins were given for
    /// (`credential-targets` in the state folder, [`kvero_core::targets`]); `None` keeps it for
    /// this run of the engine only.
    pub credential_targets: Option<PathBuf>,
    /// Where the Azure CLI keeps its configuration and sign-in for each cloud other than
    /// global Azure, a folder per cloud (`azure-cli` in the state folder), so that a sign-in to
    /// Azure in China and the user's own to global Azure hold side by side. The state folder is
    /// one an MCP client's sandbox hides already (PLAN-MCP section 8).
    pub azure_cli_dir: PathBuf,
    pub settings: Settings,
    pub secrets: Arc<Secrets>,
    pub ssh_env: SshEnv,
    /// The history file; `None` records nothing.
    pub history: Option<PathBuf>,
    pub history_limits: HistoryLimits,
    /// Where the Local scratch database goes.
    pub scratch_dir: PathBuf,
    /// Overrides [`Settings::paused_timeout`], whose unit is minutes, for tests.
    pub paused_timeout: Option<Duration>,
    /// Overrides how long a watch runs at most ([`Command::Watch`]), an hour, for tests.
    pub watch_for: Option<Duration>,
    /// Overrides how long the check of a login's rights before an MCP run may take, for tests.
    pub rights_within: Option<Duration>,
    /// The proxy for HTTPS (Azure Monitor Logs): `HTTPS_PROXY` and `NO_PROXY` as the app's
    /// environment has them, none in a test unless it sets one.
    pub proxy: ProxyEnv,
    pub wake: Wake,
    /// Where the Azure view's listing asks Azure Resource Manager, and the CA its certificate is
    /// checked against: a test's fake server. Only a test sets it, and no file can.
    #[cfg(feature = "testing")]
    pub azure_base: Option<(String, Option<String>)>,
    /// Lets the endpoint of an Azure Monitor Logs profile with `ssh` be `localhost`, which is
    /// refused otherwise as the SSH host's own: a test's fake server behind the test's SSH
    /// server. Only a test sets it, and no file can.
    #[cfg(feature = "testing")]
    pub endpoint_behind_ssh: bool,
}

impl EngineOptions {
    /// The system's paths, the keyring, the environment's proxy, default settings and no
    /// connections yet.
    pub fn new(wake: Wake) -> EngineOptions {
        EngineOptions {
            connections: Vec::new(),
            ssh: Vec::new(),
            scripts: Vec::new(),
            script_env: Vec::new(),
            trusted_scripts: Some(kvero_platform::paths::state_dir().join("trusted-scripts")),
            credential_targets: Some(kvero_platform::paths::state_dir().join("credential-targets")),
            azure_cli_dir: kvero_platform::paths::state_dir().join("azure-cli"),
            settings: Settings::default(),
            secrets: Arc::new(Secrets::new()),
            ssh_env: SshEnv::from_system(),
            history: Some(History::default_path()),
            history_limits: HistoryLimits::default(),
            scratch_dir: kvero_platform::paths::runtime_dir(),
            paused_timeout: None,
            watch_for: None,
            rights_within: None,
            proxy: ProxyEnv::from_env(),
            wake,
            #[cfg(feature = "testing")]
            azure_base: None,
            #[cfg(feature = "testing")]
            endpoint_behind_ssh: false,
        }
    }

    /// Everything in `dir`, for a test: secrets in memory only, the SSH environment of
    /// [`SshEnv::isolated`] (no agent, no `ssh_config`, `known_hosts` in `dir`), the history in
    /// `dir/state/history.db`, the trusted scripts in `dir/state/trusted-scripts`, the servers
    /// the kept passwords are for in `dir/state/credential-targets`, the Azure
    /// CLI's folders for other clouds in `dir/state/azure-cli` and Local in `dir/run`; default settings, no connections, no
    /// proxy whatever `HTTPS_PROXY` says, and a wake that does nothing. A test changes what it
    /// needs from here, so none of them starts from the system's paths, keyring or proxy.
    ///
    /// The Azure CLI is a path in `dir` that does not exist ([`no_azure_cli`]), so that no test
    /// runs the user's `az`, signed in to the user's Azure, by accident: a test that wants a
    /// token sets a fake CLI of its own (the setting `[azure] cli`). A script before connecting
    /// sees folders in `dir` as its home and its XDG folders ([`script_env`]).
    #[cfg(any(test, feature = "testing"))]
    pub fn isolated(dir: &Path) -> EngineOptions {
        EngineOptions {
            connections: Vec::new(),
            ssh: Vec::new(),
            scripts: Vec::new(),
            script_env: script_env(dir),
            trusted_scripts: Some(dir.join("state").join("trusted-scripts")),
            credential_targets: Some(dir.join("state").join("credential-targets")),
            azure_cli_dir: dir.join("state").join("azure-cli"),
            settings: Settings { azure_cli: Some(no_azure_cli(dir)), ..Settings::default() },
            secrets: Arc::new(Secrets::session_only("tests")),
            ssh_env: SshEnv::isolated(dir),
            history: Some(dir.join("state").join("history.db")),
            history_limits: HistoryLimits::default(),
            scratch_dir: dir.join("run"),
            paused_timeout: None,
            watch_for: None,
            rights_within: None,
            proxy: ProxyEnv::none(),
            wake: Arc::new(|| {}),
            #[cfg(feature = "testing")]
            azure_base: None,
            #[cfg(feature = "testing")]
            endpoint_behind_ssh: false,
        }
    }
}

/// The Azure CLI of a test that has no fake one of its own: a path in its folder `dir` that does
/// not exist. Asking it for a token fails, loudly and at once, where the CLI on `PATH` would
/// sign in to the user's own Azure.
#[cfg(any(test, feature = "testing"))]
pub fn no_azure_cli(dir: &Path) -> String {
    dir.join("no-azure-cli-in-tests").display().to_string()
}

/// The variables a test's scripts get on top of the test process's environment: a home and the
/// XDG folders in `dir`, so that no script a test runs sees the user's (CLAUDE.md).
#[cfg(any(test, feature = "testing"))]
pub fn script_env(dir: &Path) -> Vec<(String, std::ffi::OsString)> {
    let home = dir.join("home");
    [
        ("HOME", home.clone()),
        ("USERPROFILE", home),
        ("XDG_CONFIG_HOME", dir.join("config")),
        ("XDG_STATE_HOME", dir.join("state")),
        ("XDG_RUNTIME_DIR", dir.join("run")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.into_os_string()))
    .collect()
}

/// The core thread's stack. A release build needs a few hundred KiB to connect; a debug build
/// keeps the futures it polls on the stack unoptimised and needs over 2 MiB, more than a thread
/// gets by default. Only what is used is ever committed.
const CORE_STACK: usize = 8 << 20;

/// The handle to the core thread. Dropping it shuts the engine down and waits for it.
pub struct Engine {
    tx: mpsc::UnboundedSender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Starts the core thread. Events arrive on the returned receiver; `wake` is called after
    /// each one.
    pub fn start(opts: EngineOptions) -> io::Result<(Engine, std_mpsc::Receiver<Event>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        let (etx, erx) = std_mpsc::channel();
        let ev = EventTx { tx: etx, wake: opts.wake.clone() };
        let thread = std::thread::Builder::new().name("kvero-core".into()).stack_size(CORE_STACK).spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    ev.send(Event::Error(DbError::new(Stage::Driver, e.to_string())));
                    ev.send(Event::Stopped);
                    return;
                }
            };
            let local = tokio::task::LocalSet::new();
            local.block_on(&rt, async move {
                let core = core::Core::new(opts, ev);
                core.serve(rx).await;
            });
            // Tasks still holding sessions are dropped with the LocalSet; their streams (SSH
            // channels, sockets) need the runtime's reactor when they are dropped.
            let _context = rt.enter();
            drop(local);
        })?;
        Ok((Engine { tx, thread: Some(thread) }, erx))
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    /// Stops the engine and waits until its sessions are closed and Local is deleted.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The way out to the UI.
#[derive(Clone)]
pub(crate) struct EventTx {
    tx: std_mpsc::Sender<Event>,
    wake: Wake,
}

impl EventTx {
    pub fn send(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            (self.wake)();
        }
    }

    /// A way out to a test's own receiver, with nothing to wake: for the parts outside this
    /// module that send events (the prompt bridge).
    #[cfg(test)]
    pub(crate) fn to(tx: std_mpsc::Sender<Event>) -> EventTx {
        EventTx { tx, wake: Arc::new(|| {}) }
    }
}
