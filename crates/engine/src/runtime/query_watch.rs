//! The watch (PLAN-QUERY-STORE.md section 5): who runs the queries of a SQL Server database, looked
//! up once a second on a session of its own while the user has it run, and kept in Local. Query
//! Store keeps no user with a query, so the one way to see who runs a slow one, with the
//! timeouts and the waits that no event tells of, is to look while it runs.
//!
//! A look reads the running requests only. Tying each of them to its Query Store query on the
//! server costs twenty times as much, every second, so it is done once for each statement the
//! watch has not seen before ([`Statements`]), a few at a time.
//!
//! A watch never connects twice: that could ask for a password out of nowhere, an hour after
//! the user started it. So everything that takes its session away ends it, and the window says
//! why.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::driver::{DbError, ErrorCode, Stage, UtcTime};
use kvero_core::query_store::watch::{Seen, StatementKey, sample_text};
use kvero_core::query_store::{QueryHash, hash_text, is_missing_right};

use super::core::Core;
use super::job::{Halt, Ticket};
use super::pins::PinName;
#[cfg(doc)]
use super::protocol::Command;
use super::protocol::{Event, WatchEnd, WatchEvent, WatchId, WatchRequest};
use crate::local::{Local, Look, PinInfo, Watched};
use crate::session::DriverSession;

/// How long a watch runs at most: one that was forgotten asks no server for days.
pub(super) const AT_MOST: Duration = Duration::from_secs(3600);

/// How often it looks, and the time a first look stands for.
const EVERY: Duration = Duration::from_secs(1);

/// How long the server may take for an answer before the watch gives up.
const ANSWER: Duration = Duration::from_secs(5);

/// How long it may take to say which query the watch is of, before the first look: a large store
/// takes a while to find it, and nothing is missed meanwhile.
const FIRST_ANSWER: Duration = Duration::from_secs(30);

/// How long it may take to say which query a statement is: the watch looks at nothing meanwhile,
/// and can do without.
const LOOK_UP: Duration = Duration::from_secs(5);

/// How long no statement is asked for after one took longer than that.
const AFTER_SLOW: Duration = Duration::from_secs(60);

/// How long a look waits for another writer in Local, as the next look is due in a second: what
/// cannot be written is kept for then.
const LOCAL_IN_USE: Duration = Duration::from_millis(200);

/// How long the watch's last write waits for one.
const LOCAL_AT_THE_END: Duration = Duration::from_secs(10);

/// The most requests that wait to be written while something else writes into Local: a
/// transaction left open there must not fill the memory.
const MOST_WAITING: usize = 50_000;

/// How many statements are tied to their query after each look.
const ASKED_A_LOOK: usize = 2;

/// When a statement the store did not have is asked for again, after each time in vain: one that
/// runs for the first time is recorded once it ended, and under the capture mode `AUTO` not
/// before it ran a few times.
const ASK_AGAIN: [Duration; 4] = [Duration::from_secs(10), Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900)];

/// The most statements a watch tells apart: an application that writes its values into its SQL
/// makes a new one with every run.
const MOST_STATEMENTS: usize = 50_000;

/// A watch that runs.
pub(super) struct WatchJob {
    watch: WatchId,
    what: WatchRequest,
    ticket: Ticket,
    /// Why it was stopped, once it was.
    stopped: RefCell<Option<WatchEnd>>,
    /// The table of its samples, once it is made.
    table: RefCell<Option<String>>,
    /// The user dropped that table: it goes when the watch is over.
    drop_after: Cell<bool>,
    /// What it saw and could not write yet, as something else wrote into Local.
    waiting: RefCell<Vec<Look>>,
    /// How many of the requests it saw are in its table.
    written: Cell<u64>,
}

impl WatchJob {
    fn new(watch: WatchId, what: WatchRequest) -> WatchJob {
        WatchJob {
            watch,
            what,
            ticket: Ticket::new(),
            stopped: RefCell::default(),
            table: RefCell::default(),
            drop_after: Cell::new(false),
            waiting: RefCell::default(),
            written: Cell::new(0),
        }
    }

    /// The id of the connection it watches.
    pub(super) fn connection(&self) -> &str {
        &self.what.connection
    }

    fn stop(&self, why: WatchEnd) {
        self.stopped.borrow_mut().get_or_insert(why);
        self.ticket.cancel();
    }
}

