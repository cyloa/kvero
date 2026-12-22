//! The scripts run before connecting (PLAN-CONNECT-SCRIPT S2 to S4): small `sh` scripts written
//! into a temporary folder, each seeing the test's own `HOME`. Elsewhere than on Unix only the
//! tests that run no script are built, and the helpers wait unused.

#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use kvero_core::config::{DbAuth, SshProfile};
use kvero_core::secrets::Secrets;
use kvero_ssh::{SshEnv, SshManager, SshOptions};

use super::*;
use crate::prompt::{HubPrompter, PromptHub};
use crate::secret_queue::SecretQueue;
use crate::session::SessionLimits;

/// A script `name` that runs `sh -c code` with `args` after it (`$0`, `$1`, …).
fn script(name: &str, code: &str, args: &[&Path]) -> Script {
    let mut run = vec!["sh".to_string(), "-c".to_string(), code.to_string()];
    run.extend(args.iter().map(|p| p.display().to_string()));
    Script { name: name.into(), run, ..Script::default() }
}

/// A connection's need of `s`.
fn need(s: Script) -> Need {
    let owner = Owner::Connection {
        id: Some("k3f9q2".into()),
        name: "ACME ERP".into(),
        engine: Engine::Postgres,
        host: "10.0.4.12".into(),
        port: Some(5432),
        ssh: Some("acme-jump".into()),
    };
    Need { script: s, owner, system_ssh: false }
}

/// Runs whose scripts see `dir`'s home and folders, and whose events go to the receiver.
fn runs(dir: &Path) -> (Arc<ScriptRuns>, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    (Arc::new(ScriptRuns::new(Some(EventTx::to(tx)), crate::runtime::script_env(dir), None)), rx)
}

/// The script events sent so far.
fn script_events(rx: &mpsc::Receiver<Event>) -> Vec<ScriptEvent> {
    rx.try_iter()
        .filter_map(|e| match e {
            Event::Script(s) => Some(s),
            _ => None,
        })
        .collect()
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
}

/// Waits up to 5 s for `path` to hold a process id, and gives it.
async fn pid_in(path: &Path) -> u32 {
    for _ in 0..100 {
        if let Some(pid) = std::fs::read_to_string(path).ok().and_then(|t| t.trim().parse().ok()) {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no process id in {}", path.display());
}

/// Whether process `pid` ends within 3 s.
async fn ends(pid: u32) -> bool {
    for _ in 0..60 {
        if !kvero_platform::process::is_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Ten connects that need a script at once (the tabs of a restored session) share one run, and
/// each gets its end; the run counts once.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn ten_connects_at_once_share_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("runs");
    let (runs, events) = runs(dir.path());
    let n = need(script("fw", "echo run >> \"$0\"; sleep 0.3", &[&log]));
    let waits: Vec<_> = (0..10)
        .map(|_| {
            let (runs, n) = (runs.clone(), n.clone());
            tokio::spawn(async move { runs.run(&n, ScriptReason::First, None).await })
        })
        .collect();
    for w in waits {
        assert!(w.await.unwrap().is_ok());
    }
    assert_eq!(lines(&log), ["run"], "one run for ten connects");
    assert_eq!(runs.worked(&n.key()), 1);
    let events = script_events(&events);
    assert!(matches!(&events[..], [ScriptEvent::Started { script, .. }, ScriptEvent::Ended { result: Ok(()), .. }] if script == "fw"), "{events:?}");
}

/// The run is the script's own, not the first connect's: when that one gives up (a cancelled
/// tab), the run goes on for the one still waiting, and is not started twice.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_run_goes_on_when_its_first_waiter_gives_up() {
    let dir = tempfile::tempdir().unwrap();
    let (log, done) = (dir.path().join("runs"), dir.path().join("done"));
    let (runs, _events) = runs(dir.path());
    let n = need(script("fw", "echo run >> \"$0\"; sleep 0.5; echo yes > \"$1\"", &[&log, &done]));
    let first = tokio::time::timeout(Duration::from_millis(150), runs.run(&n, ScriptReason::First, None));
    let second = {
        let (runs, n) = (runs.clone(), n.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            runs.run(&n, ScriptReason::First, None).await
        })
    };
    assert!(first.await.is_err(), "the first waiter gave up");
    assert!(second.await.unwrap().is_ok());
    assert_eq!(lines(&done), ["yes"], "the run went to its end");
    assert_eq!(lines(&log), ["run"], "and ran once");
}

/// A run nobody waits for any more is ended, with what it started, and says so; the next
/// connect starts a new one.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_run_nobody_waits_for_ends_with_what_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let pid = dir.path().join("pid");
    let (runs, events) = runs(dir.path());
    let n = need(script("fw", "sleep 30 & echo $! > \"$0\"; wait", &[&pid]));
    let waiting = tokio::spawn({
        let (runs, n) = (runs.clone(), n.clone());
        async move { runs.run(&n, ScriptReason::First, None).await }
    });
    let sleep = pid_in(&pid).await;
    waiting.abort();
    let _ = waiting.await;
    assert!(ends(sleep).await, "the script's child {sleep} still runs");
    tokio::task::yield_now().await;
    let events = script_events(&events);
    assert!(matches!(&events[..], [ScriptEvent::Started { .. }, ScriptEvent::Stopped { script, reason: ScriptReason::First }] if script == "fw"), "{events:?}");
    assert_eq!(runs.worked(&n.key()), 0);
    assert!(runs.entries().get(&n.key()).is_some_and(|e| e.running.is_none()), "no run left going on");
}

