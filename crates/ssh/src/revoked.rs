//! ssh_config's `RevokedHostKeys`: a file of host keys that are trusted nowhere, read as
//! `ssh` reads it (`sshkey_check_revoked` in its `authfile.c`). A file that starts as a key
//! revocation list is one ([`krl`]); any other is a list of public keys, one per line, with
//! `#` comments.
//!
//! A host key is revoked when the file lists it; a host certificate when the file lists the
//! key inside it, or the key of the CA that signed it, or (in a KRL) its serial or key ID
//! under that CA. Keys are the same as `ssh` has them ([`crate::keys`]): a certificate line
//! stands for the key inside it. A file that cannot be read, a line that is no public key, or
//! a KRL that cannot be followed refuses the connection, as `ssh` refuses it: the list exists
//! to stop keys, and one that cannot be read cannot say a key is fine. For the same reason a
//! key that cannot be encoded, and so cannot be looked up in it, is refused too.

mod krl;

use std::path::{Path, PathBuf};

use russh::keys::Certificate;
use russh::keys::ssh_key::public::KeyData;

use crate::keys;
use krl::{Krl, KrlRevokes};

/// A `RevokedHostKeys` file, read.
#[derive(Clone, Debug)]
pub(crate) struct RevokedKeys {
    path: PathBuf,
    list: List,
}

#[derive(Clone, Debug)]
enum List {
    Krl(Krl),
    /// The plain key blob of each key line, with its line number.
    Keys(Vec<(usize, Vec<u8>)>),
}

impl RevokedKeys {
    /// Reads the file at `path`. The error says why it cannot be used, without the path.
    pub(crate) fn load(path: &Path) -> Result<RevokedKeys, String> {
        let data = std::fs::read(path).map_err(|e| format!("cannot read it: {e}"))?;
        let list = match krl::parse(&data).map_err(|e| format!("it is a key revocation list that cannot be read: {e}"))? {
            Some(k) => List::Krl(k),
            None => List::Keys(key_lines(&data)?),
        };
        Ok(RevokedKeys { path: path.to_owned(), list })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Why the file revokes the host key `key`, in words that follow "the file revokes it:";
    /// `None` when it does not.
    pub(crate) fn key(&self, key: &KeyData) -> Option<String> {
        let Some(blob) = keys::blob(key) else {
            return Some("the key cannot be encoded to look it up there".to_owned());
        };
        match &self.list {
            List::Krl(k) => k.key(&blob).map(|r| krl_words(&r, "the key")),
            List::Keys(lines) => lines.iter().find(|(_, b)| *b == blob).map(|(line, _)| format!("line {line} lists the key")),
        }
    }

    /// Why the file revokes the host certificate `cert`: its key, its CA's key, or itself;
    /// `None` when it does not.
    pub(crate) fn certificate(&self, cert: &Certificate) -> Option<String> {
        if let Some(why) = self.key(cert.public_key()) {
            return Some(why);
        }
        let Some(ca) = keys::blob(cert.signature_key()) else {
            return Some("the key of the CA that signed the certificate cannot be encoded to look it up there".to_owned());
        };
        let ca_fingerprint = keys::fingerprint(cert.signature_key());
        match &self.list {
            List::Krl(k) => k.key(&ca).map(|r| krl_words(&r, "the key of the CA that signed the certificate")).or_else(|| {
                k.certificate(&ca, cert.serial(), cert.key_id()).map(|r| format!("{} of the CA {ca_fingerprint}", krl_words(&r, "the certificate")))
            }),
            List::Keys(lines) => lines
                .iter()
                .find(|(_, b)| *b == ca)
                .map(|(line, _)| format!("line {line} lists the key of the CA that signed the certificate ({ca_fingerprint})")),
        }
    }
}

/// What a KRL entry revokes, about `what` ("the key", …).
fn krl_words(r: &KrlRevokes, what: &str) -> String {
    match r {
        KrlRevokes::Key => format!("it lists {what}"),
        KrlRevokes::KeySha1 => format!("it lists the SHA-1 hash of {what}"),
        KrlRevokes::KeySha256 => format!("it lists the SHA-256 hash of {what}"),
        KrlRevokes::Serial(n) => format!("it revokes serial {n}"),
        KrlRevokes::KeyId(id) => format!("it revokes the key ID \"{id}\""),
    }
}

/// The keys of a plain list, one per line as `ssh-keygen` writes them (`type base64
/// [comment]`, between them spaces or tabs, as `ssh` reads them), each with the blob of its
/// plain key ([`keys::blob`]) and its line number; blank lines and `#` comments are passed
/// over. A certificate line counts as the key inside it, as `ssh` compares keys there. Any
/// other line is an error, as it is to `ssh`, and so is a key that cannot be encoded: it could
/// not be compared, so the list could not stop it.
///
/// The file is taken line by line as bytes, as `ssh` reads it (`sshkey_in_file` in its
/// `authfile.c`): a comment in an encoding other than UTF-8 (a name in Latin-1) is no reason
/// to refuse every host. A key's type and base64 are ASCII, so a byte that is not text there
/// still makes the line no key; one in the comment after a key does not matter.
fn key_lines(data: &[u8]) -> Result<Vec<(usize, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for (i, raw) in data.split(|&b| b == b'\n').enumerate() {
        let line = raw.trim_ascii();
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let line = String::from_utf8_lossy(line);
        let mut fields = line.split_ascii_whitespace();
        let blob = match (fields.next(), fields.next()) {
            (Some(key_type), Some(b64)) => keys::plain_key_of_line(key_type, b64).and_then(|k| keys::blob(&k)),
            _ => None,
        };
        out.push((i + 1, blob.ok_or_else(|| format!("line {} is not a public key", i + 1))?));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
