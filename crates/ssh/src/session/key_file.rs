//! Key files in a login. What a file needs before it can be offered is decided once
//! ([`key_file_kind`]); its passphrase comes through the [`Remembered`] policy; and an
//! encrypted key whose public half is known is decrypted, and signs ([`KeyFileSigner`]), only
//! once the server took that half, as `ssh` does.

use std::path::Path;
use std::sync::Arc;

use russh::MethodKind;
use russh::keys::agent::AgentIdentity;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKey};

use super::auth::{Attempt, KeyState, Login, Next, Outcome, Remembered};
use crate::prompt::{LoginTarget, Prompter};
use crate::{Secret, SshError};

/// The question a cancel stops, in the error text.
const PASSPHRASE: &str = "key passphrase";

impl<'a> Login<'a> {
    /// Logs in with the key file `path`; `passphrase` is its remembered passphrase. The file
    /// is noted in the log whatever comes of it, so that it is offered once.
    pub(super) async fn key_file(&mut self, path: &Path, passphrase: Option<Secret>) -> Result<Outcome, SshError> {
        let mut secret = Remembered::new(passphrase);
        match key_file_kind(path) {
            KeyFileKind::Encrypted(Some(public)) => {
                return self.encrypted_key_file(path, public, secret).await;
            }
            KeyFileKind::Encrypted(None) => return self.locked_key_file(path, secret).await,
            KeyFileKind::Plain => {}
        }
        let shown = path.display();
        let first = secret.remembered();
        let cannot_read = |why: &dyn std::fmt::Display| Outcome::Unusable(format!("cannot read key file {shown}: {why}"));
        let key = match russh::keys::load_secret_key(path, first.as_ref().map(Secret::expose)) {
            Ok(k) => k,
            Err(russh::keys::Error::IO(io)) => return Ok(self.passed_over(path, cannot_read(&io))),
            // Encrypted, or a remembered passphrase that does not open the key: one is asked
            // for. A key classed as plain can still be encrypted: ssh-key's strict reader
            // takes an encrypted OpenSSH key with text after its `-----END` line for an
            // unencrypted one, while russh reads it. This is how such a key logs in.
            Err(e) if first.is_some() || matches!(e, russh::keys::Error::KeyIsEncrypted) => {
                match unlock(path, &mut secret, &self.passphrase_question(path)).await {
                    Ok(k) => k,
                    Err(out) => return Ok(self.passed_over(path, out)),
                }
            }
            Err(e) => return Ok(self.passed_over(path, cannot_read(&e))),
        };
        self.offered(path);
        if !self.offers(MethodKind::PublicKey) {
            return Ok(Outcome::Failed);
        }
        self.offer_private_key(key).await
    }

    /// Notes `path` as offered.
    fn offered(&mut self, path: &Path) {
        self.note(Attempt::Key { path: path.to_owned(), state: KeyState::Offered });
    }

    /// Notes `path` as passed over, with what came of it: unusable, or its question cancelled.
    fn passed_over(&mut self, path: &Path, out: Outcome) -> Outcome {
        self.note(Attempt::Key { path: path.to_owned(), state: KeyState::PassedOver });
        out
    }

    /// Logs in with a key already read whole.
    async fn offer_private_key(&mut self, key: PrivateKey) -> Result<Outcome, SshError> {
        let hash = self.rsa_hash(key.algorithm().is_rsa()).await;
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        let r = self.handle.authenticate_publickey(self.hop.user.clone(), key).await.map_err(|e| self.session_err(e))?;
        Ok(self.result(r))
    }

    /// An encrypted key file whose public half cannot be read without the passphrase (PEM or
    /// PKCS#8 without a `.pub` file next to it): there is nothing to offer before the key is
    /// decrypted, so the passphrase is asked for first, as `ssh` does, though only when the
    /// server takes keys at all.
    async fn locked_key_file(&mut self, path: &Path, mut secret: Remembered) -> Result<Outcome, SshError> {
        if !self.offers(MethodKind::PublicKey) {
            self.offered(path);
            return Ok(Outcome::Failed);
        }
        let key = match unlock(path, &mut secret, &self.passphrase_question(path)).await {
            Ok(k) => k,
            Err(out) => return Ok(self.passed_over(path, out)),
        };
        self.offered(path);
        self.offer_private_key(key).await
    }