/// A retry tells its run where the connect failed: it does not wait for a run going on that was
/// started for another reason and told nothing, but starts its own once that one ended. Another
/// retry told the same waits for it; a connect that tells nothing waits for any run.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_retry_runs_told_what_failed() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("runs");
    let (runs, _events) = runs(dir.path());
    let n = need(script("fw", "echo \"$KVERO_REASON $KVERO_FAILED_STAGE $KVERO_SEEN_ADDRESS\" >> \"$0\"; sleep 0.3", &[&log]));
    let seen = RetryInfo { stage: "login", seen: Some("203.0.113.7".into()) };
    let start = |reason, retry: Option<RetryInfo>, after: u64| {
        let (runs, n) = (runs.clone(), n.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(after)).await;
            runs.run(&n, reason, retry.as_ref()).await
        })
    };
    let waits = [
        start(ScriptReason::First, None, 0),
        start(ScriptReason::Retry, Some(seen.clone()), 50),
        start(ScriptReason::Retry, Some(seen.clone()), 100),
        start(ScriptReason::Always, None, 450),
    ];
    for w in waits {
        assert!(w.await.unwrap().is_ok());
    }
    assert_eq!(lines(&log), ["first  ", "retry login 203.0.113.7"], "the first run, then one for both retries, which the last connect joined");
    assert_eq!(runs.worked(&n.key()), 2);
}

/// A script that runs out of time is ended even when it has no group of its own (Windows may
/// refuse the job object): waiting for it ends.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_script_without_a_group_is_ended_all_the_same() {
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("30").kill_on_drop(true);
    let mut child = Child { child: cmd.spawn().unwrap(), group: None };
    child.end();
    let status = tokio::time::timeout(Duration::from_secs(5), child.child.wait()).await.expect("ended").unwrap();
    assert!(!status.success());
}

/// A script that runs out of time is ended, together with what it started, and the connect
/// fails at the script's stage, naming the program and the time.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_timeout_ends_the_script_and_what_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let pid = dir.path().join("pid");
    let (runs, _events) = runs(dir.path());
    let mut s = script("slow", "sleep 30 & echo $! > \"$0\"; echo waiting; wait", &[&pid]);
    s.timeout = Some(1);
    let started = Instant::now();
    let e = runs.run(&need(s), ScriptReason::First, None).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!((e.stage, e.message.as_str()), (Stage::Script, "script slow: sh did not end within 1 s, and was ended"));
    assert_eq!(e.script_output.as_deref().map(ScriptOutput::text), Some("waiting\n"));
    assert!(ends(pid_in(&pid).await).await, "the script's child still runs");
}

/// A script may leave a process running on purpose (a tunnel, an agent). That process holds
/// the output open, and the connect does not wait for it: it goes on a moment after the script
/// ended, and the process is left alone.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_process_the_script_leaves_holds_nothing_up() {
    let dir = tempfile::tempdir().unwrap();
    let (pid, group) = (dir.path().join("pid"), dir.path().join("group"));
    let (runs, _events) = runs(dir.path());
    let n = need(script("tunnel", "echo $$ > \"$1\"; sleep 30 & echo $! > \"$0\"; echo up", &[&pid, &group]));
    let started = Instant::now();
    assert!(runs.run(&n, ScriptReason::First, None).await.is_ok());
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    let sleep = pid_in(&pid).await;
    let alive = kvero_platform::process::is_alive(sleep);
    // Whatever the test found, nothing it started outlives it.
    kvero_platform::process::end_group(pid_in(&group).await);
    assert!(alive, "the process the script left was ended");
}

/// What a script is told: who it runs for and why, in its variables, with the test's own home
/// (never the user's) and an empty standard input.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn what_a_script_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join("env");
    let (runs, _events) = runs(dir.path());
    let n = need(script("fw", "env > \"$0\"; cat > \"$0.in\"", &[&env]));
    assert!(runs.run(&n, ScriptReason::First, None).await.is_ok());
    let told: Vec<String> = lines(&env);
    let get = |k: &str| told.iter().find_map(|l| l.strip_prefix(&format!("{k}="))).map(str::to_string);
    assert_eq!(get("HOME"), Some(dir.path().join("home").display().to_string()), "the test's home");
    assert_eq!(get("XDG_CONFIG_HOME"), Some(dir.path().join("config").display().to_string()));
    for (k, v) in [
        ("KVERO_SCRIPT", "fw"),
        ("KVERO_REASON", "first"),
        ("KVERO_FOR", "connection"),
        ("KVERO_HOST", "10.0.4.12"),
        ("KVERO_PORT", "5432"),
        ("KVERO_SSH_PROFILE", "acme-jump"),
        ("KVERO_CONNECTION_ID", "k3f9q2"),
        ("KVERO_CONNECTION_NAME", "ACME ERP"),
        ("KVERO_ENGINE", "postgres"),
    ] {
        assert_eq!(get(k).as_deref(), Some(v), "{k}");
    }
    assert_eq!((get("KVERO_FAILED_STAGE"), get("KVERO_SEEN_ADDRESS")), (None, None), "only on a retry");
    assert_eq!(std::fs::read(dir.path().join("env.in")).unwrap(), b"", "nothing on standard input");

    // An SSH profile's script, on a retry.
    let ssh = Need { owner: Owner::Ssh { profile: "acme-jump".into(), host: "jump.acme.example".into(), port: 2222 }, ..n.clone() };
    let retry = RetryInfo { stage: "ssh", seen: Some("203.0.113.7".into()) };
    assert!(runs.run(&ssh, ScriptReason::Retry, Some(&retry)).await.is_ok());
    let told: Vec<String> = lines(&env);
    let get = |k: &str| told.iter().find_map(|l| l.strip_prefix(&format!("{k}="))).map(str::to_string);
    for (k, v) in [
        ("KVERO_REASON", Some("retry")),
        ("KVERO_FOR", Some("ssh")),
        ("KVERO_HOST", Some("jump.acme.example")),
        ("KVERO_PORT", Some("2222")),
        ("KVERO_SSH_PROFILE", Some("acme-jump")),
        ("KVERO_CONNECTION_ID", None),
        ("KVERO_ENGINE", None),
        ("KVERO_FAILED_STAGE", Some("ssh")),
        ("KVERO_SEEN_ADDRESS", Some("203.0.113.7")),
    ] {
        assert_eq!(get(k).as_deref(), v, "{k}");
    }
}

