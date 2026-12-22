//! The engine's state on the core thread and the dispatch of the application's commands: each
//! goes to the tab, the schema session or the pin it is for, or starts a task of its own.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use kvero_core::assist::refusal;
use kvero_core::config::azure::{ScriptScope, fingerprint};
use kvero_core::config::{self, Cloud, Connection, Settings};
use kvero_core::driver::{DbError, Stage};
use kvero_core::query_store::hash_text;
use kvero_core::secrets::{Secret, Secrets};
use kvero_core::targets::Target;
use kvero_ssh::{SshManager, SshOptions};
use tokio::sync::mpsc;

use super::export::ExportJob;
use super::job::{Registry, Ticket};
use super::pins::PinRegistry;
use super::protocol::{Command, Event, WatchEnd};
use super::query_watch::WatchJob;
use super::run::{McpRun, UserRun};
use super::schema::SchemaJob;
use super::tab::{Tab, TabCmd, TabKind};
use super::upload::{TempJob, UploadJob};
use super::{EngineOptions, EventTx};
use crate::history::Recorder;
use crate::local::{Local, is_local, local_connection};
use crate::prompt::{HubPrompter, PromptHub};
use crate::script::ScriptEvent;
use crate::secret_queue::SecretQueue;
use crate::session::{self, ConnectCtx, ConnectFor, DriverSession, SessionLimits};

/// How long the engine waits at its end for the secrets' changes still to be made.
const SECRET_WRITES_AT_EXIT: Duration = Duration::from_secs(5);

/// A find or a listing under way. Let go of (cancelled, over, or another one asked under its
/// number), its task ends and tells nothing more.
struct Asked {
    task: tokio::task::AbortHandle,
    /// Set when it is let go of, for what its task started and the abort reaches a moment later.
    ended: Rc<Cell<bool>>,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.ended.set(true);
        self.task.abort();
    }
}

pub(super) struct Core {
    pub(super) ev: EventTx,
    prompts: Arc<PromptHub>,
    ssh: SshManager,
    secrets: Arc<Secrets>,
    /// The Entra ID tokens of the connections that log in with one, shared by their sessions.
    entra: Arc<crate::entra::Tokens>,
    /// The proxy for HTTPS ([`EngineOptions::proxy`]), one copy for every session, as its
    /// URL may hold a password.
    proxy: Arc<crate::http::ProxyEnv>,
    connections: RefCell<Vec<Connection>>,
    ssh_profiles: RefCell<Vec<config::SshProfile>>,
    scripts: RefCell<Vec<config::Script>>,
    /// Where the Azure view set its connections' scripts, by connection id.
    script_scopes: RefCell<Arc<HashMap<String, ScriptScope>>>,
    /// The runs of the scripts before connecting, shared by every connect.
    script_runs: Arc<crate::script::ScriptRuns>,
    /// Keeps the requests to Azure Resource Graph within the account's quota.
    graph: Arc<crate::azure_logs::graph::Limiter>,
    pub(super) settings: RefCell<Settings>,
    /// Where the Azure CLI keeps its sign-ins to clouds other than global Azure
    /// ([`EngineOptions::azure_cli_dir`]).
    azure_cli_dir: std::path::PathBuf,
    /// Overrides [`Settings::paused_timeout`], for tests.
    pub(super) paused_timeout: Option<Duration>,
    /// The finds of the connection form under way ([`Command::FindAzureTargets`]), by the
    /// application's number: a cancel drops the task.
    finds: RefCell<HashMap<u64, Asked>>,
    /// The Azure view's listings under way ([`Command::ListAzure`]), by the application's
    /// number: a cancel drops the task, and `az` and the requests with it.
    lists: RefCell<HashMap<u64, Asked>>,
    /// A test's Resource Manager ([`EngineOptions::azure_base`]).
    #[cfg(feature = "testing")]
    azure_base: Option<(String, Option<String>)>,
    /// A test's fake query API behind its SSH server ([`EngineOptions::endpoint_behind_ssh`]).
    #[cfg(feature = "testing")]
    endpoint_behind_ssh: bool,
    pub(super) tabs: RefCell<HashMap<super::TabId, Rc<Tab>>>,
    /// The schema session's task of each connection that has one, by the connection's id.
    pub(super) schema: RefCell<HashMap<String, mpsc::UnboundedSender<SchemaJob>>>,
    local: Result<Local, DbError>,
    pub(super) history: RefCell<Recorder>,
    pub(super) pins: PinRegistry,
    /// The watch that runs, if one does ([`Command::Watch`]).
    pub(super) watch: RefCell<Option<Rc<WatchJob>>>,
    /// How long one runs at most ([`EngineOptions::watch_for`]).
    pub(super) watch_for: Duration,
    /// How long the check of a login's rights before an MCP run may take
    /// ([`EngineOptions::rights_within`]).
    pub(super) rights_within: Duration,
    /// The exports under way, by the application's number.
    pub(super) exports: Registry<ExportJob>,
    /// The uploads from their preparing to their end, by the application's number.
    pub(super) uploads: Registry<UploadJob>,
    /// The changes of the kept secrets, the window's and the answers to the logins' questions,
    /// in the order they were asked ([`Command::Secret`], [`crate::secret_queue`]).
    kept: Arc<SecretQueue>,
    /// The task that makes the keyring's part of those changes one by one, until the engine
    /// stops.
    secret_writes: RefCell<Option<tokio::task::JoinHandle<()>>>,
}

