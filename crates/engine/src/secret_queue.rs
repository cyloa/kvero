//! The changes of the kept secrets, in the order they were asked (B27): the window's
//! ([`Command::Secret`](crate::Command::Secret)) and the engine's own, a password or passphrase
//! answered at a login's question.
//!
//! Each change holds for this session's copies at once ([`SecretOp::hold`]), and its keyring part
//! waits behind the changes asked before it: one task makes them one by one, each off the core
//! thread, as the keyring talks D-Bus and may wait for the desktop to unlock it. A rename that
//! follows another then finds what the first one moved, and a password remembered during a login
//! cannot land in the keyring after the delete the user made right after answering.
//!
//! An answer takes its place in that order the moment the core takes it in, before the login
//! that asked goes on ([`crate::prompt::PromptHub::answer`]). A database password is kept then. An
//! SSH profile's password or passphrase is held until the profile's login ended and kept only if
//! it worked; the changes asked meanwhile are made to it as they would have been to a kept one
//! ([`SecretOp::follow`]), so it ends under the profile's new name, or nowhere once deleted.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use kvero_core::driver::{DbError, Stage};
use kvero_core::secrets::{Secret, SecretKey, SecretOp, Secrets};
use kvero_core::targets::Target;
use tokio::sync::mpsc;

use crate::runtime::{Event, EventTx};

/// The way the engine changes the kept secrets, shared by the core (the window's changes) and the
/// prompt bridge (the answers). Only the login's forgetting of a refused password goes past it:
/// that touches this session's copy alone, on the core thread, in its place among the others.
pub(crate) struct SecretQueue {
    secrets: Arc<Secrets>,
    state: Mutex<State>,
}

struct State {
    /// The way to the task that makes the keyring's part; gone once the engine stops.
    writes: Option<mpsc::UnboundedSender<SecretOp>>,
    /// The SSH secrets answered with "Remember" for a login under way, by the name of the
    /// profile that logs in; the SSH manager logs a profile in once at a time.
    held: HashMap<String, Vec<Answered>>,
}

/// A secret the user answered a login's question with.
#[derive(Clone)]
pub(crate) struct Answered {
    /// What it is kept under.
    pub key: SecretKey,
    pub secret: Secret,
    /// Where the login goes that it was given for.
    pub target: Option<Target>,
}