/// The statements a watch saw, each with a number in its tables, and which of them are still to
/// be tied to a query.
#[derive(Default)]
struct Statements {
    known: HashMap<Which, Known>,
    /// Those whose query is not known, in the order they are asked for.
    open: VecDeque<Open>,
    /// None is asked for before then: the last one took the server too long.
    not_before: Option<Instant>,
    /// The login may not read Query Store, so none is asked for. The samples still say who runs
    /// what.
    refused: bool,
}

/// What makes two requests run the same statement: its key, or its text where the server does
/// not give one.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Which {
    Key(StatementKey),
    Text(String),
}

struct Known {
    number: i64,
    query: Option<i64>,
}

struct Open {
    key: StatementKey,
    /// How often it was asked for in vain.
    tries: usize,
    /// Not before then.
    at: Instant,
}

impl Statements {
    /// The number of the statement `seen` runs and its query, if that is known; a new one is
    /// added to `look`.
    fn number(&mut self, seen: &Seen, look: &mut Look, now: Instant) -> (i64, Option<i64>) {
        let which = match &seen.key {
            Some(key) => Which::Key(key.clone()),
            None => Which::Text(seen.statement.clone()),
        };
        if let Some(k) = self.known.get(&which) {
            return (k.number, k.query);
        }
        // Beyond the most of them, all that are new are one.
        let full = self.known.len() >= MOST_STATEMENTS;
        let number = if full { 0 } else { self.known.len() as i64 + 1 };
        if full {
            if let Entry::Vacant(other) = self.known.entry(Which::Text(String::new())) {
                other.insert(Known { number, query: None });
                look.statements.push((number, format!("(not told apart: more than {MOST_STATEMENTS} different statements)")));
            }
            return (number, None);
        }
        look.statements.push((number, seen.statement.clone()));
        if let Some(key) = seen.key.as_ref().filter(|_| !self.refused) {
            self.open.push_back(Open { key: key.clone(), tries: 0, at: now });
        }
        self.known.insert(which, Known { number, query: None });
        (number, None)
    }

    /// The next statement to ask for, if the time for one has come.
    fn next(&mut self, now: Instant) -> Option<Open> {
        if self.not_before.is_some_and(|t| now < t) {
            return None;
        }
        let at = self.open.iter().position(|o| o.at <= now)?;
        self.open.remove(at)
    }

    /// What the store said of `asked`: its query, for the tables, or that it has none yet.
    fn answered(&mut self, mut asked: Open, query: Option<i64>, now: Instant) -> Option<(i64, i64)> {
        match query {
            Some(query) => {
                let known = self.known.get_mut(&Which::Key(asked.key))?;
                known.query = Some(query);
                Some((known.number, query))
            }
            None => {
                let wait = ASK_AGAIN.get(asked.tries)?;
                asked.tries += 1;
                asked.at = now + *wait;
                self.open.push_back(asked);
                None
            }
        }
    }

    /// The server did not say which query `asked` is, for `why`: it is asked for again later,
    /// unless the login may not know. A lookup it took too long for keeps the others waiting
    /// too, so that the watch goes on looking in between.
    fn not_answered(&mut self, asked: Open, why: &NoAnswer, now: Instant) {
        match why {
            NoAnswer::TooSlow => self.not_before = Some(now + AFTER_SLOW),
            NoAnswer::Failed(DbError { code: Some(ErrorCode::Number(n)), .. }) if is_missing_right(*n) => {
                self.refused = true;
                self.open.clear();
                return;
            }
            NoAnswer::Failed(_) => {}
        }
        self.answered(asked, None, now);
    }
}

/// Why the server did not say which query a statement is. The session goes on.
#[derive(Debug)]
enum NoAnswer {
    /// Not within [`LOOK_UP`]: what was asked is cancelled.
    TooSlow,
    Failed(DbError),
}

impl Core {
    /// [`Command::Watch`].
    pub(super) fn start_watch(self: &Rc<Self>, watch: WatchId, what: WatchRequest) {
        self.stop_watch(None, WatchEnd::Stopped);
        let job = Rc::new(WatchJob::new(watch, what));
        *self.watch.borrow_mut() = Some(job.clone());
        let core = self.clone();
        tokio::task::spawn_local(async move {
            let mut r = core.watch_on(&job).await;
            // The session is closed by now; what waits for Local is written before the end is
            // told, and what is lost is told with it, also where the user stopped the watch.
            if let Err(e) = core.write_rest(&job).await {
                *job.stopped.borrow_mut() = None;
                r = Err(e.into());
            }
            core.watch_ended(&job, r);
        });
    }

