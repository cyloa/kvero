//! An MCP tab's share of the hub (PLAN-MCP section 6, "The MCP tab"): the requests approved for
//! it, the run that answers one of them, and the request its editor holds. The rules of what
//! may start, what waits, and what a cancel, a bridge gone or a closed tab takes with it are
//! here, so that the window only says what the tab is doing.

use std::collections::VecDeque;

use kvero_engine::{HistorySource, RunId, TabId};

use super::{Active, CallRef, Pending, Phase, Terms};
use crate::control::BridgeId;
use crate::tab::Activity;

/// A request approved (or covered by a grant), waiting for its MCP tab.
#[derive(Clone, Debug)]
pub struct Approved {
    pub pending: Pending,
    pub source: HistorySource,
    /// The SQL as it runs: the request's, or the user's edit of it.
    pub sql: String,
    pub send_back: bool,
    /// What the user agreed to on its card, or with the grant that covers it.
    pub terms: Terms,
}

/// A request whose SQL is in an MCP tab's editor, answered from there with Ctrl+Enter.
#[derive(Clone, Debug)]
pub struct Editing {
    pub pending: Pending,
    /// The edited SQL goes back to the client with the answer.
    pub send_back: bool,
    /// What its card stood for when the user chose Edit there.
    pub terms: Terms,
}

/// A run the engine is to stop (`Command::CancelMcp`), also before it starts: the request it
/// answers is answered already, or went with its bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub tab: TabId,
    pub run: RunId,
}

/// What a client's cancel of a call took out of the MCP tabs.
#[derive(Debug, Default)]
pub struct Cancelled {
    /// The call was found waiting for a tab, in an editor or running.
    pub found: bool,
    /// It was the request in an MCP tab's editor: the user is told.
    pub edited: bool,
    /// The runs the engine is to stop.
    pub stops: Vec<Stop>,
}

/// One MCP tab and what it does for the clients. The tab is opened for one connection and
/// answers that connection's requests only, one run at a time.
#[derive(Debug)]
pub struct McpLane {
    /// The connection's id.
    pub connection: String,
    /// The run that answers a request, from the moment it is sent to its end.
    pub active: Option<Active>,
    /// Approved requests waiting for the tab, oldest first.
    pub waiting: VecDeque<Approved>,
    /// The request the tab's editor answers.
    pub editing: Option<Editing>,
}

impl McpLane {
    pub fn new(connection: String) -> McpLane {
        McpLane { connection, active: None, waiting: VecDeque::new(), editing: None }
    }

    /// Whether `call` is a request of this tab's that is still to be answered: waiting for the
    /// tab, being edited, or answered by a run that has not answered yet or not started yet.
    pub fn holds(&self, call: CallRef) -> bool {
        self.waiting.iter().any(|a| a.pending.call == call)
            || self.editing.as_ref().is_some_and(|e| e.pending.call == call)
            || self.active.as_ref().is_some_and(|a| a.spec.call == call && !matches!(a.phase, Phase::Answered | Phase::Ending))
    }

    /// Whether the next approved request may start, with the tab doing `activity`. The tab is
    /// free when nothing runs, or when the last run's answer went and only its paused result is
    /// left (a new run stops it there). A run sent and not started yet keeps the tab: the
    /// engine may still refuse it as busy.
    pub fn may_start(&self, activity: Activity) -> bool {
        let free = match self.active.as_ref().map(|a| &a.phase) {
            None => true,
            Some(Phase::Answered) => activity == Activity::Paused,
            Some(Phase::Sent(_) | Phase::Running | Phase::StoppedUnstarted | Phase::Ending) => false,
        };
        free && !activity.running()
    }

    /// Approved request `a` waits for the tab, behind those approved before it.
    pub fn approved(&mut self, a: Approved) {
        self.waiting.push_back(a);
    }

    /// The approved request to start next, taken out.
    pub fn take_next(&mut self) -> Option<Approved> {
        self.waiting.pop_front()
    }

    /// `run` was sent to the engine to answer `a`. Until it starts it keeps `a`: refused as
    /// busy, `a` waits for the tab again.
    pub fn sent(&mut self, mut run: Active, a: Approved) {
        run.phase = Phase::Sent(Box::new(a));
        self.active = Some(run);
    }

    /// The run that answers a request is not wanted any more: it counts as answered, and the
    /// engine is to stop it, also before it starts. Its number, if the tab has one.
    pub fn stop(&mut self) -> Option<RunId> {
        let a = self.active.as_mut()?;
        a.set_answered();
        Some(a.spec.run)
    }

