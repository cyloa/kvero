//! Grants (PLAN-MCP section 6, "Grants"): a bridge's read-only runs on a dev or staging
//! connection without a card, for the session or a while, at most [`GRANT_RATE`] a minute. A
//! grant is for the connection's target and login as they were when it was given
//! (PLAN-AZURE-VIEW section 10): its id stays when `az` changes the account under a listed
//! connection, or the user edits a profile's host or an SSH host it goes through. Once it ended
//! it stays ended, also when the connection is as it was again: the user is asked. What it lets
//! the client see is fixed with it too: a profile that shows more later shows it to runs approved
//! or granted after that, not to those this grant covers.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kvero_core::config::azure::fingerprint;
use kvero_core::config::{Connection, Env, McpAccess, SshProfile};

use super::Terms;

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
    /// What it was given for: it covers nothing once the target changed, and what it covers
    /// shows the client no more than the profile did then.
    terms: Terms,
    until: Option<Instant>,
    /// When the runs of the last minute ran, for the rate limit.
    recent: VecDeque<Instant>,
}

/// The most runs a grant covers in a minute; beyond that a card shows, which stops an automated
/// probe from running through it (PLAN-MCP section 4).
pub const GRANT_RATE: usize = 60;
/// How long the timed grant lasts.
pub const GRANT_MINUTES: u64 = 15;

/// Whether a connection can have grants: one open to MCP runs, on dev or staging. A profile
/// without `env` gets none, and every run on prod gets a card, as does one on a login that is not
/// shown to only read ([`Connection::mcp_every_run_asks`]).
pub fn grants_allowed(conn: &Connection) -> bool {
    conn.mcp == McpAccess::Run && !conn.mcp_every_run_asks() && matches!(conn.env, Some(Env::Dev | Env::Staging))
}

/// A connected bridge: one MCP client session.
#[derive(Clone, Debug, Default)]
pub struct Bridge {
    /// What the bridge said in its hello: the asking project, and the MCP client's name made
    /// fit to show ([`kvero_core::assist::check::display_name`]).
    pub project: Option<String>,
    pub client: Option<String>,
    grants: Vec<Grant>,
    /// The names `list_connections` showed this bridge, in its order, each with the connection
    /// it stood for (PLAN-AZURE-VIEW section 7): a listed resource's name can pass to another
    /// one when the listing changes, and a request by it is then refused until the client lists
    /// again.
    shown: Vec<(String, String)>,
}

impl Bridge {
    /// Grants read-only runs on `conn` to this bridge, if it can have grants. `ssh` are the
    /// file's SSH profiles: the hosts it goes through are part of what the grant is for.
    pub fn grant(&mut self, conn: &Connection, ssh: &[SshProfile], how: GrantFor, now: Instant) -> bool {
        if !grants_allowed(conn) {
            return false;
        }
        let until = match how {
            GrantFor::Session => None,
            GrantFor::Duration(d) => Some(now + d),
        };
        self.grants.retain(|g| g.connection != conn.id);
        self.grants.push(Grant { connection: conn.id.clone(), terms: Terms::of(conn, ssh), until, recent: VecDeque::new() });
        true
    }

    /// `list_connections` showed this bridge these names, of these connections (name, id).
    pub fn showed(&mut self, names: impl IntoIterator<Item = (String, String)>) {
        self.shown = names.into_iter().collect();
    }

    /// Whether `name`, as this bridge was shown it, stood for another connection than `id`: the
    /// first of that name, or, for a name in another case, any that could have been meant. Two
    /// profiles may have one name, and the client then means the first
    /// ([`kvero_core::assist::shape::find_connection`]).
    pub fn name_moved(&self, name: &str, id: &str) -> bool {
        let name = name.trim();
        match self.shown.iter().find(|(n, _)| n == name) {
            Some((_, was)) => was != id,
            None => self.shown.iter().any(|(n, was)| n.eq_ignore_ascii_case(name) && was != id),
        }
    }

    /// The connections this bridge has a grant on.
    pub fn granted(&self) -> impl Iterator<Item = &str> {
        self.grants.iter().map(|g| g.connection.as_str())
    }

    /// Ends the grants on connections whose target or login is no longer what they were given
    /// for (`now` gives a connection's fingerprint, `None` for one that is gone or can have no
    /// grants), and names those connections.
    pub fn end_changed(&mut self, now: &dyn Fn(&str) -> Option<u64>) -> Vec<String> {
        let mut ended = Vec::new();
        self.grants.retain(|g| {
            let same = now(&g.connection) == Some(g.terms.target);
            if !same {
                ended.push(g.connection.clone());
            }
            same
        });
        ended
    }