    /// Stops the watch that runs, if it is `watch` or any is meant.
    pub(super) fn stop_watch(&self, watch: Option<WatchId>, why: WatchEnd) {
        let job = self.watch.borrow().clone();
        if let Some(job) = job.filter(|j| watch.is_none_or(|w| w == j.watch)) {
            job.stop(why);
        }
    }

    /// Stops the watch that writes into Local's table `name`, which is dropped once it is over.
    /// Whether one does.
    pub(super) fn drop_watched(&self, name: &str) -> bool {
        let job = self.watch.borrow().clone();
        let Some(job) = job.filter(|j| j.table.borrow().as_deref().is_some_and(|t| t.eq_ignore_ascii_case(name))) else { return false };
        job.drop_after.set(true);
        job.stop(WatchEnd::Stopped);
        true
    }

    fn tell_watch(&self, job: &WatchJob, event: WatchEvent) {
        self.ev.send(Event::Watching { watch: job.watch, event });
    }

    fn watch_ended(self: &Rc<Self>, job: &Rc<WatchJob>, r: Result<(), Halt>) {
        let ours = self.watch.borrow().as_ref().is_some_and(|w| Rc::ptr_eq(w, job));
        if ours {
            *self.watch.borrow_mut() = None;
        }
        let end = match (job.stopped.borrow_mut().take(), r) {
            (Some(why), _) => why,
            (None, Ok(())) => WatchEnd::TimeUp,
            (None, Err(Halt::Cancelled)) => WatchEnd::Stopped,
            (None, Err(Halt::Failed(e))) => WatchEnd::Failed(e),
        };
        if let Some(table) = job.table.borrow().as_deref() {
            let pin = self.pins.list().into_iter().find(|p| p.name == table);
            if job.drop_after.get() {
                self.drop_table(PinName::new(table));
            } else if let Some(pin) = pin {
                self.pins.put(PinInfo { rows: job.written.get(), ..pin });
                self.ev.send(Event::Pins(self.pins.list()));
            }
        }
        self.tell_watch(job, WatchEvent::Ended(end));
    }

    /// The watch from its connect to its end: `Ok` when its time is up.
    async fn watch_on(&self, job: &WatchJob) -> Result<(), Halt> {
        let what = &job.what;
        let conn = self.connection(&what.connection)?;
        let mut session = self.own_session(&conn, &job.ticket).await?;
        let s = &mut session;
        job.ticket.work_on(s, async |s| s.limit_waits().await).await?;
        let hash = match what.query {
            Some(query) => {
                let rows = job.ask(s, &hash_text(&what.database, query, what.server), FIRST_ANSWER).await?;
                let gone = || DbError::new(Stage::Query, format!("the Query Store of {} has no query {query} any more", what.database));
                Some(QueryHash::read(&rows).ok_or_else(gone)?.hash)
            }
            None => None,
        };
        let local = self.local()?;
        let table = local.begin_watch(&what.database, self.pins.under_way()).await?;
        *job.table.borrow_mut() = Some(table.clone());
        self.pins.put(PinInfo {
            name: table.clone(),
            connection: what.connection.clone(),
            connection_name: conn.name.clone(),
            sql: String::new(),
            rows: 0,
            pinned_at: SystemTime::now(),
            trim_trailing_spaces: false,
            exact_columns: Vec::new(),
            range: None,
            columns: Vec::new(),
            watch: Some(Watched { database: what.database.clone(), query: what.query }),
        });
        self.ev.send(Event::Pins(self.pins.list()));
        self.tell_watch(job, WatchEvent::Started { table: table.clone() });

        let text = sample_text(&what.database, hash, what.server);
        let until = Instant::now() + self.watch_for;
        let mut statements = Statements::default();
        let (mut samples, mut rows_seen, mut last) = (0, 0, None);
        let mut next = Instant::now();
        while next < until {
            job.ticket.wait_until(next).await?;
            let now = Instant::now();
            let time = UtcTime::from_system(SystemTime::now()).iso();
            let rows = job.ask(s, &text, ANSWER).await?;
            // A look stands for the time since the one before, so that a server that answers
            // slowly, and is asked less, still adds up.
            let seconds = last.map_or(EVERY, |before| now - before).as_secs_f64();
            last = Some(now);
            let mut look = Look { time_utc: time.replace('T', " ").trim_end_matches('Z').to_string(), seconds, ..Look::default() };
            for mut seen in rows.iter().filter_map(|r| Seen::read(r)) {
                let (number, query) = statements.number(&seen, &mut look, now);
                // Its text is written once, by its number.
                seen.statement = String::new();
                look.seen.push((seen, number, query));
            }
            samples += 1;
            rows_seen += look.seen.len() as u64;
            if !look.seen.is_empty() {
                job.waiting.borrow_mut().push(look);
            }
            job.write(local, &table, LOCAL_IN_USE).await?;
            self.tell_watch(job, WatchEvent::Sampled { samples, rows: rows_seen });

            let mut look = Look::default();
            for _ in 0..ASKED_A_LOOK {
                let Some(asked) = statements.next(Instant::now()) else { break };
                match job.look_up(s, &asked.key.query_text(&what.database, what.server)).await? {
                    Ok(query) => look.queries.extend(statements.answered(asked, query, now)),
                    Err(why) => statements.not_answered(asked, &why, Instant::now()),
                }
            }
            if !look.queries.is_empty() {
                job.waiting.borrow_mut().push(look);
                job.write(local, &table, LOCAL_IN_USE).await?;
            }
            next = (now + EVERY).max(Instant::now());
        }
        Ok(())
    }