impl Core {
    pub(super) fn new(opts: EngineOptions, ev: EventTx) -> Rc<Core> {
        if let Err(e) = opts.secrets.record_at(opts.credential_targets, &opts.connections, &opts.ssh) {
            log::warn!("the record of the servers the kept passwords are for could not be written: {e}");
        }
        let (kept, writer) = SecretQueue::new(opts.secrets.clone(), ev.clone());
        let secret_writes = tokio::task::spawn_local(writer);
        let prompts = Arc::new(PromptHub::new(ev.clone(), kept.clone()));
        let ssh_opts = SshOptions { keepalive: opts.settings.keepalive().unwrap_or(Duration::from_secs(3600)), ..SshOptions::default() };
        let prompter = HubPrompter::new(prompts.clone(), kept.clone());
        let ssh = SshManager::new(opts.ssh_env, ssh_opts, Arc::new(prompter));
        let (history, error) = Recorder::open(opts.history, opts.history_limits);
        // Told once; the next run tries again.
        if let Some(e) = error {
            ev.send(Event::Error(DbError::new(Stage::File, e)));
        }
        let script_runs = Arc::new(crate::script::ScriptRuns::new(Some(ev.clone()), opts.script_env, opts.trusted_scripts));
        let local = Local::create(&opts.scratch_dir);
        if let Err(e) = &local {
            ev.send(Event::Error(e.clone()));
        }
        Rc::new(Core {
            ev,
            prompts,
            ssh,
            secrets: opts.secrets,
            entra: Arc::default(),
            proxy: Arc::new(opts.proxy),
            connections: RefCell::new(opts.connections),
            ssh_profiles: RefCell::new(opts.ssh),
            scripts: RefCell::new(opts.scripts),
            script_scopes: RefCell::default(),
            script_runs,
            graph: Arc::default(),
            settings: RefCell::new(opts.settings),
            azure_cli_dir: opts.azure_cli_dir,
            paused_timeout: opts.paused_timeout,
            finds: RefCell::default(),
            lists: RefCell::default(),
            #[cfg(feature = "testing")]
            azure_base: opts.azure_base,
            #[cfg(feature = "testing")]
            endpoint_behind_ssh: opts.endpoint_behind_ssh,
            tabs: RefCell::new(HashMap::new()),
            schema: RefCell::new(HashMap::new()),
            local,
            history: RefCell::new(history),
            pins: PinRegistry::default(),
            watch: RefCell::default(),
            watch_for: opts.watch_for.unwrap_or(super::query_watch::AT_MOST),
            rights_within: opts.rights_within.unwrap_or(super::run::RIGHTS_WITHIN),
            exports: Registry::default(),
            uploads: Registry::default(),
            kept,
            secret_writes: RefCell::new(Some(secret_writes)),
        })
    }

    fn ctx(&self) -> ConnectCtx {
        self.ctx_for(ConnectFor::Tab, None)
    }

    /// What a session has to know of the settings as they are now.
    pub(super) fn session_limits(&self) -> SessionLimits {
        let settings = self.settings.borrow();
        SessionLimits { paused_timeout: self.paused_timeout.or(settings.paused_timeout()), memory_budget: settings.memory_budget_bytes() }
    }

