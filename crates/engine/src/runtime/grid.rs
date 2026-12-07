//! The sink of a tab's runs: it passes their output to the UI as events, pages it, keeps it
//! within the memory budget, and holds back what would flood the messages.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use kvero_core::driver::{Column, Flow, Message, RunNote, SchemaSource, Sink, Summary, pause};
use kvero_core::result::{Chunk, ResultState};

use super::core::Core;
use super::job::Ticket;
use super::protocol::{RunEvent, RunId, TabEvent};
use super::schema::{SchemaAsks, late_failed};
use super::tab::{Pause, Tab, Timer};
use crate::session::DriverSession;

/// The server messages of a run (`PRINT`, `NOTICE`, warnings, "n rows affected") passed on as they
/// come. Past these, only the last [`MESSAGE_TAIL`] are kept, and passed on when the run ends after
/// a line that counts the ones left out: a loop of `RAISE NOTICE` or `PRINT` would otherwise fill
/// the memory with messages.
const MESSAGE_HEAD: u64 = 1000;
const MESSAGE_TAIL: usize = 100;

/// How far a run's output may go.
pub(super) struct GridLimits {
    /// Rows to a page.
    pub page: u64,
    /// The memory its results may take; `None` for a consumer that keeps none of them (the
    /// headless `--exec`). Such a consumer keeps no messages either, so only with a budget are
    /// the messages past [`MESSAGE_HEAD`] held back.
    pub budget: Option<u64>,
    /// How long a result may wait paused; `None`: for good.
    pub timeout: Option<Duration>,
    pub page_end: PageEnd,
}

/// What a page of rows does to a result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PageEnd {
    /// It pauses the result until the user fetches more.
    Pause,
    /// It ends the result of every statement but the last, so that the later ones can run on
    /// the session (the client's runs); the last one pauses.
    NextStatement,
}

/// Why the sink ended the current result set early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    /// The memory budget.
    Budget,
    /// The first page, to make way for the next statement: the engine stopped it, nobody
    /// cancelled it.
    Page,
}

/// Passes a run's output to the UI as events, pages it, and keeps it within the memory budget.
pub(super) struct GridSink {
    tab: Rc<Tab>,
    run: RunId,
    ticket: Ticket,
    limits: GridLimits,
    next_set: u32,
    set: Option<u32>,
    /// The current set was ended by the sink, and the UI told why.
    cut: Option<Cut>,
    since_page: u64,
    used: u64,
    /// What the driver holds of the answer besides the rows it handed over
    /// ([`RunNote::Holding`]), which counts against the budget with them.
    holding: u64,
    /// The first result set of the current statement, and the number its sets start at: a
    /// batch's render is its first set's, its statistics are all of its sets'.
    statement_first: Option<u32>,
    statement_start: u32,
    /// The current statement is the run's last one.
    last: bool,
    /// Messages of the run so far, and the last ones held back past [`MESSAGE_HEAD`].
    messages: u64,
    held: VecDeque<Message>,
    /// Where what the schema says of a result set's columns is asked ([`SchemaAsks::ask`]):
    /// the orders a grid sorts by and the type names it shows; None for a consumer that only
    /// writes the rows out.
    schema: Option<Rc<Core>>,
    /// The result sets the schema session was asked about, and its answers.
    asks: SchemaAsks,
}

impl GridSink {
    pub(super) fn new(tab: Rc<Tab>, run: RunId, ticket: Ticket, limits: GridLimits, schema: Option<Rc<Core>>) -> GridSink {
        GridSink {
            tab,
            run,
            ticket,
            limits,
            next_set: 0,
            set: None,
            cut: None,
            since_page: 0,
            used: 0,
            holding: 0,
            statement_first: None,
            statement_start: 0,
            last: true,
            messages: 0,
            held: VecDeque::new(),
            schema,
            asks: SchemaAsks::default(),
        }
    }

    pub(super) fn run(&self) -> RunId {
        self.run
    }

    /// A statement of the run starts; `last` says whether it is the run's last one.
    pub(super) fn next_statement(&mut self, last: bool) {
        self.last = last;
        self.statement_first = None;
        self.statement_start = self.next_set;
    }

    fn send(&self, event: RunEvent) {
        self.tab.run_event(self.run, event);
    }

    fn result_state(&self, set: u32, state: ResultState, note: Option<String>) {
        self.send(RunEvent::ResultState { set, state, note });
    }

    fn finish_set(&mut self, ended_early: bool) {
        if let Some(set) = self.set.take() {
            if self.cut.is_none() {
                let state = if ended_early { ResultState::Truncated } else { ResultState::Complete };
                self.result_state(set, state, None);
            }
            self.cut = None;
        }
    }

    /// Ends the current set early, for `cut`, and tells the UI why.
    fn cut(&mut self, set: u32, cut: Cut, note: String) -> Flow {
        self.cut = Some(cut);
        self.result_state(set, ResultState::Truncated, Some(note));
        Flow::Stop
    }

