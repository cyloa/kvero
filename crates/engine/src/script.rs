//! Scripts run before connecting (`docs/dev/plans/PLAN-CONNECT-SCRIPT.md`): a program the user
//! names in `connections.toml`, run on this machine before a connection's first network step,
//! for instance to put this machine's address on a server's allow list.
//!
//! [`before`] runs once at the top of every connect (`session::connect`), before any driver
//! starts and so before every stage that goes over the network: the scripts of the connection's
//! SSH chain, the outermost jump host's first, then the connection's own. Not inside the drivers'
//! transports: those open again for every login attempt and for a cancel's second stream. A
//! connect that then fails where an allow list stops it ([`Blocked`]) runs the scripts concerned
//! once more and tries once more ([`retry`]).
//!
//! A run is a task of its own, not part of any one connect ([`ScriptRuns`]): the connects that
//! need the same script at once (the tabs of a restored session) share it, one that is cancelled
//! only stops waiting, and the run is ended when no connect waits for it any more. A run of a
//! script that changes a firewall must not be killed halfway because the first tab gave up.
//!
//! The program is started directly, never through a shell, with an empty standard input, in a
//! process group of its own that a timeout ends whole. Its environment is the app's, with what
//! the script needs to know in `KVERO_*` variables and never a secret. Its output is read until
//! it exits, then for a moment more, and is for the screen only ([`ScriptOutput`]).
//!
//! Before a script runs for a connection or an SSH profile for the first time, and once its
//! `run` list changed, the user is asked whether it may ([`trust`]); an MCP tab's connect is
//! refused instead.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kvero_core::config::{self, Connection, Script, ScriptWhen, SshVia};
use kvero_core::driver::{Blocked, DbError, Engine, ScriptOutput, Stage};
use kvero_platform::process::ProcessGroup;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

use crate::prompt::{Answer, PromptHub, PromptKind};
use crate::runtime::{Event, EventTx};
use crate::session::{ConnectCtx, ConnectFor};

mod trust;
use trust::Whose;

/// How much of a script's output is kept: its last part.
const KEEP_OUTPUT: usize = 64 * 1024;

/// How long the output is read after the script exited: a process it left running may hold
/// the pipe open for good.
const READ_AFTER_EXIT: Duration = Duration::from_secs(1);

/// The variables a script is told things in. Each is set where it applies and removed where
/// it does not, so one the app inherited never reaches a script as if Kvero had set it.
const VARIABLES: [&str; 11] = [
    "KVERO_SCRIPT", "KVERO_REASON", "KVERO_FOR", "KVERO_HOST", "KVERO_PORT", "KVERO_SSH_PROFILE", "KVERO_CONNECTION_ID", "KVERO_CONNECTION_NAME",
    "KVERO_ENGINE", "KVERO_FAILED_STAGE", "KVERO_SEEN_ADDRESS",
];

/// Why a script runs, as `KVERO_REASON` tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptReason {
    /// Before the first connect through it in this run of the app (`when = "first"`).
    First,
    /// Before every new session (`when = "always"`).
    Always,
    /// Again, after a connect failed the way a missing allow-list entry fails.
    Retry,
    /// The connection test, which always runs it.
    Test,
    /// The user asked for it ("Run now").
    Manual,
}

impl ScriptReason {
    /// The word `KVERO_REASON` holds.
    pub fn key(self) -> &'static str {
        match self {
            ScriptReason::First => "first",
            ScriptReason::Always => "always",
            ScriptReason::Retry => "retry",
            ScriptReason::Test => "test",
            ScriptReason::Manual => "manual",
        }
    }
}

/// A run of a script started or ended ([`Event::Script`]): for the status bar, the connection
/// test's step and "Show last output". A run is shared by every connect that needs it while it
/// goes on ([`ScriptRuns::run`]): `reason` is the one it was started for.
#[derive(Clone, Debug)]
pub enum ScriptEvent {
    Started {
        script: String,
        reason: ScriptReason,
    },
    Ended {
        script: String,
        reason: ScriptReason,
        took: Duration,
        /// Why it failed, naming the program and never quoting its output.
        result: Result<(), String>,
        /// What it printed: for the screen only, never logged.
        output: ScriptOutput,
    },
    /// A run that started was ended before it ended by itself: no connect waited for it any
    /// more, or the engine stopped. It has no end of its own to show.
    Stopped {
        script: String,
        reason: ScriptReason,
    },
    /// A run the user asked for ([`Command::RunScript`](crate::Command::RunScript)) did not
    /// start: the connection or the script is gone, or the user did not let it run.
    Refused {
        script: String,
        error: DbError,
    },
}

