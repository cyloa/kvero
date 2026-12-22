//! The russh handler of a session: it checks the host key the server presents against the
//! hop's known_hosts files, asks the user about an unknown one, and keeps why the session
//! ended. A host that an `@cert-authority` line names is asked for a host certificate first,
//! and one the CA vouches for needs no question ([`known_hosts::KnownHosts::check_certificate`]).
//! Channels are opened by this side only; the handler refuses the server's.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use russh::keys::{Algorithm, Certificate, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelOpenFailure, client};

use super::describe;
use crate::keys;
use crate::known_hosts::{self, CertificateStatus, HostKeyFiles, HostKeyStatus, KnownHosts};
use crate::profile::Hop;
use crate::prompt::{HopChain, HostKeyDecision, Prompter, UnknownHostKey};
use crate::revoked::RevokedKeys;
use crate::trusted;
use crate::{CertificateRefusal, HostKeyError, SshError};

/// The russh handler: checks the host key, and passes on what the session reports.
pub(super) struct Client {
    host: String,
    port: u16,
    /// The name known_hosts holds the host under ([`known_hosts::lookup_name`]).
    known_name: String,
    /// The name a host certificate has to list ([`known_hosts::principal_name`]).
    principal: String,
    /// The entries of the hop's known_hosts files, read once when the connection starts: the
    /// key types on record decide the order host keys are asked for in ([`Client::key_order`]),
    /// and the key the server then presents is looked up in the same entries. A user file
    /// that cannot be read is reported when the key is checked, with its path.
    known: Result<KnownHosts, (PathBuf, io::Error)>,
    /// The files, for adding an accepted key to.
    known_hosts: HostKeyFiles,
    /// ssh_config's `RevokedHostKeys` file, read once when the connection starts; one that
    /// cannot be read is reported when the key is checked, with its path and why.
    revoked: Option<Result<RevokedKeys, (PathBuf, String)>>,
    /// ssh_config's `CASignatureAlgorithms`.
    ca_algorithms: Vec<String>,
    /// Our record of when keys were trusted ([`trusted`]): noted when a key is saved, read for
    /// a changed key.
    trust_record: Option<PathBuf>,
    /// The way of the connection this session is opened for, this host asking: the question
    /// about an unknown key shows it.
    chain: HopChain,
    prompter: Arc<dyn Prompter>,
    /// Set while a prompt is open, so the handshake timeout does not run out on the user.
    prompting: Arc<AtomicBool>,
    lost: Arc<Mutex<Option<String>>>,
}

#[derive(Debug)]
pub(super) enum HandlerError {
    Russh(russh::Error),
    Ssh(SshError),
}

impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        HandlerError::Russh(e)
    }
}

/// Refuses a channel the server opens, whatever its kind. This client asks for none (no remote
/// forwarding, no X11, no agent forwarding), and russh would take each one, without a limit.
async fn refuse(reply: client::ChannelOpenHandle) -> Result<(), HandlerError> {
    reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
    Ok(())
}

impl client::Handler for Client {
    type Error = HandlerError;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, HandlerError> {
        // The revoked keys file first, before known_hosts, as `ssh` checks it
        // (`verify_host_key` in its `sshconnect.c`).
        self.check_revoked(key).map_err(HandlerError::Ssh)?;
        match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => self.check_key(key, None).await,
            PublicKeyOrCertificate::Certificate(c) => self.check_certificate(c).await,
        }
        .map_err(HandlerError::Ssh)?;
        Ok(true)
    }

    async fn disconnected(&mut self, reason: client::DisconnectReason<HandlerError>) -> Result<(), HandlerError> {
        let text = match &reason {
            client::DisconnectReason::ReceivedDisconnect(info) => {
                format!("the server closed the session ({:?}: {})", info.reason_code, info.message)
            }
            client::DisconnectReason::Error(HandlerError::Russh(e)) => describe(e),
            client::DisconnectReason::Error(HandlerError::Ssh(e)) => e.to_string(),
        };
        if let Ok(mut l) = self.lost.lock() {
            l.get_or_insert(text);
        }
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            client::DisconnectReason::Error(e) => Err(e),
        }
    }

    // Every kind of channel a server can open is refused; a kind russh does not know, it
    // refuses by itself.

    async fn server_channel_open_session(
        &mut self,
        _: Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }

    async fn server_channel_open_direct_tcpip(
        &mut self,
        _: Channel<client::Msg>,
        _: &str,
        _: u32,
        _: &str,
        _: u32,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }

    async fn server_channel_open_direct_streamlocal(
        &mut self,
        _: Channel<client::Msg>,
        _: &str,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        _: Channel<client::Msg>,
        _: &str,
        _: u32,
        _: &str,
        _: u32,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }

    async fn server_channel_open_forwarded_streamlocal(
        &mut self,
        _: Channel<client::Msg>,
        _: &str,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }

    async fn server_channel_open_x11(
        &mut self,
        _: Channel<client::Msg>,
        _: &str,
        _: u32,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        _: Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), HandlerError> {
        refuse(reply).await
    }
}