    fn pause(&mut self, set: u32) -> Flow {
        let (gate, resume) = pause();
        let timer = self.limits.timeout.map(|t| {
            let tab = self.tab.clone();
            let run = self.run;
            let ticket = self.ticket.clone();
            let task = tokio::task::spawn_local(async move {
                tokio::time::sleep(t).await;
                // The timer goes with its pause: once the pause is over, it is aborted and
                // never gets here.
                if let Some(p) = tab.end_pause(&ticket) {
                    let secs = t.as_secs();
                    let after = if secs >= 120 { format!("{} minutes", secs / 60) } else { format!("{secs} s") };
                    let text = format!(
                        "The paused result was cancelled after {after} without fetching more rows, as it kept the \
                         query open on the server."
                    );
                    tab.run_event(run, RunEvent::Message(Message::warning(text)));
                    p.gate.stop();
                }
            });
            Timer(task.abort_handle())
        });
        self.tab.pause(&self.ticket, Pause { gate, run: self.run, set, _timer: timer });
        Flow::Pause(resume)
    }

    /// Passes on the messages held back past [`MESSAGE_HEAD`], after a line that counts the ones
    /// left out.
    fn flush_messages(&mut self) {
        let held = self.held.len();
        let left_out = self.messages.saturating_sub(MESSAGE_HEAD + held as u64);
        if left_out > 0 {
            let text = format!("{left_out} more messages were left out; the last {held} follow.");
            self.send(RunEvent::Message(Message::warning(text)));
        }
        while let Some(m) = self.held.pop_front() {
            self.send(RunEvent::Message(m));
        }
    }
}

impl GridSink {
    /// After the run, on the session it ran on: what only that session can say of the result
    /// sets' columns, which the schema session found nothing for (the orders of enum types its
    /// own open transaction made), goes to the grid as the schema session's answer does. Nothing
    /// is asked after a cancel. An error, which means the transaction could not be kept as it
    /// was, is told in the run's messages.
    pub(super) async fn read_in_transaction(&self, s: &mut DriverSession) {
        if self.ticket.cancelled() {
            return;
        }
        for (set, late) in self.asks.late(s).await {
            match late {
                Ok(found) => {
                    if found.iter().any(|f| f.order.is_some()) {
                        self.tab.event(TabEvent::FromSchema { run: self.run, set, columns: found });
                    }
                }
                Err(e) => self.send(RunEvent::Message(Message::warning(late_failed(&e)))),
            }
        }
    }
}

impl Drop for GridSink {
    /// The sink lives as long as the run: what it held back goes out before the run's end.
    fn drop(&mut self) {
        self.flush_messages();
    }
}

impl Sink for GridSink {
    fn columns(&mut self, cols: &[Column]) {
        self.finish_set(false);
        let set = self.next_set;
        self.next_set += 1;
        self.set = Some(set);
        self.statement_first.get_or_insert(set);
        // A page is a page of this set: the rows of an earlier one that ended short of a page
        // do not count towards it.
        self.since_page = 0;
        self.send(RunEvent::Columns { set, columns: cols.into() });
        // The schema session answers while the rows come; the grid takes the orders and type
        // names then. A collation alone is of no use to it.
        if let Some(core) = &self.schema {
            let (tab, run) = (self.tab.clone(), self.run);
            let connection = self.tab.connection.borrow().id.clone();
            self.asks.ask(core, &connection, set, cols, SchemaSource::serves_grid, move |columns| {
                if columns.iter().any(|f| f.order.is_some() || f.type_name.is_some()) {
                    tab.event(TabEvent::FromSchema { run, set, columns });
                }
            });
        }
    }

    fn rows(&mut self, chunk: Chunk) -> Flow {
        let Some(set) = self.set else { return Flow::Continue };
        self.used += chunk.memory() as u64;
        self.since_page += chunk.rows() as u64;
        self.send(RunEvent::Rows { set, chunk: Arc::new(chunk) });
        if let Some(budget) = self.limits.budget
            && self.used + self.holding > budget
        {
            return self.cut(set, Cut::Budget, format!("stopped at the memory budget of {} MB", budget / (1024 * 1024)));
        }
        if self.since_page >= self.limits.page {
            self.since_page = 0;
            if self.limits.page_end == PageEnd::NextStatement && !self.last {
                return self.cut(set, Cut::Page, "stopped at the first page, for the next statement".to_string());
            }
            return self.pause(set);
        }
        Flow::Continue
    }

    fn message(&mut self, m: Message) {
        self.messages += 1;
        if self.limits.budget.is_none() || self.messages <= MESSAGE_HEAD {
            return self.send(RunEvent::Message(m));
        }
        if self.held.len() == MESSAGE_TAIL {
            self.held.pop_front();
        }
        self.held.push_back(m);
    }

    fn note(&mut self, note: RunNote) {
        match note {
            RunNote::Render(render) => {
                if let Some(set) = self.statement_first {
                    self.send(RunEvent::Render { set, render });
                }
            }
            RunNote::Statistics(stats) => self.send(RunEvent::Statistics { sets: self.statement_start..self.next_set, stats: Arc::new(stats) }),
            RunNote::Holding(bytes) => self.holding = bytes,
        }
    }

    fn done(&mut self, summary: &mut Summary) {
        // A pause that was never waited at (the result ended right at a page's end) goes.
        drop(self.tab.end_pause(&self.ticket));
        // A result ended at its first page to make way for the next statement ran, with more
        // rows: the driver counts it cancelled, as the sink stopped it. A cancel of the user's
        // stays one, also on a statement that is not the last.
        if self.cut == Some(Cut::Page) && !self.ticket.cancelled() {
            summary.cancelled = false;
        }
        self.finish_set(summary.cancelled || summary.error.is_some());
    }
}