/// Whom a run is for, which its `KVERO_*` variables describe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    Connection {
        /// `None` for a connection the form has not saved yet.
        id: Option<String>,
        name: String,
        engine: Engine,
        /// The database's host and port, as seen from the SSH host or from here.
        host: String,
        port: Option<u16>,
        /// The SSH profile the connection goes through.
        ssh: Option<String>,
    },
    Ssh {
        profile: String,
        /// The SSH host and port, after ssh_config.
        host: String,
        port: u16,
    },
}

/// A script a connect needs, and for whom.
#[derive(Clone, Debug)]
pub(crate) struct Need {
    pub(crate) script: Script,
    pub(crate) owner: Owner,
    /// For an SSH profile's script: the profile connects through the system ssh, which has no
    /// session of the app's to prove it got through.
    system_ssh: bool,
}

impl Need {
    fn key(&self) -> Key {
        // A script the Azure view set on a subscription opens each server's firewall (it reads
        // `KVERO_HOST`): the databases of one server share a run, two servers never do.
        let host = match &self.owner {
            Owner::Connection { id: Some(id), host, .. } if kvero_core::config::azure::is_built(id) => Some(host.to_ascii_lowercase()),
            _ => None,
        };
        Key { name: self.script.name.clone(), run: self.script.run.clone(), host }
    }
}

/// What a script is kept by: its name and its program and arguments, so a script whose `run`
/// was edited counts as one that never ran; for a connection the Azure view built, also the
/// database's host.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    name: String,
    run: Vec<String>,
    host: Option<String>,
}

/// What a connect noted of its scripts in [`before`], for its [`retry`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Noted {
    needs: Vec<Need>,
    /// How many runs of each had worked when the connect started: one that ended since (another
    /// tab's) need not run again for this connect.
    worked: Vec<u64>,
    /// Which this connect ran, or waited for a run of: running them once more right after
    /// cannot help it.
    ran: Vec<bool>,
}

/// What a retry tells the script about the failure ([`ScriptReason::Retry`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RetryInfo {
    /// `ssh`, `database` or `login`.
    pub(crate) stage: &'static str,
    /// The address the server said it refused.
    pub(crate) seen: Option<String>,
}

/// What a connect that failed does about its scripts ([`retry`]).
#[derive(Debug, Default)]
pub(crate) struct Retry {
    /// Connect once more: a script concerned ran again for it, or another connect's run of one
    /// worked since it started.
    pub(crate) again: bool,
    /// The scripts concerned that ran for this connect, which a failure after them names.
    ran: Vec<String>,
}

impl Retry {
    /// `e`, the connect's last failure, with a line that the scripts concerned ran, when they
    /// did and it failed where an allow list stops it all the same.
    pub(crate) fn told(&self, mut e: DbError) -> DbError {
        if e.blocked.is_some() && !self.ran.is_empty() {
            let (what, names) = match &self.ran[..] {
                [one] => ("Script", one.clone()),
                [first @ .., last] => ("Scripts", format!("{} and {last}", first.join(", "))),
                [] => unreachable!(),
            };
            e.message = format!("{}\n{what} {names} ran before connecting, and the connect still failed.", e.message);
        }
        e
    }
}

/// The runs of the scripts, shared by every connect of the engine: the run going on for each
/// script, and how many have worked.
pub(crate) struct ScriptRuns {
    entries: Mutex<HashMap<Key, Entry>>,
    /// Where [`ScriptEvent`]s go; `None` in tests that do not look.
    events: Option<EventTx>,
    /// Variables set for every script on top of the app's environment: a test's own `HOME`
    /// and the like.
    env: Vec<(String, OsString)>,
    next: AtomicU64,
    /// The record of the scripts the user let run, and of the Azure CLI the settings name
    /// ([`CliTrust`]); `None` keeps none.
    trust: Option<PathBuf>,
    /// The questions whether a script may run that wait for their answer, so that connects that
    /// need the same answer at once (the tabs of a restored session) share one.
    questions: Mutex<HashMap<Question, watch::Receiver<Option<bool>>>>,
}

/// What a question whether a script may run is about: for whom (`None`: a connection not saved
/// yet), the script, and its `run` list's hash. For the Azure CLI, as the record has it.
type Question = (Option<Whose>, String, String);

#[derive(Default)]
struct Entry {
    /// The runs that worked, in this run of the app.
    worked: u64,
    running: Option<Running>,
}