    /// The tab connects anew before the request that waits for it, so the paused result left of
    /// the run it answered last is to be ended. That run's number, the first time this is asked;
    /// with nothing waiting the result stays the user's to read.
    pub fn end_paused(&mut self) -> Option<RunId> {
        if self.waiting.is_empty() {
            return None;
        }
        let a = self.active.as_mut().filter(|a| matches!(a.phase, Phase::Answered))?;
        a.phase = Phase::Ending;
        Some(a.spec.run)
    }

    /// The engine did not start run `run`, and it is done with. Refused because the tab was
    /// still `busy` (its paused result was just fetched on), the request it was to answer
    /// waits for the tab again, first. Refused for another reason, that request is returned, to
    /// be told so. One the client cancelled or whose bridge went was answered then, and only goes.
    pub fn not_started(&mut self, run: RunId, busy: bool) -> Option<Approved> {
        if !self.active.as_ref().is_some_and(|a| a.spec.run == run) {
            return None;
        }
        let Phase::Sent(next) = self.active.take()?.phase else { return None };
        let next = *next;
        if busy {
            self.waiting.push_front(next);
            return None;
        }
        Some(next)
    }

    /// Request `p` goes into the tab's editor, from a card that stood for `terms`. One request is
    /// edited at a time: the one there before, if any, is given back, to wait for the user's card
    /// again.
    pub fn edit(&mut self, p: Pending, terms: Terms) -> Option<Pending> {
        let before = self.editing.take().map(|e| e.pending);
        self.editing = Some(Editing { pending: p, send_back: true, terms });
        before
    }

    /// The client cancelled `call`, and this is tab `tab`: the request leaves the tab whether it
    /// waits for it or is in its editor, and the run that answers it is stopped. Said in `out`.
    pub fn cancel(&mut self, tab: TabId, call: CallRef, out: &mut Cancelled) {
        if let Some(i) = self.waiting.iter().position(|a| a.pending.call == call) {
            self.waiting.remove(i);
            out.found = true;
        }
        if self.editing.as_ref().is_some_and(|e| e.pending.call == call) {
            self.editing = None;
            out.found = true;
            out.edited = true;
        }
        if self.active.as_ref().is_some_and(|a| a.spec.call == call && !a.is_answered())
            && let Some(run) = self.stop()
        {
            out.found = true;
            out.stops.push(Stop { tab, run });
        }
    }

    /// Bridge `bridge` went: its requests leave the tab, and the run under way for it is to be
    /// stopped. A run sent and not started stays until the engine starts or refuses it; it
    /// counts as answered, and the stop reaches it before the server does.
    pub fn bridge_gone(&mut self, bridge: BridgeId) -> Option<RunId> {
        self.waiting.retain(|a| a.pending.call.bridge != bridge);
        if self.editing.as_ref().is_some_and(|e| e.pending.call.bridge == bridge) {
            self.editing = None;
        }
        if self.active.as_ref().is_some_and(|a| a.spec.call.bridge == bridge && !a.is_answered()) {
            return self.stop();
        }
        None
    }

    /// The requests a grant covered, waiting for the tab on a connection that `no_grants` says
    /// has no grants now (moved to prod, or the tab works on a session opened on prod): they
    /// are taken out, to wait for the user's card.
    pub fn ungranted(&mut self, no_grants: impl Fn(&str) -> bool) -> Vec<Pending> {
        self.take_waiting(|a| a.source == HistorySource::McpGranted && no_grants(&a.pending.connection)).into_iter().map(|a| a.pending).collect()
    }

    /// The requests waiting for the tab that `which` picks, taken out in their order.
    pub fn take_waiting(&mut self, which: impl Fn(&Approved) -> bool) -> Vec<Approved> {
        let (out, kept): (Vec<Approved>, Vec<Approved>) = self.waiting.drain(..).partition(|a| which(a));
        self.waiting = kept.into();
        out
    }

    /// Whether closing the tab would cancel a client's call: a run not answered yet, a request
    /// waiting for the tab, or one in its editor ([`McpLane::close`]).
    pub fn holds_calls(&self) -> bool {
        self.active.as_ref().is_some_and(|a| !a.is_answered()) || !self.waiting.is_empty() || self.editing.is_some()
    }