    /// `client`: the MCP client whose request opens the connection, if one does. Every question
    /// of the connect says so then: the connection's own, the SSH hosts' and the Azure CLI's.
    fn ctx_for(&self, purpose: ConnectFor, client: Option<&str>) -> ConnectCtx {
        let (prompts, ssh) = match client {
            Some(client) => {
                let prompts = Arc::new(self.prompts.for_client(client));
                let ssh = self.ssh.asking(Arc::new(HubPrompter::new(prompts.clone(), self.kept.clone())));
                (prompts, ssh)
            }
            None => (self.prompts.clone(), self.ssh.clone()),
        };
        let trust = crate::script::CliTrust::new(self.script_runs.clone(), prompts.clone(), purpose.asks_scripts());
        ConnectCtx {
            ssh,
            ssh_profiles: self.ssh_profiles.borrow().clone(),
            secrets: self.secrets.clone(),
            prompts,
            purpose,
            limits: self.session_limits(),
            entra: crate::entra::Entra {
                tokens: self.entra.clone(),
                cli: crate::entra::AzCli::new(self.settings.borrow().azure_cli.as_deref(), self.azure_cli_dir.clone(), trust),
            },
            proxy: self.proxy.clone(),
            scripts: self.scripts.borrow().clone(),
            script_runs: self.script_runs.clone(),
            script_scopes: self.script_scopes.borrow().clone(),
            graph: self.graph.clone(),
            saved_target: None,
            #[cfg(feature = "testing")]
            endpoint_behind_ssh: self.endpoint_behind_ssh,
        }
    }

    pub(super) fn connection(&self, id: &str) -> Result<Connection, DbError> {
        if is_local(id) {
            return Ok(local_connection());
        }
        self.connections.borrow().iter().find(|c| c.id == id).cloned().ok_or_else(|| DbError::new(Stage::Driver, format!("no connection with id \"{id}\"")))
    }

    /// Whether connection `id` goes where `target` stands for ([`fingerprint`]), by the profiles as
    /// they are now.
    pub(super) fn goes_to(&self, id: &str, target: u64) -> bool {
        self.connection(id).is_ok_and(|c| fingerprint(&c, &self.ssh_profiles.borrow()) == target)
    }

    pub(super) fn local(&self) -> Result<&Local, DbError> {
        self.local.as_ref().map_err(Clone::clone)
    }

