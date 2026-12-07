//! Logging in once the host key is trusted: what the hop's [`SshAuth`] asks for, or what `ssh`
//! would try (the agent, key files, keyboard-interactive, a password), until the server lets
//! the user in or nothing is left. What was tried is a typed log of [`Attempt`]s: the error
//! text lists it, and it tells what was used already. Each method reports an [`Outcome`], and
//! a secret it needs comes through one policy, [`Remembered`].

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh::client::{AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::PublicKey;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::{MethodKind, MethodSet};

use super::describe;
use super::host_key::Client;
use crate::profile::{Hop, SshAuth, SshEnv};
use crate::prompt::{KeyboardInteractive, Prompter};
use crate::{Secret, SshError};

/// Why a login failed when the stored password was refused and the question for another one
/// was cancelled.
pub(super) const STORED_PASSWORD_REFUSED: &str = "the server refused the remembered password";

/// How many partial successes in a row a login follows before giving up on the server.
const MAX_AUTH_STEPS: usize = 8;

/// One thing a login tried. Its text is what the error lists under "Tried".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Attempt {
    /// The agent's keys, `keys` of them, offered one after the other.
    Agent {
        keys: usize,
    },
    /// The agent could not be asked for its keys, for the reason given ("no SSH_AUTH_SOCK").
    AgentUnavailable {
        why: String,
    },
    /// A key file, offered or passed over.
    Key {
        path: PathBuf,
        state: KeyState,
    },
    /// A password, the remembered one or one asked for.
    Password {
        remembered: bool,
    },
    /// A password was to be given, but the server takes one in no way.
    PasswordNotOffered,
    KeyboardInteractive,
}

/// How far a key file got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyState {
    /// Read, or its public half known, and so offered, as far as the server takes keys.
    Offered,
    /// Not offered: it could not be read or decrypted, or its passphrase was not given.
    PassedOver,
}

impl fmt::Display for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Attempt::Agent { keys } => {
                let s = if *keys == 1 { "" } else { "s" };
                write!(f, "publickey from the agent ({keys} key{s})")
            }
            Attempt::AgentUnavailable { why } => write!(f, "agent ({why})"),
            Attempt::Key { path, state: KeyState::Offered } => {
                write!(f, "publickey {}", path.display())
            }
            Attempt::Key { path, state: KeyState::PassedOver } => {
                write!(f, "key file {}", path.display())
            }
            Attempt::Password { remembered: true } => f.write_str("remembered password"),
            Attempt::Password { remembered: false } => f.write_str("password"),
            Attempt::PasswordNotOffered => f.write_str("password (not offered by the server)"),
            Attempt::KeyboardInteractive => f.write_str("keyboard-interactive"),
        }
    }
}

/// An attempt in the log, and whether the server took it but wanted another method as well.
struct Tried {
    attempt: Attempt,
    more_required: bool,
}

impl fmt::Display for Tried {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.attempt.fmt(f)?;
        if self.more_required {
            f.write_str(" (accepted, more required)")?;
        }
        Ok(())
    }
}

/// A key file a login passed over while it tried keys in turn, and why: for the error text
/// when nothing else works either.
#[derive(Debug)]
enum Skipped {
    /// It could not be used, for the reason given, which names the file and holds no secret.
    Unusable(String),
    /// The question for its passphrase was cancelled.
    NoPassphrase(PathBuf),
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Skipped::Unusable(why) => f.write_str(why),
            Skipped::NoPassphrase(path) => write!(f, "key file {}: its passphrase was not given", path.display()),
        }
    }
}

