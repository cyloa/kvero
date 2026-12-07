//! When two keys are the same key, as OpenSSH decides it for known_hosts and for the revoked
//! keys file (`sshkey_equal_public` in its `sshkey.c`): by the plain public key, a certificate
//! standing for the key inside it. Keys are compared by their blob, the wire encoding of that
//! plain key, which is what a known_hosts line or a key revocation list holds.
//!
//! A key that cannot be encoded has no blob, so it is the same as no other key. What that
//! means is for each check to say, and each fails closed: such a key is never a known host key,
//! and a revoked keys list cannot clear it.

use russh::keys::ssh_key::encoding::Encode;
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{Certificate, HashAlg, PublicKey};

/// The plain key `key` stands for: the key inside it when it is a certificate, else itself.
pub(crate) fn plain(key: &KeyData) -> &KeyData {
    match key.certificate() {
        Some(cert) => cert.public_key(),
        None => key,
    }
}

/// The blob of the plain key `key` stands for, as known_hosts and the revoked keys file
/// compare keys. `None` when it cannot be encoded: then it matches nothing.
pub(crate) fn blob(key: &KeyData) -> Option<Vec<u8>> {
    plain(key).encode_vec().ok()
}

/// The plain key of a key line, its type and base64 as known_hosts and `ssh-keygen` write them
/// (`ssh-ed25519 AAAA…`): the key itself, or the key inside a certificate. `None` when they read
/// as neither.
pub(crate) fn plain_key_of_line(key_type: &str, b64: &str) -> Option<KeyData> {
    let text = format!("{key_type} {b64}");
    match PublicKey::from_openssh(&text) {
        Ok(key) => Some(plain(key.key_data()).clone()),
        Err(_) => Certificate::from_openssh(&text).ok().map(|cert| cert.public_key().clone()),
    }
}

/// `SHA256:…`, as `ssh` and `ssh-keygen -l` show `key`. A key that cannot be encoded has no
/// fingerprint (ssh-key would panic computing one), and is called what it is instead.
pub(crate) fn fingerprint(key: &KeyData) -> String {
    match key.encode_vec() {
        Ok(_) => key.fingerprint(HashAlg::Sha256).to_string(),
        Err(_) => "(a key that cannot be encoded)".to_owned(),
    }
}

#[cfg(test)]
mod tests;