/// A run going on, and the connects that wait for it.
struct Running {
    id: u64,
    waiters: usize,
    done: watch::Receiver<Option<Arc<Ended>>>,
    task: tokio::task::AbortHandle,
    /// What the run was told about a failure, when a retry started it.
    retry: Option<RetryInfo>,
}

/// What a connect that needs a script finds ([`ScriptRuns::join`]).
enum Joined {
    /// The run it waits for, its own or one going on that serves it too.
    Waits(u64, watch::Receiver<Option<Arc<Ended>>>),
    /// A run going on that was not told what this retry tells: the retry starts its own once
    /// that one ended.
    After(watch::Receiver<Option<Arc<Ended>>>),
}

/// How a run ended.
#[derive(Debug)]
struct Ended {
    result: Result<(), String>,
    took: Duration,
    output: ScriptOutput,
}

impl ScriptRuns {
    pub(crate) fn new(events: Option<EventTx>, env: Vec<(String, OsString)>, trust: Option<PathBuf>) -> ScriptRuns {
        ScriptRuns { entries: Mutex::new(HashMap::new()), events, env, next: AtomicU64::new(1), trust, questions: Mutex::new(HashMap::new()) }
    }

    /// The answer to `question`: that of the one going on, else of a new one, `ask`. A connect
    /// that asked and gave up (a cancelled tab) leaves the question to one that still waits.
    pub(crate) async fn answer(&self, question: Question, ask: impl Future<Output = bool>) -> bool {
        let mut ask = Some(ask);
        loop {
            // The question going on, or a new one of this connect's.
            let going_on = {
                let mut questions = self.questions.lock().unwrap_or_else(PoisonError::into_inner);
                match questions.get(&question) {
                    Some(rx) => Err(rx.clone()),
                    None => {
                        let (tx, rx) = watch::channel(None);
                        questions.insert(question.clone(), rx.clone());
                        Ok((tx, rx))
                    }
                }
            };
            match going_on {
                Ok((tx, rx)) => {
                    let _asking = Asking { runs: self, question: &question, rx };
                    let answer = ask.take().expect("asked once").await;
                    let _ = tx.send(Some(answer));
                    return answer;
                }
                Err(mut rx) => {
                    if let Ok(answer) = rx.wait_for(Option::is_some).await {
                        return answer.unwrap_or(false);
                    }
                }
            }
        }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn worked(&self, key: &Key) -> u64 {
        self.entries().get(key).map_or(0, |e| e.worked)
    }

    fn send(&self, e: ScriptEvent) {
        if let Some(events) = &self.events {
            events.send(Event::Script(e));
        }
    }

    /// Runs `need`'s script for `reason`, or waits for the run of it going on; the error of a run
    /// that failed, with its output. A caller that gives up (its future dropped) stops waiting;
    /// the run is ended once nobody waits for it.
    ///
    /// A retry tells its run where the connect failed and which address the server saw
    /// (`retry`), which a script may need to let this computer in: it waits only for a run told
    /// the same. A run going on for another reason is let end first, and the retry's own starts
    /// after it.
    pub(crate) async fn run(self: &Arc<Self>, need: &Need, reason: ScriptReason, retry: Option<&RetryInfo>) -> Result<(), DbError> {
        let key = need.key();
        let (id, mut done) = loop {
            match self.join(&key, need, reason, retry) {
                Joined::Waits(id, done) => break (id, done),
                Joined::After(mut going_on) => {
                    let _ = going_on.wait_for(Option::is_some).await;
                }
            }
        };
        let _waiter = Waiter { runs: self.clone(), key, id };
        let ended = match done.wait_for(Option::is_some).await {
            Ok(v) => v.clone(),
            Err(_) => None,
        };
        let name = &need.script.name;
        match ended {
            Some(e) => match &e.result {
                Ok(()) => Ok(()),
                Err(why) => Err(DbError::new(Stage::Script, format!("script {name}: {why}")).with_script_output(e.output.clone())),
            },
            // The engine stops: the run went with it.
            None => Err(DbError::new(Stage::Script, format!("script {name}: stopped"))),
        }
    }

    /// The run of `key` going on, counted as waited for, else a new one started for `need`. A
    /// retry does not wait for a run going on that was told something else: see [`Self::run`].
    fn join(self: &Arc<Self>, key: &Key, need: &Need, reason: ScriptReason, retry: Option<&RetryInfo>) -> Joined {
        let mut entries = self.entries();
        let entry = entries.entry(key.clone()).or_default();
        if let Some(r) = &mut entry.running {
            if retry.is_some() && r.retry.as_ref() != retry {
                return Joined::After(r.done.clone());
            }
            r.waiters += 1;
            return Joined::Waits(r.id, r.done.clone());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = watch::channel(None);
        let mut env = environment(need, reason, retry);
        env.extend(self.env.iter().cloned());
        let runs = self.clone();
        let (key, script) = (key.clone(), need.script.clone());
        let task = tokio::spawn(async move {
            let mut told = Told { runs: runs.clone(), script: script.name.clone(), reason, done: false };
            runs.send(ScriptEvent::Started { script: script.name.clone(), reason });
            let ended = execute(&script.run, script.timeout(), &env).await;
            runs.finished(&key, id, &ended);
            told.done = true;
            runs.send(ScriptEvent::Ended { script: script.name.clone(), reason, took: ended.took, result: ended.result.clone(), output: ended.output.clone() });
            let _ = tx.send(Some(Arc::new(ended)));
        });
        entry.running = Some(Running { id, waiters: 1, done: rx.clone(), task: task.abort_handle(), retry: retry.cloned() });
        Joined::Waits(id, rx)
    }

    /// Run `id` of `key` ended: it is no longer the one going on, and counts if it worked.
    fn finished(&self, key: &Key, id: u64, ended: &Ended) {
        let mut entries = self.entries();
        let entry = entries.entry(key.clone()).or_default();
        if entry.running.as_ref().is_some_and(|r| r.id == id) {
            entry.running = None;
        }
        if ended.result.is_ok() {
            entry.worked += 1;
        }
    }
}

/// One connect waiting for run `id` of `key`. The last one to go ends a run that is still going
/// on: nobody needs it any more.
struct Waiter {
    runs: Arc<ScriptRuns>,
    key: Key,
    id: u64,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let mut entries = self.runs.entries();
        let Some(entry) = entries.get_mut(&self.key) else { return };
        let Some(r) = entry.running.as_mut().filter(|r| r.id == self.id) else { return };
        r.waiters -= 1;
        if r.waiters == 0 {
            r.task.abort();
            entry.running = None;
        }
    }
}

/// The connect that asks a question: when it is done, answered or given up, the question is no
/// longer the one going on.
struct Asking<'a> {
    runs: &'a ScriptRuns,
    question: &'a Question,
    rx: watch::Receiver<Option<bool>>,
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        let mut questions = self.runs.questions.lock().unwrap_or_else(PoisonError::into_inner);
        if questions.get(self.question).is_some_and(|rx| rx.same_channel(&self.rx)) {
            questions.remove(self.question);
        }
    }
}

