//! Checking a server's host key against OpenSSH `known_hosts` files, and adding one. A host is
//! looked up, and added, under one name: its [`lookup_name`].
//!
//! Understands plain host lists with wildcards and negation, hashed entries (`|1|salt|hash`),
//! `[host]:port` for ports other than 22, and the `@revoked` and `@cert-authority` markers, in
//! the user's files and the machine's alike.
//!
//! An `@cert-authority` line names a certificate authority (CA) whose host certificates are
//! trusted for the hosts its patterns match; its key is never taken for a host key itself. A
//! host certificate is checked as OpenSSH checks it ([`KnownHosts::check_certificate`],
//! following `check_host_key` in its `sshconnect.c`, `check_hostkeys_by_key_or_type` in
//! `hostfile.c`, and `cert_parse` and `sshkey_cert_check_host` in `sshkey.c`): a certificate
//! whose signature does not verify, or whose key or CA key is `@revoked`, is refused; one that
//! fails any other check is set aside, and the key inside it is checked as a plain host key.
//! An `@revoked` line compares keys as `ssh` does (`sshkey_equal_public`, [`crate::keys`]): one
//! that holds a certificate revokes the key inside it, wherever that key turns up.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use data_encoding::BASE64;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{Algorithm, Certificate, PublicKey};
use sha1::Sha1;

use kvero_platform::paths;
use kvero_platform::time::utc_date;

use crate::{keys, pattern, text};

/// What the known_hosts file says about a host and the key it presented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// An entry for this host holds exactly this key.
    Known,
    /// The host has an entry with a key of the same type, but a different key: either the
    /// server was reinstalled or someone is in between. `file` is the file that holds the
    /// entry (empty for text given to [`KnownHosts::parse`]). `trusted` is the fingerprint of
    /// the key on record, so the user can compare it with the presented one; `None` when the
    /// stored key cannot be read as a key.
    Changed { file: PathBuf, line: usize, trusted: Option<String> },
    /// The key is marked `@revoked`, in `file`.
    Revoked { file: PathBuf, line: usize },
    /// No entry with this key type. `other_types` lists key types that are known for the host
    /// (an older client may have stored its RSA key while the server now offers Ed25519).
    Unknown { other_types: Vec<String> },
    /// The key cannot be encoded ([`keys::blob`]), so it can be compared with no entry: not
    /// with one that trusts it, and not with an `@revoked` one either. It is refused, not asked
    /// about.
    Unencodable,
}

/// What a host certificate is to the known_hosts files ([`KnownHosts::check_certificate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertificateStatus {
    /// A CA line for the host holds the key that signed it, and it passes every check.
    Trusted,
    /// Not taken, for `reason`: the key inside it is to be checked as a plain host key, as
    /// `ssh` then does.
    PlainKey { reason: SetAside },
    /// The certificate's signature does not verify with the CA key it names. `ssh` cannot even
    /// read such a certificate, and ends the connection.
    BadSignature,
    /// The key inside the certificate is marked `@revoked`, in `file`.
    KeyRevoked { file: PathBuf, line: usize },
    /// The CA key that signed it is marked `@revoked`, in `file`.
    AuthorityRevoked { file: PathBuf, line: usize },
}

/// Why a host certificate was set aside for the plain key inside it
/// ([`CertificateStatus::PlainKey`]). Its text is one plain clause, for "The host's
/// certificate was not used: …", which the unknown-host question shows; `ssh` prints its own
/// words for the same checks above its question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetAside {
    /// No `@cert-authority` line for `name` holds the CA key (`authority`, a fingerprint)
    /// that signed it.
    UnknownAuthority { name: String, authority: String },
    /// A user certificate.
    NotHostCertificate,
    /// Valid only from `from`, a Unix time.
    NotYetValid { from: u64 },
    /// Valid only until `until`, a Unix time, which has passed.
    Expired { until: u64 },
    /// It lists no principals: a certificate for every host, which OpenSSH 10.3 stopped
    /// honouring.
    NoPrincipals,
    /// `name` is not among its principals, `listed`.
    OtherNames { name: String, listed: Vec<String> },
    /// It has critical options, which no host certificate may have.
    CriticalOptions(Vec<String>),
    /// Its CA signed it with `algorithm`, which `CASignatureAlgorithms` does not allow.
    Algorithm { algorithm: String },
}

