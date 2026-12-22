//! What the session tests run against: an SSH server inside the test over an in-memory pipe,
//! a prompter with fixed answers that notes what it was asked, and throwaway keys.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{Certificate, PublicKey};
use russh::server::{self, Msg as ServerMsg};
use russh::{Channel, ChannelOpenFailure, MethodKind, MethodSet};

use super::{Session, connect};
use crate::known_hosts::HostKeyFiles;
use crate::profile::{Hop, SshAuth, SshEnv, SshOptions};
use crate::prompt::{HostKeyDecision, KeyboardInteractive, LoginTarget, Prompter, UnknownHostKey};
use crate::{Secret, SshError};

/// An SSH server inside the test, over an in-memory pipe. By default user `tester` logs in
/// with the password `right`, or with any key; the fields narrow that down.
#[derive(Clone, Default)]
pub(super) struct TestServer {
    /// What the server offers before anything was tried; `None` is russh's default.
    pub methods: Option<MethodSet>,
    /// The keys accepted; empty takes any.
    pub keys: Vec<PublicKey>,
    /// After the key, what the server still wants (a partial success).
    pub after_key: Option<MethodSet>,
    /// Keyboard-interactive asks for a one-time code, `123456`.
    pub otp: bool,
    /// Keyboard-interactive asks for the password, `right`, at one hidden prompt, as PAM
    /// does for a server that takes passwords only that way.
    pub kbd_password: bool,
    /// After a wrong answer at that prompt, keyboard-interactive asks again within the same
    /// exchange, this many times, instead of failing the exchange.
    pub kbd_again: usize,
    /// The passwords and answers the server got, in order, by the name the tests know them by
    /// ([`known`]): `password stale`, `kbd right`, … So a test checks what was sent without a
    /// secret in its output.
    pub tries: Arc<Mutex<Vec<String>>>,
    /// The channels the client closed.
    pub closed: Arc<Mutex<Vec<russh::ChannelId>>>,
    /// Set once the connection has ended.
    pub ended: Arc<AtomicBool>,
    /// A host certificate for the host key, presented to a client that asks for one.
    pub certificate: Option<Certificate>,
    /// The host key, in place of [`server_host_key`]: a server reinstalled.
    pub host_key: Option<russh::keys::PrivateKey>,
    /// After the login the server opens a channel of each kind there is, and sends the kinds and
    /// whether the client refused them.
    pub opens: Option<tokio::sync::mpsc::UnboundedSender<Vec<(&'static str, bool)>>>,
}

impl TestServer {
    /// Whether `key` may log in. Asked about the public half alone first, as OpenSSH
    /// does, and again with the signature.
    fn takes(&self, key: &PublicKey) -> bool {
        self.keys.is_empty() || self.keys.iter().any(|k| k.key_data() == key.key_data())
    }

    /// What the client may go on with after a refusal.
    fn still(&self) -> MethodSet {
        self.methods.clone().unwrap_or_else(|| MethodSet::from(&[MethodKind::Password, MethodKind::PublicKey][..]))
    }

    fn reject(&self) -> server::Auth {
        server::Auth::Reject { proceed_with_methods: Some(self.still()), partial_success: false }
    }

    /// Notes that `method` got the secret `s`, by its name.
    fn got(&self, method: &str, s: &[u8]) {
        self.tries.lock().unwrap().push(format!("{method} {}", known(s)));
    }
}

/// The name the tests give a secret they send: `right` and `123456` are what the server takes,
/// `stale-secret` is a remembered password that stopped working, `wrong` and `wrong too` are
/// mistyped answers.
fn known(s: &[u8]) -> &'static str {
    match s {
        b"right" => "right",
        b"stale-secret" => "stale",
        b"wrong" | b"wrong too" => "wrong",
        b"123456" => "code",
        _ => "other",
    }
}