impl Client {
    /// The handler for a connection to `hop`, its known_hosts files read now. A key the user
    /// trusts and saves is noted in `trust_record`.
    pub(super) fn new(
        hop: &Hop,
        trust_record: Option<PathBuf>,
        prompter: Arc<dyn Prompter>,
        prompting: Arc<AtomicBool>,
        lost: Arc<Mutex<Option<String>>>,
    ) -> Client {
        Client {
            host: hop.host.clone(),
            port: hop.port,
            known_name: known_hosts::lookup_name(&hop.host, hop.port, hop.host_key_alias.as_deref()),
            principal: known_hosts::principal_name(&hop.host, hop.host_key_alias.as_deref()),
            known: KnownHosts::load_files(&hop.known_hosts),
            known_hosts: hop.known_hosts.clone(),
            revoked: hop.revoked_host_keys.as_deref().map(|p| RevokedKeys::load(p).map_err(|why| (p.to_owned(), why))),
            ca_algorithms: hop.ca_signature_algorithms.clone(),
            trust_record,
            chain: hop.chain.clone(),
            prompter,
            prompting,
            lost,
        }
    }

    /// The host key algorithms to offer, those of the key types known_hosts holds for the host
    /// first (see [`host_key_order`]).
    pub(super) fn key_order(&self) -> Vec<Algorithm> {
        let known_types = match &self.known {
            Ok(kh) => kh.key_types(&self.known_name),
            Err(_) => Vec::new(),
        };
        host_key_order(&known_types)
    }

    /// The host key algorithms to ask for as certificates, ahead of every plain key: all that
    /// OpenSSH asks for by default, when an `@cert-authority` line names the host, as `ssh`
    /// puts them first then (`order_hostkeyalgs` in its `sshconnect2.c`). None otherwise, so
    /// a host without a CA is asked for plain keys only, as before.
    pub(super) fn certificate_order(&self) -> Vec<Algorithm> {
        match &self.known {
            Ok(kh) if kh.has_cert_authority(&self.known_name) => certificate_algorithms(),
            _ => Vec::new(),
        }
    }

    /// Refuses a host key or certificate that ssh_config's `RevokedHostKeys` file revokes
    /// ([`RevokedKeys`]), and any key when that file cannot be read, as `ssh` refuses it, or
    /// when the key cannot be looked up in it.
    fn check_revoked(&self, key: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let Some(revoked) = &self.revoked else {
            return Ok(());
        };
        let list = revoked.as_ref().map_err(|(path, why)| file_error(path, why.clone()))?;
        let (why, plain) = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => (list.key(key.key_data()), key.key_data()),
            PublicKeyOrCertificate::Certificate(c) => (list.certificate(c), c.public_key()),
        };
        match why {
            None => Ok(()),
            Some(why) => Err(SshError::from(HostKeyError::RevokedByFile {
                host: self.known_name.clone(),
                fingerprint: keys::fingerprint(plain),
                revoked_keys: list.path().to_owned(),
                why,
            })),
        }
    }

    /// Checks a host certificate ([`KnownHosts::check_certificate`]). One that is not taken
    /// but not refused either leaves the key inside it to be checked as a plain host key, as
    /// `ssh` does: known, changed, or asked about. Why it was not taken goes to the log, and to
    /// the question about an unknown key, where `ssh` prints it above its own question.
    async fn check_certificate(&self, cert: &Certificate) -> Result<(), SshError> {
        let kh = self.known.as_ref().map_err(|(path, e)| file_error(path, e.to_string()))?;
        let key = PublicKey::new(cert.public_key().clone(), "");
        let host = self.known_name.clone();
        let fingerprint = keys::fingerprint(key.key_data());
        let authority = keys::fingerprint(cert.signature_key());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let refused =
            |why| SshError::from(HostKeyError::CertificateRefused { host: host.clone(), fingerprint: fingerprint.clone(), authority: authority.clone(), why });
        match kh.check_certificate(&self.known_name, &self.principal, cert, now, &self.ca_algorithms) {
            CertificateStatus::Trusted => Ok(()),
            CertificateStatus::PlainKey { reason } => {
                log::warn!("the host certificate of {host} is not taken: {reason}; its key {fingerprint} is checked as a plain host key");
                self.check_key(&key, Some(reason.to_string())).await
            }
            CertificateStatus::BadSignature => Err(refused(CertificateRefusal::BadSignature)),
            CertificateStatus::KeyRevoked { file, line } => Err(SshError::from(HostKeyError::Revoked { host, fingerprint, known_hosts: file, line })),
            CertificateStatus::AuthorityRevoked { file, line } => Err(refused(CertificateRefusal::AuthorityRevoked { known_hosts: file, line })),
        }
    }

    /// Checks a plain host key against known_hosts, and asks about an unknown one.
    /// `set_aside` is why the host's certificate was not used, when `key` is the key inside
    /// one: the question says so.
    async fn check_key(&self, key: &PublicKey, set_aside: Option<String>) -> Result<(), SshError> {
        let kh = self.known.as_ref().map_err(|(path, e)| file_error(path, e.to_string()))?;
        let label = self.known_name.clone();
        let fingerprint = keys::fingerprint(key.key_data());
        match kh.check(&self.known_name, key) {
            HostKeyStatus::Known => Ok(()),
            HostKeyStatus::Changed { file, line, trusted } => {
                // The record is read off the runtime's threads: a slow disk must not hold up the
                // other sessions on them.
                let trusted_added = match (self.trust_record.clone(), trusted.clone()) {
                    (Some(record), Some(t)) => {
                        let name = self.known_name.clone();
                        tokio::task::spawn_blocking(move || trusted::added(&record, &name, &t)).await.ok().flatten()
                    }
                    _ => None,
                };
                Err(SshError::from(HostKeyError::Changed {
                    host: label,
                    key_type: key.algorithm().as_str().to_owned(),
                    fingerprint,
                    trusted,
                    trusted_added,
                    known_hosts: file,
                    line,
                }))
            }
            HostKeyStatus::Revoked { file, line } => Err(SshError::from(HostKeyError::Revoked { host: label, fingerprint, known_hosts: file, line })),
            HostKeyStatus::Unencodable => Err(SshError::from(HostKeyError::Unencodable { host: label, key_type: key.algorithm().as_str().to_owned() })),
            HostKeyStatus::Unknown { other_types } => {
                let q = UnknownHostKey {
                    host: self.host.clone(),
                    port: self.port,
                    key_type: key.algorithm().as_str().to_owned(),
                    fingerprint: fingerprint.clone(),
                    other_known_types: other_types,
                    certificate_set_aside: set_aside,
                    chain: self.chain.clone(),
                };
                self.prompting.store(true, Ordering::SeqCst);
                let decision = self.prompter.unknown_host_key(&q).await;
                self.prompting.store(false, Ordering::SeqCst);
                match decision {
                    HostKeyDecision::Reject => Err(SshError::from(HostKeyError::Rejected { host: label, fingerprint })),
                    HostKeyDecision::AcceptOnce => Ok(()),
                    // Into the first user file, as `ssh` adds it. With `UserKnownHostsFile
                    // none` there is none, and the key holds for this connection only, as
                    // `ssh` then has it too.
                    HostKeyDecision::AcceptAndSave => match self.known_hosts.write_to() {
                        Some(path) => {
                            known_hosts::append(path, &self.known_name, key).map_err(|e| file_error(path, format!("cannot add the key: {e}")))?;
                            self.note_trusted(&fingerprint).await;
                            Ok(())
                        }
                        None => {
                            log::warn!(
                                "the host key of {label} is not saved: ssh_config sets \
                                 UserKnownHostsFile none"
                            );
                            Ok(())
                        }
                    },
                }
            }
        }
    }
}