/// A script that fails stops the connect at its stage: the error names the script and the
/// program and how it ended, and carries what it printed, stdout and stderr in the order they
/// came, apart from the message.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_failed_script_says_how_it_ended() {
    let dir = tempfile::tempdir().unwrap();
    let (runs, events) = runs(dir.path());
    let e = runs.run(&need(script("fw", "echo to-out; sleep 0.1; echo to-err >&2; exit 3", &[])), ScriptReason::First, None).await.unwrap_err();
    assert_eq!(e.stage, Stage::Script);
    assert!(e.message.starts_with("script fw: sh ended with exit code 3 after 0."), "{}", e.message);
    assert_eq!(e.script_output.as_deref().map(ScriptOutput::text), Some("to-out\nto-err\n"));
    let events = script_events(&events);
    assert!(matches!(&events[..], [_, ScriptEvent::Ended { result: Err(why), output, .. }] if why.contains("exit code 3") && output.text().contains("to-err")));

    let missing = Script { name: "gone".into(), run: vec![dir.path().join("no-such-program").display().to_string()], ..Script::default() };
    let e = runs.run(&need(missing), ScriptReason::First, None).await.unwrap_err();
    assert_eq!(e.message, format!("script gone: {} was not found", dir.path().join("no-such-program").display()));
    assert_eq!(e.script_output, None);

    let killed = runs.run(&need(script("hup", "kill -9 $$", &[])), ScriptReason::First, None).await.unwrap_err();
    assert!(killed.message.starts_with("script hup: sh was ended by a signal after"), "{}", killed.message);
    assert_eq!(runs.worked(&need(script("fw", "", &[])).key()), 0);
}

/// Only the last part of a long output is kept, from a whole character on.
#[test]
fn only_the_end_of_a_long_output_is_kept() {
    let mut tail = Tail::default();
    tail.push("é".repeat(KEEP_OUTPUT).as_bytes());
    tail.push(b"\nend\n");
    let text = tail.text();
    assert!(text.len() <= KEEP_OUTPUT && text.ends_with("é\nend\n") && !text.contains('\u{FFFD}'), "{}", text.len());
}

/// The test's answers to the questions whether a script may run, and the questions asked.
#[derive(Clone, Default)]
pub(crate) struct Asked {
    questions: Arc<Mutex<Vec<PromptKind>>>,
    /// "Don't run" instead of "Run".
    pub(crate) refuse: Arc<AtomicBool>,
    /// How long the answer takes.
    delay: Arc<Mutex<Duration>>,
}

impl Asked {
    pub(crate) fn questions(&self) -> Vec<PromptKind> {
        self.questions.lock().unwrap().clone()
    }
}

/// A connect context over `dir`, with `scripts` and `ssh` profiles and nothing to connect to,
/// whose questions are answered "Run".
pub(crate) fn ctx(dir: &Path, scripts: Vec<Script>, ssh: Vec<SshProfile>) -> ConnectCtx {
    asking(dir, scripts, ssh).0
}

/// [`ctx`] with its answers to the questions whether a script may run, which the test can
/// change, and the questions asked. The scripts' trust is recorded in `dir`.
pub(crate) fn asking(dir: &Path, scripts: Vec<Script>, ssh: Vec<SshProfile>) -> (ConnectCtx, Asked) {
    let (tx, rx) = mpsc::channel();
    let secrets = Arc::new(Secrets::session_only("tests"));
    let (queue, _writer) = SecretQueue::new(secrets.clone(), EventTx::to(tx.clone()));
    let prompts = Arc::new(PromptHub::new(EventTx::to(tx), queue.clone()));
    let prompter = Arc::new(HubPrompter::new(prompts.clone(), queue));
    let asked = Asked::default();
    // Holds the hub weakly: the thread ends with the context, whose senders go with it.
    std::thread::spawn({
        let (hub, asked) = (Arc::downgrade(&prompts), asked.clone());
        move || {
            for e in rx {
                let Event::Prompt { prompt, kind } = e else { continue };
                asked.questions.lock().unwrap().push(kind);
                std::thread::sleep(*asked.delay.lock().unwrap());
                let answer = if asked.refuse.load(Ordering::Relaxed) { Answer::Cancel } else { Answer::Allow { remember: false } };
                if let Some(hub) = hub.upgrade() {
                    hub.answer(prompt, answer);
                }
            }
        }
    });
    let script_runs = Arc::new(ScriptRuns::new(None, crate::runtime::script_env(dir), Some(dir.join("state").join("trusted-scripts"))));
    let trust = CliTrust::new(script_runs.clone(), prompts.clone(), true);
    let ctx = ConnectCtx {
        ssh: SshManager::new(SshEnv::isolated(dir), SshOptions::default(), prompter),
        ssh_profiles: ssh,
        secrets,
        prompts,
        purpose: ConnectFor::Tab,
        limits: SessionLimits { paused_timeout: None, memory_budget: 1 << 20 },
        entra: crate::entra::Entra {
            tokens: Arc::default(),
            cli: crate::entra::AzCli::new(Some(&crate::runtime::no_azure_cli(dir)), dir.join("state").join("azure-cli"), trust),
        },
        proxy: Arc::new(crate::http::ProxyEnv::none()),
        scripts,
        script_runs,
        script_scopes: Arc::default(),
        graph: Arc::default(),
        saved_target: None,
        #[cfg(feature = "testing")]
        endpoint_behind_ssh: false,
    };
    (ctx, asked)
}

fn hop(name: &str, jump: Option<&str>, before: Option<&str>) -> SshProfile {
    SshProfile { name: name.into(), host: format!("{name}.example"), jump: jump.map(Into::into), before: before.map(Into::into), ..SshProfile::default() }
}

