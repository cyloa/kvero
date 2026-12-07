//! Runs on a network that dies without a reset, and a cancel the server never answers: Esc gives
//! the session up after a while, so the user always gets the tab back, and a slow link that is
//! still draining a cancelled result is left alone. The same holds for every job that runs SQL
//! on a session, on PostgreSQL and SQL Server: a pin on a session of its own or on its tab's, a
//! refresh, a full export, the cancels the engine sends itself (a paused result's timeout), and
//! on PostgreSQL a run of the MCP client's in its read-only transaction.
//!
//! A proxy in this process stands between the engine and the rig: it can stop passing bytes
//! either way while keeping every socket open (a dead VPN or Wi-Fi sends no reset), and it can
//! pass them slowly.
//!
//! Needs Docker (the rig's sshd and PostgreSQL), so `#[ignore]`d:
//! `cargo test -p kvero-engine --test stalls -- --ignored`.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use common::{Flavor, Harness, Other, Outcome, PG_PASSWORD, PgTls, Rig, Target, answers, options, reconnect_warning, tab_state};
use kvero_core::assist::check::Purpose;
use kvero_core::driver::{MessageLevel, Summary};
use kvero_core::export::{ExportFile, RowFormat, TsvOptions};
use kvero_core::result::ResultState;
use kvero_engine::{Command, Event, ExportSource, HistorySource, JobEnd, PinRequest, PinStage, RunEvent, TabEvent, TabId, TabState};

/// How long the engine waits for a cancelled statement's server before it gives the session up.
const UNANSWERED: Duration = Duration::from_secs(10);

/// A TCP proxy to `target` on 127.0.0.1. While frozen it passes no byte either way, and no end of
/// a stream; with a rate it passes at most that many bytes a second each way.
struct Proxy {
    port: u16,
    frozen: Arc<AtomicBool>,
    rate: Arc<AtomicU64>,
}

impl Proxy {
    fn start(target: u16) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (frozen, rate) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (f, r) = (frozen.clone(), rate.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else { continue };
                pass(client.try_clone().unwrap(), server.try_clone().unwrap(), f.clone(), r.clone());
                pass(server, client, f.clone(), r.clone());
            }
        });
        Proxy { port, frozen, rate }
    }

    fn freeze(&self, on: bool) {
        self.frozen.store(on, Ordering::SeqCst);
    }
}