    /// An encrypted key file whose public half is known: the server is asked about that half
    /// first, and the key is decrypted only once the server would take it, as `ssh` does.
    /// So a host that does not know the key (a password-only jump host, say) costs no
    /// passphrase question.
    async fn encrypted_key_file(&mut self, path: &Path, public: PublicKey, secret: Remembered) -> Result<Outcome, SshError> {
        self.offered(path);
        if !self.offers(MethodKind::PublicKey) {
            return Ok(Outcome::Failed);
        }
        let hash = self.rsa_hash(public.algorithm().is_rsa()).await;
        let mut signer = KeyFileSigner { path, public: public.clone(), secret, question: self.passphrase_question(path) };
        let r = self.handle.authenticate_publickey_with(self.hop.user.clone(), public, hash, &mut signer).await;
        match r {
            Ok(r) => Ok(self.result(r)),
            Err(SignError::Key(out)) => Ok(out),
            Err(SignError::Lost) => Err(SshError::session(&self.hop.label, "lost during public key authentication")),
        }
    }

    /// How to ask for the passphrase of `path`: the profile's own when it is the file of its
    /// [`SshAuth::KeyFile`](crate::SshAuth::KeyFile), not when ssh_config or `ssh`'s defaults
    /// named it.
    fn passphrase_question(&self, path: &Path) -> PassphraseQuestion<'a> {
        let own = matches!(&self.hop.auth, crate::SshAuth::KeyFile { path: own, .. } if own == path);
        PassphraseQuestion { prompter: self.prompter, target: self.hop.target(), own }
    }
}

/// What a key file needs before it can be offered.
enum KeyFileKind {
    /// Not encrypted, or not readable as a key at all: it is read whole, and a failure to do
    /// so is reported then.
    Plain,
    /// Encrypted, with its public half when that can be read without the passphrase: from the
    /// key file itself in OpenSSH's format, which keeps it unencrypted, else from the `.pub`
    /// file next to it, as `ssh` does. Without it (PEM or PKCS#8 and no `.pub`), the key has
    /// to be decrypted before anything can be offered.
    Encrypted(Option<PublicKey>),
}

fn key_file_kind(path: &Path) -> KeyFileKind {
    let Ok(text) = std::fs::read_to_string(path) else {
        return KeyFileKind::Plain;
    };
    if text.contains("-----BEGIN OPENSSH PRIVATE KEY-----") {
        return match PrivateKey::from_openssh(text.trim()) {
            Ok(key) if key.is_encrypted() => KeyFileKind::Encrypted(Some(key.public_key().clone())),
            _ => KeyFileKind::Plain,
        };
    }
    let encrypted = text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----")
        || text.contains("Proc-Type: 4,ENCRYPTED")
        || (text.starts_with("PuTTY-User-Key-File-") && !text.contains("Encryption: none"));
    if !encrypted {
        return KeyFileKind::Plain;
    }
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    let public = std::fs::read_to_string(public).ok().and_then(|p| PublicKey::from_openssh(p.trim()).ok());
    KeyFileKind::Encrypted(public)
}

/// The way to ask for a key file's passphrase in a login: the prompter, who the login is for,
/// and whether the key is the profile's own (see [`Prompter`]).
struct PassphraseQuestion<'a> {
    prompter: &'a Arc<dyn Prompter>,
    target: LoginTarget,
    own: bool,
}

impl PassphraseQuestion<'_> {
    async fn ask(&self, path: &Path) -> Option<Secret> {
        self.prompter.key_passphrase(&self.target, path, self.own).await
    }
}