fn connection(before: Option<&str>, ssh: Option<&str>) -> Connection {
    let mut c = Connection::new(Engine::Postgres);
    (c.id, c.name, c.host, c.ssh, c.before) = ("c1".into(), "Shop".into(), Some("db.internal".into()), ssh.map(Into::into), before.map(Into::into));
    c
}

/// Each script writes its name into `log`.
fn logging(name: &str, log: &Path, when: ScriptWhen) -> Script {
    Script { when, ..script(name, "echo \"$KVERO_SCRIPT $KVERO_REASON $KVERO_FOR\" >> \"$0\"", &[log]) }
}

/// PLAN-CONNECT-SCRIPT section 3: the scripts of the SSH chain run first, the outermost jump
/// host's first, then the connection's; `first` runs once while it works, `always` every time,
/// and a connection test runs them all. The stage is told once they passed, and only for a
/// connection that has scripts.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn before_runs_the_chain_outermost_first_then_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let scripts = vec![logging("outer-fw", &log, ScriptWhen::First), logging("inner-fw", &log, ScriptWhen::Always), logging("db-fw", &log, ScriptWhen::First)];
    let ssh = vec![hop("inner", Some("outer"), Some("inner-fw")), hop("outer", None, Some("outer-fw"))];
    let mut ctx = ctx(dir.path(), scripts, ssh);
    let conn = connection(Some("db-fw"), Some("inner"));
    let mut stages = Vec::new();
    before(&ctx, &conn, &mut |s| stages.push(s)).await.unwrap();
    assert_eq!(lines(&log), ["outer-fw first ssh", "inner-fw always ssh", "db-fw first connection"]);
    assert_eq!(stages, [Stage::Script]);

    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log)[3..], ["inner-fw always ssh"], "first ran once, always again");

    ctx.purpose = ConnectFor::Test { saved: None, password: None };
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log)[4..], ["outer-fw test ssh", "inner-fw test ssh", "db-fw test connection"], "a test runs them all");

    // A script named twice runs once, at its first place; one with no scripts tells no stage.
    let shared = Connection { before: Some("outer-fw".into()), ..conn.clone() };
    let needs = needs(&ctx, &shared).unwrap();
    assert_eq!(needs.iter().map(|n| n.script.name.as_str()).collect::<Vec<_>>(), ["outer-fw", "inner-fw"]);
    let mut stages = Vec::new();
    before(&ctx, &connection(None, None), &mut |s| stages.push(s)).await.unwrap();
    assert!(stages.is_empty());
}

/// A script whose `run` was edited counts as one that never ran.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_edited_script_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let mut ctx = ctx(dir.path(), vec![logging("fw", &log, ScriptWhen::First)], Vec::new());
    let conn = connection(Some("fw"), None);
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log).len(), 1);
    ctx.scripts[0].run.push("--again".into());
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log).len(), 2);
}

/// A connect stops at the script's stage, before anything else, for a script that is missing
/// and for one on a connection with no network step of ours; a failed script stops it too.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn before_refuses_what_it_cannot_run() {
    let dir = tempfile::tempdir().unwrap();
    let failing = script("fails", "exit 1", &[]);
    let ctx = ctx(dir.path(), vec![failing], vec![hop("jump", None, Some("gone"))]);
    let said = |r: Result<Noted, DbError>| r.map(|_| ()).map_err(|e| (e.stage, e.message));
    let script_err = |m: &str| Err((Stage::Script, m.to_string()));
    assert_eq!(
        said(before(&ctx, &connection(Some("nowhere"), None), &mut |_| {}).await),
        script_err("connection \"Shop\" names the script \"nowhere\", which connections.toml does not have; the connection waits until it is added")
    );
    assert_eq!(
        said(before(&ctx, &connection(None, Some("jump")), &mut |_| {}).await),
        script_err("SSH profile \"jump\" names the script \"gone\", which connections.toml does not have; the connection waits until it is added")
    );
    // A command in the place of the name may hold a password.
    assert_eq!(
        said(before(&ctx, &connection(Some("/opt/vpn/up.sh --password hunter2"), None), &mut |_| {}).await),
        script_err("connection \"Shop\" names a script that connections.toml does not have; the connection waits until it is added")
    );
    let mut file = connection(Some("fails"), None);
    (file.engine, file.database) = (Engine::Sqlite, Some("/tmp/x.db".into()));
    assert_eq!(said(before(&ctx, &file, &mut |_| {}).await), script_err("SQLite has no network step to run a script before; leave before out"));
    let e = before(&ctx, &connection(Some("fails"), None), &mut |_| {}).await.unwrap_err();
    assert!(e.message.starts_with("script fails: sh ended with exit code 1"), "{}", e.message);
    // An SQLite file with an SSH profile does not go through it, nor run its script.
    let mut file = connection(None, Some("jump"));
    (file.engine, file.auth) = (Engine::Sqlite, DbAuth::Sql);
    assert!(before(&ctx, &file, &mut |_| {}).await.is_ok());
}

/// A connection of the engine to `127.0.0.1:port`, with `before`.
fn postgres_at(port: u16, before: Option<&str>) -> Connection {
    let mut c = connection(before, None);
    (c.host, c.port, c.user) = (Some("127.0.0.1".into()), Some(port), Some("app".into()));
    c
}

