//! The engine's events: handed over one at a time by a scripted test, or pumped from the real
//! engine with a deadline, the engine's questions answered through their dialogs; and the runs
//! a test sends.

use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use kvero::keymap::Focus;
use kvero::prompts::PromptDialog;
use kvero::state::Confirm;
use kvero_engine::{Event, PromptKind};
use kvero_ui::window::{ModifiersState as M, NamedKey};

use super::{NONE, Rig, T};

impl Rig {
    /// Hands the app an engine event, as the window does, and draws. The grid knows where it is
    /// only after a frame, and fetching more is decided then.
    pub fn event(&mut self, ev: Event) {
        self.event_undrawn(ev);
        self.draw();
        let now = self.now();
        self.app.animate(now);
    }

    /// Hands the app an engine event without a frame after it.
    pub fn event_undrawn(&mut self, ev: Event) {
        let now = self.now();
        self.app.engine_event(&mut self.host, ev, now);
    }

    /// Hands over the engine events already there.
    pub fn pump_now(&mut self) {
        while let Some(ev) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.event_undrawn(ev);
        }
    }

    /// The next engine event within `d`, if one comes.
    fn next_event(&mut self, d: Duration) -> Option<Event> {
        let rx = self.events.as_ref().expect("an engine");
        match rx.recv_timeout(d) {
            Ok(ev) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("engine gone"),
        }
    }

    /// Hands over one engine event if one comes within 50 ms, and those after it, and draws
    /// as the window would.
    fn pump_once(&mut self, left: Duration) {
        if let Some(ev) = self.next_event(left.min(Duration::from_millis(50))) {
            self.event_undrawn(ev);
            self.pump_now();
            self.draw();
            let now = self.now();
            self.app.animate(now);
        }
    }

    /// Hands over engine events, drawing as the window would, until `done` holds.
    pub fn pump_until(&mut self, what: &str, done: impl Fn(&Rig) -> bool) {
        let deadline = Instant::now() + T;
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}; notice {:?}", self.app.notice());
            self.pump_once(left);
        }
        self.draw();
    }

    /// Wakes the app as the window would, every few milliseconds, until the cell viewer shows
    /// the value its thread makes ready, and draws.
    pub fn viewer_ready(&mut self) {
        let deadline = Instant::now() + T;
        while self.app.viewer().waiting() {
            assert!(Instant::now() < deadline, "timed out waiting for the cell viewer's value");
            std::thread::sleep(Duration::from_millis(5));
            let now = self.now();
            self.app.wake(&mut self.host, now);
        }
        self.draw();
    }

    /// Wakes the app as the window would, every few milliseconds, until the history palette's
    /// search past the lines is done, and draws.
    pub fn history_searched(&mut self) {
        let deadline = Instant::now() + T;
        while self.modal::<kvero::history::HistoryView>().searching() {
            assert!(Instant::now() < deadline, "timed out waiting for the history search");
            std::thread::sleep(Duration::from_millis(2));
            let now = self.now();
            self.app.wake(&mut self.host, now);
        }
        self.draw();
    }

    /// Stops taking the real engine's events: what it sends from here on is dropped.
    pub fn stop_events(&mut self) {
        self.events = None;
    }

    /// Hands over the engine events that come within `d`.
    pub fn settle(&mut self, d: Duration) {
        let until = Instant::now() + d;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match self.events.as_ref().map(|rx| rx.recv_timeout(left)) {
                Some(Ok(ev)) => self.event_undrawn(ev),
                _ => break,
            }
        }
        self.draw();
    }

    /// Hands over engine events until `done` holds, at most `limit`, answering the engine's
    /// questions through their dialogs as a person would: an unknown host key is trusted and
    /// saved (its button found by its name: Enter would cancel), and a secret is typed from
    /// `replies`. Each question is noted in [`Rig::asked`]; one with no reply fails the test.
    pub fn pump_answering(&mut self, replies: &[Reply<'_>], what: &str, limit: Duration, done: impl Fn(&Rig) -> bool) {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(p) = self.top::<PromptDialog>() {
                let kind = p.kind.clone();
                self.answer_question(replies, &kind);
                continue;
            }
            if done(self) {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}; notice {:?}; messages {:?}", self.app.notice(), self.tab().messages().lines);
            self.pump_once(left);
        }
        self.draw();
    }

    /// Answers the question on top, of kind `kind`, as [`Rig::pump_answering`] says.
    fn answer_question(&mut self, replies: &[Reply<'_>], kind: &PromptKind) {
        let (asked, owner, remember) = match kind {
            PromptKind::HostKey(_) => {
                self.asked.push("host key");
                self.tab_to::<PromptDialog>("Trust and save");
                self.key(NamedKey::Enter, NONE);
                return;
            }
            PromptKind::DatabasePassword { connection, retry, .. } => {
                let connection = connection.clone().unwrap_or_default();
                assert!(!retry, "the password for {connection} was refused");
                ("database password", connection, false)
            }
            PromptKind::SshPassword { target, .. } => ("ssh password", target.profile.clone(), true),
            PromptKind::KeyPassphrase { target, .. } => ("passphrase", target.profile.clone(), true),
            other => panic!("unexpected question {other:?}"),
        };
        self.asked.push(asked);
        let secret = replies.iter().find_map(|r| match (asked, r) {
            ("database password", Reply::Database(c, pw)) | ("ssh password", Reply::SshPassword(c, pw)) | ("passphrase", Reply::Passphrase(c, pw))
                if *c == owner =>
            {
                Some(pw.to_string())
            }
            _ => None,
        });
        let secret = secret.unwrap_or_else(|| panic!("no reply to the {asked} of {owner}"));
        self.type_text(&secret);
        if remember {
            self.key(NamedKey::Tab, NONE);
            self.key(NamedKey::Space, NONE);
        }
        self.key(NamedKey::Enter, NONE);
    }

    /// Replaces the active editor's text (as a paste would) and runs it all, as Ctrl+Shift+Enter
    /// in the editor. It does not wait: a scripted test plays the run next.
    pub fn run_all(&mut self, sql: &str) {
        self.focus(Focus::Editor);
        self.set_sql(sql);
        self.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    }

    /// Replaces the editor's text (as a paste would) and runs it all on the real engine, to its
    /// end: a protected connection's question is answered with Run.
    pub fn run_to_end(&mut self, sql: &str) {
        let before = self.tab().run_id();
        self.set_sql(sql);
        self.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        if self.top::<Confirm>().is_some() {
            // A protected connection asks first, Cancel focused: Right to Run, then Enter once
            // the question has been up a moment.
            self.key(NamedKey::ArrowRight, NONE);
            self.wait_armed();
            self.key(NamedKey::Enter, NONE);
        }
        self.pump_until("the run to start", move |r| r.tab().run_id() != before);
        self.wait_run();
    }

    /// Waits for the active tab's run to end.
    pub fn wait_run(&mut self) {
        self.pump_until("the run to end", |r| {
            let t = r.tab();
            !t.busy() && t.run_id().is_some() && t.summary().is_some()
        });
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Reply<'a> {
    /// The password of the connection of this id.
    Database(&'a str, &'a str),
    /// The SSH password of this profile, typed with "Remember".
    SshPassword(&'a str, &'a str),
    /// The passphrase of this profile's key, typed with "Remember".
    Passphrase(&'a str, &'a str),
}