/// Decrypts an encrypted key file with the passphrases `secret` hands out: the remembered one,
/// else (or when that one does not open it) one asked for once. When it cannot be opened, the
/// key file's [`Outcome`]: [`Outcome::Cancelled`] with the passphrase question, or
/// [`Outcome::Unusable`] with why, which holds no passphrase.
async fn unlock(path: &Path, secret: &mut Remembered, question: &PassphraseQuestion<'_>) -> Result<PrivateKey, Outcome> {
    let shown = path.display();
    let wrong = || Outcome::Unusable(format!("cannot decrypt key file {shown} (wrong passphrase?)"));
    loop {
        match secret.next(|| question.ask(path)).await {
            Next::Remembered(secret) => {
                // When the remembered one does not open it, the next one is asked for.
                if let Ok(k) = russh::keys::load_secret_key(path, Some(secret.expose())) {
                    return Ok(k);
                }
            }
            Next::Asked(secret) => {
                return russh::keys::load_secret_key(path, Some(secret.expose())).map_err(|_| wrong());
            }
            Next::Refused => {
                return Err(Outcome::Unusable(format!(
                    "cannot read key file {shown}: the remembered passphrase does not decrypt it \
                     (wrong passphrase?)"
                )));
            }
            Next::Cancelled => return Err(Outcome::Cancelled(PASSPHRASE)),
            Next::Done => return Err(wrong()),
        }
    }
}

/// Signs for an encrypted key file once the server has taken its public half. Only then is
/// the key decrypted, through [`unlock`].
struct KeyFileSigner<'a> {
    path: &'a Path,
    /// The half the server took; the decrypted key must be its pair.
    public: PublicKey,
    secret: Remembered,
    question: PassphraseQuestion<'a>,
}

/// Why [`KeyFileSigner`] did not sign.
#[derive(Debug)]
enum SignError {
    /// The session ended.
    Lost,
    /// The key could not be opened or used: what comes of the key file in the login,
    /// [`Outcome::Cancelled`] or [`Outcome::Unusable`].
    Key(Outcome),
}

impl From<russh::SendError> for SignError {
    fn from(_: russh::SendError) -> Self {
        SignError::Lost
    }
}

impl KeyFileSigner<'_> {
    /// The SSH signature of `data` with `key`, the hash given for an RSA key.
    fn sign(key: &PrivateKey, hash: Option<russh::keys::HashAlg>, data: &[u8]) -> Result<Vec<u8>, russh::keys::ssh_key::Error> {
        use russh::keys::signature::Signer as _;
        use russh::keys::ssh_encoding::Encode as _;
        use russh::keys::ssh_key::private::KeypairData;
        let signature: russh::keys::ssh_key::Signature = match key.key_data() {
            KeypairData::Rsa(rsa) => (rsa, hash).try_sign(data)?,
            other => other.try_sign(data)?,
        };
        Ok(signature.encode_vec()?)
    }
}

