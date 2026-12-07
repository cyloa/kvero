//! A change of a tab's connection profile while the tab works ([`QueryTab::defer_profile`]):
//! the change waits for the tab's session, the results it already showed are marked as having
//! come from where the profile connected before, and their SQL is not run again elsewhere
//! ([`QueryTab::rerun_of`]).

use kvero_core::config::{Connection, SshProfile};
use kvero_core::driver::MessageLevel;

use super::QueryTab;
use crate::results::ResultView;

/// A change of the tab's connection profile that waits for the tab's session: the profile now
/// connects elsewhere, but a run or a transaction keeps the session where it was until it ends.
/// The first such change makes it and the later ones change only `profile`. It goes whole, when
/// the tab gets a new session ([`QueryTab::session_replaced`]) or a later change brings the
/// profile back to where the session connects ([`QueryTab::profile_back`]).
pub(super) struct DeferredProfile {
    /// The profile as it is now, which the tab connects as once nothing keeps the session.
    profile: Connection,
    /// The SSH profiles as they were when the first change came, so the ones the session
    /// connected through. A later change is compared with where the session goes, not with what
    /// the change before it left.
    session_ssh: Vec<SshProfile>,
    /// The session was opened on a production profile: Protect still asks until the tab
    /// connects again, since the statements still go where the profile pointed before, whatever
    /// its environment says now.
    protected: bool,
}

impl DeferredProfile {
    /// The first change that waits, to `profile`. Until now the profile was where the session
    /// is (`session`, through the SSH profiles `ssh`), so its environment and SSH profiles are
    /// the session's.
    pub(super) fn first(session: &Connection, ssh: &[SshProfile], profile: Connection) -> DeferredProfile {
        DeferredProfile { profile, session_ssh: ssh.to_vec(), protected: session.is_protected() }
    }
}

/// What Messages says once when the results came from where the profile connected before.
const FROM_BEFORE: &str = "The connection's profile changed where it connects: the results shown came from where it connected before, so pinning them or exporting them in full is turned off until the query runs again.";

/// Whether a result came from where the tab's connection profile connects now
/// ([`ResultView::profile`]). Only then is its SQL run again on a session of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileMark {
    /// It did.
    Current,
    /// The profile changed where it connects, but the change waits for the tab's session, which
    /// still connects where the result came from ([`QueryTab::defer_profile`]). A later change
    /// that brings the profile back there makes it `Current` again ([`QueryTab::profile_back`]);
    /// a new session makes it `Changed`.
    Waiting,
    /// The profile changed where it connects, and the tab connected anew since: for good
    /// ([`QueryTab::mark_results_from_before`]).
    Changed,
}

impl ProfileMark {
    /// Whether the profile changed since the result came, for now or for good.
    pub fn changed(self) -> bool {
        self != ProfileMark::Current
    }
}

/// Why a result's SQL is not run again on a session of its own (a pin, a full export), with what
/// the user is told ([`QueryTab::rerun_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoRerun {
    /// It came from where the profile connected before it changed, or a change of the profile
    /// waits for the tab's session: run again, it would read from where the profile connects now.
    ProfileChanged,
    /// It came over MCP: its SQL runs only in its tab, read-only and rolled back.
    Mcp,
    /// A later result set of a batch: running the batch again gives its first one.
    LaterResultSet,
}

impl NoRerun {
    /// Why the export dialog offers only the loaded rows, after "The full result is not
    /// offered:".
    pub fn export_note(self) -> &'static str {
        match self {
            NoRerun::ProfileChanged => {
                "it came from where the connection's profile connected before it changed, and running it again would read from where it connects now."
            }
            NoRerun::Mcp => "it came over MCP, and its SQL runs only in this tab, read-only and rolled back.",
            NoRerun::LaterResultSet => "this result came after another one of the same batch, and running the batch again gives that one.",
        }
    }

    /// What the status bar says when the result is to be pinned.
    pub fn pin_note(self) -> &'static str {
        match self {
            NoRerun::ProfileChanged => "This result came from where the connection's profile connected before it changed: run its query again to pin it",
            NoRerun::Mcp => "A result that came over MCP is not run again: run its SQL in a tab of your own to pin it",
            NoRerun::LaterResultSet => {
                "This result came after another one of the same batch, so running it again gives that one: run its statement on its own to pin it"
            }
        }
    }
}