    /// The tab closed: the calls of what it was doing for the clients, which are cancelled. Its
    /// run unless answered, then the requests waiting for it, then the one in its editor.
    pub fn close(self) -> Vec<CallRef> {
        let mut calls = Vec::new();
        if let Some(a) = self.active
            && !a.is_answered()
        {
            calls.push(a.spec.call);
        }
        calls.extend(self.waiting.into_iter().map(|a| a.pending.call));
        calls.extend(self.editing.map(|e| e.pending.call));
        calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_hub::tests::{active, approved, pending, terms};

    /// A lane on "dev" whose run 7 answers call 1 of bridge 1, sent and maybe `unstarted`.
    fn running(unstarted: bool) -> McpLane {
        let mut lane = McpLane::new("dev".into());
        lane.sent(active(1, 7), approved(1, 1, HistorySource::McpApproved));
        if !unstarted {
            lane.active.as_mut().unwrap().started();
        }
        lane
    }

    /// One run at a time: the next request starts when nothing runs, or when only the paused
    /// result of a run whose answer went is left. A run sent and not started keeps the tab.
    #[test]
    fn a_lane_starts_one_run_at_a_time() {
        let idle = McpLane::new("dev".into());
        let works = Activity::Running { since: std::time::Instant::now() };
        assert!(idle.may_start(Activity::Idle));
        assert!(!idle.may_start(works), "a run of the tab's own keeps it");
        assert!(idle.may_start(Activity::Paused), "a paused result is stopped by the next run");

        let mut lane = running(true);
        assert!(!lane.may_start(Activity::Idle), "sent, not started: the engine may refuse it as busy");
        assert!(!lane.may_start(Activity::Paused));
        lane.active.as_mut().unwrap().started();
        assert!(!lane.may_start(Activity::Paused), "paused before its answer went");
        lane.active.as_mut().unwrap().set_answered();
        assert!(lane.may_start(Activity::Paused), "answered, and only its paused result is left");
        assert!(!lane.may_start(works), "answered, and still reading rows");
    }

    /// A run the engine refused as busy gives its request back to wait first; refused for
    /// another reason the request is to be told; a cancelled one only goes, as does an event of
    /// another run.
    #[test]
    fn a_run_not_started_gives_its_request_back() {
        let mut lane = running(true);
        lane.approved(approved(1, 2, HistorySource::McpApproved));
        assert!(lane.not_started(8, true).is_none());
        assert!(lane.active.is_some(), "another run's refusal changes nothing");
        assert!(lane.not_started(7, true).is_none());
        assert!(lane.active.is_none());
        assert_eq!(lane.waiting.iter().map(|a| a.pending.call.call).collect::<Vec<_>>(), [1, 2], "the refused one waits first");

        let mut lane = running(true);
        assert_eq!(lane.not_started(7, false).map(|a| a.pending.call.call), Some(1), "told why");
        assert!(lane.waiting.is_empty());

        let mut lane = running(true);
        assert_eq!(lane.stop(), Some(7));
        assert!(lane.not_started(7, true).is_none());
        assert!(lane.waiting.is_empty() && lane.active.is_none(), "cancelled before its refusal: it goes");
    }

    /// A cancel finds its call wherever it is in the tab; a run that answered already is not
    /// stopped again.
    #[test]
    fn a_cancel_takes_the_request_out_of_its_tab() {
        let mut lane = running(false);
        lane.approved(approved(1, 2, HistorySource::McpApproved));
        assert!(lane.edit(pending(1, 3), terms()).is_none());
        assert!(lane.holds(CallRef { bridge: 1, call: 1 }) && lane.holds(CallRef { bridge: 1, call: 3 }));
        assert!(!lane.holds(CallRef { bridge: 2, call: 1 }));

        let mut out = Cancelled::default();
        lane.cancel(5, CallRef { bridge: 1, call: 2 }, &mut out);
        assert!(out.found && !out.edited && out.stops.is_empty() && lane.waiting.is_empty());
        let mut out = Cancelled::default();
        lane.cancel(5, CallRef { bridge: 1, call: 3 }, &mut out);
        assert!(out.found && out.edited && lane.editing.is_none());
        let mut out = Cancelled::default();
        lane.cancel(5, CallRef { bridge: 1, call: 1 }, &mut out);
        assert_eq!(out.stops, [Stop { tab: 5, run: 7 }]);
        assert!(!lane.holds(CallRef { bridge: 1, call: 1 }), "answered and started: the number is free");
        let mut out = Cancelled::default();
        lane.cancel(5, CallRef { bridge: 1, call: 1 }, &mut out);
        assert!(!out.found && out.stops.is_empty(), "answered already");
    }

    /// One request is edited at a time: the one before goes back to the card. A bridge that
    /// goes takes its requests and stops its run; a closed tab cancels what it held.
    #[test]
    fn edits_bridges_and_closes() {
        let mut lane = running(false);
        assert!(lane.edit(pending(2, 1), terms()).is_none());
        assert_eq!(lane.edit(pending(2, 2), terms()).map(|p| p.call.call), Some(1));
        lane.approved(approved(2, 3, HistorySource::McpGranted));
        lane.approved(approved(1, 4, HistorySource::McpApproved));
        assert_eq!(lane.bridge_gone(2), None, "its run is bridge 1's");
        assert!(lane.editing.is_none());
        assert_eq!(lane.waiting.iter().map(|a| a.pending.call).collect::<Vec<_>>(), [CallRef { bridge: 1, call: 4 }]);
        assert_eq!(lane.bridge_gone(1), Some(7));
        assert!(lane.waiting.is_empty());
        assert_eq!(lane.close(), Vec::<CallRef>::new(), "the run answered when its bridge went");

        let mut lane = running(true);
        lane.approved(approved(1, 2, HistorySource::McpApproved));
        lane.edit(pending(1, 3), terms());
        assert_eq!(lane.close().iter().map(|c| c.call).collect::<Vec<_>>(), [1, 2, 3]);
    }

    /// Granted requests on a connection without grants now leave the tab for the card; approved
    /// ones and those on other connections stay.
    #[test]
    fn granted_requests_go_back_to_the_card() {
        let mut lane = McpLane::new("dev".into());
        lane.approved(approved(1, 1, HistorySource::McpGranted));
        lane.approved(approved(1, 2, HistorySource::McpApproved));
        lane.approved(approved(1, 3, HistorySource::McpGranted));
        assert!(lane.ungranted(|id| id == "prod").is_empty());
        let back = lane.ungranted(|id| id == "dev");
        assert_eq!(back.iter().map(|p| p.call.call).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(lane.waiting.iter().map(|a| a.pending.call.call).collect::<Vec<_>>(), [2]);
    }

    /// Before the tab connects anew, the paused result of a run that answered is ended, once: the
    /// tab stays taken until its end comes, and the answered call's number stays free. A run that
    /// has not answered is not ended so.
    #[test]
    fn a_paused_result_is_ended_once_for_a_new_session() {
        let mut lane = running(false);
        assert_eq!(lane.end_paused(), None, "its answer is still to come");
        lane.active.as_mut().unwrap().set_answered();
        assert!(lane.may_start(Activity::Paused));
        assert_eq!(lane.end_paused(), None, "nothing waits for the tab");
        lane.approved(approved(1, 2, HistorySource::McpApproved));
        assert_eq!(lane.end_paused(), Some(7));
        assert!(!lane.may_start(Activity::Paused) && !lane.may_start(Activity::Idle), "taken until the end comes");
        assert_eq!(lane.end_paused(), None, "asked once");
        assert!(!lane.holds(CallRef { bridge: 1, call: 1 }) && lane.holds(CallRef { bridge: 1, call: 2 }));
        assert!(lane.active.as_ref().is_some_and(Active::is_answered));
        assert_eq!(McpLane::new("dev".into()).end_paused(), None);
    }

    /// A run stopped before the engine started it moves to `Answered` once it starts: the call
    /// number is free, a paused tab may start the next request, and later result or done events
    /// do not settle a second answer.
    #[test]
    fn a_stopped_unstarted_run_becomes_answered_when_it_starts() {
        use crate::mcp_hub::Settled;
        use kvero_core::driver::Summary;
        use kvero_core::result::ResultState;
        use std::time::Instant;

        let mut lane = running(true);
        let call = CallRef { bridge: 1, call: 1 };
        assert!(lane.active.as_ref().unwrap().unstarted().is_some());
        assert_eq!(lane.stop(), Some(7));
        let a = lane.active.as_mut().unwrap();
        assert!(matches!(a.phase, Phase::StoppedUnstarted));
        assert!(a.is_answered() && a.unstarted().is_none());
        assert!(lane.holds(call), "still unstarted: call number stays taken");
        assert!(!lane.may_start(Activity::Paused));

        lane.active.as_mut().unwrap().started();
        let a = lane.active.as_mut().unwrap();
        assert!(matches!(a.phase, Phase::Answered));
        assert!(!lane.holds(call), "started and already answered: call number is free");
        assert!(lane.may_start(Activity::Paused));

        let a = lane.active.as_mut().unwrap();
        assert_eq!(a.result_state(ResultState::Paused, Instant::now()), Settled::Waiting);
        assert_eq!(a.run_done(&Summary::default()), Settled::Waiting);
    }
}