    /// Writes what the watch `job`, which is over, saw and could not write yet, unless its table
    /// goes: the error says why some of it is lost.
    async fn write_rest(&self, job: &WatchJob) -> Result<(), DbError> {
        let table = job.table.borrow().clone();
        let Some(table) = table.filter(|_| !job.drop_after.get() && !job.waiting.borrow().is_empty()) else { return Ok(()) };
        job.write(self.local()?, &table, LOCAL_AT_THE_END).await?;
        match job.rows_waiting() {
            0 => Ok(()),
            n => Err(DbError::new(Stage::Query, format!("another statement holds Local, so the last {n} of the requests it saw could not be written"))),
        }
    }
}

impl WatchJob {
    /// The rows `sql` gives, within the time `limit` the server has for its answer. A session that
    /// did not answer in time is given up: its answer may still come, in the place of the next
    /// one.
    async fn ask(&self, s: &mut DriverSession, sql: &str, limit: Duration) -> Result<Vec<Vec<Option<String>>>, Halt> {
        let answer = tokio::time::timeout(limit, self.ticket.work_on(s, async |s| s.texts(sql).await)).await;
        match answer {
            Ok(rows) => Ok(rows??),
            Err(_) => {
                s.give_up();
                Err(DbError::new(Stage::Disconnected, format!("the server did not answer within {} seconds", limit.as_secs())).into())
            }
        }
    }

    /// The query's number that `sql` gives, if the store has one. A question that takes longer
    /// than [`LOOK_UP`], or fails, is no reason to end the watch: what was asked is cancelled,
    /// and the session goes on. It ends only where the session is gone, or does not answer the
    /// cancel either.
    async fn look_up(&self, s: &mut DriverSession, sql: &str) -> Result<Result<Option<i64>, NoAnswer>, Halt> {
        let cancel = s.cancel_handle();
        let slow = Cell::new(false);
        let asked = self.ask(s, sql, LOOK_UP + ANSWER);
        let hurry = async {
            tokio::time::sleep(LOOK_UP).await;
            slow.set(true);
            cancel.cancel();
            std::future::pending::<()>().await
        };
        let r = tokio::select! {
            r = asked => r,
            () = hurry => unreachable!("it waits for the answer"),
        };
        match r {
            Err(Halt::Failed(_)) | Ok(_) if slow.get() && s.is_alive() => Ok(Err(NoAnswer::TooSlow)),
            Ok(rows) => Ok(Ok(rows.first().and_then(|r| r.first()?.as_deref()?.parse().ok()))),
            Err(Halt::Failed(e)) if s.is_alive() => Ok(Err(NoAnswer::Failed(e))),
            Err(e) => Err(e),
        }
    }

    /// How many of the requests it saw are not written yet.
    fn rows_waiting(&self) -> usize {
        self.waiting.borrow().iter().map(|l| l.seen.len()).sum()
    }