/// A port nothing listens on, a moment ago.
fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// PLAN-CONNECT-SCRIPT section 4: a failure where an allow list stops the connect runs the
/// scripts it concerns, outermost first: an SSH host's, its profile's and those of the profiles
/// outside it; the database's and its login's, the connection's. Each is told the stage and,
/// for a login, the address the server saw. A script whose run worked since the connect started
/// is not run again, and one this connect ran is not either; a failure of any other kind runs
/// nothing.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_blocked_connect_runs_the_scripts_it_concerns() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let logging = |name: &str| Script { ..script(name, "echo \"$KVERO_SCRIPT $KVERO_REASON $KVERO_FAILED_STAGE $KVERO_SEEN_ADDRESS\" >> \"$0\"", &[&log]) };
    let scripts = vec![logging("outer-fw"), logging("inner-fw"), logging("db-fw")];
    let ssh = vec![hop("inner", Some("outer"), Some("inner-fw")), hop("outer", None, Some("outer-fw"))];
    let ctx = ctx(dir.path(), scripts, ssh);
    let conn = connection(Some("db-fw"), Some("inner"));
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    let fresh = |d: &DbError| DbError { message: d.message.clone(), ..d.clone() };
    let blocked = |b: Blocked| DbError::new(Stage::Channel, "refused").with_blocked(b);

    // This connect ran them all: running them once more cannot help it.
    let noted = before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log).len(), 3, "first ran once");
    let ran_here = Noted { ran: vec![true; 3], ..noted.clone() };
    let r = retry(&ctx, &conn, &ran_here, &blocked(Blocked::Database)).await.unwrap();
    assert!(!r.again);
    assert_eq!(r.told(blocked(Blocked::Database)).message, "refused\nScript db-fw ran before connecting, and the connect still failed.");

    // The inner SSH host: its profile's script and the outer one's, outermost first.
    let r = retry(&ctx, &conn, &noted, &blocked(Blocked::Ssh("inner".into()))).await.unwrap();
    assert!(r.again);
    assert_eq!(lines(&log)[3..], ["outer-fw retry ssh ", "inner-fw retry ssh "]);
    assert_eq!(r.told(blocked(Blocked::Database)).message, "refused\nScripts outer-fw and inner-fw ran before connecting, and the connect still failed.");
    // A connect that started with them: their runs worked since, so it only tries again.
    let r = retry(&ctx, &conn, &noted, &blocked(Blocked::Ssh("outer".into()))).await.unwrap();
    assert!(r.again);
    assert_eq!(lines(&log).len(), 5);

    // The login: the connection's script, with the address the server saw.
    let r = retry(&ctx, &conn, &noted, &blocked(Blocked::Login { seen: Some("203.0.113.7".into()) })).await.unwrap();
    assert!(r.again);
    assert_eq!(lines(&log)[5..], ["db-fw retry login 203.0.113.7"]);

    // Anything else runs nothing and leaves the error as it is.
    let other = DbError::new(Stage::Login, "password authentication failed");
    let r = retry(&ctx, &conn, &before(&ctx, &conn, &mut |_| {}).await.unwrap(), &other).await.unwrap();
    assert!(!r.again);
    assert_eq!(r.told(fresh(&other)), other);
    // A connection without a script of its own: the database is not its SSH chain's business.
    let bare = connection(None, Some("inner"));
    let r = retry(&ctx, &bare, &before(&ctx, &bare, &mut |_| {}).await.unwrap(), &blocked(Blocked::Database)).await.unwrap();
    assert!(!r.again);
    assert_eq!(lines(&log).len(), 6);
}

/// A script that fails on the retry is the connect's error.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_script_that_fails_on_the_retry_is_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("ran");
    let s = script("fw", "[ ! -e \"$0\" ] && touch \"$0\" && exit 0; echo no >&2; exit 4", &[&flag]);
    let ctx = ctx(dir.path(), vec![s], Vec::new());
    let conn = connection(Some("fw"), None);
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    let noted = before(&ctx, &conn, &mut |_| {}).await.unwrap();
    let e = retry(&ctx, &conn, &noted, &DbError::new(Stage::Tcp, "refused").with_blocked(Blocked::Database)).await.unwrap_err();
    assert_eq!(e.stage, Stage::Script);
    assert!(e.message.starts_with("script fw: sh ended with exit code 4"), "{}", e.message);
}

/// The whole of it, without a server: a database port that refuses connections until the
/// script has run on the retry. The script had worked before, so the connect runs it only
/// once the port refused, tells it so, and then gets through to the port (where nothing speaks
/// PostgreSQL: the login fails, not the TCP connection).
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_port_that_opens_once_the_script_ran() {
    let dir = tempfile::tempdir().unwrap();
    let (log, opened, bound) = (dir.path().join("log"), dir.path().join("opened"), dir.path().join("bound"));
    // On a retry the script asks for the port and waits until the test has opened it.
    let code = "echo \"$KVERO_REASON $KVERO_FAILED_STAGE\" >> \"$0\"; [ \"$KVERO_REASON\" = retry ] || exit 0; \
                touch \"$1\"; i=0; while [ ! -e \"$2\" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done";
    let ctx = ctx(dir.path(), vec![script("fw", code, &[&log, &opened, &bound])], Vec::new());
    let port = closed_port();
    let conn = postgres_at(port, Some("fw"));
    ctx.script_runs.run(&needs(&ctx, &conn).unwrap()[0], ScriptReason::First, None).await.unwrap();
    let accepted = Arc::new(AtomicU64::new(0));
    let listener = tokio::spawn({
        let accepted = accepted.clone();
        async move {
            while !opened.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
            std::fs::write(&bound, "").unwrap();
            while let Ok((s, _)) = l.accept().await {
                accepted.fetch_add(1, Ordering::Relaxed);
                drop(s);
            }
        }
    });
    let mut stages = Vec::new();
    let e = tokio::time::timeout(Duration::from_secs(20), crate::session::connect(&ctx, &conn, &mut |s| stages.push(s))).await.unwrap().err().unwrap();
    assert_ne!(e.stage, Stage::Tcp, "{e:?}");
    assert_eq!(e.blocked, None);
    assert_eq!(lines(&log), ["first ", "retry database"]);
    assert!(stages.contains(&Stage::Tcp), "{stages:?}");
    listener.abort();
    assert!(accepted.load(Ordering::Relaxed) > 0);
}