impl std::fmt::Display for SetAside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetAside::UnknownAuthority { name, authority } => {
                write!(f, "no @cert-authority line for {name} holds the key of the CA that signed it ({authority})")
            }
            SetAside::NotHostCertificate => f.write_str("it is a user certificate, not a host certificate"),
            SetAside::NotYetValid { from } => write!(f, "it is valid only from {}", utc_date(*from)),
            SetAside::Expired { until } => write!(f, "it expired on {}", utc_date(*until)),
            SetAside::NoPrincipals => f.write_str("it names no host"),
            SetAside::OtherNames { name, listed } => write!(f, "it is for {}, not for {name}", listed.join(", ")),
            SetAside::CriticalOptions(names) => write!(f, "it has critical options ({}), which a host certificate may not have", names.join(", ")),
            SetAside::Algorithm { algorithm } => {
                write!(f, "its CA signed it with {algorithm}, which CASignatureAlgorithms does not allow")
            }
        }
    }
}

/// What a line's marker makes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    /// A host key.
    None,
    /// `@revoked`: a key that is trusted nowhere.
    Revoked,
    /// `@cert-authority`: a CA whose host certificates are trusted for the line's hosts.
    CertAuthority,
}

#[derive(Clone, Debug)]
struct Entry {
    /// Which of [`KnownHosts::files`] the entry is in.
    file: usize,
    line: usize,
    marker: Marker,
    hosts: Hosts,
    key_type: String,
    key_blob: Vec<u8>,
    /// The blob of the plain key the line holds ([`keys::blob`]): of the key inside it for a
    /// certificate line. `@revoked` lines are compared by it, as `ssh` compares them with
    /// `sshkey_equal_public`, which reads the key inside a certificate. A line that reads as no
    /// key at all has `key_blob` here, so it still revokes that very blob; `None` for a key
    /// that cannot be encoded, which is the same as no key that can.
    plain_blob: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
enum Hosts {
    Patterns(Vec<String>),
    Hashed { salt: Vec<u8>, hash: Vec<u8> },
}

/// One parsed known_hosts file, or several read as one ([`KnownHosts::load_files`]).
#[derive(Clone, Debug, Default)]
pub struct KnownHosts {
    /// The files the entries come from; none for parsed text.
    files: Vec<PathBuf>,
    entries: Vec<Entry>,
}

/// The known_hosts files that apply to one host: the user's and the machine's, or those
/// ssh_config's `UserKnownHostsFile` and `GlobalKnownHostsFile` name in their place. A key is
/// looked up in all of them; a key the user accepts is added to the first user file, as `ssh`
/// does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostKeyFiles {
    /// Read, and the first one written to. Empty for `UserKnownHostsFile none`: then an
    /// accepted key cannot be kept.
    pub user: Vec<PathBuf>,
    /// The machine's files (`/etc/ssh/ssh_known_hosts`, …), or ssh_config's
    /// `GlobalKnownHostsFile`: only read, never written to.
    pub global: Vec<PathBuf>,
}

impl HostKeyFiles {
    /// Just `path`, as when ssh_config names no file.
    #[cfg(test)]
    pub fn single(path: PathBuf) -> Self {
        HostKeyFiles { user: vec![path], global: Vec::new() }
    }

    /// Where an accepted key is added.
    pub fn write_to(&self) -> Option<&Path> {
        self.user.first().map(PathBuf::as_path)
    }
}