    /// Writes what waits into its `table` of Local, in the order it was seen. Where something
    /// else writes there for longer than `wait`, it goes on waiting.
    async fn write(&self, local: &Local, table: &str, wait: Duration) -> Result<(), DbError> {
        let looks = self.waiting.take();
        if looks.is_empty() {
            return Ok(());
        }
        let rows: usize = looks.iter().map(|l| l.seen.len()).sum();
        let left = local.keep_watched(table, looks, wait).await?;
        if left.is_empty() {
            self.written.set(self.written.get() + rows as u64);
        }
        *self.waiting.borrow_mut() = left;
        if self.rows_waiting() > MOST_WAITING {
            return Err(DbError::new(Stage::Query, "another statement has held Local for too long"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(handle: &str, statement: &str) -> Seen {
        let cells = ["web", "web", "PC", "shop", "10.0.0.1", "", "61", "1500", "", "", handle, "3", "0x02", "0", statement];
        Seen::read(&cells.map(|c| Some(c.to_string()))).unwrap()
    }

    /// A statement is written once, however often it is seen, and asked for until the store has
    /// it, later each time.
    #[test]
    fn a_statement_is_written_once_and_asked_for_until_it_is_known() {
        let mut s = Statements::default();
        let t = Instant::now();
        let mut look = Look::default();
        assert_eq!(s.number(&seen("0x0A", "SELECT 1"), &mut look, t), (1, None));
        assert_eq!(s.number(&seen("0x0B", "SELECT 2"), &mut look, t), (2, None));
        assert_eq!(s.number(&seen("0x0A", "SELECT 1"), &mut look, t), (1, None));
        assert_eq!(look.statements, [(1, "SELECT 1".to_string()), (2, "SELECT 2".to_string())]);

        let first = s.next(t).unwrap();
        assert_eq!(s.answered(first, None, t), None);
        let second = s.next(t).unwrap();
        assert_eq!(s.answered(second, Some(42), t), Some((2, 42)));
        assert!(s.next(t).is_none(), "the first waits");
        assert_eq!(s.number(&seen("0x0B", "SELECT 2"), &mut look, t), (2, Some(42)));
        let mut at = t;
        for wait in ASK_AGAIN {
            assert!(s.next(at + wait - Duration::from_millis(1)).is_none());
            at += wait;
            let again = s.next(at).unwrap();
            assert_eq!(s.answered(again, None, at), None);
        }
        assert!(s.next(at + Duration::from_secs(36_000)).is_none(), "given up");
    }

    /// An error that passes, or a lookup that takes too long, loses no statement: it is asked for
    /// again. After one that took too long the others wait as well, for a minute.
    #[test]
    fn a_statement_the_server_did_not_tell_is_asked_for_again() {
        let mut s = Statements::default();
        let t = Instant::now();
        let mut look = Look::default();
        s.number(&seen("0x0A", "SELECT 1"), &mut look, t);
        s.number(&seen("0x0B", "SELECT 2"), &mut look, t);
        let failed = |number| NoAnswer::Failed(DbError { code: Some(ErrorCode::Number(number)), ..DbError::new(Stage::Schema, "x") });

        // Chosen as a deadlock's victim: the other is asked for at once, this one later.
        let first = s.next(t).unwrap();
        s.not_answered(first, &failed(1205), t);
        let second = s.next(t).unwrap();
        s.not_answered(second, &NoAnswer::TooSlow, t);
        assert!(s.next(t + ASK_AGAIN[0]).is_none(), "the server was too slow");
        let later = t + AFTER_SLOW;
        let first = s.next(later).unwrap();
        assert_eq!(s.answered(first, Some(41), later), Some((1, 41)));
        let second = s.next(later).unwrap();
        assert_eq!(s.answered(second, Some(42), later), Some((2, 42)));

        // Without the right no other is asked for, also none seen later.
        s.number(&seen("0x0C", "SELECT 3"), &mut look, later);
        s.number(&seen("0x0D", "SELECT 4"), &mut look, later);
        let third = s.next(later).unwrap();
        s.not_answered(third, &failed(916), later);
        assert_eq!(s.number(&seen("0x0E", "SELECT 5"), &mut look, later), (5, None));
        assert!(s.next(later + Duration::from_secs(36_000)).is_none());
    }

    /// A lookup that takes too long is cancelled on the server, and the same session goes on with
    /// the next question, also after one that failed.
    #[tokio::test]
    #[ignore = "needs Docker: cargo test -p kvero-engine --lib query_watch -- --ignored"]
    async fn a_slow_lookup_does_not_end_the_session() {
        use kvero_core::config::{Connection, TlsMode};
        use kvero_core::driver::Engine;
        use kvero_platform::secret::Secret;
        use kvero_testkit::{Container, MSSQL_PASSWORD, docker_output, unique_id};

        let password = format!("MSSQL_SA_PASSWORD={MSSQL_PASSWORD}");
        let options = ["-p", "127.0.0.1::1433", "-e", "ACCEPT_EULA=Y", "-e", &password, "-e", "MSSQL_MEMORY_LIMIT_MB=2048"];
        let server = Container::run(format!("kvero-test-lookup-{}", unique_id()), &options, "mcr.microsoft.com/mssql/server:2022-latest", &[]);
        let deadline = Instant::now() + Duration::from_secs(240);
        while !String::from_utf8_lossy(&docker_output(&["logs", server.name()]).stdout).contains("Recovery is complete") {
            assert!(Instant::now() < deadline, "{}", server.logs());
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let mut c = Connection::new(Engine::Mssql);
        (c.host, c.port, c.user) = (Some("127.0.0.1".into()), Some(server.published(1433)), Some("sa".into()));
        (c.database, c.tls) = (Some("master".into()), Some(TlsMode::Prefer));
        let dir = tempfile::tempdir().unwrap();
        let ctx = crate::session::ConnectCtx {
            purpose: crate::session::ConnectFor::Test { saved: None, password: Some(Secret::new(MSSQL_PASSWORD)) },
            ..crate::script::tests::ctx(dir.path(), vec![], vec![])
        };
        let mut s = crate::session::connect(&ctx, &c, &mut |_| ()).await.unwrap();

        let what = WatchRequest { connection: String::new(), database: "shop".into(), query: None, server: kvero_core::query_store::Server::new(16, 3) };
        let job = WatchJob::new(1, what);
        let started = Instant::now();
        let slow = job.look_up(&mut s, "WAITFOR DELAY '00:01:00'; SELECT '42'").await.unwrap();
        assert!(matches!(slow, Err(NoAnswer::TooSlow)), "{slow:?}");
        let took = started.elapsed();
        assert!(took >= LOOK_UP && took < LOOK_UP + ANSWER, "{took:?}");
        assert!(matches!(job.look_up(&mut s, "SELECT '43'").await, Ok(Ok(Some(43)))));
        let failed = job.look_up(&mut s, "SELECT CAST(1 / 0 AS varchar(9))").await.unwrap();
        assert!(matches!(&failed, Err(NoAnswer::Failed(e)) if e.code == Some(ErrorCode::Number(8134))), "{failed:?}");
        assert!(matches!(job.look_up(&mut s, "SELECT '44' WHERE 1 = 0").await, Ok(Ok(None))));
        assert!(s.is_alive());
    }

    /// Without a key there is nothing to ask; the text tells such statements apart.
    #[test]
    fn a_statement_without_a_key_is_known_by_its_text() {
        let mut s = Statements::default();
        let t = Instant::now();
        let mut look = Look::default();
        assert_eq!(s.number(&seen("", "a"), &mut look, t).0, 1);
        assert_eq!(s.number(&seen("", "b"), &mut look, t).0, 2);
        assert_eq!(s.number(&seen("", "a"), &mut look, t).0, 1);
        assert!(s.next(t).is_none());
    }

    #[test]
    fn too_many_statements_are_one() {
        let mut s = Statements::default();
        let t = Instant::now();
        let mut look = Look::default();
        for i in 0..MOST_STATEMENTS + 5 {
            s.number(&seen(&format!("0x{i:08X}"), "x"), &mut look, t);
        }
        assert_eq!(look.statements.len(), MOST_STATEMENTS + 1);
        assert_eq!(s.number(&seen("0xFFFFFFFF", "y"), &mut look, t), (0, None));
        assert_eq!(look.statements.len(), MOST_STATEMENTS + 1);
        assert_eq!(s.number(&seen("0x00000000", "x"), &mut look, t).0, 1, "those before stay apart");
    }
}