impl server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_succeeded(&mut self, session: &mut server::Session) -> Result<(), Self::Error> {
        if let Some(opens) = self.opens.take() {
            let handle = session.handle();
            tokio::spawn(async move {
                let answers = [
                    ("session", handle.channel_open_session().await),
                    ("direct-tcpip", handle.channel_open_direct_tcpip("db", 1, "x", 1).await),
                    ("direct-streamlocal", handle.channel_open_direct_streamlocal("/x").await),
                    ("forwarded-tcpip", handle.channel_open_forwarded_tcpip("db", 1, "x", 1).await),
                    ("forwarded-streamlocal", handle.channel_open_forwarded_streamlocal("/x").await),
                    ("x11", handle.channel_open_x11("x", 1).await),
                    ("agent", handle.channel_open_agent().await),
                ];
                let refused = |r| matches!(r, Err(russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited)));
                let _ = opens.send(answers.into_iter().map(|(kind, r)| (kind, refused(r))).collect());
            });
        }
        Ok(())
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<server::Auth, Self::Error> {
        self.got("password", password.as_bytes());
        // As OpenSSH does, the password may be tried again.
        Ok(if user == "tester" && password == "right" { server::Auth::Accept } else { self.reject() })
    }

    async fn auth_publickey_offered(&mut self, _user: &str, offer: server::PublicKeyOffer<'_>) -> Result<server::Auth, Self::Error> {
        Ok(if self.takes(offer.public_key) { server::Auth::Accept } else { self.reject() })
    }

    async fn auth_publickey(&mut self, _user: &str, key: server::VerifiedPublicKey<'_>) -> Result<server::Auth, Self::Error> {
        if !self.takes(key.public_key) {
            return Ok(self.reject());
        }
        Ok(match self.after_key.take() {
            Some(more) => {
                self.methods = Some(more.clone());
                server::Auth::Reject { proceed_with_methods: Some(more), partial_success: true }
            }
            None => server::Auth::Accept,
        })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        response: Option<server::Response<'a>>,
    ) -> Result<server::Auth, Self::Error> {
        let (prompt, echo, answer) = match (self.otp, self.kbd_password) {
            (true, _) => ("Verification code: ", true, &b"123456"[..]),
            (false, true) => ("Password: ", false, &b"right"[..]),
            (false, false) => return Ok(self.reject()),
        };
        let ask = || server::Auth::Partial { name: "".into(), instructions: "".into(), prompts: vec![(prompt.into(), echo)].into() };
        Ok(match response {
            None => ask(),
            Some(mut r) => {
                let given = r.next();
                self.got("kbd", given.as_deref().unwrap_or_default());
                if given.as_deref() == Some(answer) {
                    server::Auth::Accept
                } else if self.kbd_again > 0 {
                    self.kbd_again -= 1;
                    ask()
                } else {
                    self.reject()
                }
            }
        })
    }

    /// `fast` is opened at once, `slow` after 2 s, `late` after 300 ms, `hang` after a
    /// minute (a firewalled target), and `refused` is refused with OpenSSH's text.
    async fn channel_open_direct_tcpip(
        &mut self,
        _channel: Channel<ServerMsg>,
        host: &str,
        _port: u32,
        _originator: &str,
        _originator_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let delay = match host {
            "slow" => Duration::from_secs(2),
            "late" => Duration::from_millis(300),
            "hang" => Duration::from_secs(60),
            "refused" => {
                reply.reject(ChannelOpenFailure::Other { code: 2, reason: "Connection refused".into() }).await;
                return Ok(());
            }
            _ => Duration::ZERO,
        };
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            reply.accept().await;
        });
        Ok(())
    }

    async fn channel_close(&mut self, channel: russh::ChannelId, _session: &mut server::Session) -> Result<(), Self::Error> {
        self.closed.lock().unwrap().push(channel);
        Ok(())
    }
}

/// Fixed answers, and which questions were asked.
pub(super) struct Answers {
    password: Option<&'static str>,
    passphrase: Option<&'static str>,
    /// The answer to every keyboard-interactive prompt.
    kbd: Option<&'static str>,
    /// The answer to an unknown host key; asking is recorded only for other answers than
    /// the default, accepting once, so that the other tests' lists stay as they are.
    host_key: HostKeyDecision,
    asked: Mutex<Vec<&'static str>>,
    /// Each password or passphrase question, and whether it was the profile's own.
    own: Mutex<Vec<(&'static str, bool)>>,
    /// Each login's start and end, with the profile it was for.
    logins: Mutex<Vec<String>>,
    /// Each unknown host key asked about.
    host_keys: Mutex<Vec<UnknownHostKey>>,
    /// Each password question's login.
    targets: Mutex<Vec<LoginTarget>>,
}

impl Answers {
    pub fn new(password: Option<&'static str>, passphrase: Option<&'static str>) -> Arc<Answers> {
        Arc::new(Answers { password, passphrase, ..Answers::none() })
    }

    pub fn keyboard(kbd: &'static str) -> Arc<Answers> {
        Answers::keyboard_or_cancel(Some(kbd))
    }

    /// Answers every keyboard-interactive prompt with `kbd`; `None` cancels the rounds.
    pub fn keyboard_or_cancel(kbd: Option<&'static str>) -> Arc<Answers> {
        Arc::new(Answers { kbd, ..Answers::none() })
    }

    /// The password `right`, and `host_key` for an unknown host key.
    pub fn host_key(host_key: HostKeyDecision) -> Arc<Answers> {
        Arc::new(Answers { password: Some("right"), host_key, ..Answers::none() })
    }

    /// No answer but accepting an unknown host key once, and nothing asked yet.
    fn none() -> Answers {
        Answers {
            password: None,
            passphrase: None,
            kbd: None,
            host_key: HostKeyDecision::AcceptOnce,
            asked: Mutex::default(),
            own: Mutex::default(),
            logins: Mutex::default(),
            host_keys: Mutex::default(),
            targets: Mutex::default(),
        }
    }

    /// The unknown host keys asked about, in order.
    pub fn host_keys(&self) -> Vec<UnknownHostKey> {
        self.host_keys.lock().unwrap().clone()
    }

    /// The logins asked for a password, in order.
    pub fn targets(&self) -> Vec<LoginTarget> {
        self.targets.lock().unwrap().clone()
    }

    pub fn asked(&self) -> Vec<&'static str> {
        self.asked.lock().unwrap().clone()
    }