/// How one method of logging in went.
#[derive(Debug)]
pub(super) enum Outcome {
    Success,
    /// The server took the method but wants another one as well (`AuthenticationMethods
    /// publickey,password` on the server, for example).
    Partial,
    /// The server did not take it, or does not take the method at all.
    Failed,
    /// It could not be used, for the reason given (a key file that cannot be read, a
    /// remembered secret refused and the question for another one cancelled). The text holds
    /// no secret.
    Unusable(String),
    /// The user cancelled the question for what is named ("password", "key passphrase").
    Cancelled(&'static str),
}

/// The policy for a secret a login step needs, a password or a key's passphrase: the
/// remembered one first, without a question; when there is none, or it was refused (changed
/// since, or mistyped when it was remembered), one asked for, once. A remembered secret that
/// stopped working so costs one question instead of failing every connect, and cancelling that
/// question reports what went wrong: the remembered one was refused. Every step takes its
/// secrets through [`Remembered::next`], keyboard-interactive's password prompt as well, so
/// this is the one place the policy is decided.
pub(super) struct Remembered {
    held: Held,
}

/// How far a [`Remembered`] has got.
enum Held {
    /// The remembered secret, not handed out yet.
    Stored(Secret),
    /// Nothing was remembered, and nothing was asked yet.
    Nothing,
    /// The remembered secret was handed out, and nothing was asked yet: a question now
    /// follows its refusal.
    HandedOut,
    /// The one question was asked.
    Asked,
}

/// What [`Remembered::next`] hands out: a secret, or the answers to the question that asks for
/// it (`T`: one secret, or a keyboard-interactive round's answers).
pub(super) enum Next<T = Secret> {
    /// The remembered secret, without a question.
    Remembered(Secret),
    /// What the user answered.
    Asked(T),
    /// The question was cancelled and no remembered secret was tried: the user cancelled.
    Cancelled,
    /// The question that followed a refused remembered secret was cancelled: the refusal is
    /// why the step failed.
    Refused,
    /// The secrets to try have been tried.
    Done,
}

impl Remembered {
    pub(super) fn new(stored: Option<Secret>) -> Remembered {
        Remembered { held: stored.map_or(Held::Nothing, Held::Stored) }
    }

    /// The remembered secret without a question, the first time only, for a step that may turn
    /// out to need none (a key file that is not encrypted after all). A question that
    /// [`Remembered::next`] asks after it follows its refusal.
    pub(super) fn remembered(&mut self) -> Option<Secret> {
        match std::mem::replace(&mut self.held, Held::Nothing) {
            Held::Stored(secret) => {
                self.held = Held::HandedOut;
                Some(secret)
            }
            other => {
                self.held = other;
                None
            }
        }
    }

    /// The secret to try next: the remembered one, then what the user answers to `ask`, once.
    pub(super) async fn next<T, F>(&mut self, ask: impl FnOnce() -> F) -> Next<T>
    where
        F: Future<Output = Option<T>>,
    {
        let after_refusal = match std::mem::replace(&mut self.held, Held::Asked) {
            Held::Stored(secret) => {
                self.held = Held::HandedOut;
                return Next::Remembered(secret);
            }
            Held::Asked => return Next::Done,
            Held::Nothing => false,
            Held::HandedOut => true,
        };
        match ask().await {
            Some(answer) => Next::Asked(answer),
            None if after_refusal => Next::Refused,
            None => Next::Cancelled,
        }
    }
}

/// State of one login: who logs in, what the server takes, and what was tried.
pub(super) struct Login<'a> {
    pub(super) handle: &'a mut Handle<Client>,
    pub(super) prompter: &'a Arc<dyn Prompter>,
    pub(super) hop: &'a Hop,
    env: &'a SshEnv,
    /// What the server accepts now; after a partial success, what it still wants.
    methods: MethodSet,
    /// What was tried, in order: for the error text, and so that what follows a partial
    /// success offers each key, and asks each question, once.
    log: Vec<Tried>,
    /// The keys passed over (unreadable, passphrase not given), for the error text when
    /// nothing else works either.
    skipped: Vec<Skipped>,
}