impl SecretQueue {
    /// The queue over `secrets`, and the task that makes the keyring's part of each change, for
    /// the caller to spawn. A part that fails is an [`Event::Error`] on `ev` that says which
    /// secret, never the secret itself.
    pub fn new(secrets: Arc<Secrets>, ev: EventTx) -> (Arc<SecretQueue>, impl Future<Output = ()> + Send + 'static) {
        let (tx, mut rx) = mpsc::unbounded_channel::<SecretOp>();
        let queue = Arc::new(SecretQueue { secrets: secrets.clone(), state: Mutex::new(State { writes: Some(tx), held: HashMap::new() }) });
        let writer = async move {
            while let Some(op) = rx.recv().await {
                let stage = if op.is_ssh() { Stage::SshAuth } else { Stage::Login };
                let secrets = secrets.clone();
                if let Ok(Err(e)) = tokio::task::spawn_blocking(move || op.apply(&secrets)).await {
                    ev.send(Event::Error(DbError::new(stage, e.to_string())));
                }
            }
        };
        (queue, writer)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes `op`: its part in this session's copies at once, and its keyring part after the
    /// changes asked before it. A secret held for a login under way follows it.
    pub fn change(&self, op: SecretOp) {
        self.change_in(&mut self.state(), op);
    }

    fn change_in(&self, state: &mut State, op: SecretOp) {
        for list in state.held.values_mut() {
            list.retain_mut(|held| match op.follow(&held.key) {
                Some(followed) => {
                    held.key = followed;
                    true
                }
                None => false,
            });
        }
        op.hold(&self.secrets);
        if let Some(writes) = &state.writes {
            let _ = writes.send(op);
        }
    }

    /// A database password answered at its question: kept for this session, and with `remember`
    /// in the keyring too.
    pub fn answered(&self, Answered { key, secret, target }: Answered, remember: bool) {
        let mut state = self.state();
        if remember {
            self.change_in(&mut state, SecretOp::Remember { key, secret, target });
        } else {
            // Kept in memory only: nothing for the keyring, whose own stays for where it was
            // given, and it does not block.
            self.secrets.hold(&key, secret, target);
        }
    }

    /// An SSH secret answered at a question of `profile`'s login, to be kept once the login
    /// worked, when the answer has "Remember" (`remember`). The last answer counts, so one
    /// without it lets go of what an earlier question held.
    pub fn hold(&self, profile: &str, answered: Answered, remember: bool) {
        let mut state = self.state();
        let list = state.held.entry(profile.to_string()).or_default();
        list.retain(|a| a.key != answered.key);
        if remember {
            list.push(answered);
        }
    }

    /// The login of `profile` starts: what was held for one of it that never ended is void.
    pub fn login_started(&self, profile: &str) {
        self.state().held.remove(profile);
    }

    /// The login of `profile` ended: what was held for it is kept if the server let it in
    /// (`ok`), and dropped if not, so a mistyped secret is never tried on every connect.
    pub fn login_ended(&self, profile: &str, ok: bool) {
        let mut state = self.state();
        let held = state.held.remove(profile).unwrap_or_default();
        if ok {
            for Answered { key, secret, target } in held {
                self.change_in(&mut state, SecretOp::Remember { key, secret, target });
            }
        }
    }

    /// The engine stops: the task makes the keyring's part of what was asked so far, and ends.
    /// Later changes hold for the session only.
    pub fn close(&self) {
        self.state().writes = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;

    use super::*;

    /// A queue over a slow keyring (as one waiting for the desktop to unlock it), with its writer
    /// running, and the events it sends.
    fn slow_queue() -> (Arc<SecretQueue>, Arc<Secrets>, tokio::task::JoinHandle<()>, std_mpsc::Receiver<Event>) {
        let (tx, events) = std_mpsc::channel();
        let secrets = Arc::new(Secrets::slow_keyring(Duration::from_millis(50)));
        let (queue, writer) = SecretQueue::new(secrets.clone(), EventTx::to(tx));
        (queue, secrets, tokio::spawn(writer), events)
    }

    fn answer(key: &SecretKey, secret: &str) -> Answered {
        Answered { key: key.clone(), secret: Secret::new(secret), target: None }
    }

    /// Whether the keyring, not this session's copy, holds `want` under `key` (`None`: nothing).
    fn keyring_holds(secrets: &Secrets, key: &SecretKey, want: Option<&str>) -> bool {
        secrets.forget_session(key);
        secrets.get(key).map(|s| s.expose().to_string()).as_deref() == want
    }

    /// A database password remembered at its question, then deleted right after: nothing is
    /// left. Remembered again and renamed right after: it is under the new name. The session's
    /// copies follow at once, the keyring in the same order.
    #[tokio::test(flavor = "current_thread")]
    async fn a_remembered_answer_takes_its_place_among_the_changes() {
        let (queue, secrets, writer, events) = slow_queue();
        let (key, other) = (SecretKey::database("c"), SecretKey::database("d"));
        queue.answered(answer(&key, "pw"), true);
        queue.change(SecretOp::Delete(key.clone()));
        assert!(secrets.get(&key).is_none(), "the session's copy goes at once");
        queue.answered(answer(&key, "pw2"), true);
        queue.change(SecretOp::Rename { from: key.clone(), to: other.clone() });
        assert!(secrets.get(&other).is_some_and(|s| s.expose() == "pw2"), "the session's copy is under the new name at once");
        queue.close();
        writer.await.unwrap();
        assert!(keyring_holds(&secrets, &key, None), "nothing under the old one");
        assert!(keyring_holds(&secrets, &other, Some("pw2")), "the keyring holds it under the new name");
        assert!(events.try_recv().is_err(), "no keyring failure");
    }

    /// A password answered without "Remember" is this session's at once, and the keyring's part
    /// of an earlier Remember of the same key, made later, does not take its place.
    #[tokio::test(flavor = "current_thread")]
    async fn an_answer_without_remember_is_not_overwritten_by_an_earlier_remember() {
        let (queue, secrets, writer, _events) = slow_queue();
        let key = SecretKey::database("c");
        queue.answered(answer(&key, "typo"), true);
        // The server refused it, and the user answered again, without "Remember".
        secrets.forget_session(&key);
        queue.answered(answer(&key, "right"), false);
        queue.close();
        writer.await.unwrap();
        assert!(secrets.get(&key).is_some_and(|s| s.expose() == "right"), "the session keeps the newer one");
    }

    /// An SSH secret held for a login follows a rename asked while the login runs, and is kept
    /// under the new name once the login worked; one held when its profile's secret is deleted
    /// is kept nowhere; one of a login that failed is dropped.
    #[tokio::test(flavor = "current_thread")]
    async fn a_held_secret_follows_the_changes_asked_during_its_login() {
        let (queue, secrets, writer, _events) = slow_queue();
        let (from, to) = (SecretKey::ssh_password("jump"), SecretKey::ssh_password("gateway"));
        queue.login_started("jump");
        queue.hold("jump", answer(&from, "pw"), true);
        queue.change(SecretOp::Rename { from: from.clone(), to: to.clone() });
        assert!(secrets.get(&to).is_none(), "nothing is kept before the login worked");
        queue.login_ended("jump", true);
        assert!(secrets.get(&to).is_some_and(|s| s.expose() == "pw"), "kept under the new name");

        let phrase = SecretKey::key_passphrase("bastion");
        queue.login_started("bastion");
        queue.hold("bastion", answer(&phrase, "phrase"), true);
        queue.change(SecretOp::Delete(phrase.clone()));
        queue.login_ended("bastion", true);
        assert!(secrets.get(&phrase).is_none(), "deleted while held: kept nowhere");

        let pw = SecretKey::ssh_password("web");
        queue.login_started("web");
        queue.hold("web", answer(&pw, "typo"), true);
        queue.login_ended("web", false);
        assert!(secrets.get(&pw).is_none(), "a login that failed keeps nothing");

        queue.close();
        writer.await.unwrap();
        assert!(keyring_holds(&secrets, &to, Some("pw")));
        assert!(keyring_holds(&secrets, &from, None));
        assert!(keyring_holds(&secrets, &phrase, None));
    }
}
