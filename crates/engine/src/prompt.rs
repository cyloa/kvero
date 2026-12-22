//! Questions for the user, asked from the core thread and answered by the UI.
//!
//! The SSH layer asks through its [`Prompter`] trait (host keys, passwords, passphrases); the
//! drivers ask for a database password the keyring does not have, and the SQL Server driver
//! whether it may go on with outdated TLS. Both become an
//! [`Event::Prompt`](crate::Event::Prompt) with an id, and the waiting connection attempt goes on
//! when the UI sends [`Command::Answer`](crate::Command::Answer) with that id. A prompt that is
//! never answered is cancelled when the engine stops.
//!
//! What the engine keeps of an answer, the question says ([`Keep`]), and it is kept the moment
//! the answer arrives, so that it takes its place among the changes of the kept secrets in the
//! order the user made them ([`SecretQueue`]): a database password under its connection, an SSH
//! profile's own password or passphrase with "Remember" under that profile, once its login
//! worked ([`HubPrompter`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kvero_core::config::DbAuth;
use kvero_core::secrets::{Secret, SecretKey};
use kvero_core::targets::{Place, Target};
use kvero_ssh::{HostKeyDecision, KeyboardInteractive, LoginTarget, PromptFuture, Prompter, UnknownHostKey};
use tokio::sync::oneshot;

use crate::runtime::{Event, EventTx};
use crate::secret_queue::{Answered, SecretQueue};

/// What the user is asked.
#[derive(Clone, Debug)]
pub enum PromptKind {
    /// An SSH host whose key is not in known_hosts: show the fingerprint and ask.
    HostKey(UnknownHostKey),
    /// The password of an SSH login; `target.profile` names the SSH profile that logs in.
    /// Answer with [`Answer::Secret`]. With `remember`, the engine keeps it in the keyring under
    /// that profile once the profile's login worked. `can_remember` says whether that is any
    /// use: only the password of a profile that logs in by password is looked up again. The
    /// question of such a profile says in its chain where the profile goes, and that a password
    /// kept for it was given for another place ([`ssh_place`]).
    SshPassword { target: LoginTarget, can_remember: bool },
    /// The passphrase of the key file `key`, for the SSH login `target`. Answer with
    /// [`Answer::Secret`]; `remember` and `can_remember` as for [`PromptKind::SshPassword`]:
    /// only the passphrase of the profile's own key file is looked up again, not that of a
    /// key file ssh_config names.
    KeyPassphrase { target: LoginTarget, key: PathBuf, can_remember: bool },
    /// One round of SSH keyboard-interactive. Answer with [`Answer::Secrets`], one per prompt.
    KeyboardInteractive(KeyboardInteractive),
    /// The database password of a connection, which the keyring does not hold (or held a wrong
    /// one, then `retry` is set). Answer with [`Answer::Secret`]; `remember` stores it in the
    /// keyring under the connection's id. `connection` is the id the answer is kept under:
    /// `None` for a connection test with a typed password, which keeps nothing. `place` is where
    /// the password goes, and that the one kept was given for another place, when it was.
    DatabasePassword { connection: Option<String>, name: String, user: String, retry: bool, place: Box<Place> },
    /// An Entra ID access token to paste for the connection (`auth = "entra-token"`). Answer
    /// with [`Answer::Secret`]; `remember` is ignored: the engine keeps the token in memory
    /// until it runs out (until the app closes when the token does not say), never in the
    /// keyring. `again` says that the token pasted before ran out or was refused. `connection`
    /// as for [`PromptKind::DatabasePassword`]. `place` is where the token goes, and that one
    /// pasted before, still good, was for another server.
    EntraToken { connection: Option<String>, name: String, again: bool, place: Box<Place> },
    /// A SQL Server refused the TLS handshake (`reason`, the error as it came), as one does that
    /// knows only TLS 1.0 or 1.1 or old ciphers: may the connection try again with those
    /// allowed (`tls_legacy`)? Answer with [`Answer::Allow`]. "Remember" is the UI's to keep, in
    /// the profile of `connection` (`None` for a connection test with a typed password, as for
    /// [`PromptKind::DatabasePassword`]); the engine keeps nothing of it. The certificate is
    /// checked as the profile's TLS mode says either way.
    LegacyTls {
        connection: Option<String>,
        name: String,
        /// The database host as the profile has it.
        host: String,
        reason: String,
    },
    /// May the script `script` run before connecting to the connection `name`
    /// (PLAN-CONNECT-SCRIPT section 7)? Asked before it runs for the first time for the
    /// connection, or for the SSH profile `profile` when it is that profile's, and again once
    /// its `run` list changed. Answer with [`Answer::Allow`] to run it; anything else does not,
    /// and the connect fails. `kept` says whether the engine records the answer: not for a
    /// connection test of a connection that is not saved yet, which asks each time. `scope` is
    /// set for a script the Azure view set above the connection ("the databases of shop-sql"):
    /// the answer is kept for all of them.
    RunScript {
        name: String,
        profile: Option<String>,
        scope: Option<String>,
        script: String,
        /// The program and its arguments, as a command line.
        command: String,
        kept: bool,
    },
    /// May the program that the setting `[azure] cli` names run as the Azure CLI? Asked before
    /// it runs for the first time, and again once the setting names another. Answer with
    /// [`Answer::Allow`] to run it, which the engine records; anything else does not, and what
    /// needed a token or the subscriptions fails.
    RunAzureCli {
        /// The program, its `~` expanded.
        program: String,
    },
    /// May the login of the connection `name` go to the server of `place`: a SQL Server Windows
    /// login (`auth`) that has not gone there before, or the Entra ID token of an `entra-cli`
    /// login, to a host that is not one of Azure SQL's own? Answer with [`Answer::Allow`] to go
    /// on; anything else does not, and the connect fails. `kept` says whether the engine records
    /// the answer, as for [`PromptKind::RunScript`].
    HandOver { name: String, auth: DbAuth, place: Box<Place>, kept: bool },
}