/// Whether `need`'s script may run for the connect of `conn`: the user let it run for its
/// connection or SSH profile, as it is now, or says so now. "Run" is recorded, except for a
/// connection not saved yet. An MCP tab's connect never asks: the user opens the connection in
/// Kvero once to allow it. Ten tabs that need the answer at once share one question.
async fn allowed(ctx: &ConnectCtx, conn: &Connection, need: &Need) -> Result<(), DbError> {
    let runs = &ctx.script_runs;
    let name = &need.script.name;
    let digest = trust::digest(&need.script.run);
    // A built connection's script set on its server or subscription is let run there once,
    // for every database under it.
    let scope = match (&need.owner, &ctx.purpose) {
        // A connection test's connection is the form's: what it was let run for stays its own.
        (_, ConnectFor::Test { .. }) => None,
        (Owner::Connection { id: Some(id), .. }, _) => ctx.script_scopes.get(id),
        _ => None,
    };
    let whose = match (&need.owner, scope) {
        (_, Some(s)) => Some(Whose::Scope(s.key.clone())),
        (Owner::Connection { id, .. }, None) => id.clone().map(Whose::Connection),
        (Owner::Ssh { profile, .. }, None) => Some(Whose::Ssh(profile.clone())),
    };
    let record = runs.trust.clone().zip(whose.clone());
    if let Some((path, whose)) = record.clone() {
        let (name, digest) = (name.clone(), digest.clone());
        if tokio::task::spawn_blocking(move || trust::trusted(&path, &whose, &name, &digest)).await.unwrap_or(false) {
            return Ok(());
        }
    }
    if !ctx.purpose.asks_scripts() {
        return Err(DbError::new(Stage::Script, format!("script {name} has not been allowed to run yet: open the connection in Kvero once to allow it")));
    }
    let kind = PromptKind::RunScript {
        name: conn.name.clone(),
        scope: scope.map(|s| s.label.clone()),
        profile: match &need.owner {
            Owner::Ssh { profile, .. } => Some(profile.clone()),
            Owner::Connection { .. } => None,
        },
        script: name.clone(),
        command: need.script.command_line(),
        kept: record.is_some(),
    };
    let ask = async {
        if !matches!(ctx.prompts.ask(kind).await, Answer::Allow { .. }) {
            return false;
        }
        if let Some((path, whose)) = record {
            let (name, digest) = (name.clone(), digest.clone());
            let noted = tokio::task::spawn_blocking(move || trust::note(&path, &whose, &name, &digest)).await;
            if let Ok(Err(e)) = noted {
                log::warn!("the record of trusted scripts could not be written: {e}");
            }
        }
        true
    };
    if runs.answer((whose, name.clone(), digest.clone()), ask).await {
        Ok(())
    } else {
        Err(DbError::new(Stage::Script, format!("script {name}: not allowed to run")))
    }
}