impl QueryTab {
    /// The profile now connects elsewhere, but a run, a paused result or a transaction keeps
    /// the tab's session where it is until it ends ([`QueryTab::pending_profile`]); `ssh` are the
    /// SSH profiles as they were before this change. What does not decide where the session
    /// connects applies now ([`Connection::relabel`]): the name, group and environment (Protect
    /// asks by the environment as it is now) and the MCP keys (what a client is told of a run).
    /// The results shown came from where the profile connected before, and so does whatever the
    /// old session gives until it ends: pinning and full exports, which run the SQL again on a
    /// new session, are turned off for them from now on.
    pub fn defer_profile(&mut self, c: Connection, ssh: &[SshProfile]) {
        match &mut self.session.deferred {
            Some(d) => d.profile = c.clone(),
            // Made before `connection` takes the new environment: the session was opened on the
            // one it has now.
            None => self.session.deferred = Some(DeferredProfile::first(&self.connection, ssh, c.clone())),
        }
        self.connection.relabel(&c);
        let out = &mut self.output;
        if out.results.iter().all(|r| r.profile.changed()) {
            return;
        }
        for r in out.results.iter_mut().filter(|r| !r.profile.changed()) {
            r.profile = ProfileMark::Waiting;
        }
        out.messages.push(MessageLevel::Warning, FROM_BEFORE);
    }

    /// The profile as it is now, while a change of it waits for the tab's session, which still
    /// connects where the profile did before ([`QueryTab::defer_profile`]); `None` when none
    /// waits.
    pub fn pending_profile(&self) -> Option<&Connection> {
        self.session.deferred.as_ref().map(|d| &d.profile)
    }

    /// The SSH profiles the tab's session connected through, while a change of the profile
    /// waits for it; `None` when none waits (the session goes where the profile does).
    pub fn session_ssh(&self) -> Option<&[SshProfile]> {
        self.session.deferred.as_ref().map(|d| d.session_ssh.as_slice())
    }

    /// A later change brought the profile back to where the tab's session connects: the change
    /// that waited is no more. Protect follows the profile's environment again, and the
    /// results the wait marked can be pinned and exported in full again, since running their
    /// SQL again reads where they came from.
    pub fn profile_back(&mut self) {
        if self.session.deferred.take().is_none() {
            return;
        }
        let mut any = false;
        for r in self.output.results.iter_mut().filter(|r| r.profile == ProfileMark::Waiting) {
            r.profile = ProfileMark::Current;
            any = true;
        }
        if any {
            self.output
                .messages
                .push(MessageLevel::Info, "The connection's profile connects where it did again: its results can be pinned and exported in full again.");
        }
    }

    /// Marks the results as having come from where the profile connected before it changed,
    /// saying so once in Messages. They stay to be read. The tab has a new session now, so the
    /// mark stays for good.
    pub fn mark_results_from_before(&mut self) {
        let out = &mut self.output;
        let all = out.results.iter().all(|r| r.profile.changed());
        for r in &mut out.results {
            r.profile = ProfileMark::Changed;
        }
        if !all {
            out.messages.push(MessageLevel::Warning, FROM_BEFORE);
        }
    }

    /// Whether a statement that does more than read asks first: the profile is production now,
    /// or was when the session in use was opened.
    pub fn is_protected(&self) -> bool {
        self.connection.is_protected() || self.session.deferred.as_ref().is_some_and(|d| d.protected)
    }

    /// The SQL that gives result `r` of this tab again, run on a session of its own (a pin, a
    /// full export), or why it is not run again. What else a pin or an export asks of that SQL
    /// (that it only reads, that no transaction is open) is theirs to ask.
    pub fn rerun_of<'a>(&self, r: &'a ResultView) -> Result<&'a str, NoRerun> {
        // Also while a change only waits: a session of its own connects as the profile is now.
        if r.profile.changed() || self.session.deferred.is_some() {
            return Err(NoRerun::ProfileChanged);
        }
        match &r.rerun {
            Some(_) if self.is_mcp() => Err(NoRerun::Mcp),
            Some(sql) => Ok(sql),
            None => Err(NoRerun::LaterResultSet),
        }
    }
}