/// The name under which OpenSSH stores a host: `host` on port 22, else `[host]:port`, in lower
/// case as `ssh` writes and hashes it.
pub fn host_label(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

/// The name known_hosts holds a host's keys under: ssh_config's `HostKeyAlias` when there is
/// one (as `ssh` uses it: without the port, in lower case), else [`host_label`].
pub fn lookup_name(host: &str, port: u16, alias: Option<&str>) -> String {
    match alias {
        Some(a) => a.to_ascii_lowercase(),
        None => host_label(host, port),
    }
}

impl KnownHosts {
    /// Reads `path`; a missing file has no entries.
    #[cfg(test)]
    pub fn load(path: &Path) -> io::Result<Self> {
        Self::load_files(&HostKeyFiles::single(path.to_owned())).map_err(|(_, e)| e)
    }

    /// Reads all of `files` as one, the user files first, so that a lookup checks every one of
    /// them, as `ssh` does. A missing file has no entries. A user file that cannot be read is
    /// an error, with its path: the user is told rather than asked about a key the file may
    /// hold. A global file that cannot be read is passed over, as `ssh` does. A byte that is not
    /// UTF-8 costs no file ([`text::read`]): the other lines count, the revoked keys among them.
    pub fn load_files(files: &HostKeyFiles) -> Result<Self, (PathBuf, io::Error)> {
        let mut out = KnownHosts::default();
        for (path, user) in files.user.iter().map(|p| (p, true)).chain(files.global.iter().map(|p| (p, false))) {
            let text = match text::read(path) {
                Ok(t) => t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) if user => return Err((path.clone(), e)),
                Err(e) => {
                    log::debug!("known_hosts {} passed over: {e}", path.display());
                    continue;
                }
            };
            out.files.push(path.clone());
            out.parse_into(&text, out.files.len() - 1);
        }
        Ok(out)
    }

    /// Parses known_hosts text. Lines that cannot be read are skipped, as `ssh` does.
    #[cfg(test)]
    pub fn parse(text: &str) -> Self {
        let mut out = KnownHosts::default();
        out.parse_into(text, 0);
        out
    }

    /// Adds the entries of `text`, which is the file numbered `file`.
    fn parse_into(&mut self, text: &str, file: usize) {
        let entries = &mut self.entries;
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split_whitespace();
            let mut first = fields.next().unwrap_or_default();
            let mut marker = Marker::None;
            if let Some(m) = first.strip_prefix('@') {
                marker = match m {
                    "revoked" => Marker::Revoked,
                    "cert-authority" => Marker::CertAuthority,
                    _ => continue,
                };
                first = match fields.next() {
                    Some(f) => f,
                    None => continue,
                };
            }
            let (Some(key_type), Some(b64)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Ok(key_blob) = BASE64.decode(b64.as_bytes()) else {
                continue;
            };
            let hosts = if let Some(h) = first.strip_prefix("|1|") {
                let Some((salt, hash)) = h.split_once('|') else {
                    continue;
                };
                let (Ok(salt), Ok(hash)) = (BASE64.decode(salt.as_bytes()), BASE64.decode(hash.as_bytes())) else {
                    continue;
                };
                Hosts::Hashed { salt, hash }
            } else {
                Hosts::Patterns(first.split(',').map(str::to_owned).collect())
            };
            let plain_blob = match keys::plain_key_of_line(key_type, b64) {
                Some(plain) => keys::blob(&plain),
                None => Some(key_blob.clone()),
            };
            entries.push(Entry { file, line: i + 1, marker, hosts, key_type: key_type.to_owned(), key_blob, plain_blob });
        }
    }

    /// The file an entry is in, empty for parsed text.
    fn file_of(&self, e: &Entry) -> PathBuf {
        self.files.get(e.file).cloned().unwrap_or_default()
    }

    /// Looks up `key` under `name`, a [`lookup_name`].
    pub fn check(&self, name: &str, key: &PublicKey) -> HostKeyStatus {
        let Some(blob) = keys::blob(key.key_data()) else {
            return HostKeyStatus::Unencodable;
        };
        let key_type = keys::plain(key.key_data()).algorithm().as_str().to_owned();
        // A revoked key stays revoked whichever host it turns up on, and also when an entry
        // written before the revocation still trusts it: revoking comes after trusting.
        if let Some(e) = self.revoked(&blob) {
            return HostKeyStatus::Revoked { file: self.file_of(e), line: e.line };
        }
        let mut changed = None;
        let mut other_types = Vec::new();
        for e in self.host_keys(name) {
            if e.key_blob == blob {
                return HostKeyStatus::Known;
            }
            if e.key_type == key_type {
                changed.get_or_insert(e);
            } else if !other_types.contains(&e.key_type) {
                other_types.push(e.key_type.clone());
            }
        }
        match changed {
            Some(e) => HostKeyStatus::Changed {
                file: self.file_of(e),
                line: e.line,
                trusted: PublicKey::from_bytes(&e.key_blob).ok().map(|k| keys::fingerprint(k.key_data())),
            },
            None => HostKeyStatus::Unknown { other_types },
        }
    }

    /// The key types held for `name`, in file order, each once: the client asks the server for
    /// these first, so a host on record only with, say, an RSA key is not met with an
    /// "unknown key" question for the Ed25519 key it also has.
    pub fn key_types(&self, name: &str) -> Vec<String> {
        let mut types: Vec<String> = Vec::new();
        for e in self.host_keys(name) {
            if !types.contains(&e.key_type) {
                types.push(e.key_type.clone());
            }
        }
        types
    }

    /// The host key entries for `name`: neither revoked nor a CA.
    fn host_keys<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Entry> {
        self.entries.iter().filter(move |e| e.marker == Marker::None && e.matches(name))
    }

    /// The `@revoked` entry of the plain key `blob` ([`keys::blob`]), whichever host it names:
    /// a revoked key stays revoked wherever it turns up. A line that holds a certificate
    /// revokes the key inside it.
    fn revoked(&self, blob: &[u8]) -> Option<&Entry> {
        self.entries.iter().find(|e| e.marker == Marker::Revoked && e.plain_blob.as_deref() == Some(blob))
    }

    /// Whether an `@cert-authority` line names `name`: then the client asks the server for a
    /// host certificate first, as `ssh` does (`order_hostkeyalgs` in its `sshconnect2.c`).
    pub fn has_cert_authority(&self, name: &str) -> bool {
        self.entries.iter().any(|e| e.marker == Marker::CertAuthority && e.matches(name))
    }

    /// Checks the host certificate `cert`, presented by the host known as `name` (a
    /// [`lookup_name`]), at the Unix time `now`, as OpenSSH does. `principal` is the name the
    /// certificate has to list ([`principal_name`]): unlike `name`, it never has a port.
    ///
    /// In OpenSSH's order: a signature that does not verify is refused, as `ssh` cannot even
    /// read the certificate then; so is a certificate whose key, or whose CA key, is
    /// `@revoked`. Every other failure leaves the plain key inside it to be checked: no
    /// `@cert-authority` line for `name` with the CA key, not a host certificate, not yet or
    /// no longer valid, no principals (a "golden ticket" that OpenSSH 10.3 stopped honouring),
    /// `principal` not among them (each a pattern with `*` and `?`, as OpenSSH matches host
    /// principals), critical options (none are defined for host certificates), or a signature
    /// algorithm outside `ca_algorithms`, ssh_config's `CASignatureAlgorithms` (OpenSSH's
    /// default has no SHA-1 RSA and no DSA); each is a pattern, as `ssh` matches them.
    pub fn check_certificate(&self, name: &str, principal: &str, cert: &Certificate, now: u64, ca_algorithms: &[String]) -> CertificateStatus {
        if cert.verify_signature().is_err() {
            return CertificateStatus::BadSignature;
        }
        // The signature covers the encoding of both keys, so a certificate whose keys cannot
        // be encoded has not been verified: it is refused as one whose signature does not
        // verify, before anything could take "no line matches" for "not revoked".
        let (Some(key), Some(ca)) = (keys::blob(cert.public_key()), keys::blob(cert.signature_key())) else {
            return CertificateStatus::BadSignature;
        };
        if let Some(e) = self.revoked(&key) {
            return CertificateStatus::KeyRevoked { file: self.file_of(e), line: e.line };
        }
        if let Some(e) = self.revoked(&ca) {
            return CertificateStatus::AuthorityRevoked { file: self.file_of(e), line: e.line };
        }
        let plain = |reason: SetAside| CertificateStatus::PlainKey { reason };
        if !self.entries.iter().any(|e| e.marker == Marker::CertAuthority && e.key_blob == ca && e.matches(name)) {
            let authority = keys::fingerprint(cert.signature_key());
            return plain(SetAside::UnknownAuthority { name: name.to_owned(), authority });
        }
        if !cert.cert_type().is_host() {
            return plain(SetAside::NotHostCertificate);
        }
        if now < cert.valid_after() {
            return plain(SetAside::NotYetValid { from: cert.valid_after() });
        }
        if now >= cert.valid_before() {
            return plain(SetAside::Expired { until: cert.valid_before() });
        }
        let principals = cert.valid_principals();
        if principals.is_empty() {
            return plain(SetAside::NoPrincipals);
        }
        if !principals.iter().any(|p| pattern::wildcard(p, principal)) {
            return plain(SetAside::OtherNames { name: principal.to_owned(), listed: principals.to_vec() });
        }
        if !cert.critical_options().is_empty() {
            return plain(SetAside::CriticalOptions(cert.critical_options().keys().cloned().collect()));
        }
        let signed_with = cert.signature().algorithm();
        if !allowed_ca_signature(&signed_with, ca_algorithms) {
            return plain(SetAside::Algorithm { algorithm: signed_with.to_string() });
        }
        CertificateStatus::Trusted
    }
}