/// Logs in on `handle` as the hop says.
pub(super) async fn authenticate(handle: &mut Handle<Client>, env: &SshEnv, prompter: &Arc<dyn Prompter>, hop: &Hop) -> Result<(), SshError> {
    let methods = match handle.authenticate_none(hop.user.clone()).await.map_err(|e| SshError::session(&hop.label, describe(&e)))? {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure { remaining_methods, .. } => remaining_methods,
    };
    let mut login = Login { handle, prompter, hop, env, methods, log: Vec::new(), skipped: Vec::new() };
    let mut outcome = match &hop.auth {
        SshAuth::Agent => login.agent(env.agent_socket.as_deref()).await?,
        SshAuth::KeyFile { path, passphrase } => login.key_file(path, passphrase.clone()).await?,
        SshAuth::Password { password } => login.password(password.clone()).await?,
        SshAuth::Default => match login.public_keys().await? {
            Outcome::Failed => login.interactive().await?,
            other => other,
        },
    };
    if let Outcome::Partial = outcome {
        outcome = login.after_partial().await?;
    }
    match outcome {
        Outcome::Success => Ok(()),
        Outcome::Partial | Outcome::Failed => {
            let detail = (!login.skipped.is_empty()).then(|| login.skipped.iter().map(Skipped::to_string).collect::<Vec<_>>().join("; "));
            Err(login.failure(detail))
        }
        Outcome::Unusable(why) => Err(login.failure(Some(why))),
        Outcome::Cancelled(what) => Err(SshError::Cancelled { ssh_host: hop.label.clone(), what: what.to_owned() }),
    }
}

fn method_names(m: &MethodSet) -> Vec<String> {
    m.iter().map(|k| <&str>::from(k).to_owned()).collect()
}

impl<'a> Login<'a> {
    /// What `ssh` does after a partial success: the methods the server still wants, in
    /// `ssh`'s order (publickey, keyboard-interactive, password), with the keys not offered
    /// yet and through the prompter, until the server is satisfied or nothing is left.
    async fn after_partial(&mut self) -> Result<Outcome, SshError> {
        for _ in 0..MAX_AUTH_STEPS {
            let out = match self.public_keys().await? {
                Outcome::Failed => self.interactive().await?,
                other => other,
            };
            if !matches!(out, Outcome::Partial) {
                return Ok(out);
            }
        }
        Ok(Outcome::Failed)
    }

    /// The agent's keys and the hop's key files (ssh_config's `IdentityFile`, else `ssh`'s
    /// default files), each once. A key that cannot be used (unreadable, or its passphrase
    /// question cancelled) is noted and the next one tried, as `ssh` does.
    async fn public_keys(&mut self) -> Result<Outcome, SshError> {
        if !self.offers(MethodKind::PublicKey) {
            return Ok(Outcome::Failed);
        }
        let agent_used = self.has_tried(|a| matches!(a, Attempt::Agent { .. } | Attempt::AgentUnavailable { .. }));
        if !agent_used && self.env.agent_socket.is_some() {
            let out = self.agent(self.env.agent_socket.as_deref()).await?;
            if !matches!(out, Outcome::Failed) {
                return Ok(out);
            }
        }
        let hop = self.hop;
        for key in &hop.identity_files {
            let used = self.has_tried(|a| matches!(a, Attempt::Key { path, .. } if path == key));
            if used || !key.is_file() {
                continue;
            }
            if !self.offers(MethodKind::PublicKey) {
                break;
            }
            match self.key_file(key, None).await? {
                Outcome::Failed => {}
                Outcome::Unusable(why) => self.skipped.push(Skipped::Unusable(why)),
                Outcome::Cancelled(_) => self.skipped.push(Skipped::NoPassphrase(key.clone())),
                out => return Ok(out),
            }
        }
        Ok(Outcome::Failed)
    }