impl Client {
    /// Notes in our record that the user trusted `fingerprint` for this host now, once it is in
    /// known_hosts. A record that cannot be written costs only the date a later changed key's
    /// dialog would show, so it is logged and the connection goes on.
    /// The note is written off the runtime's threads (it syncs the file to disk), and waited
    /// for, so a changed key's dialog after it finds it.
    async fn note_trusted(&self, fingerprint: &str) {
        let Some(record) = self.trust_record.clone() else { return };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (name, fingerprint, path) = (self.known_name.clone(), fingerprint.to_owned(), record.clone());
        let noted = tokio::task::spawn_blocking(move || trusted::note(&path, &name, &fingerprint, now)).await;
        let why = match noted {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        log::warn!("cannot note when the host key of {} was trusted in {}: {why}", self.known_name, record.display());
    }
}

/// The error for a known_hosts file that cannot be used.
fn file_error(known_hosts: &Path, reason: String) -> SshError {
    SshError::from(HostKeyError::File { known_hosts: known_hosts.to_owned(), reason })
}

/// The host key algorithms OpenSSH asks for as certificates by default, in its order: russh's
/// own list without SHA-1 RSA, which OpenSSH dropped from its defaults in 8.8.
fn certificate_algorithms() -> Vec<Algorithm> {
    russh::Preferred::DEFAULT.key.iter().filter(|a| **a != Algorithm::Rsa { hash: None }).cloned().collect()
}

/// The host key algorithms to offer, those of the key types known_hosts already holds for the
/// host first. The server then shows the key on record instead of another of its keys, which
/// would be "unknown" and teach the user to trust whatever is shown.
fn host_key_order(known_types: &[String]) -> Vec<Algorithm> {
    let key_type = |a: &Algorithm| match a {
        // One RSA key signs with any of the RSA hashes; known_hosts calls it `ssh-rsa`.
        Algorithm::Rsa { .. } => "ssh-rsa".to_owned(),
        other => other.as_str().to_owned(),
    };
    let all = russh::Preferred::DEFAULT.key;
    let (mut first, rest): (Vec<Algorithm>, Vec<Algorithm>) = all.iter().cloned().partition(|a| known_types.contains(&key_type(a)));
    first.extend(rest);
    first
}

#[cfg(test)]
mod tests {
    use super::super::test_server::*;
    use super::*;
    use russh::keys::HashAlg;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use std::time::Duration;