    pub(super) async fn open_session(&self, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<DriverSession, DbError> {
        self.open_session_for(None, conn, progress).await
    }

    /// [`Core::open_session`], for a request of the MCP client `client` if one is named: the
    /// questions of the connect say so.
    pub(super) async fn open_session_for(
        &self,
        client: Option<&str>,
        conn: &Connection,
        progress: &mut (dyn FnMut(Stage) + Send),
    ) -> Result<DriverSession, DbError> {
        if is_local(&conn.id) {
            let path = self.local()?.path().to_path_buf();
            let s = session::open_local(path).await?;
            progress(Stage::File);
            return Ok(s);
        }
        session::connect(&self.ctx_for(ConnectFor::Tab, client), conn, progress).await
    }

    /// A session for an MCP tab: read-only on the server. Local is the app's own scratch
    /// database and never the client's.
    pub(super) async fn open_mcp_session(&self, conn: &Connection) -> Result<DriverSession, DbError> {
        if is_local(&conn.id) {
            return Err(DbError::new(Stage::Driver, refusal::NOT_RUNNABLE));
        }
        let ctx = self.ctx_for(ConnectFor::Mcp, None);
        session::connect_read_only(&ctx, conn, &mut |_| {}).await
    }

    pub(super) fn tab(&self, id: super::TabId) -> Option<Rc<Tab>> {
        self.tabs.borrow().get(&id).cloned()
    }

    pub(super) async fn serve(self: Rc<Self>, mut rx: mpsc::UnboundedReceiver<Command>) {
        while let Some(cmd) = rx.recv().await {
            if let Command::Shutdown = cmd {
                break;
            }
            self.handle(cmd);
        }
        // Closing: stop what runs, end the tabs, close SSH, delete Local (on drop). An export's
        // task is dropped with the others; it waits for its writer, which removes the file.
        let tabs: Vec<Rc<Tab>> = self.tabs.borrow_mut().drain().map(|(_, t)| t).collect();
        for t in &tabs {
            t.stop();
        }
        drop(tabs);
        for job in self.exports.all() {
            job.stop();
        }
        self.stop_watch(None, WatchEnd::Stopped);
        self.schema.borrow_mut().clear();
        // `az` and the requests of a listing or a find end now, not after the waits below.
        self.lists.borrow_mut().clear();
        self.finds.borrow_mut().clear();
        self.prompts.cancel_all();
        // The secrets' changes asked before the window closed are made, unless the keyring
        // keeps waiting for the desktop.
        self.kept.close();
        let writes = self.secret_writes.borrow_mut().take();
        if let Some(task) = writes {
            let _ = tokio::time::timeout(SECRET_WRITES_AT_EXIT, task).await;
        }
        self.ssh.close_all().await;
        self.ev.send(Event::Stopped);
    }

    pub(super) fn handle(self: &Rc<Self>, cmd: Command) {
        match cmd {
            Command::Shutdown => {}
            Command::SetConfig { connections, ssh, scripts, settings, script_scopes } => {
                *self.script_scopes.borrow_mut() = Arc::new(script_scopes.into_iter().collect());
                self.set_config(connections, ssh, scripts, settings)
            }
            Command::Test { test, connection, ssh, scripts, password } => {
                let core = self.clone();
                tokio::task::spawn_local(async move { core.test(test, *connection, ssh, scripts, password).await });
            }
            Command::RunScript { connection, script } => {
                let core = self.clone();
                tokio::task::spawn_local(async move { core.run_script(&connection, &script).await });
            }
            Command::FindAzureTargets { find, connection, ssh, scripts } => self.find_targets(find, *connection, ssh, scripts),
            Command::CancelFindAzureTargets { find } => {
                self.finds.borrow_mut().remove(&find);
            }
            Command::ListAzure { list, cloud, scope } => self.list_azure(list, cloud, scope),
            Command::CancelListAzure { list } => {
                self.lists.borrow_mut().remove(&list);
            }
            Command::Open { tab, session, connection, connect } => {
                if let Some(t) = self.open_tab(tab, session, &connection, TabKind::User)
                    && connect
                {
                    t.send(Ticket::new(), TabCmd::Connect);
                }
            }
            Command::OpenMcp { tab, session, connection } => {
                self.open_tab(tab, session, &connection, TabKind::Mcp);
            }
            Command::Close { tab } => {
                let t = self.tabs.borrow_mut().remove(&tab);
                if let Some(t) = t {
                    t.close();
                }
            }
            Command::Run { tab, run, sql, delivery, split, range, history } => {
                self.queue_run(tab, run, TabCmd::Run(UserRun { run, sql, delivery, split, range, history }));
            }
            Command::McpRun { tab, run, sql, purpose, source, range } => {
                self.queue_run(tab, run, TabCmd::McpRun(McpRun { run, sql, purpose, source, range }));
            }
            Command::Cancel { tab } => {
                if let Some(t) = self.tab(tab) {
                    // The user's runs sent before the cancel, which the user cannot tell from the
                    // one under way. The client's runs and the pins that wait have cancels of
                    // their own.
                    t.cancel_waiting(|cmd| matches!(cmd, TabCmd::Run(_)));
                    t.stop();
                }
            }
            Command::CancelMcp { tab, run } => {
                let Some(t) = self.tab(tab) else { return };
                if t.kind == TabKind::Mcp && t.doing_run() == Some(run) {
                    t.stop();
                } else {
                    t.cancel_waiting(|cmd| matches!(cmd, TabCmd::McpRun(r) if r.run == run));
                }
            }
            Command::FetchMore { tab } => {
                if let Some(t) = self.tab(tab) {
                    t.fetch_more();
                }
            }
            cmd @ (Command::LoadSchema { .. } | Command::Check { .. } | Command::Estimate { .. } | Command::Describe { .. }) => {
                if let Some((connection, job)) = SchemaJob::of(cmd) {
                    self.schema_job(connection, job);
                }
            }
            Command::ForClient { client, command } => {
                if let Some((connection, job)) = SchemaJob::of(*command) {
                    self.schema_job(connection, SchemaJob::ForClient { client, job: Box::new(job) });
                }
            }
            Command::RecordRejected { connection, engine, sql } => self.history.borrow_mut().rejected(connection, engine, &sql),
            Command::Pin { pin, tab } => self.pin(pin, tab),
            Command::CancelPin { name } => self.cancel_pin(&name),
            Command::RefreshPins { refresh, names } => {
                let core = self.clone();
                tokio::task::spawn_local(async move { core.refresh(refresh, names).await });
            }
            Command::DropPin { name } => self.drop_pin(&name),
            Command::Watch { watch, what } => self.start_watch(watch, what),
            Command::StopWatch { watch } => self.stop_watch(Some(watch), WatchEnd::Stopped),
            Command::HashQuery { job, connection, database, query, server } => {
                self.schema_job(connection, SchemaJob::HashQuery { job, sql: hash_text(&database, query, server) })
            }
            Command::Export { export, source, format, file } => self.export(export, source, format, file),
            Command::CancelExport { export } => self.cancel_export(export),
            Command::PrepareUpload { upload, source, target } => self.prepare_upload(upload, source, target),
            Command::UploadTargetTable { upload, table } => self.upload_target_table(upload, table),
            Command::Upload { upload, spec } => self.upload(upload, spec),
            Command::CancelUpload { upload } => self.cancel_upload(upload),
            Command::DropTemporary { tab, name } => self.temporary(tab, TempJob::Drop { name }),
            Command::CheckTemporary { tab, names } => self.temporary(tab, TempJob::Check { names }),
            // An answer's secret is kept as it arrives, in its place among the secrets' changes.
            Command::Answer { prompt, answer } => self.prompts.answer(prompt, answer),
            // What holds for the session holds now; the keyring's part waits behind the changes
            // asked before it, the answers' included.
            Command::Secret(op) => self.kept.change(op),
        }
    }

    /// The profiles or settings changed. A schema session whose profile changed goes (all of
    /// them when the SSH profiles changed); the tabs take their profile's new version, which
    /// their next session connects with.
    ///
    /// The schema task of a connection that is still there goes on, so its answers keep the
    /// order of the jobs: those already queued are answered from the old session, and the app
    /// drops them as from before the change, then the session goes, and the jobs after open
    /// one with the new profile. A new task beside the old one could answer a level asked for
    /// again before the old one answered it from the old target. A connection that went ends
    /// its task once its queue is done.
    ///
    /// A watch on a profile that changed ends: it never connects again, and what it looks at is no
    /// longer where the connection goes.
    ///
    /// A script whose `run` changed counts as one that never ran; a run going on finishes, and
    /// the next connect reads the new list.
    ///
    /// The lists are compared by a map of ids: the Azure view sends thousands of connections, and
    /// a search of the list for each would cost the square of them on this one thread.
    fn set_config(&self, connections: Vec<Connection>, ssh: Vec<config::SshProfile>, scripts: Vec<config::Script>, settings: Settings) {
        let by_id: HashMap<&str, &Connection> = connections.iter().map(|c| (c.id.as_str(), c)).collect();
        let changed: std::collections::HashSet<String> = {
            let old = self.connections.borrow();
            old.iter().filter(|o| by_id.get(o.id.as_str()) != Some(o)).map(|o| o.id.clone()).collect()
        };
        {
            let all = *self.ssh_profiles.borrow() != ssh;
            self.schema.borrow_mut().retain(|id, tx| {
                if !all && !changed.contains(id) {
                    return true;
                }
                by_id.contains_key(id.as_str()) && tx.send(SchemaJob::Reset).is_ok()
            });
        }
        let moved = self.watch.borrow().as_ref().is_some_and(|w| changed.contains(w.connection()) || *self.ssh_profiles.borrow() != ssh);
        if moved {
            self.stop_watch(None, WatchEnd::ProfileChanged);
        }
        for t in self.tabs.borrow().values() {
            let id = t.connection.borrow().id.clone();
            if let Some(c) = by_id.get(id.as_str()) {
                *t.connection.borrow_mut() = (*c).clone();
            }
        }
        drop(by_id);
        // The app starts the engine before it told it of any profile: these are the first then.
        if let Err(e) = self.secrets.first_targets(&connections, &ssh) {
            log::warn!("the record of the servers the kept passwords are for could not be written: {e}");
        }
        *self.connections.borrow_mut() = connections;
        *self.ssh_profiles.borrow_mut() = ssh;
        *self.scripts.borrow_mut() = scripts;
        *self.settings.borrow_mut() = settings;
    }

    /// A script run now, as the user asked ([`Command::RunScript`]). A run that ended is told by
    /// its own event; what kept it from running, by [`ScriptEvent::Refused`].
    async fn run_script(&self, connection: &str, script: &str) {
        let conn = self.connections.borrow().iter().find(|c| c.id == connection).cloned();
        let result = match conn {
            Some(conn) => crate::script::now(&self.ctx(), &conn, script).await,
            None => Err(DbError::new(Stage::Script, format!("script {script}: the connection is gone from connections.toml"))),
        };
        if let Err(error) = result {
            self.ev.send(Event::Script(ScriptEvent::Refused { script: script.to_string(), error }));
        }
    }

    /// Lists the targets the account can read for the form's profile `conn`
    /// ([`Command::FindAzureTargets`]), on a task of its own that a cancel drops: `az`'s run
    /// and the request end with it.
    fn find_targets(self: &Rc<Self>, find: u64, conn: Connection, ssh: Vec<config::SshProfile>, scripts: Vec<config::Script>) {
        let core = self.clone();
        let task = tokio::task::spawn_local(async move {
            let mut ctx = core.ctx();
            ctx.ssh_profiles = ssh;
            ctx.scripts = scripts;
            let result = crate::azure_logs::find_targets(&ctx, &conn).await;
            core.finds.borrow_mut().remove(&find);
            core.ev.send(Event::AzureTargets { find, result });
        });
        self.finds.borrow_mut().insert(find, Asked { task: task.abort_handle(), ended: Rc::default() });
    }

    /// Lists `scope` of `cloud` for the Azure view ([`Command::ListAzure`]), on a task of its own
    /// that a cancel drops: `az`'s runs and the requests end with it.
    fn list_azure(self: &Rc<Self>, list: u64, cloud: Cloud, scope: crate::azure_view::ListScope) {
        let core = self.clone();
        let base = crate::azure_view::Base { url: cloud.resource_manager().trim_end_matches('/').to_string(), tls_ca: None };
        #[cfg(feature = "testing")]
        let base = match &self.azure_base {
            Some((url, ca)) => crate::azure_view::Base { url: url.clone(), tls_ca: ca.clone() },
            None => base,
        };
        let ended = Rc::new(Cell::new(false));
        let over = ended.clone();
        let task = tokio::task::spawn_local(async move {
            let ctx = core.ctx();
            let ev = core.ev.clone();
            // The groups of a listing run on tasks of their own, which end with this one's: one
            // of them can still be polled between the cancel and that.
            let told = over.clone();
            let tell: Rc<dyn Fn(crate::azure_view::Listed)> = Rc::new(move |l| match l {
                _ if told.get() => {}
                crate::azure_view::Listed::Accounts(result) => ev.send(Event::AzureListed { list, result }),
                crate::azure_view::Listed::Part(part) => ev.send(Event::AzurePartListed { list, part: Box::new(part) }),
            });
            crate::azure_view::list(&ctx, cloud, scope, base, tell).await;
            if !over.get() {
                core.lists.borrow_mut().remove(&list);
                core.ev.send(Event::AzureListDone { list });
            }
        });
        self.lists.borrow_mut().insert(list, Asked { task: task.abort_handle(), ended });
    }

    /// The staged connection test of the connection form ([`Command::Test`]).
    async fn test(&self, test: u64, conn: Connection, ssh: Vec<config::SshProfile>, scripts: Vec<config::Script>, password: Option<Secret>) {
        let ev = self.ev.clone();
        let mut progress = move |passed: Stage| ev.send(Event::TestStep { test, passed });
        let result = if is_local(&conn.id) {
            self.open_session(&conn, &mut progress).await
        } else {
            let mut ctx = self.ctx();
            ctx.ssh_profiles = ssh;
            ctx.scripts = scripts;
            // A script's answer is kept for a connection that is saved; the form's id is known
            // to be one only if the engine has it. A typed password is the test's alone: the
            // drivers keep neither it nor one asked for when it is refused.
            let saved = self.connections.borrow().iter().find(|c| c.id == conn.id && !conn.id.is_empty()).cloned();
            ctx.saved_target = saved.as_ref().map(|c| (c.auth(), Target::of(c, &self.ssh_profiles.borrow())));
            let saved = saved.map(|c| c.id);
            ctx.purpose = ConnectFor::Test { saved, password };
            session::connect(&ctx, &conn, &mut progress).await
        };
        self.ev.send(Event::TestDone { test, result: result.map(|s| s.info()) });
    }
}