impl russh::Signer for KeyFileSigner<'_> {
    type Error = SignError;

    /// `to_sign` comes back with the signature appended, which is what russh sends on.
    async fn auth_sign(&mut self, _key: &AgentIdentity, hash: Option<russh::keys::HashAlg>, mut to_sign: Vec<u8>) -> Result<Vec<u8>, SignError> {
        use russh::keys::ssh_encoding::Encode as _;
        let key = unlock(self.path, &mut self.secret, &self.question).await.map_err(SignError::Key)?;
        let shown = self.path.display();
        let unusable = |why: String| SignError::Key(Outcome::Unusable(why));
        if key.public_key().key_data() != self.public.key_data() {
            return Err(unusable(format!("key file {shown} does not match its public key ({shown}.pub)")));
        }
        let signature = Self::sign(&key, hash, &to_sign).map_err(|e| unusable(format!("cannot sign with key file {shown}: {e}")))?;
        signature.encode(&mut to_sign).map_err(|e| unusable(format!("cannot sign with key file {shown}: {e}")))?;
        Ok(to_sign)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_server::*;
    use super::*;
    use crate::SshAuth;
    use russh::keys::Algorithm;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::keys::ssh_key::{Cipher, Kdf, LineEnding};

    /// A remembered passphrase that does not open the key is asked for once.
    #[tokio::test(flavor = "current_thread")]
    async fn a_wrong_stored_passphrase_is_asked_for_once() {
        let dir = tempfile::tempdir().unwrap();
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&[9; 32]));
        let kdf = Kdf::Bcrypt { salt: vec![1; 16], rounds: 1 };
        let encrypted = key.encrypt_with(Cipher::Aes256Ctr, kdf, 0x5eed_5eed, "right").unwrap();
        let path = dir.path().join("id_test");
        std::fs::write(&path, encrypted.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let with = |p: &str| SshAuth::KeyFile { path: path.clone(), passphrase: Some(Secret::from(p)) };

        let answers = Answers::new(None, Some("right"));
        assert!(login(with("stale-secret"), answers.clone(), dir.path()).await.is_ok());
        assert_eq!(answers.asked(), ["passphrase"]);

        let answers = Answers::new(None, None);
        let e = login(with("stale-secret"), answers.clone(), dir.path()).await.err().unwrap();
        let text = e.to_string();
        assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
        assert!(text.contains("wrong passphrase") && !text.contains("stale-secret"), "{text}");

        let answers = Answers::new(None, None);
        assert!(login(with("right"), answers.clone(), dir.path()).await.is_ok());
        assert!(answers.asked().is_empty());
    }

    /// R13: an encrypted key file is offered by its public half first, which OpenSSH's format
    /// keeps unencrypted, and its passphrase is asked for only once the server takes that half,
    /// as `ssh` does. Before, Default auth asked for the passphrase of every encrypted default
    /// key on each connect, also to a host that knows none of them and takes a password.
    #[tokio::test(flavor = "current_thread")]
    async fn an_encrypted_key_is_unlocked_only_once_the_server_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted = dir.path().join("id_ed25519");
        let enc_public = write_encrypted_key(&encrypted, 8, "unlock");
        let other = write_key(&dir.path().join("id_other"), 4);
        let env = test_env(dir.path());
        let mut default_hop = test_hop(SshAuth::Default);
        default_hop.identity_files = vec![encrypted.clone()];
        let key_hop = test_hop(SshAuth::KeyFile { path: encrypted.clone(), passphrase: None });
        let knows = |keys: Vec<PublicKey>, m: &[MethodKind]| TestServer { methods: methods(m), keys, ..TestServer::default() };

        // A host that knows another key and takes a password: no passphrase question.
        let password_host = knows(vec![other.clone()], &[MethodKind::PublicKey, MethodKind::Password]);
        let answers = Answers::new(Some("right"), Some("unlock"));
        let r = connect_to(password_host, &env, &default_hop, answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["password"]);

        // The profile's own key file, which the host does not know: refused, no question.
        let answers = Answers::new(None, Some("unlock"));
        let e = connect_to(knows(vec![other], &[MethodKind::PublicKey]), &env, &key_hop, answers.clone()).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Auth, "{e}");
        assert!(answers.asked().is_empty(), "{:?}", answers.asked());

        // A host that knows the key: the passphrase is asked for then, and opens it.
        let takes = knows(vec![enc_public], &[MethodKind::PublicKey]);
        for hop in [&default_hop, &key_hop] {
            let answers = Answers::new(None, Some("unlock"));
            let r = connect_to(takes.clone(), &env, hop, answers.clone()).await;
            assert!(r.is_ok(), "{:?}", r.err());
            assert_eq!(answers.asked(), ["passphrase"]);
        }

        // A wrong one fails, and says so without the passphrase.
        let answers = Answers::new(None, Some("not-it"));
        let e = connect_to(takes.clone(), &env, &key_hop, answers.clone()).await.err().unwrap();
        let text = e.to_string();
        assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
        assert!(text.contains("wrong passphrase") && !text.contains("not-it"), "{text}");
        assert_eq!(answers.asked(), ["passphrase"]);

        // A remembered one opens it without a question.
        let answers = Answers::new(None, None);
        let stored = test_hop(SshAuth::KeyFile { path: encrypted.clone(), passphrase: Some(Secret::from("unlock")) });
        assert!(connect_to(takes, &env, &stored, answers.clone()).await.is_ok());
        assert!(answers.asked().is_empty());
    }

    /// R13: a key whose file encrypts its public half as well (PKCS#8) is offered by the
    /// `.pub` file next to it, so it too is unlocked only once the server takes it; a `.pub`
    /// that belongs to another key is reported.
    #[tokio::test(flavor = "current_thread")]
    async fn an_encrypted_pkcs8_key_is_offered_by_its_pub_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_pkcs8");
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&[6; 32]));
        let mut pem = Vec::new();
        russh::keys::encode_pkcs8_pem_encrypted(&key, b"unlock", 1, &mut pem).unwrap();
        std::fs::write(&path, &pem).unwrap();
        let pub_file = dir.path().join("id_pkcs8.pub");
        std::fs::write(&pub_file, key.public_key().to_openssh().unwrap()).unwrap();
        let other = write_key(&dir.path().join("id_other"), 4);
        let env = test_env(dir.path());
        let hop = test_hop(SshAuth::KeyFile { path: path.clone(), passphrase: None });
        let knows = |keys: Vec<PublicKey>| TestServer { methods: methods(&[MethodKind::PublicKey]), keys, ..TestServer::default() };

        let answers = Answers::new(None, Some("unlock"));
        let e = connect_to(knows(vec![other.clone()]), &env, &hop, answers.clone()).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Auth, "{e}");
        assert!(answers.asked().is_empty(), "{:?}", answers.asked());

        let answers = Answers::new(None, Some("unlock"));
        let r = connect_to(knows(vec![key.public_key().clone()]), &env, &hop, answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["passphrase"]);

        std::fs::write(&pub_file, other.to_openssh().unwrap()).unwrap();
        let answers = Answers::new(None, Some("unlock"));
        let e = connect_to(knows(vec![other]), &env, &hop, answers).await.err().unwrap();
        assert!(e.to_string().contains("does not match its public key"), "{e}");
    }

    /// R13: an encrypted PKCS#8 key without a `.pub` file has no public half to offer, so
    /// its passphrase is asked for first, as `ssh` does, and the key is then offered whole.
    /// Before, the login failed with "cannot read key file" without asking. A server that
    /// takes no keys costs no question, a remembered passphrase none either, and a wrong one
    /// says so without showing it.
    #[tokio::test(flavor = "current_thread")]
    async fn an_encrypted_key_without_a_public_half_is_unlocked_before_it_is_offered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_pkcs8");
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&[11; 32]));
        let mut pem = Vec::new();
        russh::keys::encode_pkcs8_pem_encrypted(&key, b"unlock", 1, &mut pem).unwrap();
        std::fs::write(&path, &pem).unwrap();
        let other = write_key(&dir.path().join("id_other"), 4);
        let env = test_env(dir.path());
        let with = |passphrase: Option<&str>| test_hop(SshAuth::KeyFile { path: path.clone(), passphrase: passphrase.map(Secret::from) });
        let knows = |keys: Vec<PublicKey>, m: &[MethodKind]| TestServer { methods: methods(m), keys, ..TestServer::default() };
        let takes = knows(vec![key.public_key().clone()], &[MethodKind::PublicKey]);

        let answers = Answers::new(None, Some("unlock"));
        let r = connect_to(takes.clone(), &env, &with(None), answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["passphrase"]);

        // A host that does not know the key: asked, as ssh asks, and refused.
        let answers = Answers::new(None, Some("unlock"));
        let e = connect_to(knows(vec![other], &[MethodKind::PublicKey]), &env, &with(None), answers.clone()).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Auth, "{e}");
        assert_eq!(answers.asked(), ["passphrase"]);

        // The question cancelled.
        let e = connect_to(takes.clone(), &env, &with(None), Answers::new(None, None)).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Cancelled, "{e}");

        // A wrong one, and a wrong remembered one that is asked for again once.
        let answers = Answers::new(None, Some("not-it"));
        let e = connect_to(takes.clone(), &env, &with(None), answers.clone()).await.err().unwrap();
        let text = e.to_string();
        assert!(text.contains("wrong passphrase") && !text.contains("not-it"), "{text}");
        assert_eq!(answers.asked(), ["passphrase"]);
        let answers = Answers::new(None, Some("unlock"));
        assert!(connect_to(takes.clone(), &env, &with(Some("stale-secret")), answers.clone()).await.is_ok());
        assert_eq!(answers.asked(), ["passphrase"]);

        // Remembered: no question.
        let answers = Answers::new(None, None);
        assert!(connect_to(takes.clone(), &env, &with(Some("unlock")), answers.clone()).await.is_ok());
        assert!(answers.asked().is_empty());

        // Default auth with the key among its files, to a host that takes only a password:
        // no passphrase question.
        let mut default_hop = test_hop(SshAuth::Default);
        default_hop.identity_files = vec![path.clone()];
        let answers = Answers::new(Some("right"), Some("unlock"));
        let r = connect_to(knows(Vec::new(), &[MethodKind::Password]), &env, &default_hop, answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["password"]);
        // ... and to one that takes it: unlocked, and in.
        let answers = Answers::new(None, Some("unlock"));
        assert!(connect_to(takes, &env, &default_hop, answers.clone()).await.is_ok());
        assert_eq!(answers.asked(), ["passphrase"]);
    }

    /// An encrypted OpenSSH key with text after its `-----END` line: ssh-key's strict reader
    /// takes it for an unencrypted key, and russh reads it all the same. Its passphrase is
    /// asked for, or the remembered one used, and a remembered one that does not open it is
    /// asked for once. Without that retry, the login failed with "The key is encrypted".
    #[tokio::test(flavor = "current_thread")]
    async fn an_encrypted_key_with_text_after_its_end_line_is_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_trailing");
        let public = write_encrypted_key(&path, 12, "unlock");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("a note after the key\n");
        std::fs::write(&path, text).unwrap();
        assert!(matches!(key_file_kind(&path), KeyFileKind::Plain));
        let env = test_env(dir.path());
        let server = TestServer { methods: methods(&[MethodKind::PublicKey]), keys: vec![public], ..TestServer::default() };
        let with = |passphrase: Option<&str>| test_hop(SshAuth::KeyFile { path: path.clone(), passphrase: passphrase.map(Secret::from) });

        let answers = Answers::new(None, Some("unlock"));
        let r = connect_to(server.clone(), &env, &with(None), answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["passphrase"]);

        let answers = Answers::new(None, None);
        let r = connect_to(server.clone(), &env, &with(Some("unlock")), answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(answers.asked().is_empty());

        let answers = Answers::new(None, Some("unlock"));
        let r = connect_to(server.clone(), &env, &with(Some("stale-secret")), answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["passphrase"]);

        // The question after a wrong remembered one cancelled: the error says why.
        let answers = Answers::new(None, None);
        let e = connect_to(server.clone(), &env, &with(Some("stale-secret")), answers.clone()).await.err().unwrap();
        let text = e.to_string();
        assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
        assert!(text.contains("the remembered passphrase does not decrypt it") && !text.contains("stale-secret"), "{text}");
        assert!(text.contains("Tried: key file"), "{text}");

        // Cancelled without a remembered one: a cancel. A wrong one typed: says so.
        let e = connect_to(server.clone(), &env, &with(None), Answers::new(None, None)).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Cancelled, "{e}");
        let e = connect_to(server, &env, &with(None), Answers::new(None, Some("not-it"))).await.err().unwrap();
        let text = e.to_string();
        assert!(text.contains("cannot decrypt key file") && !text.contains("not-it"), "{text}");
    }

    /// R13: the RSA path of [`KeyFileSigner`]. An encrypted RSA key the server takes is
    /// unlocked with one question and signs with the RSA hash the server asks for. With the
    /// wrong hash or key data the server would refuse the signature.
    #[tokio::test(flavor = "current_thread")]
    async fn an_encrypted_rsa_key_signs_once_the_server_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_rsa");
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Rsa { hash: None }).unwrap();
        let kdf = Kdf::Bcrypt { salt: vec![2; 16], rounds: 1 };
        let enc = key.encrypt_with(Cipher::Aes256Ctr, kdf, 0x5eed_5eed, "unlock").unwrap();
        std::fs::write(&path, enc.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let server = TestServer { methods: methods(&[MethodKind::PublicKey]), keys: vec![key.public_key().clone()], ..TestServer::default() };
        let hop = test_hop(SshAuth::KeyFile { path: path.clone(), passphrase: None });
        let answers = Answers::new(None, Some("unlock"));
        let r = connect_to(server.clone(), &test_env(dir.path()), &hop, answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["passphrase"]);

        // Through Default auth as well, as a key file of ssh's.
        let mut default_hop = test_hop(SshAuth::Default);
        default_hop.identity_files = vec![path];
        let answers = Answers::new(None, Some("unlock"));
        let r = connect_to(server, &test_env(dir.path()), &default_hop, answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.asked(), ["passphrase"]);
    }
}