    pub fn own(&self) -> Vec<(&'static str, bool)> {
        self.own.lock().unwrap().clone()
    }

    pub fn logins(&self) -> Vec<String> {
        self.logins.lock().unwrap().clone()
    }
}

impl Prompter for Answers {
    fn unknown_host_key<'a>(&'a self, key: &'a UnknownHostKey) -> crate::PromptFuture<'a, HostKeyDecision> {
        self.host_keys.lock().unwrap().push(key.clone());
        if self.host_key != HostKeyDecision::AcceptOnce {
            self.asked.lock().unwrap().push("host key");
        }
        let answer = self.host_key;
        Box::pin(async move { answer })
    }

    fn password<'a>(&'a self, target: &'a LoginTarget, own: bool) -> crate::PromptFuture<'a, Option<Secret>> {
        self.targets.lock().unwrap().push(target.clone());
        self.asked.lock().unwrap().push("password");
        self.own.lock().unwrap().push(("password", own));
        Box::pin(async move { self.password.map(Secret::from) })
    }

    fn key_passphrase<'a>(&'a self, _target: &'a LoginTarget, _key_file: &'a Path, own: bool) -> crate::PromptFuture<'a, Option<Secret>> {
        self.asked.lock().unwrap().push("passphrase");
        self.own.lock().unwrap().push(("passphrase", own));
        Box::pin(async move { self.passphrase.map(Secret::from) })
    }

    fn keyboard_interactive<'a>(&'a self, round: &'a KeyboardInteractive) -> crate::PromptFuture<'a, Option<Vec<Secret>>> {
        self.asked.lock().unwrap().push("keyboard-interactive");
        let n = round.prompts.len();
        Box::pin(async move { self.kbd.map(|a| vec![Secret::from(a); n]) })
    }

    fn login_started(&self, target: &LoginTarget) {
        self.logins.lock().unwrap().push(format!("started {}", target.profile));
    }

    fn login_ended<'a>(&'a self, target: &'a LoginTarget, ok: bool) -> crate::PromptFuture<'a, ()> {
        let how = if ok { "ok" } else { "refused" };
        self.logins.lock().unwrap().push(format!("ended {} {how}", target.profile));
        Box::pin(async {})
    }
}

/// The environment of a test: known_hosts in `dir`, no ssh_config, no agent.
pub(super) fn test_env(dir: &Path) -> SshEnv {
    SshEnv { local_user: "tester".into(), ..SshEnv::isolated(dir) }
}

pub(super) fn test_hop(auth: SshAuth) -> Hop {
    Hop {
        name: "test".into(),
        host: "test-server".into(),
        port: 22,
        user: "tester".into(),
        auth,
        identity_files: Vec::new(),
        jump: None,
        host_key_alias: None,
        // The tests' prompter accepts every host key once, and none is saved.
        known_hosts: HostKeyFiles::default(),
        revoked_host_keys: None,
        ca_signature_algorithms: crate::config::ca_signature_algorithms(None).unwrap_or_default(),
        label: "tester@test-server:22".into(),
        chain: crate::prompt::HopChain::default(),
    }
}

/// Connects `hop` to `server` and logs in.
pub(super) async fn connect_to(server: TestServer, env: &SshEnv, hop: &Hop, prompter: Arc<Answers>) -> Result<Session, SshError> {
    let host_key = server.host_key.clone().unwrap_or_else(server_host_key);
    let mut config =
        server::Config { keys: vec![host_key], auth_rejection_time: Duration::ZERO, auth_rejection_time_initial: Some(Duration::ZERO), ..Default::default() };
    if let Some(m) = &server.methods {
        config.methods = m.clone();
    }
    config.certificates.extend(server.certificate.clone());
    let config = Arc::new(config);
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let ended = server.ended.clone();
    tokio::spawn(async move {
        if let Ok(running) = server::run_stream(config, server_end, server).await {
            let _ = running.await;
        }
        ended.store(true, Ordering::SeqCst);
    });
    let prompter: Arc<dyn Prompter> = prompter;
    connect(env, &SshOptions::default(), prompter, hop, Box::new(client_end)).await
}

/// The test server's host key, a throwaway Ed25519 key.
pub(super) fn server_host_key() -> russh::keys::PrivateKey {
    russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]))
}

/// Logs in to a fresh default [`TestServer`] with `auth`; known_hosts lives in `dir`.
pub(super) async fn login(auth: SshAuth, prompter: Arc<Answers>, dir: &Path) -> Result<Session, SshError> {
    connect_to(TestServer::default(), &test_env(dir), &test_hop(auth), prompter).await
}

pub(super) use crate::testing::{write_encrypted_key, write_key};

pub(super) fn methods(m: &[MethodKind]) -> Option<MethodSet> {
    Some(MethodSet::from(m))
}

pub(super) fn opened(r: Result<Session, SshError>) -> Session {
    match r {
        Ok(s) => s,
        Err(e) => panic!("login failed: {e}"),
    }
}

pub(super) fn stored_password(p: &str) -> SshAuth {
    SshAuth::Password { password: Some(Secret::from(p)) }
}