/// The tabs of a restored session that all find the port closed share one run of the script
/// and try once more; each error says that it ran.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn connects_that_fail_together_run_the_script_once() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let ctx = Arc::new(ctx(dir.path(), vec![logging("fw", &log, ScriptWhen::First)], Vec::new()));
    let conn = postgres_at(closed_port(), Some("fw"));
    ctx.script_runs.run(&needs(&ctx, &conn).unwrap()[0], ScriptReason::First, None).await.unwrap();
    // The engine's connects run on its own thread's task set, as here.
    let tabs = tokio::task::LocalSet::new();
    let errors: Vec<_> = (0..10)
        .map(|_| {
            let (ctx, conn) = (ctx.clone(), conn.clone());
            tabs.spawn_local(async move { crate::session::connect(&ctx, &conn, &mut |_| {}).await.err().unwrap() })
        })
        .collect();
    tabs.await;
    for e in errors {
        let e = e.await.unwrap();
        assert_eq!((e.stage, e.blocked.as_deref()), (Stage::Tcp, Some(&Blocked::Database)));
        assert!(e.message.ends_with("\nScript fw ran before connecting, and the connect still failed."), "{}", e.message);
    }
    assert_eq!(lines(&log), ["fw first connection", "fw retry connection"]);
}

/// What a question whether a script may run asks: for whom, which script, its command line, and
/// whether the answer is kept.
fn question(k: &PromptKind) -> (String, Option<String>, String, String, bool) {
    let PromptKind::RunScript { name, profile, script, command, kept, .. } = k else { panic!("{k:?}") };
    (name.clone(), profile.clone(), script.clone(), command.clone(), *kept)
}

/// PLAN-CONNECT-SCRIPT section 7: a script runs for a connection once the user let it, which is
/// asked the first time and kept; a changed `run` list is asked about again. An SSH profile's
/// script is asked about for the profile, and kept for it.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_script_runs_once_the_user_lets_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let scripts = vec![logging("fw", &log, ScriptWhen::Always), logging("jump-fw", &log, ScriptWhen::Always)];
    let (mut ctx, asked) = asking(dir.path(), scripts, vec![hop("jump", None, Some("jump-fw"))]);
    let conn = connection(Some("fw"), Some("jump"));
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    let command = |name: &str| ctx.scripts.iter().find(|s| s.name == name).unwrap().command_line();
    assert_eq!(
        asked.questions().iter().map(question).collect::<Vec<_>>(),
        [("Shop".into(), Some("jump".into()), "jump-fw".into(), command("jump-fw"), true), ("Shop".into(), None, "fw".into(), command("fw"), true)]
    );
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().len(), 2, "kept: not asked again");
    assert_eq!(lines(&log).len(), 4);

    ctx.scripts[0].run.push("--more".into());
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().len(), 3, "run changed: asked again");
    assert_eq!(question(&asked.questions()[2]).2, "fw");

    // Another connection naming the same script is asked about: the script would run for it.
    let other = Connection { id: "c2".into(), ..conn.clone() };
    before(&ctx, &other, &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().len(), 4);
    assert_eq!(question(&asked.questions()[3]).2, "fw");
}

/// "Don't run" stops the connect at the script's stage, keeps nothing, and is asked again the
/// next time.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_script_the_user_does_not_let_run_stops_the_connect() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let (ctx, asked) = asking(dir.path(), vec![logging("fw", &log, ScriptWhen::First)], Vec::new());
    asked.refuse.store(true, Ordering::Relaxed);
    let conn = connection(Some("fw"), None);
    let mut stages = Vec::new();
    let e = before(&ctx, &conn, &mut |s| stages.push(s)).await.unwrap_err();
    assert_eq!((e.stage, e.message.as_str()), (Stage::Script, "script fw: not allowed to run"));
    assert!(stages.is_empty());
    assert!(lines(&log).is_empty(), "it did not run");
    assert!(!dir.path().join("state").join("trusted-scripts").exists(), "nothing kept");
    asked.refuse.store(false, Ordering::Relaxed);
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().len(), 2, "asked again");
    assert_eq!(lines(&log).len(), 1);
}

/// A connection test of a connection that is not saved yet asks each time and keeps nothing;
/// one of a saved connection keeps the answer for it, also when a password was typed for it.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_test_keeps_the_answer_only_for_a_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let (mut ctx, asked) = asking(dir.path(), vec![logging("fw", &log, ScriptWhen::First)], Vec::new());
    ctx.purpose = ConnectFor::Test { saved: None, password: None };
    let unsaved = connection(Some("fw"), None);
    before(&ctx, &unsaved, &mut |_| {}).await.unwrap();
    before(&ctx, &unsaved, &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().iter().map(|q| question(q).4).collect::<Vec<_>>(), [false, false], "asked each time, not kept");
    assert!(!dir.path().join("state").join("trusted-scripts").exists());

    ctx.purpose = ConnectFor::Test { saved: Some("c1".into()), password: Some(kvero_core::secrets::Secret::new("typed")) };
    before(&ctx, &unsaved, &mut |_| {}).await.unwrap();
    assert!(question(&asked.questions()[2]).4, "kept for the saved connection");
    ctx.purpose = ConnectFor::Tab;
    before(&ctx, &connection(Some("fw"), None), &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().len(), 3, "its connects are not asked");
}

/// An MCP tab's connect never asks: it is refused until the user let the script run in Kvero,
/// and then runs it.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_mcp_connect_never_asks() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let (mut ctx, asked) = asking(dir.path(), vec![logging("fw", &log, ScriptWhen::Always)], Vec::new());
    let conn = connection(Some("fw"), None);
    ctx.purpose = ConnectFor::Mcp;
    let e = before(&ctx, &conn, &mut |_| {}).await.unwrap_err();
    assert_eq!((e.stage, e.message.as_str()), (Stage::Script, "script fw has not been allowed to run yet: open the connection in Kvero once to allow it"));
    assert!(asked.questions().is_empty() && lines(&log).is_empty());
    ctx.purpose = ConnectFor::Tab;
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    ctx.purpose = ConnectFor::Mcp;
    before(&ctx, &conn, &mut |_| {}).await.unwrap();
    assert_eq!((asked.questions().len(), lines(&log).len()), (1, 2));
}