/// Passes what `from` sends on to `to`, held while frozen and paced by the rate.
fn pass(mut from: TcpStream, mut to: TcpStream, frozen: Arc<AtomicBool>, rate: Arc<AtomicU64>) {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        let held = || {
            while frozen.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        for bytes in rx {
            held();
            if to.write_all(&bytes).is_err() {
                return;
            }
            let rate = rate.load(Ordering::SeqCst);
            if rate > 0 {
                std::thread::sleep(Duration::from_secs_f64(bytes.len() as f64 / rate as f64));
            }
        }
        held();
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
}

/// Waits up to `limit` for the end of run `run` of `tab`: how long it took, the run's summary and
/// its warnings.
fn end_of(h: &mut Harness, tab: TabId, run: u64, limit: Duration) -> (Duration, Summary, Vec<String>) {
    let start = Instant::now();
    let mut warnings = Vec::new();
    loop {
        let left = limit.checked_sub(start.elapsed()).unwrap_or_else(|| panic!("run {run} of tab {tab} did not end within {limit:?}"));
        let Some(e) = h.next(left) else { panic!("run {run} of tab {tab} did not end within {limit:?}") };
        match e {
            Event::Tab { tab: t, event: TabEvent::Run { run: r, event }, .. } if t == tab && r == run => match event {
                RunEvent::Message(m) if m.level == MessageLevel::Warning => warnings.push(m.text),
                RunEvent::Done { summary, .. } => {
                    // Collected here: the harness's next run in the tab comes after it.
                    h.last_run.insert(tab, run);
                    return (start.elapsed(), summary, warnings);
                }
                _ => {}
            },
            other => h.seen.push(other),
        }
    }
}

fn gave_up(warnings: &[String]) -> bool {
    warnings.iter().any(|w| w.contains("did not answer the cancel"))
}

/// Runs `SELECT 1` in `tab` and checks that it works.
fn select_1(h: &mut Harness, tab: TabId) -> Outcome {
    let o = h.run(tab, "SELECT 1", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.rows(0), [["1"]]);
    o
}

/// A run whose network dies under it ends about [`UNANSWERED`] after Esc, as cancelled and with
/// the session given up and said so, directly and through SSH. The next run connects again and
/// says what the lost session held. Closing a tab whose run hangs ends the run the same way, so
/// the tab's task does not stay behind.
#[test]
#[ignore = "needs Docker; see the file header"]
fn esc_gets_a_run_back_from_a_dead_network() {
    let rig = Rig::start(&[PgTls::Off]);
    let pg = Proxy::start(rig.pgs[0].published);
    let sshd = Proxy::start(rig.ssh_port);
    let mut direct = rig.direct("direct", 0);
    direct.port = Some(pg.port);
    let mut ssh = rig.ssh_profile();
    ssh.port = Some(sshd.port);
    let dir = rig.dir.path().join("stalls");
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = Harness::start(options(&dir, vec![direct, rig.connection("tunnel", 0)], vec![ssh]), answers(PG_PASSWORD));

    for (tab, connection, proxy) in [(1, "direct", &pg), (2, "tunnel", &sshd)] {
        h.open(tab, connection);
        select_1(&mut h, tab);
        let run = h.send_run(tab, "SELECT pg_sleep(3), 1");
        std::thread::sleep(Duration::from_millis(500));
        proxy.freeze(true);
        std::thread::sleep(Duration::from_secs(4));
        h.send(Command::Cancel { tab });
        let (took, summary, warnings) = end_of(&mut h, tab, run, UNANSWERED * 2);
        assert!(took >= UNANSWERED - Duration::from_millis(500), "{connection}: gave up after {took:?}");
        assert!(summary.cancelled && summary.error.is_none(), "{connection}: {summary:?}");
        assert!(gave_up(&warnings), "{connection}: {warnings:?}");
        h.wait_for(Duration::from_secs(5), |e| tab_state(e, tab, TabState::Disconnected));
        proxy.freeze(false);
        let o = select_1(&mut h, tab);
        assert!(reconnect_warning(&o).is_some(), "{connection}: the next run says the session was new: {:?}", o.messages);
    }

    // Closing the tab instead of Esc.
    h.open(3, "direct");
    select_1(&mut h, 3);
    let run = h.send_run(3, "SELECT pg_sleep(3), 1");
    std::thread::sleep(Duration::from_millis(500));
    pg.freeze(true);
    h.send(Command::Close { tab: 3 });
    let (_, summary, warnings) = end_of(&mut h, 3, run, UNANSWERED * 2);
    assert!(summary.cancelled && gave_up(&warnings), "{summary:?} {warnings:?}");
    h.wait_for(Duration::from_secs(5), |e| tab_state(e, 3, TabState::Closed));
    pg.freeze(false);
    h.stop();
}

/// A cancelled result that still drains over a slow link, for longer than [`UNANSWERED`], is
/// read to its end: the run ends as cancelled without giving the session up, and the next run
/// goes on on the same session.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_slow_link_draining_a_cancelled_result_keeps_its_session() {
    let rig = Rig::start(&[PgTls::Off]);
    let pg = Proxy::start(rig.pgs[0].published);
    let mut direct = rig.direct("direct", 0);
    direct.port = Some(pg.port);
    let dir = rig.dir.path().join("stalls");
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = Harness::start(options(&dir, vec![direct], vec![]), answers(PG_PASSWORD));
    h.open(1, "direct");
    select_1(&mut h, 1);

    // 10 MB at 400 KB/s: about 25 s to drain, most of it after the cancel.
    pg.rate.store(400 * 1024, Ordering::SeqCst);
    let run = h.send_run(1, "SELECT g, repeat('x', 1000) FROM generate_series(1, 10000) g");
    h.wait_for(Duration::from_secs(30), |e| matches!(e.run(), Some((1, r, RunEvent::ResultState { state: ResultState::Paused, .. })) if r == run));
    h.send(Command::Cancel { tab: 1 });
    let (took, summary, warnings) = end_of(&mut h, 1, run, Duration::from_secs(90));
    assert!(took > UNANSWERED + Duration::from_secs(2), "the drain took {took:?}: too short to show anything");
    assert!(summary.cancelled && summary.error.is_none(), "{summary:?}");
    assert!(!gave_up(&warnings), "{warnings:?}");
    pg.rate.store(0, Ordering::SeqCst);
    let o = select_1(&mut h, 1);
    assert!(reconnect_warning(&o).is_none(), "the same session goes on: {:?}", o.messages);
    h.stop();
}

// ---------------------------------------------------------------------------------------------
// Every job, not only a user's run

/// How long a result may wait paused in [`jobs_on`]'s engine.
const PAUSED: Duration = Duration::from_secs(3);

/// A server of the rig behind a [`Proxy`], and an engine with the connection `direct` to it
/// through the proxy, its password stored and a paused timeout of [`PAUSED`].
struct Frozen<'a> {
    t: &'a Target<'a>,
    proxy: Proxy,
    h: Harness,
}