/// Whether the Azure CLI that `settings.toml` names (`[azure] cli`) may run. The file may come
/// with a synced folder, as `connections.toml` may, so a change of it must not start a program
/// silently either: the user is asked before the program runs for the first time and once the
/// setting names another, and "Run" goes into the scripts' record ([`trust`]).
#[derive(Clone)]
pub(crate) struct CliTrust {
    runs: Arc<ScriptRuns>,
    prompts: Arc<PromptHub>,
    asks: bool,
}

/// What [`CliTrust::word`] finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    Run,
    DontRun,
    /// The user has not said yet, and may not be asked here.
    NotAsked,
}

impl CliTrust {
    /// `asks`: whether the user may be asked ([`ConnectFor::asks_scripts`]).
    pub(crate) fn new(runs: Arc<ScriptRuns>, prompts: Arc<PromptHub>, asks: bool) -> CliTrust {
        CliTrust { runs, prompts, asks }
    }

    /// The user's word on `program`, the setting's with `~` expanded: the one kept, else the
    /// answer to a question, which those who need it at once share.
    pub(crate) async fn word(&self, program: &str) -> Word {
        let (whose, digest) = (azure_cli_setting(), trust::digest(&[program.to_string()]));
        let record = self.runs.trust.clone();
        if let Some(path) = record.clone() {
            let (whose, digest) = (whose.clone(), digest.clone());
            if tokio::task::spawn_blocking(move || trust::trusted(&path, &whose, AZ, &digest)).await.unwrap_or(false) {
                return Word::Run;
            }
        }
        if !self.asks {
            return Word::NotAsked;
        }
        let kind = PromptKind::RunAzureCli { program: program.to_string() };
        let ask = async {
            if !matches!(self.prompts.ask(kind).await, Answer::Allow { .. }) {
                return false;
            }
            if let Some(path) = record {
                let (whose, digest) = (whose.clone(), digest.clone());
                let noted = tokio::task::spawn_blocking(move || trust::note(&path, &whose, AZ, &digest)).await;
                if let Ok(Err(e)) = noted {
                    log::warn!("the record of trusted scripts could not be written: {e}");
                }
            }
            true
        };
        if self.runs.answer((Some(whose.clone()), AZ.to_string(), digest.clone()), ask).await { Word::Run } else { Word::DontRun }
    }
}

/// What the record and the questions call the Azure CLI, where a script has its name, and the
/// setting that names it.
const AZ: &str = "az";

fn azure_cli_setting() -> Whose {
    Whose::Setting("azure.cli".to_string())
}

/// Lets the Azure CLI of the setting `cli` run, as the user's "Run" would, in `record`: for the
/// fake one of a test that is not about the question.
#[cfg(any(test, feature = "testing"))]
pub fn allow_azure_cli(record: &std::path::Path, cli: &str) {
    let program = kvero_platform::paths::expand_tilde(cli.trim()).to_string_lossy().into_owned();
    trust::note(record, &azure_cli_setting(), AZ, &trust::digest(&[program])).expect("the record can be written");
}

/// Tells that a run ended without an end of its own ([`ScriptEvent::Stopped`]): nobody waited
/// for it any more, or the engine stopped.
struct Told {
    runs: Arc<ScriptRuns>,
    script: String,
    reason: ScriptReason,
    done: bool,
}

impl Drop for Told {
    fn drop(&mut self) {
        if !self.done {
            let script = std::mem::take(&mut self.script);
            self.runs.send(ScriptEvent::Stopped { script, reason: self.reason });
        }
    }
}