/// The tabs of a restored session that need the same answer share one question; one that asked
/// and gave up leaves it to one that still waits, which asks again.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn connects_at_once_share_one_question() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let scripts = vec![logging("fw", &log, ScriptWhen::First), logging("fw2", &log, ScriptWhen::Always)];
    let (ctx, asked) = asking(dir.path(), scripts, Vec::new());
    *asked.delay.lock().unwrap() = Duration::from_millis(300);
    let ctx = Arc::new(ctx);
    let conn = connection(Some("fw"), None);
    let tabs = tokio::task::LocalSet::new();
    let ends: Vec<_> = (0..10)
        .map(|_| {
            let (ctx, conn) = (ctx.clone(), conn.clone());
            tabs.spawn_local(async move { before(&ctx, &conn, &mut |_| {}).await.map(|_| ()) })
        })
        .collect();
    tabs.await;
    for e in ends {
        assert!(e.await.unwrap().is_ok());
    }
    assert_eq!(asked.questions().len(), 1, "one question for ten tabs");
    assert_eq!(lines(&log).len(), 1, "and one run");

    // Another script: the first tab to ask gives up while the second waits.
    let other = connection(Some("fw2"), None);
    let tabs = tokio::task::LocalSet::new();
    let first = tabs.spawn_local({
        let (ctx, other) = (ctx.clone(), other.clone());
        async move { before(&ctx, &other, &mut |_| {}).await.map(|_| ()) }
    });
    let second = tabs.spawn_local({
        let (ctx, other) = (ctx.clone(), other.clone());
        async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            before(&ctx, &other, &mut |_| {}).await.map(|_| ())
        }
    });
    tabs.run_until(async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        first.abort();
        assert!(second.await.unwrap().is_ok());
    })
    .await;
    assert_eq!(asked.questions().len(), 3, "the waiting tab asked again");
}

/// A connection without an id carries `None` as its owner id, matching `ConnectCtx::kept_id`.
#[test]
fn needs_omits_empty_connection_id() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script { name: "fw".into(), run: vec!["true".into()], ..Script::default() };
    let mut ctx = ctx(dir.path(), vec![s], Vec::new());

    let mut conn = connection(Some("fw"), None);
    conn.id.clear();
    let got = needs(&ctx, &conn).unwrap();
    assert!(matches!(&got[0].owner, Owner::Connection { id: None, .. }));

    conn.id = "c1".into();
    let got = needs(&ctx, &conn).unwrap();
    assert!(matches!(&got[0].owner, Owner::Connection { id: Some(id), .. } if id == "c1"));

    ctx.purpose = ConnectFor::Test { saved: None, password: None };
    let got = needs(&ctx, &conn).unwrap();
    assert!(matches!(&got[0].owner, Owner::Connection { id: None, .. }));
}

/// PLAN-AZURE-VIEW section 7: a script the Azure view set on a subscription is asked about once
/// for the subscription and kept for it, so another server's database does not ask; but its
/// `first` run is shared only by the databases of one server, since it opens each server's
/// firewall. A profile with the same script keeps its own question.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_built_connection_is_let_run_where_its_script_was_set() {
    use kvero_core::config::azure::ScriptScope;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let (mut ctx, asked) = asking(dir.path(), vec![logging("fw", &log, ScriptWhen::First)], Vec::new());
    let scope = ScriptScope { key: "azure:global:sub-1".into(), label: "the SQL databases of the subscription Contoso Prod".into() };
    let db = |id: &str, name: &str, host: &str| {
        let mut c = Connection::new(Engine::Mssql);
        (c.id, c.name, c.host, c.before) = (id.into(), name.into(), Some(host.into()), Some("fw".into()));
        c
    };
    let orders = db("az:orders", "shop-sql/orders", "shop-sql.database.windows.net");
    let stock = db("az:stock", "shop-sql/stock", "shop-sql.database.windows.net");
    let crm = db("az:crm", "crm-sql/crm", "crm-sql.database.windows.net");
    ctx.script_scopes = Arc::new([&orders, &stock, &crm].iter().map(|c| (c.id.clone(), scope.clone())).collect());

    before(&ctx, &orders, &mut |_| {}).await.unwrap();
    let PromptKind::RunScript { name, scope: said, .. } = &asked.questions()[0] else { panic!() };
    assert_eq!((name.as_str(), said.as_deref()), ("shop-sql/orders", Some(scope.label.as_str())));
    before(&ctx, &stock, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log).len(), 1, "the same server: its run is shared");
    before(&ctx, &crm, &mut |_| {}).await.unwrap();
    assert_eq!(lines(&log).len(), 2, "another server runs it for itself");
    assert_eq!(asked.questions().len(), 1, "the subscription was let run once");
    let record = std::fs::read_to_string(dir.path().join("state").join("trusted-scripts")).unwrap();
    assert!(record.starts_with("azure azure:global:sub-1 fw "), "{record}");

    // A profile naming the script is asked about for itself.
    let profile = connection(Some("fw"), None);
    before(&ctx, &profile, &mut |_| {}).await.unwrap();
    assert_eq!(asked.questions().len(), 2);
}

/// A fake `az` at `path` that writes a line into the file `runs` beside it each time it runs, and
/// answers with a token good for an hour.
#[cfg(unix)]
fn fake_az(path: &Path) -> String {
    let body = "#!/bin/sh\necho run >> \"$(dirname \"$0\")/runs\"\necho '{\"accessToken\": \"t\", \"expires_on\": 99999999999}'\n";
    std::fs::write(path, body).unwrap();
    kvero_platform::process::make_executable(path).unwrap();
    path.display().to_string()
}

