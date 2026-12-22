//! Open transactions where a session is about to end (a tab closes or switches, the app
//! quits): the question, the COMMIT sent before, and what waited for it.

use std::time::Instant;

use kvero_core::driver::DbError;
use kvero_engine::{Command, RunId, TabId, TxState};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::tab::{QueryTab, RunText};

use super::modal::{Choice, confirmation_of};
use super::{AppState, Confirm, Modal};

/// What ends a session with a transaction open, and goes on once it is committed or rolled
/// back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AfterTx {
    /// Closing the tab.
    Close(TabId),
    /// The tab changing to another connection.
    Switch { tab: TabId, connection: String },
    /// Quitting.
    Quit,
}

/// A COMMIT sent before a session ends, and what follows once the transaction ended.
///
/// The wait is for the transaction, not for this one COMMIT: a run of the tab that ends without
/// an error and leaves no transaction open ends it, so a COMMIT the user sent before the app's
/// one commits and lets the close go on (the app's COMMIT would find nothing to commit). Only
/// the app's own COMMIT can stop it: by failing, by being refused, or by leaving the
/// transaction open.
#[derive(Clone, Debug)]
pub(super) struct CommitWait {
    tab: TabId,
    /// The app's COMMIT.
    run: RunId,
    then: AfterTx,
    /// The tab's session was lost while it waited. Its transaction went with it, committed by
    /// nobody, so a run of the user's on the next session ending it says nothing: only the
    /// app's own COMMIT decides then.
    lost: bool,
}

/// The COMMITs sent before a tab closes or switches, or the app quits, each waiting for its
/// tab's transaction to end ([`CommitWait`]). They stand apart from the window: which run's end
/// decides which wait, and what a session lost meanwhile changes, belongs to the tabs' lifecycle
/// (PLAN-TUI section 3), whichever front end asked.
#[derive(Default)]
pub(super) struct Commits(Vec<CommitWait>);

impl Commits {
    /// The app's COMMIT `run` was sent in tab `tab`; `then` goes on once its transaction ended.
    fn sent(&mut self, tab: TabId, run: RunId, then: AfterTx) {
        self.0.push(CommitWait { tab, run, then, lost: false });
    }

    /// Tab `tab`'s session was lost: what it waits for is decided by the app's COMMIT alone.
    pub(super) fn session_lost(&mut self, tab: TabId) {
        for w in self.0.iter_mut().filter(|w| w.tab == tab) {
            w.lost = true;
        }
    }

    /// Tab `tab` closed: nothing waits for its transaction any more.
    pub(super) fn tab_closed(&mut self, tab: TabId) {
        self.0.retain(|w| w.tab != tab);
    }

    /// The next wait of tab `tab` that the end of run `run` decides, taken out: the app's own
    /// COMMIT, or, when the run `ended` the transaction (no error, none open after it), any
    /// wait whose session was not lost meanwhile.
    fn decided_by(&mut self, tab: TabId, run: RunId, ended: bool) -> Option<CommitWait> {
        let at = self.0.iter().position(|w| w.tab == tab && (w.run == run || (ended && !w.lost)))?;
        Some(self.0.remove(at))
    }

    /// The wait for the app's COMMIT `run`, which the engine refused, taken out.
    pub(super) fn refused(&mut self, run: RunId) -> Option<CommitWait> {
        let at = self.0.iter().position(|w| w.run == run)?;
        Some(self.0.remove(at))
    }

    /// Whether a COMMIT still waits for `then`.
    fn waits_for(&self, then: &AfterTx) -> bool {
        self.0.iter().any(|w| w.then == *then)
    }

    /// A COMMIT that quitting waited for failed: quitting stops, and its other waits with it.
    fn quit_failed(&mut self) {
        self.0.retain(|w| w.then != AfterTx::Quit);
    }
}