/// Whether a CA may sign host certificates with `alg`, by `allowed`, the patterns of
/// `CASignatureAlgorithms` (`sshkey_check_cert_sigtype` in OpenSSH's `sshkey.c`).
fn allowed_ca_signature(alg: &Algorithm, allowed: &[String]) -> bool {
    pattern::match_list(allowed.iter().map(String::as_str), alg.as_str(), false)
}

/// The name a host certificate has to list among its principals: ssh_config's `HostKeyAlias`
/// when there is one, else the host name. Both in lower case, as `ssh` compares them: it lowers
/// the alias once after reading its configuration (`ssh.c`) and the host in `ssh_login`, before
/// either reaches `sshkey_cert_check_host`, which then matches case for case. Never with a
/// port: a certificate names hosts, not ports.
pub fn principal_name(host: &str, alias: Option<&str>) -> String {
    alias.unwrap_or(host).to_ascii_lowercase()
}

impl Entry {
    fn matches(&self, label: &str) -> bool {
        match &self.hosts {
            Hosts::Patterns(p) => pattern::match_list(p.iter().map(String::as_str), label, true),
            Hosts::Hashed { salt, hash } => {
                let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(salt) else {
                    return false;
                };
                mac.update(label.as_bytes());
                mac.verify_slice(hash).is_ok()
            }
        }
    }
}