    /// Keyboard-interactive, then a password, both asked for, each once and only when the
    /// server takes it.
    async fn interactive(&mut self) -> Result<Outcome, SshError> {
        if !self.has_tried(|a| *a == Attempt::KeyboardInteractive) && self.offers(MethodKind::KeyboardInteractive) {
            let out = self.keyboard_interactive(Remembered::new(None)).await?;
            if !matches!(out, Outcome::Failed) {
                return Ok(out);
            }
        }
        if !self.has_tried(|a| matches!(a, Attempt::Password { .. })) && self.offers(MethodKind::Password) {
            return self.send_passwords(Remembered::new(None)).await;
        }
        Ok(Outcome::Failed)
    }

    fn failure(&self, detail: Option<String>) -> SshError {
        SshError::Auth {
            ssh_host: self.hop.label.clone(),
            tried: self.log.iter().map(Tried::to_string).collect(),
            server_methods: method_names(&self.methods),
            detail,
        }
    }

    pub(super) fn session_err(&self, e: russh::Error) -> SshError {
        SshError::session(&self.hop.label, describe(&e))
    }

    /// Adds `attempt` to the log.
    pub(super) fn note(&mut self, attempt: Attempt) {
        self.log.push(Tried { attempt, more_required: false });
    }

    /// Whether the log holds an attempt `is` picks.
    fn has_tried(&self, is: impl Fn(&Attempt) -> bool) -> bool {
        self.log.iter().any(|t| is(&t.attempt))
    }

    pub(super) fn offers(&self, m: MethodKind) -> bool {
        self.methods.contains(&m)
    }

    pub(super) fn result(&mut self, r: AuthResult) -> Outcome {
        match r {
            AuthResult::Success => Outcome::Success,
            AuthResult::Failure { remaining_methods, partial_success } => self.failed(remaining_methods, partial_success),
        }
    }

    /// A failure answer: what the server takes from now on, and whether it took the method
    /// just tried (a partial success, which the log then says of that attempt).
    fn failed(&mut self, remaining: MethodSet, partial_success: bool) -> Outcome {
        if remaining.is_empty() {
            return Outcome::Failed;
        }
        self.methods = remaining;
        if !partial_success {
            return Outcome::Failed;
        }
        if let Some(last) = self.log.last_mut() {
            last.more_required = true;
        }
        Outcome::Partial
    }

    pub(super) async fn rsa_hash(&self, key_is_rsa: bool) -> Option<russh::keys::HashAlg> {
        if !key_is_rsa {
            return None;
        }
        self.handle.best_supported_rsa_hash().await.ok().flatten().flatten()
    }

    async fn agent(&mut self, socket: Option<&Path>) -> Result<Outcome, SshError> {
        let Some(socket) = socket else {
            self.note(Attempt::AgentUnavailable { why: "no SSH_AUTH_SOCK".to_owned() });
            return Ok(Outcome::Failed);
        };
        let mut agent = match connect_agent(socket).await {
            Ok(a) => a,
            Err(why) => {
                self.note(Attempt::AgentUnavailable { why });
                return Ok(Outcome::Failed);
            }
        };
        if let Some(binding) = self.handle.agent_session_binding() {
            let _ = agent.bind_session(binding, false).await;
        }
        let ids = match agent.request_identities().await {
            Ok(ids) => ids,
            Err(e) => {
                self.note(Attempt::AgentUnavailable { why: format!("cannot list keys: {e}") });
                return Ok(Outcome::Failed);
            }
        };
        let keys: Vec<PublicKey> = ids
            .into_iter()
            .filter_map(|id| match id {
                AgentIdentity::PublicKey { key, .. } => Some(key),
                AgentIdentity::Certificate { .. } => None,
            })
            .collect();
        self.note(Attempt::Agent { keys: keys.len() });
        if !self.offers(MethodKind::PublicKey) {
            return Ok(Outcome::Failed);
        }
        for key in keys {
            let hash = self.rsa_hash(key.algorithm().is_rsa()).await;
            match self.handle.authenticate_publickey_with(self.hop.user.clone(), key, hash, &mut agent).await {
                Ok(r) => match self.result(r) {
                    Outcome::Failed => {}
                    out => return Ok(out),
                },
                // The agent refused to sign with this key; the next one may work.
                Err(_) if !self.handle.is_closed() => {}
                Err(e) => {
                    return Err(SshError::session(&self.hop.label, format!("lost during agent authentication: {e}")));
                }
            }
        }
        Ok(Outcome::Failed)
    }