/// The user's answer to a [`PromptKind`].
#[derive(Clone, Debug)]
pub enum Answer {
    HostKey(HostKeyDecision),
    Secret {
        secret: Secret,
        remember: bool,
    },
    Secrets(Vec<Secret>),
    /// Go on as [`PromptKind::LegacyTls`], [`PromptKind::RunScript`], [`PromptKind::RunAzureCli`]
    /// or [`PromptKind::HandOver`] asks; `remember` asks the UI to save outdated TLS in the
    /// profile (the engine records the other answers itself).
    Allow {
        remember: bool,
    },
    /// The user closed the dialog: the connection attempt stops.
    Cancel,
}

/// Where the login of a [`PromptKind::SshPassword`] goes as the SSH profile names it, and that
/// a password kept for the profile was given for another place. `None` for a login whose
/// password the engine keeps nothing of.
pub fn ssh_place(target: &LoginTarget) -> Option<Place> {
    target.chain.note.as_deref().and_then(Place::from_note)
}

/// What the engine keeps of the answer to a question. The target is where the login goes that
/// asked: the secret is used again only there.
enum Keep {
    Nothing,
    /// A database password, under its connection: for the session, and with "Remember" in the
    /// keyring too. A connection test's question names no connection, and keeps nothing.
    Password(SecretKey, Option<Target>),
    /// The SSH profile's own password or passphrase, which the engine hands back the next time:
    /// with "Remember", held until the login of `profile` ended, and kept if it worked.
    AfterLogin {
        profile: String,
        key: SecretKey,
        target: Option<Target>,
    },
}

impl Keep {
    fn of(kind: &PromptKind) -> Keep {
        match kind {
            PromptKind::DatabasePassword { connection: Some(connection), place, .. } => {
                Keep::Password(SecretKey::database(connection), Some(place.target.clone()))
            }
            PromptKind::SshPassword { target, can_remember: true } => {
                Keep::AfterLogin { profile: target.profile.clone(), key: SecretKey::ssh_password(&target.profile), target: ssh_place(target).map(|p| p.target) }
            }
            PromptKind::KeyPassphrase { target, can_remember: true, .. } => {
                Keep::AfterLogin { profile: target.profile.clone(), key: SecretKey::key_passphrase(&target.profile), target: None }
            }
            _ => Keep::Nothing,
        }
    }