/// The variables of a run of `need`'s script for `reason`.
fn environment(need: &Need, reason: ScriptReason, retry: Option<&RetryInfo>) -> Vec<(String, OsString)> {
    let mut env: Vec<(String, OsString)> = Vec::new();
    let mut set = |k: &str, v: &str| env.push((k.to_string(), OsString::from(v)));
    set("KVERO_SCRIPT", &need.script.name);
    set("KVERO_REASON", reason.key());
    match &need.owner {
        Owner::Connection { id, name, engine, host, port, ssh } => {
            set("KVERO_FOR", "connection");
            set("KVERO_HOST", host);
            set("KVERO_PORT", &port.map(|p| p.to_string()).unwrap_or_default());
            if let Some(ssh) = ssh {
                set("KVERO_SSH_PROFILE", ssh);
            }
            set("KVERO_CONNECTION_ID", id.as_deref().unwrap_or_default());
            set("KVERO_CONNECTION_NAME", name);
            set("KVERO_ENGINE", engine.key());
        }
        Owner::Ssh { profile, host, port } => {
            set("KVERO_FOR", "ssh");
            set("KVERO_HOST", host);
            set("KVERO_PORT", &port.to_string());
            set("KVERO_SSH_PROFILE", profile);
        }
    }
    if let Some(r) = retry {
        set("KVERO_FAILED_STAGE", r.stage);
        if let Some(a) = &r.seen {
            set("KVERO_SEEN_ADDRESS", a);
        }
    }
    env
}

/// The scripts a connect of `conn` needs, in the order they run ([`config::scripts_before`]),
/// each with what it runs for. A script that `connections.toml` does not have stops the connect
/// here, and so does a script on a connection with no network step of ours (SQLite, Azure
/// Monitor Logs: [`Engine::runs_scripts_before`]), which the reader leaves out already.
pub(crate) fn needs(ctx: &ConnectCtx, conn: &Connection) -> Result<Vec<Need>, DbError> {
    if conn.before.is_some() && !conn.engine.runs_scripts_before() {
        return Err(DbError::new(Stage::Script, format!("{} has no network step to run a script before; leave before out", conn.engine.label())));
    }
    config::scripts_before(conn, &ctx.ssh_profiles)
        .into_iter()
        .map(|u| {
            let script = ctx.scripts.iter().find(|s| s.name == u.name).cloned().ok_or_else(|| {
                let whose = match u.ssh {
                    Some(p) => format!("SSH profile \"{}\"", p.name),
                    None if conn.name.is_empty() => "the connection".to_string(),
                    None => format!("connection \"{}\"", conn.name),
                };
                let which = match config::repeatable_script_name(u.name) {
                    Some(name) => format!("the script \"{name}\", which"),
                    None => "a script that".to_string(),
                };
                DbError::new(Stage::Script, format!("{whose} names {which} connections.toml does not have; the connection waits until it is added"))
            })?;
            Ok(match u.ssh {
                Some(p) => {
                    let mut sp = kvero_ssh::SshProfile::new(p.name.clone(), p.host.clone(), kvero_ssh::SshAuth::Default);
                    (sp.port, sp.user) = (p.port, p.user.clone());
                    let (host, port) = ctx.ssh.address(&sp);
                    Need { script, owner: Owner::Ssh { profile: p.name.clone(), host, port }, system_ssh: p.via == SshVia::System }
                }
                None => {
                    // A connection test's connection is the saved one it was opened from, if any.
                    let id = match &ctx.purpose {
                        ConnectFor::Test { saved, .. } => saved.clone(),
                        _ => (!conn.id.is_empty()).then(|| conn.id.clone()),
                    };
                    let owner = Owner::Connection {
                        id,
                        name: conn.name.clone(),
                        engine: conn.engine,
                        host: conn.host.as_deref().unwrap_or_default().trim().to_string(),
                        port: conn.effective_port().and_then(config::Port::known),
                        ssh: conn.ssh.clone(),
                    };
                    Need { script, owner, system_ssh: false }
                }
            })
        })
        .collect()
}