impl<'a> Frozen<'a> {
    fn start(t: &'a Target<'a>) -> Frozen<'a> {
        let mut direct = t.direct("direct");
        let proxy = Proxy::start(direct.port.expect("a published port"));
        direct.port = Some(proxy.port);
        let h = t.harness(vec![direct], |o| o.paused_timeout = Some(PAUSED));
        Frozen { t, proxy, h }
    }

    /// A query of one row that waits on the server first, long enough for the network to die
    /// under it.
    fn slow(&self) -> String {
        match self.t.flavor {
            Flavor::Postgres(_) => "SELECT 1 AS n FROM pg_sleep(5)".into(),
            Flavor::Mssql => "WAITFOR DELAY '00:00:05'; SELECT 1 AS n".into(),
            f => unreachable!("{f:?}"),
        }
    }

    fn pin(&self, name: &str, tab: Option<TabId>) {
        let pin = PinRequest { name: name.into(), connection: "direct".into(), sql: self.slow(), trim_trailing_spaces: false, range: None };
        self.h.send(Command::Pin { pin, tab });
    }

    /// Waits until the pin `name` runs its query, then lets the network die under it.
    fn freeze_once_running(&mut self, name: &str) {
        self.h.wait_for(UNANSWERED, |e| matches!(e, Event::PinProgress { name: n, stage: PinStage::Running, .. } if n == name));
        std::thread::sleep(Duration::from_millis(1500));
        self.proxy.freeze(true);
        std::thread::sleep(Duration::from_millis(500));
    }

    /// Waits for the first event `f` accepts after a cancel sent just now, and checks that it
    /// came once the engine had waited [`UNANSWERED`] for the server, not before. The network
    /// comes back after it.
    fn after_giving_up(&mut self, what: &str, f: impl FnMut(&Event) -> bool) -> Event {
        let start = Instant::now();
        let e = self.h.wait_for(UNANSWERED * 2, f);
        let took = start.elapsed();
        assert!(took >= UNANSWERED - Duration::from_millis(500), "{} {what}: ended after {took:?}", self.t.name());
        self.proxy.freeze(false);
        e
    }
}

/// Every job on a session gives a cancel the server does not answer up as a user's run does: a
/// pin on a session of its own and on its tab's, a refresh, a full export, and a paused result
/// whose timeout cancels it, with no cancel of the user's.
fn jobs_on(t: &Target<'_>) {
    let mut f = Frozen::start(t);
    f.pin_on_its_own_session();
    f.pin_on_a_tab();
    f.refresh();
    f.full_export();
    f.paused_timeout();
    // The client's runs on SQL Server need a login that cannot write, which the rig's has not.
    if matches!(t.flavor, Flavor::Postgres(_)) {
        f.mcp_run();
    }
    f.h.stop();
}