/// `ctx` with `cli` as the setting `[azure] cli`, for what it connects for now.
#[cfg(unix)]
fn set_azure_cli(ctx: &mut ConnectCtx, dir: &Path, cli: Option<&str>) {
    let trust = CliTrust::new(ctx.script_runs.clone(), ctx.prompts.clone(), ctx.purpose.asks_scripts());
    ctx.entra.cli = crate::entra::AzCli::new(cli, dir.join("clouds"), trust);
}

/// A fresh token from the context's `az`. Asked again while the fake could not be started for
/// "Text file busy": a child another test forked while it was written holds it for a moment.
#[cfg(unix)]
async fn fresh_token(ctx: &ConnectCtx) -> Result<(), DbError> {
    let mut conn = Connection::new(Engine::Mssql);
    conn.auth = kvero_core::config::DbAuth::EntraCli;
    let want = crate::entra::TokenFor::of(&conn, crate::entra::Resource::SQL);
    loop {
        match ctx.entra.token(&want, true).await {
            Err(e) if e.message.contains("Text file busy") => tokio::time::sleep(Duration::from_millis(20)).await,
            r => return r.map(|_| ()),
        }
    }
}

#[cfg(unix)]
fn programs_asked(asked: &Asked) -> Vec<String> {
    let program = |k: &PromptKind| match k {
        PromptKind::RunAzureCli { program } => program.clone(),
        k => panic!("{k:?}"),
    };
    asked.questions().iter().map(program).collect()
}

/// The program `[azure] cli` names runs once the user let it: asked the first time, also when
/// several need it at once, kept, and asked again once the setting names another. The `az` on
/// `PATH`, without the setting, is never asked about.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_azure_cli_of_the_settings_runs_once_the_user_lets_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ctx, asked) = asking(dir.path(), Vec::new(), Vec::new());
    let (az, other) = (fake_az(&dir.path().join("az")), fake_az(&dir.path().join("az-other")));
    set_azure_cli(&mut ctx, dir.path(), Some(&az));
    let (a, b) = tokio::join!(fresh_token(&ctx), ctx.entra.cli.accounts(kvero_core::config::Cloud::Global));
    a.unwrap();
    // The fake's answer is no list of subscriptions; that it ran is what counts.
    assert!(b.unwrap_err().message.contains("list of subscriptions"));
    assert_eq!(programs_asked(&asked), std::slice::from_ref(&az), "one question for both");
    fresh_token(&ctx).await.unwrap();
    assert_eq!(asked.questions().len(), 1, "kept: not asked again");
    assert_eq!(lines(&dir.path().join("runs")).len(), 3);
    let record = std::fs::read_to_string(dir.path().join("state").join("trusted-scripts")).unwrap();
    assert_eq!(record, format!("setting azure.cli az {}\n", trust::digest(std::slice::from_ref(&az))));

    set_azure_cli(&mut ctx, dir.path(), Some(&other));
    fresh_token(&ctx).await.unwrap();
    assert_eq!(programs_asked(&asked), [az.clone(), other], "another program: asked again");
    set_azure_cli(&mut ctx, dir.path(), Some(&az));
    fresh_token(&ctx).await.unwrap();
    assert_eq!(asked.questions().len(), 3, "the first one took the other's place");

    set_azure_cli(&mut ctx, dir.path(), None);
    assert!(ctx.entra.cli.allowed().await.is_ok());
    assert_eq!(asked.questions().len(), 3, "az on PATH is not asked about");
}

/// "Don't run" keeps the program from running, keeps nothing, and is asked again the next time.
/// A program that is not there is told as missing, not asked about.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_azure_cli_the_user_does_not_let_run_gives_no_token() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ctx, asked) = asking(dir.path(), Vec::new(), Vec::new());
    let az = fake_az(&dir.path().join("az"));
    set_azure_cli(&mut ctx, dir.path(), Some(&az));
    asked.refuse.store(true, Ordering::Relaxed);
    let e = fresh_token(&ctx).await.unwrap_err();
    assert_eq!((e.stage, e.message), (Stage::Token, format!("the Azure CLI at {az} (the setting [azure] cli in settings.toml) was not allowed to run")));
    assert!(lines(&dir.path().join("runs")).is_empty(), "it did not run");
    assert!(!dir.path().join("state").join("trusted-scripts").exists(), "nothing kept");
    asked.refuse.store(false, Ordering::Relaxed);
    fresh_token(&ctx).await.unwrap();
    assert_eq!(asked.questions().len(), 2, "asked again");

    set_azure_cli(&mut ctx, dir.path(), Some(&dir.path().join("gone").display().to_string()));
    let e = fresh_token(&ctx).await.unwrap_err();
    assert!(e.message.starts_with("the Azure CLI was not found at "), "{}", e.message);
    assert_eq!(asked.questions().len(), 2);
}

/// An MCP tab's connect asks nothing: the program the user has not let run is refused, and runs
/// once the user let it for a tab. Its refusal is its own: a tab that needs the token at the
/// same time asks the user and gets it.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_mcp_tab_does_not_ask_about_the_azure_cli() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ctx, asked) = asking(dir.path(), Vec::new(), Vec::new());
    let az = fake_az(&dir.path().join("az"));
    set_azure_cli(&mut ctx, dir.path(), Some(&az));
    let mut mcp = ctx.clone();
    mcp.purpose = ConnectFor::Mcp;
    set_azure_cli(&mut mcp, dir.path(), Some(&az));
    let refused = "the Azure CLI that settings.toml names ([azure] cli) has not been allowed to run yet: open the connection in Kvero once to allow it";
    assert_eq!(fresh_token(&mcp).await.unwrap_err().message, refused);
    assert!(asked.questions().is_empty() && lines(&dir.path().join("runs")).is_empty());

    let (client, tab) = tokio::join!(fresh_token(&mcp), fresh_token(&ctx));
    assert_eq!(client.unwrap_err().message, refused);
    tab.unwrap();
    assert_eq!(asked.questions().len(), 1);
    fresh_token(&mcp).await.unwrap();
    assert_eq!(asked.questions().len(), 1);
}
