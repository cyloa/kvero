//! The `run` and `explain` requests waiting for the user's card, oldest first, at most
//! [`QUEUE_LIMIT`] of them.

use std::collections::VecDeque;
use std::time::Instant;

use kvero_core::driver::{Engine, RangeAsk, TimeRange};

use super::{Ask, CallRef};
use crate::control::BridgeId;

/// A request waiting for the user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub call: CallRef,
    pub ask: Ask,
    /// The connection's id.
    pub connection: String,
    /// The connection's engine, which `sql` was checked in.
    pub engine: Engine,
    pub sql: String,
    pub note: String,
    /// The time range an Azure Monitor Logs query runs with, as the card shows it: the
    /// client's, else its MCP tab's (the profile's on a tab not open yet). `None` on the
    /// engines without time ranges.
    pub range: Option<TimeRange>,
    /// The client named the range (rather than leaving it to the tab).
    pub range_asked: bool,
    /// The asking project (the bridge's working directory), for the card.
    pub project: String,
    /// The MCP client's name, as the card shows it, if it gave one.
    pub client: Option<String>,
    pub arrived: Instant,
}

impl Pending {
    /// The time range the run asks for: the one the client named, sent as it is, else the
    /// tab's, which gives way to a query that filters on its own time ([`RangeAsk`]).
    pub fn range_ask(&self) -> Option<RangeAsk> {
        self.range.map(|r| if self.range_asked { RangeAsk::Given(r) } else { RangeAsk::Tab(r) })
    }
}

/// The most requests that wait for the user at once; more are refused.
pub const QUEUE_LIMIT: usize = 50;

/// The requests waiting for the user, oldest first.
#[derive(Clone, Debug, Default)]
pub struct Queue {
    items: VecDeque<Pending>,
}

impl Queue {
    pub fn push(&mut self, p: Pending) -> bool {
        if self.items.len() >= QUEUE_LIMIT {
            return false;
        }
        self.items.push_back(p);
        true
    }

    /// Puts a request taken out of the queue (to be edited) back at its place by arrival. It
    /// was counted when it came, so the limit does not turn it away: it would go unanswered.
    pub fn put_back(&mut self, p: Pending) {
        let at = self.items.iter().position(|q| q.arrived > p.arrived).unwrap_or(self.items.len());
        self.items.insert(at, p);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&Pending> {
        self.items.get(i)
    }

    pub fn position(&self, call: CallRef) -> Option<usize> {
        self.items.iter().position(|p| p.call == call)
    }

    pub fn remove(&mut self, call: CallRef) -> Option<Pending> {
        let i = self.position(call)?;
        self.items.remove(i)
    }

    /// Takes the requests of a bridge that went.
    pub fn remove_bridge(&mut self, bridge: BridgeId) -> Vec<Pending> {
        self.remove_where(|p| p.call.bridge == bridge)
    }

    /// Takes the requests `gone` holds for.
    pub fn remove_where(&mut self, gone: impl Fn(&Pending) -> bool) -> Vec<Pending> {
        let (gone, kept): (Vec<Pending>, Vec<Pending>) = self.items.drain(..).partition(gone);
        self.items = kept.into();
        gone
    }

    /// Takes every request ("Reject all").
    pub fn clear(&mut self) -> Vec<Pending> {
        self.items.drain(..).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Pending> {
        self.items.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_hub::tests::pending;
    use std::time::Duration;

    #[test]
    fn requests_wait_in_order_and_go_with_their_bridge() {
        let mut q = Queue::default();
        for (b, c) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
            assert!(q.push(pending(b, c)));
        }
        assert_eq!(q.get(0).unwrap().call, CallRef { bridge: 1, call: 1 });
        assert_eq!(q.remove(CallRef { bridge: 2, call: 1 }).unwrap().call.bridge, 2);
        let gone = q.remove_bridge(1);
        assert_eq!(gone.iter().map(|p| p.call.call).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(q.len(), 1);
        assert_eq!(q.clear().len(), 1);
        assert!(q.is_empty());
        for i in 0..QUEUE_LIMIT as u64 {
            assert!(q.push(pending(3, i)));
        }
        assert!(!q.push(pending(3, 999)), "the queue is bounded");

        // A request taken out to be edited goes back at its place, also into a full queue.
        let mut early = pending(4, 1);
        early.arrived = q.get(0).unwrap().arrived - Duration::from_secs(1);
        q.put_back(early);
        assert_eq!((q.len(), q.get(0).unwrap().call), (QUEUE_LIMIT + 1, CallRef { bridge: 4, call: 1 }));
    }
}
