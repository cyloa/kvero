use super::*;

use russh::keys::PrivateKey;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::ssh_key::private::Ed25519Keypair;

use crate::known_hosts::{CertificateStatus, HostKeyStatus, KnownHosts};
use crate::revoked::RevokedKeys;

/// A throwaway Ed25519 key, the same for the same `seed`.
fn throwaway(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

/// The public key of seed `seed`, as a key line holds it.
fn key(seed: u8) -> KeyData {
    throwaway(seed).public_key().key_data().clone()
}

/// A line's type and base64, as `ssh-keygen` writes them.
fn line(text: &str) -> (String, String) {
    let mut fields = text.split_whitespace().map(str::to_owned);
    (fields.next().unwrap(), fields.next().unwrap())
}

/// A host certificate for `db.example` of the key of seed `host`, signed by the CA of seed
/// `ca`, valid around `now`. `serial` tells two certificates of the same key apart.
fn certificate(host: u8, ca: u8, serial: u64) -> Certificate {
    let now = 1_800_000_000;
    let mut b = Builder::new([9u8; 32], key(host), now - 86_400, now + 86_400).unwrap();
    b.cert_type(CertType::Host).unwrap().key_id("test").unwrap().serial(serial).unwrap().valid_principal("db.example").unwrap();
    b.sign(&throwaway(ca)).unwrap()
}

/// A plain key line reads as that key, and its blob is the bytes the line's base64 holds:
/// what `ssh` compares, with no detour through text.
#[test]
fn a_plain_key_line_is_its_key() {
    let text = throwaway(7).public_key().to_openssh().unwrap();
    let (ty, b64) = line(&text);
    let read = plain_key_of_line(&ty, &b64).unwrap();
    assert_eq!(read, key(7));
    assert_eq!(blob(&read).unwrap(), data_encoding::BASE64.decode(b64.as_bytes()).unwrap());
    assert_eq!(blob(&read), throwaway(7).public_key().to_bytes().ok());
    assert_ne!(blob(&read), blob(&key(8)));
    assert_eq!(fingerprint(&read), throwaway(7).public_key().fingerprint(HashAlg::Sha256).to_string());
    assert!(fingerprint(&read).starts_with("SHA256:"));
}

/// A certificate is the same key as the plain key inside it, whether it comes as a line or as
/// key data, and not the same as the CA key that signed it, which has a blob of its own.
#[test]
fn a_certificate_is_the_key_inside_it() {
    let cert = certificate(7, 20, 1);
    let (ty, b64) = line(&cert.to_openssh().unwrap());
    assert!(ty.contains("-cert-"), "{ty}");
    let read = plain_key_of_line(&ty, &b64).unwrap();
    assert_eq!(read, key(7));
    assert_eq!(blob(&read), blob(&key(7)));
    let as_data = KeyData::from(cert.clone());
    assert_eq!(plain(&as_data), &key(7));
    assert_eq!(blob(&as_data), blob(&key(7)));
    assert_eq!(blob(cert.signature_key()), blob(&key(20)));
    assert_ne!(blob(cert.public_key()), blob(cert.signature_key()));
    // Another certificate of the same key is the same key too.
    assert_eq!(blob(&KeyData::from(certificate(7, 21, 2))), blob(&key(7)));
}

/// What is no key line is no key: a type that does not match the base64, base64 that is no
/// key, a certificate type for a plain key.
#[test]
fn a_line_that_is_no_key_reads_as_none() {
    let (_, b64) = line(&throwaway(7).public_key().to_openssh().unwrap());
    assert_eq!(plain_key_of_line("ssh-rsa", &b64), None);
    assert_eq!(plain_key_of_line("ssh-ed25519-cert-v01@openssh.com", &b64), None);
    assert_eq!(plain_key_of_line("ssh-ed25519", "AAAA"), None);
    assert_eq!(plain_key_of_line("ssh-ed25519", "not base64!"), None);
}

/// One rule in both places that revoke keys: an `@revoked` line in known_hosts and a line of
/// the `RevokedHostKeys` file that hold a certificate both revoke the plain key inside it, any
/// other certificate of that key, and a certificate that key signed as a CA; neither revokes
/// the CA that signed the revoked certificate.
#[test]
fn a_revoked_certificate_revokes_its_plain_key_in_both_lists() {
    let revoked = certificate(7, 20, 1).to_openssh().unwrap();
    let kh = KnownHosts::parse(&format!("@revoked * {revoked}\n"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("revoked");
    std::fs::write(&path, format!("{revoked}\n")).unwrap();
    let list = RevokedKeys::load(&path).unwrap();

    let plain_key = PublicKey::new(key(7), "");
    assert!(matches!(kh.check("db.example", &plain_key), HostKeyStatus::Revoked { line: 1, .. }));
    assert_eq!(list.key(&key(7)).as_deref(), Some("line 1 lists the key"));

    let other = certificate(7, 21, 2);
    let check =
        |cert: &Certificate| kh.check_certificate("db.example", "db.example", cert, 1_800_000_000, &crate::config::ca_signature_algorithms(None).unwrap());
    assert!(matches!(check(&other), CertificateStatus::KeyRevoked { line: 1, .. }));
    assert_eq!(list.certificate(&other).as_deref(), Some("line 1 lists the key"));

    let signed_by_it = certificate(8, 7, 3);
    assert!(matches!(check(&signed_by_it), CertificateStatus::AuthorityRevoked { line: 1, .. }));
    assert!(list.certificate(&signed_by_it).unwrap().starts_with("line 1 lists the key of the CA that signed the certificate"));

    assert_eq!(kh.check("db.example", &PublicKey::new(key(20), "")), HostKeyStatus::Unknown { other_types: Vec::new() });
    assert_eq!(list.key(&key(20)), None);
    assert_eq!(list.certificate(&certificate(9, 20, 4)), None);
}