/// Runs the scripts a connect of `conn` needs before it connects, as their `when` says, and
/// notes how many runs of each had worked. A connection test runs every one of them; the stage
/// is reported once they all passed. The first that fails stops the connect.
pub(crate) async fn before(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Noted, DbError> {
    let needs = needs(ctx, conn)?;
    if needs.is_empty() {
        return Ok(Noted::default());
    }
    let worked = needs.iter().map(|n| ctx.script_runs.worked(&n.key())).collect();
    let mut ran = vec![false; needs.len()];
    for (need, ran) in needs.iter().zip(&mut ran) {
        let reason = match (ctx.purpose.is_test(), need.script.when) {
            (true, _) => ScriptReason::Test,
            (false, ScriptWhen::First) => ScriptReason::First,
            (false, ScriptWhen::Always) => ScriptReason::Always,
        };
        if reason != ScriptReason::Test && skips(ctx, need).await {
            continue;
        }
        *ran = true;
        allowed(ctx, conn, need).await?;
        ctx.script_runs.run(need, reason, None).await?;
    }
    progress(Stage::Script);
    Ok(Noted { needs, worked, ran })
}

/// Runs `script`, one of those a connect of `conn` runs, now and whatever its `when` says, as the
/// user asked ("Run now"): for whom it runs before such a connect, and let run as there. What
/// kept it from starting is the error; a run that ended is told by its [`ScriptEvent::Ended`].
pub(crate) async fn now(ctx: &ConnectCtx, conn: &Connection, script: &str) -> Result<(), DbError> {
    let needs = needs(ctx, conn)?;
    let Some(need) = needs.iter().find(|n| n.script.name == script) else {
        return Err(DbError::new(Stage::Script, format!("connection \"{}\" runs no script {script} before connecting", conn.name)));
    };
    allowed(ctx, conn, need).await?;
    // Its failure is in its event, with its output.
    let _ = ctx.script_runs.run(need, ScriptReason::Manual, None).await;
    Ok(())
}

/// What a connect of `conn` that failed with `e` does about the scripts it noted
/// (PLAN-CONNECT-SCRIPT section 4). A failure where an allow list stops it ([`Blocked`]) runs the
/// scripts concerned once more, those of the SSH profile not reached and of the profiles outside
/// it, or the connection's own for its database; and the connect tries once more. Not a script
/// this connect ran already: running it again right after cannot help. Nor one whose run by
/// another connect worked since this one started: the tabs of a restored session that fail in
/// turn run it once, and the others only try again. A script that fails here is the connect's
/// error.
pub(crate) async fn retry(ctx: &ConnectCtx, conn: &Connection, noted: &Noted, e: &DbError) -> Result<Retry, DbError> {
    let Some(blocked) = e.blocked.as_deref() else { return Ok(Retry::default()) };
    let concerned = concerned(ctx, conn, blocked);
    let mut out = Retry::default();
    let mut run = Vec::new();
    for (i, need) in noted.needs.iter().enumerate() {
        if !concerned.contains(&need.script.name) {
            continue;
        }
        if noted.ran[i] {
            out.ran.push(need.script.name.clone());
        } else if ctx.script_runs.worked(&need.key()) > noted.worked[i] {
            out.ran.push(need.script.name.clone());
            out.again = true;
        } else {
            run.push(need);
        }
    }
    let seen = match blocked {
        Blocked::Login { seen } => seen.clone(),
        _ => None,
    };
    let info = RetryInfo { stage: blocked.key(), seen };
    for need in run {
        allowed(ctx, conn, need).await?;
        ctx.script_runs.run(need, ScriptReason::Retry, Some(&info)).await?;
        out.ran.push(need.script.name.clone());
        out.again = true;
    }
    Ok(out)
}

/// The names of the scripts a failure at `blocked` concerns: for an SSH host, the scripts of its
/// profile and of the profiles outside it (a host ssh_config's `ProxyJump` adds, which has no
/// script of its own, stands for the whole chain); for the database, the connection's.
fn concerned(ctx: &ConnectCtx, conn: &Connection, blocked: &Blocked) -> Vec<String> {
    match blocked {
        Blocked::Ssh(profile) => {
            let chain = conn.ssh.as_deref().and_then(|s| config::jump_chain(&ctx.ssh_profiles, s).ok()).unwrap_or_default();
            let from = chain.iter().position(|p| p.name == *profile).unwrap_or(0);
            chain[from..].iter().filter_map(|p| p.before.clone()).collect()
        }
        Blocked::Database | Blocked::Login { .. } => conn.before.iter().cloned().collect(),
    }
}

/// Whether `need` is left out of a connect: a profile's script while the built-in client has a
/// live session for the profile, which is the proof it got through; and a script of
/// `when = "first"` once a run of it worked.
async fn skips(ctx: &ConnectCtx, need: &Need) -> bool {
    if let Owner::Ssh { profile, .. } = &need.owner
        && !need.system_ssh
        && ctx.ssh.is_open(profile).await
    {
        return true;
    }
    need.script.when == ScriptWhen::First && ctx.script_runs.worked(&need.key()) > 0
}

/// Runs `run` with `env` set on top of the app's environment, for at most `timeout`, and reads
/// what it prints.
async fn execute(run: &[String], timeout: Duration, env: &[(String, OsString)]) -> Ended {
    let started = Instant::now();
    let fail = |why: String| Ended { result: Err(why), took: started.elapsed(), output: ScriptOutput::default() };
    let Some((program, args)) = run.split_first() else { return fail("no program to run".to_string()) };
    let mut cmd = std::process::Command::new(kvero_platform::paths::expand_tilde(program));
    cmd.args(args);
    for v in VARIABLES {
        cmd.env_remove(v);
    }
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    kvero_platform::process::hide_console(&mut cmd);
    kvero_platform::process::own_group(&mut cmd);
    let mut cmd = tokio::process::Command::from(cmd);
    cmd.kill_on_drop(true);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return fail(format!("{program} was not found")),
        Err(e) => return fail(format!("{program} could not be started: {e}")),
    };
    let group = child.id().map(ProcessGroup::of);
    let mut child = Child { child, group };
    let (out, err) = (child.child.stdout.take(), child.child.stderr.take());
    let tail = Mutex::new(Tail::default());
    let reading = async { tokio::join!(pump(out, &tail), pump(err, &tail)) };
    tokio::pin!(reading);
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut read_all = false;
    let status = loop {
        tokio::select! {
            _ = &mut reading, if !read_all => read_all = true,
            s = child.child.wait() => break Some(s),
            () = &mut deadline => break None,
        }
    };
    let result = match status {
        None => {
            child.end();
            let _ = child.child.wait().await;
            Err(format!("{program} did not end within {} s, and was ended", timeout.as_secs()))
        }
        Some(Err(e)) => Err(format!("{program} could not be waited for: {e}")),
        Some(Ok(status)) => {
            // A process it left running may hold the output open; it is read for a moment.
            if !read_all {
                let _ = tokio::time::timeout(READ_AFTER_EXIT, &mut reading).await;
            }
            let took = format_secs(started.elapsed());
            match status.code() {
                Some(0) => Ok(()),
                Some(n) => Err(format!("{program} ended with exit code {n} after {took} s")),
                None => Err(format!("{program} was ended by a signal after {took} s")),
            }
        }
    };
    let output = std::mem::take(&mut *tail.lock().unwrap_or_else(PoisonError::into_inner)).text();
    Ended { result, took: started.elapsed(), output: ScriptOutput::new(output) }
}