    /// Whether a password asked for is the profile's own: it logs in with
    /// [`SshAuth::Password`], so the caller can hand the password back the next time.
    fn own_password(&self) -> bool {
        matches!(self.hop.auth, SshAuth::Password { .. })
    }

    /// Logs in with `given` (a stored password) or one asked for, by the password method or,
    /// on a server that takes passwords only that way, keyboard-interactive. Which password
    /// is tried, and when one is asked for, is the [`Remembered`] policy.
    async fn password(&mut self, given: Option<Secret>) -> Result<Outcome, SshError> {
        let secret = Remembered::new(given);
        if self.offers(MethodKind::Password) {
            return self.send_passwords(secret).await;
        }
        if self.offers(MethodKind::KeyboardInteractive) {
            return self.keyboard_interactive(secret).await;
        }
        self.note(Attempt::PasswordNotOffered);
        Ok(Outcome::Failed)
    }

    /// The password method with the passwords `secret` hands out, until the server takes one.
    async fn send_passwords(&mut self, mut secret: Remembered) -> Result<Outcome, SshError> {
        let prompter = self.prompter;
        let target = self.hop.target();
        let own = self.own_password();
        loop {
            let (pw, remembered) = match secret.next(|| prompter.password(&target, own)).await {
                Next::Remembered(pw) => (pw, true),
                Next::Asked(pw) => (pw, false),
                Next::Cancelled => return Ok(Outcome::Cancelled("password")),
                Next::Refused => {
                    return Ok(Outcome::Unusable(STORED_PASSWORD_REFUSED.to_owned()));
                }
                Next::Done => return Ok(Outcome::Failed),
            };
            let out = self.send_password(pw, remembered).await?;
            if !matches!(out, Outcome::Failed) || !self.offers(MethodKind::Password) {
                return Ok(out);
            }
        }
    }

    async fn send_password(&mut self, pw: Secret, remembered: bool) -> Result<Outcome, SshError> {
        self.note(Attempt::Password { remembered });
        let r = self.handle.authenticate_password(self.hop.user.clone(), pw.expose()).await.map_err(|e| self.session_err(e))?;
        Ok(self.result(r))
    }

    /// Keyboard-interactive. A lone hidden "Password:" prompt gets what the [`Remembered`]
    /// policy of `secret` hands out: the remembered password, else the prompt asked, once.
    /// Every other prompt is asked. When the server refuses the remembered password there, the
    /// exchange starts once more, so that the prompt is asked this time, as the password method
    /// asks after a refused one.
    async fn keyboard_interactive(&mut self, mut secret: Remembered) -> Result<Outcome, SshError> {
        loop {
            let (out, gave_remembered) = self.kbd_exchange(&mut secret).await?;
            let refused = matches!(out, Outcome::Failed) && gave_remembered;
            if !refused || !self.offers(MethodKind::KeyboardInteractive) {
                return Ok(out);
            }
        }
    }