impl AppState {
    /// Asks what becomes of the open transactions a close, a switch or quitting would end:
    /// commit them first, or let the server roll them back. A transaction that failed, or one
    /// whose tab still runs a query, can only be rolled back.
    pub(super) fn ask_transaction(&mut self, host: &mut dyn Host, then: AfterTx) {
        let ids: Vec<TabId> = match &then {
            AfterTx::Close(tab) | AfterTx::Switch { tab, .. } => self.tabs.iter().filter(|t| t.id() == *tab).map(QueryTab::id).collect(),
            AfterTx::Quit => self.tabs.iter().filter(|t| t.tx() != TxState::Idle && !t.is_mcp()).map(QueryTab::id).collect(),
        };
        if ids.is_empty() {
            return;
        }
        let names: Vec<String> = ids.iter().filter_map(|&id| self.tab_label(id)).collect();
        let open: Vec<&QueryTab> = ids.iter().filter_map(|&id| self.tabs.get(id)).collect();
        let (subject, has) = if open.len() == 1 { (format!("The tab {}", names[0]), "has") } else { (names.join(", "), "have") };
        let running = open.iter().any(|t| t.activity().running());
        let failed = open.iter().all(|t| t.tx() == TxState::Failed);
        let (title, ends, word) = match &then {
            AfterTx::Close(_) => ("Close the tab with its transaction open?", "Closing the tab ends its session", "close"),
            AfterTx::Switch { .. } => ("Switch with the transaction open?", "Switching to another connection ends the tab's session", "switch"),
            AfterTx::Quit => ("Quit with transactions open?", "Quitting ends every session", "quit"),
        };
        let mut message = format!("{subject} {has} a transaction that is not committed. {ends}, and the server rolls back what is not committed.");
        if failed {
            message.push_str(" The transaction failed: it can only be rolled back.");
        } else if running {
            message.push_str(" A query still runs: Esc cancels it, and then the transaction can be committed.");
        }
        let roll = format!("Roll back and {word}");
        let commit = format!("Commit and {word}");
        let mut buttons = vec![("Cancel", ButtonKind::Normal, Choice::Cancel), (roll.as_str(), ButtonKind::Destructive, Choice::RollBack)];
        if !failed && !running {
            buttons.push((commit.as_str(), ButtonKind::Primary, Choice::Commit));
        }
        // The focus starts on the last answer: Commit where it is offered, else Roll back.
        let dialog = confirmation_of(title, &message, &buttons, buttons.len() - 1);
        self.ask(host, dialog, Confirm::Transaction(then));
    }

    /// The answer to [`AppState::ask_transaction`]: commit first, or go on and let the sessions
    /// end (the server rolls back).
    pub(super) fn transaction_chosen(&mut self, host: &mut dyn Host, then: AfterTx, commit: bool, now: Instant) {
        if !commit {
            return self.after_transaction(host, then, now);
        }
        let tabs: Vec<TabId> = match &then {
            AfterTx::Close(tab) | AfterTx::Switch { tab, .. } => vec![*tab],
            AfterTx::Quit => self.tabs.iter().filter(|t| t.tx() != TxState::Idle && !t.is_mcp()).map(|t| t.id()).collect(),
        };
        for tab in tabs {
            // Asked for in the dialog: no Protect question on top.
            if let Some(run) = self.send_run(tab, RunText::internal("COMMIT")) {
                self.commits.sent(tab, run, then.clone());
            }
        }
        self.note("Committing…", false, now);
    }

    /// What waited for the transaction: the tab closes (its text may still be asked about),
    /// switches, or the window may close.
    fn after_transaction(&mut self, host: &mut dyn Host, then: AfterTx, now: Instant) {
        match then {
            // One still open is one the user chose to roll back: a commit has ended it.
            AfterTx::Close(tab) => {
                let given_up = self.tabs.get(tab).is_some_and(|t| t.tx() != TxState::Idle);
                self.close_unless_unsaved(host, tab, given_up, now);
            }
            AfterTx::Switch { tab, connection } => {
                if let Some(conn) = self.conns.get(&connection) {
                    self.switch_now(host, tab, conn);
                }
            }
            AfterTx::Quit => self.quit_ready = true,
        }
    }

    /// Run `run` of tab `tab` ended, with `error` if it failed: the tab's commit waits see
    /// whether that ended their transaction ([`CommitWait`]).
    pub(super) fn commit_run_ended(&mut self, host: &mut dyn Host, tab: TabId, run: RunId, error: Option<&DbError>, now: Instant) {
        let Some(t) = self.tabs.get(tab) else { return };
        let dialect = t.engine();
        let ended = error.is_none() && t.tx() == TxState::Idle;
        while let Some(wait) = self.commits.decided_by(tab, run, ended) {
            self.commit_ended(host, wait, error.map(|e| e.describe(dialect)), now);
        }
    }