    /// L5: the built-in client checks host keys against ssh_config's `UserKnownHostsFile`
    /// and `GlobalKnownHostsFile`, all of their files, and adds an accepted key to the first
    /// user file; `none` means no file. Without either, the environment's own known_hosts is
    /// used, as before. Before, ssh_config's files were ignored.
    #[tokio::test(flavor = "current_thread")]
    async fn host_keys_follow_the_known_hosts_files_of_ssh_config() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let host_key = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
        let line = known_hosts::entry_line("test-server", host_key.public_key()).unwrap();
        let other = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[8; 32]));
        let changed_line = known_hosts::entry_line("test-server", other.public_key()).unwrap();
        let mut env = test_env(d);
        let config = d.join("config");
        env.ssh_config = Some(config.clone());
        let connect_with = |text: String, answers: Arc<Answers>| {
            std::fs::write(&config, text).unwrap();
            let env = env.clone();
            async move {
                let cfg = crate::config::SshConfig::load(env.ssh_config.as_deref().unwrap(), &env).unwrap();
                let profile = crate::SshProfile::new("t", "test-server", stored_password("right"));
                let hop = crate::profile::resolve(&cfg, &env, &profile).unwrap();
                connect_to(TestServer::default(), &env, &hop, answers).await
            }
        };
        let files = format!(
            "Host test-server\n  UserKnownHostsFile \"{0}/first\" \"{0}/kh-%h-%p\"\n  \
             GlobalKnownHostsFile \"{0}/global\"\n",
            d.display()
        );

        // Found in the second user file (named with tokens), or in the global one: no question.
        std::fs::write(d.join("kh-test-server-22"), format!("{line}\n")).unwrap();
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_with(files.clone(), answers.clone()).await.is_ok());
        assert_eq!(answers.asked(), Vec::<&str>::new());
        std::fs::remove_file(d.join("kh-test-server-22")).unwrap();
        std::fs::write(d.join("global"), format!("{line}\n")).unwrap();
        assert!(connect_with(files.clone(), answers.clone()).await.is_ok());
        assert!(answers.asked().is_empty());

        // A different key on record in the global file is a changed key, and the error names
        // that file.
        std::fs::write(d.join("global"), format!("# admin\n{changed_line}\n")).unwrap();
        let e = connect_with(files.clone(), answers.clone()).await.err().unwrap();
        match e {
            SshError::HostKey(ref h) if let HostKeyError::Changed { known_hosts, line, .. } = &**h => {
                let (known_hosts, line) = (known_hosts.clone(), *line);
                assert_eq!((known_hosts, line), (d.join("global"), 2));
            }
            other => panic!("{other}"),
        }
        std::fs::remove_file(d.join("global")).unwrap();

        // Unknown everywhere: accepted and saved into the first user file only.
        let answers = Answers::host_key(HostKeyDecision::AcceptAndSave);
        assert!(connect_with(files.clone(), answers.clone()).await.is_ok());
        assert_eq!(answers.asked(), ["host key"]);
        assert_eq!(std::fs::read_to_string(d.join("first")).unwrap(), format!("{line}\n"));
        assert!(!d.join("known_hosts").exists() && !d.join("kh-test-server-22").exists());
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_with(files, answers.clone()).await.is_ok());
        assert!(answers.asked().is_empty());

        // `none`: asked, and nothing written anywhere.
        std::fs::remove_file(d.join("first")).unwrap();
        let answers = Answers::host_key(HostKeyDecision::AcceptAndSave);
        let none = "Host test-server\n  UserKnownHostsFile none\n  GlobalKnownHostsFile none\n";
        assert!(connect_with(none.to_owned(), answers.clone()).await.is_ok());
        assert_eq!(answers.asked(), ["host key"]);
        assert!(!d.join("first").exists() && !d.join("known_hosts").exists());

        // ssh_config names no file: the environment's known_hosts, as before.
        let answers = Answers::host_key(HostKeyDecision::AcceptAndSave);
        assert!(connect_with("Host other\n  UserKnownHostsFile /nonexistent/x\n".to_owned(), answers.clone()).await.is_ok());
        assert_eq!(std::fs::read_to_string(d.join("known_hosts")).unwrap(), format!("{line}\n"));
    }

    /// B33: without a `GlobalKnownHostsFile` in ssh_config, the built-in client checks host
    /// keys against the machine's known_hosts files of the environment as well: a key trusted
    /// only there connects without a question, and an `@revoked` line there refuses the key,
    /// naming that file. A key the user accepts goes to the user's file, never to the
    /// machine's. Before, the machine's files were not read at all.
    #[tokio::test(flavor = "current_thread")]
    async fn host_keys_are_checked_against_the_machines_files_too() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let host_key = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
        let line = known_hosts::entry_line("test-server", host_key.public_key()).unwrap();
        let (global, unrelated) = (d.join("machine"), d.join("machine2"));
        let env = crate::SshEnv { global_known_hosts: vec![unrelated.clone(), global.clone()], ..test_env(d) };
        let connect_with = |answers: Arc<Answers>| {
            let env = env.clone();
            async move {
                let profile = crate::SshProfile::new("t", "test-server", stored_password("right"));
                let hop = crate::profile::resolve(&crate::config::SshConfig::default(), &env, &profile).unwrap();
                connect_to(TestServer::default(), &env, &hop, answers).await
            }
        };

        std::fs::write(&global, format!("{line}\n")).unwrap();
        let answers = Answers::host_key(HostKeyDecision::Reject);
        let r = connect_with(answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(answers.asked().is_empty(), "{:?}", answers.asked());

        let revoked = format!("@revoked * {}", line.split_once(' ').unwrap().1);
        std::fs::write(&global, format!("# revoked by the admin\n{revoked}\n")).unwrap();
        std::fs::write(d.join("known_hosts"), format!("{line}\n")).unwrap();
        let answers = Answers::host_key(HostKeyDecision::AcceptAndSave);
        match connect_with(answers.clone()).await.err().unwrap() {
            SshError::HostKey(ref h) if let HostKeyError::Revoked { known_hosts, line, .. } = &**h => {
                assert_eq!((known_hosts, *line), (&global, 2));
            }
            other => panic!("{other}"),
        }
        assert!(answers.asked().is_empty(), "{:?}", answers.asked());

        std::fs::write(&unrelated, "other-host ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAbc/Jt2fhIhO7PkCwYKoHdRZeSqBk7zz8hVjQyCNMyB\n").unwrap();
        std::fs::remove_file(&global).unwrap();
        std::fs::remove_file(d.join("known_hosts")).unwrap();
        let answers = Answers::host_key(HostKeyDecision::AcceptAndSave);
        assert!(connect_with(answers.clone()).await.is_ok());
        assert_eq!(answers.asked(), ["host key"]);
        assert_eq!(std::fs::read_to_string(d.join("known_hosts")).unwrap(), format!("{line}\n"));
        assert!(!global.exists());
        assert!(!std::fs::read_to_string(&unrelated).unwrap().contains("test-server"));
    }

    /// S27: a key the user trusts and saves is noted in our record with the time; a key
    /// trusted once is not. When the host presents another key later, the changed-key error
    /// carries when the key on record was trusted. A key trusted outside the app (known_hosts
    /// written by hand, no record) has no date, nor has one whose record is garbage: either is
    /// still the same changed key, and no other error.
    #[tokio::test(flavor = "current_thread")]
    async fn a_changed_key_says_when_the_app_trusted_the_one_on_record() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let env = test_env(d);
        let record = env.trust_record.clone().expect("the test environment keeps a record");
        let connect_with = |server: TestServer, answers: Arc<Answers>| {
            let env = env.clone();
            async move {
                let profile = crate::SshProfile::new("t", "test-server", stored_password("right"));
                let hop = crate::profile::resolve(&crate::config::SshConfig::default(), &env, &profile).unwrap();
                connect_to(server, &env, &hop, answers).await
            }
        };
        let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let on_record = keys::fingerprint(server_host_key().public_key().key_data());
        let reinstalled = TestServer { host_key: Some(russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[9; 32]))), ..TestServer::default() };
        let changed = |e: Option<SshError>| match e {
            Some(SshError::HostKey(h)) => match *h {
                HostKeyError::Changed { trusted, trusted_added, .. } => (trusted, trusted_added),
                other => panic!("{other}"),
            },
            other => panic!("{other:?}"),
        };

        assert!(connect_with(TestServer::default(), Answers::host_key(HostKeyDecision::AcceptOnce)).await.is_ok());
        assert!(!record.exists(), "a key trusted once is not noted");

        let before = now();
        assert!(connect_with(TestServer::default(), Answers::host_key(HostKeyDecision::AcceptAndSave)).await.is_ok());
        let after = now();
        let added = trusted::added(&record, "test-server", &on_record).expect("noted once saved");
        assert!((before..=after).contains(&added), "{before} <= {added} <= {after}");

        let e = connect_with(reinstalled.clone(), Answers::host_key(HostKeyDecision::Reject)).await.err();
        assert_eq!(changed(e), (Some(on_record.clone()), Some(added)));

        std::fs::write(&record, b"\0\xff not a record\n").unwrap();
        let e = connect_with(reinstalled.clone(), Answers::host_key(HostKeyDecision::Reject)).await.err();
        assert_eq!(changed(e), (Some(on_record.clone()), None), "a garbage record gives no date");

        std::fs::remove_file(&record).unwrap();
        let e = connect_with(reinstalled, Answers::host_key(HostKeyDecision::Reject)).await.err();
        assert_eq!(changed(e), (Some(on_record), None), "trusted outside the app: no date");
    }

    /// A record that cannot be written (its place is a folder) does not stop a key the user
    /// trusts and saves: it goes into known_hosts, and the connection goes on.
    #[tokio::test(flavor = "current_thread")]
    async fn a_record_that_cannot_be_written_does_not_stop_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        std::fs::create_dir(env.trust_record.as_ref().unwrap()).unwrap();
        let profile = crate::SshProfile::new("t", "test-server", stored_password("right"));
        let hop = crate::profile::resolve(&crate::config::SshConfig::default(), &env, &profile).unwrap();
        let r = connect_to(TestServer::default(), &env, &hop, Answers::host_key(HostKeyDecision::AcceptAndSave)).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(std::fs::read_to_string(dir.path().join("known_hosts")).unwrap().starts_with("test-server "));
    }

    /// S26: the question about an unknown key carries the chain of the hop that asks, as the
    /// session manager set it, and so does every question of the hop's login.
    #[tokio::test(flavor = "current_thread")]
    async fn the_questions_of_a_hop_carry_its_chain() {
        use crate::prompt::{ChainHop, Destination, HopChain};
        let dir = tempfile::tempdir().unwrap();
        let hop_of = |p: &str, h: &str| ChainHop { profile: p.into(), user: "tester".into(), host: h.into(), port: 22 };
        let chain = HopChain {
            hops: vec![hop_of("bastion", "bastion.example"), hop_of("test", "test-server"), hop_of("inner", "inner.example")],
            asking: 1,
            to: Some(Destination::new("db.example", 5432, "Shop")),
            note: Some("the caller's".into()),
        };
        let hop = Hop { chain: chain.clone(), ..test_hop(crate::SshAuth::Password { password: None }) };
        let answers = Answers::host_key(HostKeyDecision::AcceptOnce);
        assert!(connect_to(TestServer::default(), &test_env(dir.path()), &hop, answers.clone()).await.is_ok());
        assert_eq!(answers.host_keys().iter().map(|k| k.chain.clone()).collect::<Vec<_>>(), std::slice::from_ref(&chain));
        assert_eq!(answers.targets().iter().map(|t| t.chain.clone()).collect::<Vec<_>>(), [chain]);
    }

    /// A host certificate for the test server's host key, signed by the throwaway CA of `ca`,
    /// for `principals`, valid from an hour ago for `valid_for` seconds.
    fn host_certificate(ca: u8, principals: &[&str], valid_for: u64) -> Certificate {
        use russh::keys::ssh_key::certificate::{Builder, CertType};
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let host = server_host_key();
        let mut b = Builder::new([5u8; 32], host.public_key().key_data().clone(), now - 3600, now - 3600 + valid_for).unwrap();
        b.cert_type(CertType::Host).unwrap().key_id("test-server").unwrap();
        for p in principals {
            b.valid_principal(*p).unwrap();
        }
        b.sign(&russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[ca; 32]))).unwrap()
    }

    /// The public key of the throwaway CA of `seed`, as a known_hosts line has it.
    fn ca_key(seed: u8) -> String {
        russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32])).public_key().to_openssh().unwrap()
    }

    /// The built-in client honours `@cert-authority` as `ssh` does: a host a CA line names is
    /// asked for its certificate first, and one the CA signed for it connects without a
    /// question and without a line written. A certificate for another name, or an expired
    /// one, is set aside for the plain key inside it: asked about when unknown, connected
    /// when known. A revoked CA refuses the connection, at the host key stage. A host without
    /// a CA line is asked for plain keys only, as before, even by a server with a certificate.
    #[tokio::test(flavor = "current_thread")]
    async fn host_certificates_follow_cert_authority_lines() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let env = test_env(d);
        let kh = d.join("known_hosts");
        let connect_with = |known: String, cert: Certificate, answers: Arc<Answers>| {
            std::fs::write(&kh, known).unwrap();
            let env = env.clone();
            async move {
                let profile = crate::SshProfile::new("t", "test-server", stored_password("right"));
                let hop = crate::profile::resolve(&crate::config::SshConfig::default(), &env, &profile).unwrap();
                connect_to(TestServer { certificate: Some(cert), ..TestServer::default() }, &env, &hop, answers).await
            }
        };
        let ca_line = format!("@cert-authority test-* {}\n", ca_key(20));
        let good = host_certificate(20, &["test-server"], 7200);

        let answers = Answers::host_key(HostKeyDecision::Reject);
        let r = connect_with(ca_line.clone(), good.clone(), answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(answers.asked().is_empty(), "{:?}", answers.asked());
        assert_eq!(std::fs::read_to_string(&kh).unwrap(), ca_line);

        // Another name, or expired: the plain key is unknown, so the user is asked about it,
        // and the question says why the certificate was not used.
        let expired_on = |c: &Certificate| crate::known_hosts::SetAside::Expired { until: c.valid_before() }.to_string();
        let expired = host_certificate(20, &["test-server"], 60);
        for (cert, why) in
            [(host_certificate(20, &["other-server"], 7200), "it is for other-server, not for test-server".to_owned()), (expired.clone(), expired_on(&expired))]
        {
            let answers = Answers::host_key(HostKeyDecision::Reject);
            match connect_with(ca_line.clone(), cert, answers.clone()).await.err().unwrap() {
                SshError::HostKey(ref h) if let HostKeyError::Rejected { fingerprint, .. } = &**h => {
                    assert_eq!(fingerprint, &keys::fingerprint(server_host_key().public_key().key_data()));
                }
                other => panic!("{other}"),
            }
            assert_eq!(answers.asked(), ["host key"]);
            assert_eq!(answers.host_keys()[0].certificate_set_aside.as_deref(), Some(why.as_str()));
            assert!(why.starts_with("it "), "{why}");
        }
        assert!(expired_on(&expired).starts_with("it expired on 20"));
        // ... and a known plain key connects.
        let plain = known_hosts::entry_line("test-server", server_host_key().public_key()).unwrap();
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_with(format!("{ca_line}{plain}\n"), host_certificate(20, &["other-server"], 7200), answers.clone()).await.is_ok());
        assert!(answers.asked().is_empty());

        // Signed by a CA nobody named: set aside too.
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_with(ca_line.clone(), host_certificate(21, &["test-server"], 7200), answers.clone()).await.is_err());
        assert_eq!(answers.asked(), ["host key"]);

        // A revoked CA refuses, without a question.
        let answers = Answers::host_key(HostKeyDecision::AcceptOnce);
        let e = connect_with(format!("{ca_line}@revoked * {}\n", ca_key(20)), good.clone(), answers.clone()).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::HostKey, "{e}");
        match e {
            SshError::HostKey(ref h) if let HostKeyError::CertificateRefused { why: CertificateRefusal::AuthorityRevoked { known_hosts, line }, .. } = &**h => {
                assert_eq!((known_hosts, *line), (&kh, 2));
            }
            other => panic!("{other}"),
        }
        assert!(e.to_string().contains("marks as revoked"), "{e}");

        // No CA line: the plain key, asked about, though the server has a certificate.
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_with(format!("@cert-authority elsewhere {}\n", ca_key(20)), good, answers.clone()).await.is_err());
        assert_eq!(answers.asked(), ["host key"]);
        assert_eq!(answers.host_keys()[0].certificate_set_aside, None);
    }

    /// ssh_config's `RevokedHostKeys` refuses a host key or certificate it revokes, without a
    /// question and whatever known_hosts says, at the host key stage: a plain list that names
    /// the key, or the CA of a certificate, and a KRL made by `ssh-keygen -k` (when there is
    /// one). A file that cannot be read refuses every key, as `ssh` refuses it. ssh_config's
    /// `CASignatureAlgorithms` decides which CA signatures count: without Ed25519 the CA's
    /// certificate is set aside, and the question says why; patterns in it count as in ssh.
    /// Before, both options were ignored. A `HostKeyAlias` is the certificate's name in lower
    /// case, as ssh has it.
    #[tokio::test(flavor = "current_thread")]
    async fn revoked_host_keys_and_ca_signature_algorithms_follow_ssh_config() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut env = test_env(d);
        let config = d.join("config");
        env.ssh_config = Some(config.clone());
        let revoked = d.join("revoked");
        let connect_with = |options: String, known: String, cert: Option<Certificate>, answers: Arc<Answers>| {
            std::fs::write(&config, format!("Host test-server\n{options}")).unwrap();
            std::fs::write(d.join("known_hosts"), known).unwrap();
            let env = env.clone();
            async move {
                let cfg = crate::config::SshConfig::load(env.ssh_config.as_deref().unwrap(), &env).unwrap();
                let profile = crate::SshProfile::new("t", "test-server", stored_password("right"));
                let hop = crate::profile::resolve(&cfg, &env, &profile).unwrap();
                connect_to(TestServer { certificate: cert, ..TestServer::default() }, &env, &hop, answers).await
            }
        };
        let host = server_host_key();
        let known = format!("{}\n", known_hosts::entry_line("test-server", host.public_key()).unwrap());
        let option = format!("  RevokedHostKeys {}\n", revoked.display());
        let refused_because = |e: SshError| -> String {
            assert_eq!(e.stage(), crate::Stage::HostKey, "{e}");
            match e {
                SshError::HostKey(ref h) if let HostKeyError::RevokedByFile { revoked_keys, why, fingerprint, .. } = &**h => {
                    assert_eq!(revoked_keys, &revoked);
                    assert_eq!(fingerprint, &keys::fingerprint(server_host_key().public_key().key_data()));
                    why.clone()
                }
                other => panic!("{other}"),
            }
        };

        // A key the list names is refused although known_hosts trusts it.
        let other = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[8; 32]));
        std::fs::write(&revoked, format!("# lost\n{}\n{}\n", other.public_key().to_openssh().unwrap(), host.public_key().to_openssh().unwrap())).unwrap();
        let answers = Answers::host_key(HostKeyDecision::AcceptOnce);
        let e = connect_with(option.clone(), known.clone(), None, answers.clone()).await.err().unwrap();
        assert!(e.to_string().contains("RevokedHostKeys"), "{e}");
        assert_eq!(refused_because(e), "line 3 lists the key");
        assert!(answers.host_keys().is_empty());
        // A list without it lets the known key through.
        std::fs::write(&revoked, format!("{}\n", other.public_key().to_openssh().unwrap())).unwrap();
        assert!(connect_with(option.clone(), known.clone(), None, Answers::host_key(HostKeyDecision::Reject)).await.is_ok());

        // The CA of a host certificate, listed, refuses the certificate.
        let ca_line = format!("@cert-authority test-* {}\n", ca_key(20));
        std::fs::write(&revoked, format!("{}\n", ca_key(20))).unwrap();
        let e = connect_with(option.clone(), ca_line.clone(), Some(host_certificate(20, &["test-server"], 7200)), Answers::host_key(HostKeyDecision::Reject))
            .await
            .err()
            .unwrap();
        assert!(refused_because(e).starts_with("line 1 lists the key of the CA that signed the certificate (SHA256:"));

        // A file that is missing, or not a list, refuses every key.
        std::fs::write(&revoked, "not a key\n").unwrap();
        for _ in 0..2 {
            match connect_with(option.clone(), known.clone(), None, Answers::host_key(HostKeyDecision::AcceptOnce)).await.err().unwrap() {
                SshError::HostKey(ref h) if let HostKeyError::File { known_hosts, .. } = &**h => assert_eq!(known_hosts, &revoked),
                other => panic!("{other}"),
            }
            let _ = std::fs::remove_file(&revoked);
        }

        // A KRL, as `ssh-keygen -k` writes it for the host's public key.
        let public = d.join("host.pub");
        std::fs::write(&public, host.public_key().to_openssh().unwrap()).unwrap();
        let made =
            std::process::Command::new("ssh-keygen").arg("-q").arg("-k").arg("-f").arg(&revoked).arg(&public).stdin(std::process::Stdio::null()).status();
        if made.is_ok_and(|s| s.success()) {
            let e = connect_with(option.clone(), known.clone(), None, Answers::host_key(HostKeyDecision::AcceptOnce)).await.err().unwrap();
            assert!(refused_because(e).starts_with("it lists "));
        } else {
            eprintln!("no ssh-keygen to make a KRL with");
        }

        // A CA that signs with what CASignatureAlgorithms leaves out vouches for nothing: the
        // certificate is set aside, and the plain key asked about.
        let answers = Answers::host_key(HostKeyDecision::Reject);
        let options = "  CASignatureAlgorithms -ssh-ed25519\n".to_owned();
        assert!(connect_with(options, ca_line.clone(), Some(host_certificate(20, &["test-server"], 7200)), answers.clone()).await.is_err());
        assert_eq!(
            answers.host_keys()[0].certificate_set_aside.as_deref(),
            Some("its CA signed it with ssh-ed25519, which CASignatureAlgorithms does not allow")
        );
        let answers = Answers::host_key(HostKeyDecision::Reject);
        let options = "  CASignatureAlgorithms ssh-ed25519,rsa-sha2-512\n".to_owned();
        assert!(connect_with(options, ca_line.clone(), Some(host_certificate(20, &["test-server"], 7200)), answers.clone()).await.is_ok());
        assert!(answers.host_keys().is_empty());
        // Patterns stand for the algorithms they match, as in ssh: one that matches Ed25519
        // lets the CA vouch, one that matches only ECDSA does not.
        let answers = Answers::host_key(HostKeyDecision::Reject);
        let options = "  CASignatureAlgorithms ecdsa-sha2-*,ssh-ed*\n".to_owned();
        assert!(connect_with(options, ca_line.clone(), Some(host_certificate(20, &["test-server"], 7200)), answers.clone()).await.is_ok());
        assert!(answers.host_keys().is_empty());
        let answers = Answers::host_key(HostKeyDecision::Reject);
        let options = "  CASignatureAlgorithms ecdsa-sha2-*\n".to_owned();
        assert!(connect_with(options, ca_line, Some(host_certificate(20, &["test-server"], 7200)), answers.clone()).await.is_err());
        assert_eq!(
            answers.host_keys()[0].certificate_set_aside.as_deref(),
            Some("its CA signed it with ssh-ed25519, which CASignatureAlgorithms does not allow")
        );

        // A HostKeyAlias is looked up and matched against the principals in lower case, as
        // ssh lowers it: a certificate for `cert-host` is trusted under `HostKeyAlias
        // Cert-Host`, and one that lists only `Cert-Host` is set aside.
        let alias_ca = format!("@cert-authority cert-host {}\n", ca_key(20));
        let answers = Answers::host_key(HostKeyDecision::Reject);
        let options = "  HostKeyAlias Cert-Host\n".to_owned();
        assert!(connect_with(options.clone(), alias_ca.clone(), Some(host_certificate(20, &["cert-host"], 7200)), answers.clone()).await.is_ok());
        assert!(answers.host_keys().is_empty());
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_with(options, alias_ca, Some(host_certificate(20, &["Cert-Host"], 7200)), answers.clone()).await.is_err());
        assert_eq!(answers.host_keys()[0].certificate_set_aside.as_deref(), Some("it is for Cert-Host, not for cert-host"));
    }

    /// A server that has lost the key on record and presents one of another type is asked about
    /// with the types on record, which it was asked for first: the question can say that the
    /// recorded key is missing.
    #[tokio::test(flavor = "current_thread")]
    async fn a_key_of_another_type_comes_with_the_types_on_record() {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        std::fs::write(&env.known_hosts, "test-server ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQC7\n").unwrap();
        let hop = Hop { known_hosts: HostKeyFiles::single(env.known_hosts.clone()), ..test_hop(stored_password("right")) };
        let answers = Answers::host_key(HostKeyDecision::Reject);
        assert!(connect_to(TestServer::default(), &env, &hop, answers.clone()).await.is_err());
        let asked = answers.host_keys();
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].key_type.as_str(), asked[0].other_known_types.as_slice()), ("ssh-ed25519", &["ssh-rsa".to_owned()][..]));
    }

    /// A channel the server opens is refused, whatever its kind, and the session goes on: the
    /// channels this side opens work as before. Before, russh accepted every one of them.
    #[tokio::test(flavor = "current_thread")]
    async fn channels_the_server_opens_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (opens, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let server = TestServer { opens: Some(opens), ..Default::default() };
        let env = test_env(dir.path());
        let session = opened(connect_to(server, &env, &test_hop(stored_password("right")), Answers::new(None, None)).await);
        let answers = tokio::time::timeout(Duration::from_secs(20), answers.recv()).await.unwrap().unwrap();
        assert_eq!(answers.len(), 7);
        for (kind, refused) in answers {
            assert!(refused, "{kind}");
        }
        assert!(session.open_direct("fast", 5432, Duration::from_secs(10)).await.is_ok());
    }

    /// Certificates are asked for ahead of every plain key only for a host a CA line names,
    /// in OpenSSH's order and without SHA-1 RSA.
    #[test]
    fn certificates_are_asked_for_only_where_a_ca_vouches() {
        let algs = certificate_algorithms();
        assert_eq!(algs[0], Algorithm::Ed25519);
        assert!(!algs.contains(&Algorithm::Rsa { hash: None }));
        assert!(algs.contains(&Algorithm::Rsa { hash: Some(HashAlg::Sha512) }));
        let names: Vec<String> = algs.iter().map(Algorithm::to_certificate_type).collect();
        assert_eq!(names[0], "ssh-ed25519-cert-v01@openssh.com");
        assert_eq!(names.last().unwrap(), "rsa-sha2-256-cert-v01@openssh.com");
    }

    /// The key types known_hosts holds for a host are asked for first, the rest after them.
    #[test]
    fn host_key_types_on_record_come_first() {
        let order = host_key_order(&["ssh-rsa".to_owned()]);
        assert!(matches!(order[0], Algorithm::Rsa { .. }));
        assert!(matches!(order[2], Algorithm::Rsa { .. }));
        assert_eq!(order.len(), russh::Preferred::DEFAULT.key.len());
        assert_eq!(order[3], Algorithm::Ed25519);
        assert_eq!(host_key_order(&[]), russh::Preferred::DEFAULT.key.to_vec());
    }
}