/// Whether a known_hosts line can hold `name`, a host name or a [`lookup_name`], as that one
/// host. The first field of a line is more than a name: `,` parts several, `*` and `?` stand for
/// any characters, white space ends the field, and a `!`, `|`, `#` or `@` in front makes it a
/// negation, a hash, a comment or a marker. A key saved under such a name would be trusted for
/// other hosts too, or for none. The error says what is wrong with the name, after "the host
/// name".
///
/// Those four signs mean nothing further into a name, and brackets, colons, `%` and letters of
/// any script never do, so `[host]:port`, `fe80::1%eth0` and `bücher.example` are names as ever.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let bad = |why: String| Err(format!("{name:?} cannot be used: {why}"));
    match name.chars().next() {
        None => return bad("it is empty".to_owned()),
        Some(c @ ('!' | '|' | '#' | '@')) => return bad(format!("known_hosts does not read a name that starts with \"{c}\" as the name of a host")),
        Some(_) => {}
    }
    match name.chars().find(|c| matches!(c, ',' | '*' | '?') || c.is_whitespace() || c.is_control()) {
        None => Ok(()),
        Some(',') => bad("\",\" parts two names in known_hosts, so a key saved for it would be trusted for other hosts too".to_owned()),
        Some(c @ ('*' | '?')) => bad(format!("\"{c}\" stands for any characters in known_hosts, so a key saved for it would be trusted for other hosts too")),
        Some(_) => bad("it holds a space, a line break or another control character, which no host name has".to_owned()),
    }
}

/// The line [`append`] writes for `name`, a [`lookup_name`], and the plain key of `key`; an
/// error for a key that cannot be encoded, rather than a line that holds no key, and for a name
/// that would make it a line about other hosts ([`check_name`]).
pub fn entry_line(name: &str, key: &PublicKey) -> io::Result<String> {
    check_name(name).map_err(|why| io::Error::new(io::ErrorKind::InvalidInput, format!("the host name {why}")))?;
    let plain = keys::plain(key.key_data());
    let blob = keys::blob(plain).ok_or_else(|| io::Error::other("the key cannot be encoded"))?;
    Ok(format!("{name} {} {}", plain.algorithm().as_str(), BASE64.encode(&blob)))
}

/// Appends an entry for `name`, a [`lookup_name`], to the known_hosts file at `path`, creating
/// the file (and a private folder for it) when needed.
pub fn append(path: &Path, name: &str, key: &PublicKey) -> io::Result<()> {
    let line = entry_line(name, key)?;
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
        && !dir.exists()
    {
        paths::create_private_dir(dir)?;
    }
    let mut f = paths::open_private_file(path, false)?;
    // `open_private_file` does not append: go to the end, and start on a new line if the last
    // one was left open.
    let len = f.seek(SeekFrom::End(0))?;
    let mut prefix = "";
    if len > 0 {
        let mut r = fs::File::open(path)?;
        r.seek(SeekFrom::Start(len - 1))?;
        let mut last = [0u8];
        r.read_exact(&mut last)?;
        if last[0] != b'\n' {
            prefix = "\n";
        }
    }
    writeln!(f, "{prefix}{line}")
}

#[cfg(test)]
mod tests;