    /// `wait` is decided: `error` when the app's COMMIT did not work or was refused. What waited
    /// goes on once every transaction it waited for ended; a failure stops it, and says why.
    pub(super) fn commit_ended(&mut self, host: &mut dyn Host, wait: CommitWait, error: Option<String>, now: Instant) {
        let still_open = self.tabs.get(wait.tab).is_some_and(|t| t.tx() != TxState::Idle);
        if error.is_some() || still_open {
            // Quitting waits for every commit: one that failed stops it all.
            if wait.then == AfterTx::Quit {
                self.commits.quit_failed();
            }
            self.activate(host, wait.tab);
            let why = error.unwrap_or_else(|| "the transaction is still open".to_string());
            return self.note(format!("Not committed ({why}): nothing was closed"), true, now);
        }
        if self.commits.waits_for(&wait.then) {
            return;
        }
        self.after_transaction(host, wait.then, now);
    }

    /// The window is asked to close: whether it may close now. Open transactions are asked
    /// about first, and the answer may let it close later ([`AppState::quit_ready`]).
    pub fn request_quit(&mut self, host: &mut dyn Host) -> bool {
        self.turn(host, |s, host| {
            // An MCP tab's transaction is read-only and rolled back anyway.
            if s.quit_ready || s.tabs.iter().all(|t| t.tx() == TxState::Idle || t.is_mcp()) {
                return true;
            }
            let asking = s.modals.iter().any(|m| matches!(m, Modal::Confirm { what: Confirm::Transaction(AfterTx::Quit), .. }));
            if !asking && !s.commits.waits_for(&AfterTx::Quit) {
                s.ask_transaction(host, AfterTx::Quit);
            }
            false
        })
    }

    /// Whether the window may close now: the open transactions were committed or given up.
    pub fn quit_ready(&self) -> bool {
        self.quit_ready
    }

    /// The last things before the window closes: the session is saved, and an export under
    /// way is stopped. The engine removes its unfinished file, at the latest as it shuts down
    /// with the window.
    pub fn quit(&mut self) {
        self.quit_ready = false;
        self.close_picker();
        self.save_session();
        if let Some(job) = self.export.take() {
            self.link.send(Command::CancelExport { export: job.export });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(c: &Commits) -> Vec<RunId> {
        c.0.iter().map(|w| w.run).collect()
    }

    /// The app's COMMIT decides its own wait. A run of the user's that ends the transaction
    /// decides the tab's waits too, but not one whose session was lost meanwhile: that
    /// transaction went with the session, and only the app's COMMIT on the next one counts.
    #[test]
    fn a_run_that_ends_the_transaction_decides_its_tabs_waits() {
        let mut c = Commits::default();
        c.sent(1, 10, AfterTx::Close(1));
        c.sent(2, 20, AfterTx::Quit);
        assert!(c.decided_by(1, 99, false).is_none(), "a run that left the transaction open");
        assert_eq!(c.decided_by(1, 99, true).map(|w| w.run), Some(10));
        c.sent(1, 11, AfterTx::Quit);
        c.session_lost(1);
        assert!(c.decided_by(1, 99, true).is_none(), "lost: only its own COMMIT decides");
        assert_eq!(c.decided_by(1, 11, false).map(|w| w.run), Some(11));
        assert_eq!(runs(&c), [20]);
    }

    /// A closed tab waits for nothing; a refused COMMIT is taken out by its run; a failure
    /// while quitting drops every wait that quitting had.
    #[test]
    fn closing_refusing_and_failing_take_waits_out() {
        let mut c = Commits::default();
        c.sent(1, 10, AfterTx::Quit);
        c.sent(2, 20, AfterTx::Quit);
        c.sent(3, 30, AfterTx::Switch { tab: 3, connection: "b".into() });
        c.sent(4, 40, AfterTx::Close(4));
        c.tab_closed(4);
        assert_eq!(runs(&c), [10, 20, 30]);
        assert_eq!(c.refused(20).map(|w| w.tab), Some(2));
        assert!(c.refused(20).is_none());
        assert!(c.waits_for(&AfterTx::Quit));
        c.quit_failed();
        assert!(!c.waits_for(&AfterTx::Quit));
        assert_eq!(runs(&c), [30]);
    }
}