    /// The terms a run on `conn` at `now` runs under, if a grant covers it: the grant's, with
    /// nothing shown that the profile hides now. A covered run counts against the rate limit.
    /// The connection is looked at again: one on prod, closed to runs or pointed elsewhere since
    /// the grant has none; [`Bridge::end_changed`] ends it. `conn` is the profile as grants take
    /// it, which is prod also while its MCP tab works on a session opened on prod
    /// (`AppState::mcp_profile`): that holds the grant back without ending it.
    pub fn covers(&mut self, conn: &Connection, ssh: &[SshProfile], now: Instant) -> Option<Terms> {
        if !grants_allowed(conn) {
            return None;
        }
        self.grants.retain(|g| g.until.is_none_or(|u| u > now));
        let print = fingerprint(conn, ssh);
        let g = self.grants.iter_mut().find(|g| g.connection == conn.id && g.terms.target == print)?;
        while g.recent.front().is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(60)) {
            g.recent.pop_front();
        }
        if g.recent.len() >= GRANT_RATE {
            return None;
        }
        g.recent.push_back(now);
        Some(g.terms.within(conn))
    }

    /// The connections with a grant at `now`, and until when (`None`: the session).
    pub fn grants(&self, now: Instant) -> Vec<(String, Option<Instant>)> {
        self.grants.iter().filter(|g| g.until.is_none_or(|u| u > now)).map(|g| (g.connection.clone(), g.until)).collect()
    }
}

#[cfg(test)]
mod tests {
    use kvero_core::config::DbAuth;
    use kvero_core::driver::Engine;

    use super::*;
    use crate::mcp_hub::tests::conn;