    /// Keeps what `answer` gives. The login that asked gets the answer itself; what is kept is
    /// a clone.
    fn take(self, secrets: &SecretQueue, answer: &Answer) {
        let Answer::Secret { secret, remember } = answer else { return };
        match self {
            Keep::Nothing => {}
            Keep::Password(key, target) => secrets.answered(Answered { key, secret: secret.clone(), target }, *remember),
            Keep::AfterLogin { profile, key, target } => secrets.hold(&profile, Answered { key, secret: secret.clone(), target }, *remember),
        }
    }
}

/// The questions not answered yet, by their id: who waits for the answer, and what the engine
/// keeps of it.
type Pending = HashMap<u64, (oneshot::Sender<Answer>, Keep)>;

/// The open questions and the way to the UI. Clones share the questions.
#[derive(Clone)]
pub(crate) struct PromptHub {
    next: Arc<AtomicU64>,
    pending: Arc<Mutex<Pending>>,
    events: EventTx,
    secrets: Arc<SecretQueue>,
    /// The MCP client whose request the questions asked here come from, for the UI to say.
    client: Option<String>,
}

impl PromptHub {
    pub fn new(events: EventTx, secrets: Arc<SecretQueue>) -> PromptHub {
        PromptHub { next: Arc::new(AtomicU64::new(1)), pending: Arc::default(), events, secrets, client: None }
    }

    /// The same hub, for a connect that a request of the MCP client `client` opens: every
    /// question asked through it says so ([`Event::ClientPrompt`]).
    pub fn for_client(&self, client: &str) -> PromptHub {
        PromptHub { client: Some(client.to_string()), ..self.clone() }
    }

