//! Grants (PLAN-MCP section 6, "Grants"): a bridge's read-only runs on a dev or staging
//! connection without a card, for the session or a while, at most [`GRANT_RATE`] a minute.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kvero_core::config::{Connection, Env};

/// How long a grant lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantFor {
    /// Until the bridge goes.
    Session,
    Duration(Duration),
}

/// "Allow read-only runs on this connection": runs of this bridge on it need no card.
#[derive(Clone, Debug)]
struct Grant {
    connection: String,
    until: Option<Instant>,
    /// When the runs of the last minute ran, for the rate limit.
    recent: VecDeque<Instant>,
}

/// The most runs a grant covers in a minute; beyond that a card shows, which stops an automated
/// probe from running through it (PLAN-MCP section 4).
pub const GRANT_RATE: usize = 60;
/// How long the timed grant lasts.
pub const GRANT_MINUTES: u64 = 15;

/// Whether a connection can have grants: only dev and staging. A profile without `env` gets
/// none, and every run on prod gets a card.
pub fn grants_allowed(conn: &Connection) -> bool {
    matches!(conn.env, Some(Env::Dev | Env::Staging))
}

/// A connected bridge: one MCP client session.
#[derive(Clone, Debug, Default)]
pub struct Bridge {
    /// What the bridge said in its hello: the asking project, and the MCP client's name made
    /// fit to show ([`kvero_core::assist::check::display_name`]).
    pub project: Option<String>,
    pub client: Option<String>,
    grants: Vec<Grant>,
}

impl Bridge {
    /// Grants read-only runs on `conn` to this bridge, if its environment allows grants.
    pub fn grant(&mut self, conn: &Connection, how: GrantFor, now: Instant) -> bool {
        if !grants_allowed(conn) {
            return false;
        }
        let until = match how {
            GrantFor::Session => None,
            GrantFor::Duration(d) => Some(now + d),
        };
        self.grants.retain(|g| g.connection != conn.id);
        self.grants.push(Grant { connection: conn.id.clone(), until, recent: VecDeque::new() });
        true
    }

    /// Whether a run on `conn` at `now` is covered by a grant; a covered run counts against the
    /// rate limit. The connection's environment is looked at again: a profile moved to prod
    /// since the grant has none. `conn` is the profile as grants take it, which is prod also
    /// while its MCP tab works on a session opened on prod (`AppState::mcp_profile`).
    pub fn covers(&mut self, conn: &Connection, now: Instant) -> bool {
        if !grants_allowed(conn) {
            return false;
        }
        self.grants.retain(|g| g.until.is_none_or(|u| u > now));
        let Some(g) = self.grants.iter_mut().find(|g| g.connection == conn.id) else { return false };
        while g.recent.front().is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(60)) {
            g.recent.pop_front();
        }
        if g.recent.len() >= GRANT_RATE {
            return false;
        }
        g.recent.push_back(now);
        true
    }

    /// The connections with a grant at `now`, and until when (`None`: the session).
    pub fn grants(&self, now: Instant) -> Vec<(String, Option<Instant>)> {
        self.grants.iter().filter(|g| g.until.is_none_or(|u| u > now)).map(|g| (g.connection.clone(), g.until)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_hub::tests::conn;

    /// Grants exist on dev and staging only, end when they run out, and cover at most 60 runs a
    /// minute; a profile moved to prod loses its grant.
    #[test]
    fn grants_are_limited() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let mut prod = conn("prod", Some(Env::Prod));
        let none = conn("none", None);
        assert!(!b.grant(&prod, GrantFor::Session, t0));
        assert!(!b.grant(&none, GrantFor::Session, t0));
        assert!(!b.covers(&prod, t0));
        let dev = conn("dev", Some(Env::Dev));
        assert!(!b.covers(&dev, t0), "no grant yet");
        assert!(b.grant(&dev, GrantFor::Duration(Duration::from_secs(15 * 60)), t0));
        for i in 0..GRANT_RATE as u64 {
            assert!(b.covers(&dev, t0 + Duration::from_millis(i)), "run {i}");
        }
        assert!(!b.covers(&dev, t0 + Duration::from_secs(1)), "the 61st run in a minute gets a card");
        assert!(b.covers(&dev, t0 + Duration::from_secs(61)), "a minute later the grant covers again");
        assert!(!b.covers(&dev, t0 + Duration::from_secs(15 * 60)), "the grant ran out");
        assert!(b.grants(t0 + Duration::from_secs(15 * 60)).is_empty());
        let staging = conn("staging", Some(Env::Staging));
        assert!(b.grant(&staging, GrantFor::Session, t0));
        assert!(b.covers(&staging, t0 + Duration::from_secs(86_400)), "a session grant lasts with the bridge");
        prod.id = "staging".into();
        assert!(!b.covers(&prod, t0), "moved to prod, the grant no longer counts");
    }
}