    /// A SQL Server connection has no grants with an Entra login, on dev neither, and one that comes
    /// to sign in with Entra ID loses its grant.
    #[test]
    fn an_entra_login_has_no_grants() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let mut c = Connection { engine: Engine::Mssql, auth: DbAuth::Sql, ..conn("dev", Some(Env::Dev)) };
        assert!(b.grant(&c, &[], GrantFor::Session, t0));
        assert!(b.covers(&c, &[], t0).is_some());
        for auth in [DbAuth::EntraCli, DbAuth::EntraToken] {
            c.auth = auth;
            assert!(!grants_allowed(&c), "{auth:?}");
            assert!(b.covers(&c, &[], t0).is_none(), "{auth:?}");
            assert!(!b.grant(&c, &[], GrantFor::Session, t0), "{auth:?}");
        }
    }

    /// Grants exist on dev and staging only, end when they run out, and cover at most 60 runs a
    /// minute; a profile moved to prod loses its grant.
    #[test]
    fn grants_are_limited() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let mut prod = conn("prod", Some(Env::Prod));
        let none = conn("none", None);
        assert!(!b.grant(&prod, &[], GrantFor::Session, t0));
        assert!(!b.grant(&none, &[], GrantFor::Session, t0));
        assert!(b.covers(&prod, &[], t0).is_none());
        let dev = conn("dev", Some(Env::Dev));
        assert!(b.covers(&dev, &[], t0).is_none(), "no grant yet");
        assert!(b.grant(&dev, &[], GrantFor::Duration(Duration::from_secs(15 * 60)), t0));
        for i in 0..GRANT_RATE as u64 {
            assert!(b.covers(&dev, &[], t0 + Duration::from_millis(i)).is_some(), "run {i}");
        }
        assert!(b.covers(&dev, &[], t0 + Duration::from_secs(1)).is_none(), "the 61st run in a minute gets a card");
        assert!(b.covers(&dev, &[], t0 + Duration::from_secs(61)).is_some(), "a minute later the grant covers again");
        assert!(b.covers(&dev, &[], t0 + Duration::from_secs(15 * 60)).is_none(), "the grant ran out");
        assert!(b.grants(t0 + Duration::from_secs(15 * 60)).is_empty());
        let staging = conn("staging", Some(Env::Staging));
        assert!(b.grant(&staging, &[], GrantFor::Session, t0));
        assert!(b.covers(&staging, &[], t0 + Duration::from_secs(86_400)).is_some(), "a session grant lasts with the bridge");
        prod.id = "staging".into();
        assert!(b.covers(&prod, &[], t0).is_none(), "moved to prod, the grant no longer counts");
    }

    /// A grant lets the client see what the profile did when it was given, less what it hides as
    /// a covered run comes; a new grant takes the place of the one before, and its limits.
    #[test]
    fn a_grant_shows_no_more_than_when_it_was_given() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let dev = |counts: bool, schemas: Option<&[&str]>| Connection {
            mcp_counts: counts,
            mcp_schemas: schemas.map(|l| l.iter().map(|s| s.to_string()).collect()),
            ..conn("dev", Some(Env::Dev))
        };
        let mut seen = |given: Option<&Connection>, now: &Connection| {
            if let Some(c) = given {
                assert!(b.grant(c, &[], GrantFor::Session, t0));
            }
            let limits = b.covers(now, &[], t0).expect("covered").limits;
            (limits.counts, limits.schema.sees("crm"), limits.schema.sees("hr"))
        };
        let (open, narrow) = (dev(true, None), dev(false, Some(&["crm"])));
        assert_eq!(seen(Some(&narrow), &open), (false, true, false), "widened since: as it was given");
        assert_eq!(seen(Some(&open), &narrow), (false, true, false), "narrowed since: as it is now");
        assert_eq!(seen(None, &open), (true, true, true), "and as it was given again");
        assert_eq!(seen(Some(&dev(true, Some(&["crm"]))), &dev(true, Some(&["hr"]))), (true, false, false), "one schema for another");
    }

    /// A connection closed to runs has no grants, and one that can have none for a while loses
    /// its own for good.
    #[test]
    fn a_grant_does_not_outlive_run_access() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let dev = conn("dev", Some(Env::Dev));
        let schema = Connection { mcp: McpAccess::Schema, ..dev.clone() };
        assert!(!b.grant(&schema, &[], GrantFor::Session, t0));
        assert!(b.grant(&dev, &[], GrantFor::Session, t0));
        assert!(b.covers(&schema, &[], t0).is_none());
        assert_eq!(b.granted().collect::<Vec<_>>(), ["dev"]);
        assert_eq!(b.end_changed(&|_| None), ["dev"]);
        assert!(b.covers(&dev, &[], t0).is_none(), "opened again, it is asked again");
    }

    /// The SSH host a connection goes through is part of where it goes: edited under the same
    /// name, the grant no longer covers it.
    #[test]
    fn a_grant_ends_when_its_ssh_host_changes() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let dev = Connection { ssh: Some("jump".into()), ..conn("dev", Some(Env::Dev)) };
        let jump = |host: &str| [SshProfile { name: "jump".into(), host: host.into(), ..SshProfile::default() }];
        assert!(b.grant(&dev, &jump("a.example"), GrantFor::Session, t0));
        assert!(b.covers(&dev, &jump("a.example"), t0).is_some());
        assert!(b.covers(&dev, &jump("b.example"), t0).is_none());
        assert_eq!(b.end_changed(&|_| Some(fingerprint(&dev, &jump("b.example")))), ["dev"]);
        assert!(b.covers(&dev, &jump("a.example"), t0).is_none(), "ended");
    }

    /// A name shown for one connection that stands for another one now is said to have moved;
    /// one never shown, or still the same, is not.
    #[test]
    fn a_name_that_moved_is_told() {
        let mut b = Bridge::default();
        b.showed([("shop-ai".to_string(), "az:a".to_string())]);
        assert!(!b.name_moved("Shop-AI", "az:a"));
        assert!(b.name_moved("shop-ai", "az:b"));
        assert!(!b.name_moved("other", "az:b"), "never shown");
        // Two of one name: the first is meant, as written. Two that differ in case only are told
        // apart by it, and in a third case either could have been meant.
        let pair = |n: &str, id: &str| (n.to_string(), id.to_string());
        b.showed([pair("Shop", "one"), pair("Shop", "two"), pair("CRM", "three"), pair("crm", "four")]);
        assert!(!b.name_moved("Shop", "one") && b.name_moved("Shop", "two"));
        assert!(!b.name_moved("CRM", "three") && !b.name_moved("crm", "four"));
        assert!(b.name_moved("Crm", "three"));
    }

    /// A grant is for the target and login it was given for: another account under the same id
    /// is covered by none, and the change ends it; a change of anything else keeps it.
    #[test]
    fn a_grant_ends_when_its_target_or_login_changes() {
        let t0 = Instant::now();
        let mut b = Bridge::default();
        let mut dev = conn("dev", Some(Env::Dev));
        dev.account = Some("ann@contoso.com".into());
        assert!(b.grant(&dev, &[], GrantFor::Session, t0));
        let mut renamed = dev.clone();
        renamed.name = "Dev, renamed".into();
        assert!(b.covers(&renamed, &[], t0).is_some(), "a new name is the same target");
        let mut other = dev.clone();
        other.account = Some("bob@contoso.com".into());
        assert!(b.covers(&other, &[], t0).is_none(), "another account under the same id");
        assert!(b.end_changed(&|_| Some(fingerprint(&dev, &[]))).is_empty());
        assert_eq!(b.end_changed(&|_| Some(fingerprint(&other, &[]))), ["dev"]);
        assert!(b.grants(t0).is_empty());
        assert!(b.covers(&dev, &[], t0).is_none(), "ended: even the old login is asked again");
    }
}