    /// Asks the UI and waits for the answer; [`Answer::Cancel`] when the engine stops first.
    pub async fn ask(&self, kind: PromptKind) -> Answer {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, (tx, Keep::of(&kind)));
        self.events.send(match self.client.clone() {
            None => Event::Prompt { prompt: id, kind },
            Some(client) => Event::ClientPrompt { client, prompt: id, kind },
        });
        rx.await.unwrap_or(Answer::Cancel)
    }

    /// Delivers the UI's answer; an unknown id (already answered, or cancelled) is ignored. What
    /// the question keeps of it is kept now, before the login that asked goes on, so a change of
    /// the kept secrets the window sends after the answer comes after it.
    pub fn answer(&self, id: u64, answer: Answer) {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        if let Some((tx, keep)) = pending {
            keep.take(&self.secrets, &answer);
            let _ = tx.send(answer);
        }
    }

    /// Cancels every open question, at shutdown.
    pub fn cancel_all(&self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// The SSH layer's view of the hub. A password or passphrase answered with "Remember" is held
/// while its profile logs in ([`Keep::AfterLogin`]), and kept once the server let that profile
/// in. One refused, or typed for a login that failed, is dropped, so a mistyped one is never
/// tried on every connect. Each hop of a jump chain logs in on its own, so each keeps what
/// worked for it.
pub(crate) struct HubPrompter {
    hub: Arc<PromptHub>,
    secrets: Arc<SecretQueue>,
}

impl HubPrompter {
    pub fn new(hub: Arc<PromptHub>, secrets: Arc<SecretQueue>) -> HubPrompter {
        HubPrompter { hub, secrets }
    }

    /// Asks for a secret of a login. The SSH layer gets the answer itself; what the question
    /// keeps of it is a clone.
    async fn ask_secret(&self, kind: PromptKind) -> Option<Secret> {
        let Answer::Secret { secret, .. } = self.hub.ask(kind).await else { return None };
        Some(secret)
    }
}

impl Prompter for HubPrompter {
    fn unknown_host_key<'a>(&'a self, key: &'a UnknownHostKey) -> PromptFuture<'a, HostKeyDecision> {
        Box::pin(async move {
            match self.hub.ask(PromptKind::HostKey(key.clone())).await {
                Answer::HostKey(d) => d,
                _ => HostKeyDecision::Reject,
            }
        })
    }

    fn password<'a>(&'a self, target: &'a LoginTarget, own: bool) -> PromptFuture<'a, Option<Secret>> {
        Box::pin(async move { self.ask_secret(PromptKind::SshPassword { target: target.clone(), can_remember: own }).await })
    }

    fn key_passphrase<'a>(&'a self, target: &'a LoginTarget, key_file: &'a Path, own: bool) -> PromptFuture<'a, Option<Secret>> {
        Box::pin(async move {
            let kind = PromptKind::KeyPassphrase { target: target.clone(), key: key_file.to_path_buf(), can_remember: own };
            self.ask_secret(kind).await
        })
    }

    fn keyboard_interactive<'a>(&'a self, round: &'a KeyboardInteractive) -> PromptFuture<'a, Option<Vec<Secret>>> {
        Box::pin(async move {
            match self.hub.ask(PromptKind::KeyboardInteractive(round.clone())).await {
                Answer::Secrets(v) => Some(v),
                // A single answer for a single prompt is fine too.
                Answer::Secret { secret, .. } if round.prompts.len() == 1 => Some(vec![secret]),
                _ => None,
            }
        })
    }

    fn login_started(&self, target: &LoginTarget) {
        self.secrets.login_started(&target.profile);
    }

    fn login_ended<'a>(&'a self, target: &'a LoginTarget, ok: bool) -> PromptFuture<'a, ()> {
        self.secrets.login_ended(&target.profile, ok);
        Box::pin(async {})
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kvero_core::secrets::Secrets;

    use super::*;

    fn target() -> LoginTarget {
        LoginTarget { profile: "jump".into(), user: "tester".into(), host: "jump.example".into(), port: 22, chain: Default::default() }
    }

    /// A prompter over a hub of its own, with the hub to answer through, the secrets it keeps
    /// and the events it sends. The secrets have no keyring, and the session's part of every
    /// change holds at once, so the queue's writer is not needed.
    fn prompter() -> (HubPrompter, Arc<PromptHub>, Arc<Secrets>, mpsc::Receiver<Event>) {
        let (tx, events) = mpsc::channel();
        let secrets = Arc::new(Secrets::session_only("tests"));
        let (queue, _writer) = SecretQueue::new(secrets.clone(), EventTx::to(tx.clone()));
        let hub = Arc::new(PromptHub::new(EventTx::to(tx), queue.clone()));
        (HubPrompter::new(hub.clone(), queue), hub, secrets, events)
    }

    fn database_question(connection: &str) -> PromptKind {
        let connection = (!connection.is_empty()).then(|| connection.to_string());
        PromptKind::DatabasePassword { connection, name: "Shop".into(), user: "u".into(), retry: false, place: Box::default() }
    }

    /// An answer is kept as its question says the moment it arrives, before the login that
    /// asked goes on: a database password under its connection. A connection test's question
    /// names none and keeps nothing, and an SSH password that is not the profile's own is not
    /// kept, though answered with "Remember".
    #[tokio::test(flavor = "current_thread")]
    async fn an_answer_is_kept_as_its_question_says_when_it_arrives() {
        let (p, hub, secrets, events) = prompter();
        let key = SecretKey::database("c");
        let kept_on_arrival = async {
            loop {
                if let Ok(Event::Prompt { prompt, .. }) = events.try_recv() {
                    hub.answer(prompt, Answer::Secret { secret: Secret::new("pw"), remember: false });
                    return secrets.get(&key).is_some_and(|s| s.expose() == "pw");
                }
                tokio::task::yield_now().await;
            }
        };
        let (got, kept) = tokio::join!(hub.ask(database_question("c")), kept_on_arrival);
        assert!(matches!(got, Answer::Secret { .. }));
        assert!(kept, "kept before the login went on");

        let answer = Answer::Secret { secret: Secret::new("typed"), remember: true };
        let got = answered(&hub, &events, Box::pin(hub.ask(database_question(""))), answer).await;
        assert!(matches!(got, Answer::Secret { .. }));
        assert!(secrets.get(&SecretKey::database("")).is_none(), "a connection test's answer is not kept");

        let t = target();
        p.login_started(&t);
        let answer = Answer::Secret { secret: Secret::new("other"), remember: true };
        assert!(answered(&hub, &events, p.password(&t, false), answer).await.is_some());
        p.login_ended(&t, true).await;
        assert!(secrets.get(&SecretKey::ssh_password("jump")).is_none(), "not the profile's own: not kept");
    }

    /// What `ask` gives once the question it raises is answered with `answer`, as the UI would.
    async fn answered<T>(hub: &PromptHub, events: &mpsc::Receiver<Event>, ask: PromptFuture<'_, T>, answer: Answer) -> T {
        let answer_it = async {
            loop {
                if let Ok(Event::Prompt { prompt, .. }) = events.try_recv() {
                    hub.answer(prompt, answer);
                    return;
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::join!(ask, answer_it).0
    }

    /// Q13: the SSH layer gets the very secret the user answered with, moved, not one rebuilt
    /// from its text as when core and the SSH layer had a type each, which left a copy behind.
    /// Only the one "Remember" keeps is a clone, and the store gets that one.
    #[tokio::test(flavor = "current_thread")]
    async fn an_answered_secret_reaches_the_ssh_layer_itself() {
        let (p, hub, secrets, events) = prompter();
        let t = target();

        let typed = Secret::new("typed password");
        let at = typed.expose().as_ptr();
        p.login_started(&t);
        let got = answered(&hub, &events, p.password(&t, true), Answer::Secret { secret: typed, remember: true }).await.unwrap();
        assert!(got.expose() == "typed password", "the secret answered");
        assert_eq!(got.expose().as_ptr(), at, "moved, not copied");
        p.login_ended(&t, true).await;
        let kept = secrets.get(&SecretKey::ssh_password("jump")).expect("remembered");
        assert!(kept.expose() == "typed password", "the secret answered is kept");
        assert_ne!(kept.expose().as_ptr(), at, "the store keeps a clone of its own");

        let typed = Secret::new("typed passphrase");
        let at = typed.expose().as_ptr();
        let ask = p.key_passphrase(&t, Path::new("/keys/id_ed25519"), false);
        let got = answered(&hub, &events, ask, Answer::Secret { secret: typed, remember: false }).await.unwrap();
        assert_eq!(got.expose().as_ptr(), at, "moved, not copied");

        let round = KeyboardInteractive {
            target: t.clone(),
            name: String::new(),
            instructions: String::new(),
            prompts: vec![("Code: ".into(), true), ("Password: ".into(), false)],
        };
        let typed = vec![Secret::new("123"), Secret::new("pw")];
        let at: Vec<_> = typed.iter().map(|s| s.expose().as_ptr()).collect();
        let got = answered(&hub, &events, p.keyboard_interactive(&round), Answer::Secrets(typed)).await.unwrap();
        assert_eq!(got.iter().map(|s| s.expose().as_ptr()).collect::<Vec<_>>(), at, "moved, not copied");

        let round = KeyboardInteractive { prompts: vec![("Password: ".into(), false)], ..round };
        let typed = Secret::new("pw");
        let at = typed.expose().as_ptr();
        let answer = Answer::Secret { secret: typed, remember: false };
        let got = answered(&hub, &events, p.keyboard_interactive(&round), answer).await.unwrap();
        assert_eq!(got.iter().map(|s| s.expose().as_ptr()).collect::<Vec<_>>(), [at], "moved, not copied");
    }

    /// Q13: core's and the SSH layer's `Secret` are one type, so a stored secret goes into an
    /// SSH profile by being moved (this compiles only so), and the types that carry one across
    /// the crates print none.
    #[test]
    fn one_secret_type_crosses_the_crates_unprinted() {
        let stored: kvero_core::secrets::Secret = Secret::new("hunter2");
        let at = stored.expose().as_ptr();
        let for_ssh: kvero_ssh::Secret = stored;
        assert_eq!(for_ssh.expose().as_ptr(), at);

        let password = kvero_ssh::SshAuth::Password { password: Some(for_ssh) };
        let mut profile = kvero_ssh::SshProfile::new("jump", "jump.example", password);
        let key = kvero_ssh::SshAuth::KeyFile { path: "/keys/id_ed25519".into(), passphrase: Some(Secret::new("hunter2")) };
        profile.jump = Some(Box::new(kvero_ssh::SshProfile::new("inner", "inner.example", key)));
        let test = crate::Command::Test {
            test: 1,
            connection: Box::new(crate::local_connection()),
            ssh: Vec::new(),
            scripts: Vec::new(),
            password: Some(Secret::new("hunter2")),
        };
        let answers = [Answer::Secret { secret: Secret::new("hunter2"), remember: true }, Answer::Secrets(vec![Secret::new("hunter2")])];
        for shown in [format!("{profile:?}"), format!("{test:?}"), format!("{answers:?}"), format!("{answers:#?}")] {
            assert!(!shown.contains("hunter2"), "{shown}");
            assert!(shown.contains("Secret(***)"), "{shown}");
        }
    }
}