fn format_secs(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64())
}

/// Reads `pipe` to its end into `tail`.
async fn pump(pipe: Option<impl AsyncRead + Unpin>, tail: &Mutex<Tail>) {
    let Some(mut pipe) = pipe else { return };
    let mut buf = [0u8; 8192];
    while let Ok(n) = pipe.read(&mut buf).await
        && n > 0
    {
        tail.lock().unwrap_or_else(PoisonError::into_inner).push(&buf[..n]);
    }
}

/// The last [`KEEP_OUTPUT`] bytes of what a script printed, stdout and stderr in the order
/// they came.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    /// Its start was dropped, maybe in the middle of a character.
    cut: bool,
}

impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > 2 * KEEP_OUTPUT {
            self.bytes.drain(..self.bytes.len() - KEEP_OUTPUT);
            self.cut = true;
        }
    }

    /// The text kept, from the first whole character on.
    fn text(self) -> String {
        let from = self.bytes.len().saturating_sub(KEEP_OUTPUT);
        let mut kept = &self.bytes[from..];
        if self.cut || from > 0 {
            while let [b, rest @ ..] = kept
                && b & 0xC0 == 0x80
            {
                kept = rest;
            }
        }
        String::from_utf8_lossy(kept).into_owned()
    }
}

/// A script's process and its group: dropped while it still runs (a timeout, nobody waiting,
/// the engine stopping), it ends the group and then the script itself, so what the script
/// started ends too. After the script ended nothing is ended: a script may leave a process
/// running on purpose.
struct Child {
    child: tokio::process::Child,
    group: Option<ProcessGroup>,
}

impl Child {
    /// Ends the group, then the script: a script the system would not put in a group of its own
    /// (a job object Windows refused) is ended all the same, so waiting for it ends.
    fn end(&mut self) {
        if let Some(g) = &self.group {
            g.end();
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.child.id().is_some() {
            self.end();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