    /// One keyboard-interactive exchange, from its start to the server's verdict, with the
    /// password prompt answered from `secret`; and whether the last answer there was the
    /// remembered password.
    async fn kbd_exchange(&mut self, secret: &mut Remembered) -> Result<(Outcome, bool), SshError> {
        const KBD: &str = "keyboard-interactive login";
        self.note(Attempt::KeyboardInteractive);
        let prompter = self.prompter;
        let mut gave_remembered = false;
        let user = self.hop.user.clone();
        let mut resp = self.handle.authenticate_keyboard_interactive_start(user, None).await.map_err(|e| self.session_err(e))?;
        // A server that keeps asking forever is cut off.
        for _ in 0..16 {
            match resp {
                KeyboardInteractiveAuthResponse::Success => return Ok((Outcome::Success, gave_remembered)),
                KeyboardInteractiveAuthResponse::Failure { remaining_methods, partial_success } => {
                    return Ok((self.failed(remaining_methods, partial_success), gave_remembered));
                }
                KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                    let lone_password = prompts.len() == 1 && !prompts[0].echo && prompts[0].prompt.to_ascii_lowercase().contains("password");
                    let round = KeyboardInteractive {
                        target: self.hop.target(),
                        name,
                        instructions,
                        prompts: prompts.iter().map(|p| (p.prompt.clone(), p.echo)).collect(),
                    };
                    let answers: Vec<Secret> = if prompts.is_empty() {
                        Vec::new()
                    } else if lone_password {
                        match secret.next(|| prompter.keyboard_interactive(&round)).await {
                            Next::Remembered(password) => {
                                gave_remembered = true;
                                vec![password]
                            }
                            Next::Asked(answers) => {
                                gave_remembered = false;
                                answers
                            }
                            Next::Cancelled => return Ok((Outcome::Cancelled(KBD), false)),
                            Next::Refused => {
                                return Ok((Outcome::Unusable(STORED_PASSWORD_REFUSED.to_owned()), false));
                            }
                            // The server asks for the password again in the same exchange,
                            // after the one answer: the user is not asked twice.
                            Next::Done => return Ok((Outcome::Failed, false)),
                        }
                    } else {
                        match prompter.keyboard_interactive(&round).await {
                            Some(a) => a,
                            None => return Ok((Outcome::Cancelled(KBD), false)),
                        }
                    };
                    if answers.len() != prompts.len() {
                        let why = "the prompter gave a wrong number of answers".to_owned();
                        return Ok((Outcome::Unusable(why), false));
                    }
                    let answers = answers.iter().map(|a| a.expose().to_owned()).collect();
                    resp = self.handle.authenticate_keyboard_interactive_respond(answers).await.map_err(|e| self.session_err(e))?;
                }
            }
        }
        Ok((Outcome::Failed, gave_remembered))
    }
}

/// An agent client, as each system reaches the agent.
type Agent = AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>;

/// The agent at `socket`, a Unix socket.
#[cfg(unix)]
async fn connect_agent(socket: &Path) -> Result<Agent, String> {
    AgentClient::connect_uds(socket).await.map(AgentClient::dynamic).map_err(|e| format!("cannot reach {}: {e}", socket.display()))
}

/// The agent at `socket`, a named pipe: the OpenSSH agent service's own
/// (`\\.\pipe\openssh-ssh-agent`) or the one `SSH_AUTH_SOCK` names. When no agent answers
/// there, PuTTY's Pageant is asked, if it runs: it is where many Windows users keep their
/// keys, and it serves no pipe of OpenSSH's unless told to. Pageant is never asked when there
/// is no `socket` at all (`SSH_AUTH_SOCK` set but empty), which is how a test or a user says
/// "no agent".
#[cfg(windows)]
async fn connect_agent(socket: &Path) -> Result<Agent, String> {
    let pipe = match AgentClient::connect_named_pipe(socket).await {
        Ok(a) => return Ok(a.dynamic()),
        Err(e) => e,
    };
    match AgentClient::connect_pageant().await {
        Ok(a) => Ok(a.dynamic()),
        Err(pageant) => {
            log::debug!("no Pageant either: {pageant}");
            Err(format!("cannot reach {}: {pipe}; and Pageant does not run", socket.display()))
        }
    }
}

/// Elsewhere russh has no way to reach an agent, so the agent counts as unavailable and the
/// login goes on with what else it has, instead of the crate not building for that system.
#[cfg(not(any(unix, windows)))]
async fn connect_agent(socket: &Path) -> Result<Agent, String> {
    Err(format!("cannot reach {}: this system has no SSH agent client", socket.display()))
}

#[cfg(test)]
mod tests;
