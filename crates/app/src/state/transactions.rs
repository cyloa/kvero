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
    pub(super) tab: TabId,
    /// The app's COMMIT.
    pub(super) run: RunId,
    then: AfterTx,
    /// The tab's session was lost while it waited. Its transaction went with it, committed by
    /// nobody, so a run of the user's on the next session ending it says nothing: only the
    /// app's own COMMIT decides then.
    pub(super) lost: bool,
}

impl AppState {
    /// Asks what becomes of the open transactions a close, a switch or quitting would end:
    /// commit them first, or let the server roll them back. A transaction that failed, or one
    /// whose tab still runs a query, can only be rolled back.
    pub(super) fn ask_transaction(&mut self, host: &mut dyn Host, then: AfterTx) {
        let open: Vec<&QueryTab> = match &then {
            AfterTx::Close(tab) | AfterTx::Switch { tab, .. } => self.tabs.iter().filter(|t| t.id() == *tab).collect(),
            AfterTx::Quit => self.tabs.iter().filter(|t| t.tx() != TxState::Idle && !t.is_mcp()).collect(),
        };
        if open.is_empty() {
            return;
        }
        let names: Vec<String> = open.iter().map(|t| t.title()).collect();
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
            return self.after_transaction(host, then);
        }
        let tabs: Vec<TabId> = match &then {
            AfterTx::Close(tab) | AfterTx::Switch { tab, .. } => vec![*tab],
            AfterTx::Quit => self.tabs.iter().filter(|t| t.tx() != TxState::Idle && !t.is_mcp()).map(|t| t.id()).collect(),
        };
        for tab in tabs {
            // Asked for in the dialog: no Protect question on top.
            if let Some(run) = self.send_run(tab, RunText::internal("COMMIT")) {
                self.commits.push(CommitWait { tab, run, then: then.clone(), lost: false });
            }
        }
        self.note("Committing…", false, now);
    }

    /// What waited for the transaction: the tab closes (its text may still be asked about),
    /// switches, or the window may close.
    fn after_transaction(&mut self, host: &mut dyn Host, then: AfterTx) {
        match then {
            AfterTx::Close(tab) => self.close_unless_text(host, tab),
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
        while let Some(at) = self.commits.iter().position(|w| w.tab == tab && (w.run == run || (ended && !w.lost))) {
            self.commit_ended(host, at, error.map(|e| e.describe(dialect)), now);
        }
    }

    /// The wait at `at` ([`CommitWait`]) is decided: `error` when the app's COMMIT did not work
    /// or was refused. What waited goes on once every transaction it waited for ended; a
    /// failure stops it, and says why.
    pub(super) fn commit_ended(&mut self, host: &mut dyn Host, at: usize, error: Option<String>, now: Instant) {
        let wait = self.commits.remove(at);
        let still_open = self.tabs.get(wait.tab).is_some_and(|t| t.tx() != TxState::Idle);
        if error.is_some() || still_open {
            // Quitting waits for every commit: one that failed stops it all.
            if wait.then == AfterTx::Quit {
                self.commits.retain(|c| c.then != AfterTx::Quit);
            }
            self.activate(host, wait.tab);
            let why = error.unwrap_or_else(|| "the transaction is still open".to_string());
            return self.note(format!("Not committed ({why}): nothing was closed"), true, now);
        }
        if self.commits.iter().any(|c| c.then == wait.then) {
            return;
        }
        self.after_transaction(host, wait.then);
    }

    /// The window is asked to close: whether it may close now. Open transactions are asked
    /// about first, and the answer may let it close later ([`AppState::quit_ready`]).
    pub fn request_quit(&mut self, host: &mut dyn Host) -> bool {
        // An MCP tab's transaction is read-only and rolled back anyway.
        if self.quit_ready || self.tabs.iter().all(|t| t.tx() == TxState::Idle || t.is_mcp()) {
            return true;
        }
        let asking = self.modals.iter().any(|m| matches!(m, Modal::Confirm { what: Confirm::Transaction(AfterTx::Quit), .. }));
        if !asking && !self.commits.iter().any(|c| c.then == AfterTx::Quit) {
            self.ask_transaction(host, AfterTx::Quit);
        }
        false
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
        self.save_session();
        if let Some(job) = self.export.take() {
            self.link.send(Command::CancelExport { export: job.export });
        }
    }
}