impl Frozen<'_> {
    /// A pin from no tab, on a session of its own.
    fn pin_on_its_own_session(&mut self) {
        self.pin("own", None);
        self.freeze_once_running("own");
        self.h.send(Command::CancelPin { name: "own".into() });
        let e = self.after_giving_up("pin on its own session", |e| matches!(e, Event::PinDone { name, .. } if name == "own"));
        assert!(matches!(e, Event::PinDone { end: JobEnd::Cancelled, .. }), "{}: {e:?}", self.t.name());
    }

    /// A pin on its tab's session; the tab connects again for its next run.
    fn pin_on_a_tab(&mut self) {
        let n = self.t.name();
        self.h.open(1, "direct");
        select_1(&mut self.h, 1);
        self.pin("on_tab", Some(1));
        self.freeze_once_running("on_tab");
        self.h.send(Command::CancelPin { name: "on_tab".into() });
        let e = self.after_giving_up("pin on a tab", |e| matches!(e, Event::PinDone { name, .. } if name == "on_tab"));
        assert!(matches!(e, Event::PinDone { end: JobEnd::Cancelled, .. }), "{n}: {e:?}");
        self.h.wait_for(Duration::from_secs(5), |e| tab_state(e, 1, TabState::Disconnected));
        let o = select_1(&mut self.h, 1);
        assert!(reconnect_warning(&o).is_some(), "{n}: the next run says the session was new: {:?}", o.messages);
    }

    /// A refresh of a pinned table.
    fn refresh(&mut self) {
        let n = self.t.name();
        self.pin("kept", None);
        let e = self.h.wait_for(Duration::from_secs(30), |e| matches!(e, Event::PinDone { name, .. } if name == "kept"));
        assert!(matches!(e, Event::PinDone { end: JobEnd::Done(1), .. }), "{n}: {e:?}");
        // The pin's own progress is not the refresh's.
        self.h.seen.clear();
        self.h.send(Command::RefreshPins { refresh: 7, names: vec!["kept".into()], then: None });
        self.freeze_once_running("kept");
        self.h.send(Command::CancelPin { name: "kept".into() });
        let e = self.after_giving_up("refresh", |e| matches!(e, Event::RefreshDone { refresh: 7, .. }));
        assert!(matches!(e, Event::RefreshDone { end: JobEnd::Cancelled, .. }), "{n}: {e:?}");
    }

    /// A full export, on a session of its own.
    fn full_export(&mut self) {
        let n = self.t.name();
        let target = self.t.rig.expect("a rig").dir.path().join(format!("stalled-{}.tsv", common::rand_suffix()));
        let file = ExportFile::create(&target).unwrap();
        let source = ExportSource::Full { connection: "direct".into(), sql: self.slow(), range: None };
        self.h.send(Command::Export { export: 3, source, format: RowFormat::Tsv(TsvOptions::default()), file });
        // Its session opens and its query goes out well within this.
        std::thread::sleep(Duration::from_millis(2000));
        self.proxy.freeze(true);
        std::thread::sleep(Duration::from_millis(500));
        self.h.send(Command::CancelExport { export: 3 });
        let e = self.after_giving_up("export", |e| matches!(e, Event::ExportDone { export: 3, .. }));
        assert!(matches!(e, Event::ExportDone { end: JobEnd::Cancelled, .. }), "{n}: {e:?}");
        assert!(!target.exists(), "{n}: no file of a cancelled export");
    }

    /// A paused result that its timeout cancels (B22): the cancel is the engine's own.
    fn paused_timeout(&mut self) {
        let n = self.t.name();
        self.h.open(2, "direct");
        select_1(&mut self.h, 2);
        let run = self.h.send_run(2, self.t.big(100_000));
        self.h.wait_for(Duration::from_secs(30), |e| matches!(e.run(), Some((2, r, RunEvent::ResultState { state: ResultState::Paused, .. })) if r == run));
        self.proxy.freeze(true);
        let (took, summary, warnings) = end_of(&mut self.h, 2, run, PAUSED + UNANSWERED * 2);
        self.proxy.freeze(false);
        assert!(took >= PAUSED + UNANSWERED - Duration::from_millis(500), "{n}: the paused result ended after {took:?}");
        assert!(summary.cancelled && summary.error.is_none(), "{n}: {summary:?}");
        assert!(gave_up(&warnings) && warnings.iter().any(|w| w.contains("paused result was cancelled")), "{n}: {warnings:?}");
        let o = select_1(&mut self.h, 2);
        assert!(reconnect_warning(&o).is_some(), "{n}: the next run says the session was new: {:?}", o.messages);
    }

    /// A run of the MCP client's, in a read-only transaction of its own: its cancel is given up
    /// as a user's run's is, and the ROLLBACK after it is not sent to a session given up.
    fn mcp_run(&mut self) {
        let n = self.t.name();
        self.h.send(Command::OpenMcp { tab: 3, session: 0, connection: "direct".into() });
        let run = self.h.run_id();
        let sql = self.slow();
        self.h.send(Command::McpRun { tab: 3, run, sql, purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
        self.h.wait_for(Duration::from_secs(30), |e| matches!(e.run(), Some((3, r, RunEvent::StatementStarted { .. })) if r == run));
        std::thread::sleep(Duration::from_millis(1500));
        self.proxy.freeze(true);
        std::thread::sleep(Duration::from_millis(500));
        self.h.send(Command::CancelMcp { tab: 3, run });
        let (took, summary, warnings) = end_of(&mut self.h, 3, run, UNANSWERED * 2);
        self.proxy.freeze(false);
        assert!(took >= UNANSWERED - Duration::from_millis(500), "{n}: the client's run ended after {took:?}");
        assert!(summary.cancelled && summary.error.is_none(), "{n}: {summary:?}");
        assert!(gave_up(&warnings), "{n}: {warnings:?}");
    }
}

/// [`jobs_on`] PostgreSQL.
#[test]
#[ignore = "needs Docker; see the file header"]
fn every_job_gives_up_a_cancel_postgres_does_not_answer() {
    let rig = Rig::start(&[PgTls::Off]);
    jobs_on(&Target::postgres(&rig, 0));
}

/// [`jobs_on`] SQL Server, whose driver once had a rule of its own for this (B21).
#[test]
#[ignore = "needs Docker; see the file header"]
fn every_job_gives_up_a_cancel_sql_server_does_not_answer() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    jobs_on(&Target::mssql(&rig));
}
