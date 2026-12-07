//! The fixtures in `fixtures/` were made by `fixtures/make.sh` with OpenSSH 10.6's
//! `ssh-keygen`: throwaway Ed25519 keys (their private halves were not kept), host
//! certificates for `test-server`, and `revoked.krl` from `spec` under the CA `ca.pub`. The
//! KRL has a certificates section with serial bitmaps, a range, a list and a key ID, and
//! sections of explicit keys, SHA-1 and SHA-256 hashes. `ssh-keygen -Q -f revoked.krl` says
//! of each file what the tests below expect.

use super::*;
use russh::keys::{HashAlg, PublicKey};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/", $name))
    };
}

fn key(text: &str) -> KeyData {
    PublicKey::from_openssh(text.trim()).unwrap().key_data().clone()
}

fn cert(text: &str) -> Certificate {
    Certificate::from_openssh(text.trim()).unwrap()
}

/// `bytes` written to a file in `dir`, read back as a `RevokedHostKeys` file.
fn load(dir: &Path, bytes: &[u8]) -> Result<RevokedKeys, String> {
    let path = dir.join("revoked");
    std::fs::write(&path, bytes).unwrap();
    RevokedKeys::load(&path)
}

/// The KRL that `ssh-keygen -k` wrote revokes what `ssh-keygen -Q` says it revokes, by
/// every kind of section, and nothing else.
#[test]
fn an_ssh_keygen_krl_revokes_what_ssh_keygen_says() {
    let dir = tempfile::tempdir().unwrap();
    let krl = load(dir.path(), include_bytes!("fixtures/revoked.krl")).unwrap();
    assert_eq!(krl.key(&key(fixture!("explicit.pub"))).as_deref(), Some("it lists the key"));
    assert_eq!(krl.key(&key(fixture!("sha1.pub"))).as_deref(), Some("it lists the SHA-1 hash of the key"));
    assert_eq!(krl.key(&key(fixture!("sha256.pub"))).as_deref(), Some("it lists the SHA-256 hash of the key"));
    for fine in [fixture!("fine.pub"), fixture!("ca.pub"), fixture!("ca2.pub")] {
        assert_eq!(krl.key(&key(fine)), None, "{fine}");
    }
    let ca = key(fixture!("ca.pub"));
    let ca_fp = PublicKey::new(ca, "").fingerprint(HashAlg::Sha256);
    let revoked = [
        (fixture!("c-serial5-cert.pub"), format!("it revokes serial 5 of the CA {ca_fp}")),
        (fixture!("c-serial15-cert.pub"), format!("it revokes serial 15 of the CA {ca_fp}")),
        (fixture!("c-serial1003-cert.pub"), format!("it revokes serial 1003 of the CA {ca_fp}")),
        (fixture!("c-serial300000-cert.pub"), format!("it revokes serial 300000 of the CA {ca_fp}")),
        (fixture!("c-serial900000-cert.pub"), format!("it revokes serial 900000 of the CA {ca_fp}")),
        (fixture!("c-id-cert.pub"), format!("it revokes the key ID \"revoked-id\" of the CA {ca_fp}")),
        (fixture!("c-explicit-key-cert.pub"), "it lists the key".to_owned()),
        (fixture!("c-ca3-cert.pub"), "it lists the key of the CA that signed the certificate".to_owned()),
    ];
    for (text, why) in revoked {
        assert_eq!(krl.certificate(&cert(text)), Some(why), "{text}");
    }
    // Serial 1004 is a gap in the bitmap, 3 is in no section, and serial 5 of another CA is
    // that CA's own.
    for fine in [fixture!("c-serial1004-cert.pub"), fixture!("c-serial3-cert.pub"), fixture!("c-ca2-serial5-cert.pub")] {
        assert_eq!(krl.certificate(&cert(fine)), None, "{fine}");
    }
}

/// A plain list revokes a key on one of its lines, a certificate whose key or CA key is on
/// one, with the line; comments and blank lines are passed over, and a certificate line
/// stands for the key inside it.
#[test]
fn a_plain_list_revokes_keys_and_the_certificates_of_listed_cas() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("# revoked by the admin\n\n{}\n  {}{}", fixture!("explicit.pub").trim(), fixture!("ca3.pub"), fixture!("c-serial5-cert.pub"));
    let list = load(dir.path(), text.as_bytes()).unwrap();
    assert_eq!(list.key(&key(fixture!("explicit.pub"))).as_deref(), Some("line 3 lists the key"));
    assert_eq!(list.key(&key(fixture!("fine.pub"))).as_deref(), Some("line 5 lists the key"));
    assert_eq!(list.key(&key(fixture!("sha1.pub"))), None);
    let ca3 = PublicKey::new(key(fixture!("ca3.pub")), "").fingerprint(HashAlg::Sha256);
    assert_eq!(list.certificate(&cert(fixture!("c-ca3-cert.pub"))).as_deref(), Some("line 5 lists the key"));
    let only_ca3 = load(dir.path(), fixture!("ca3.pub").as_bytes()).unwrap();
    assert_eq!(only_ca3.certificate(&cert(fixture!("c-ca3-cert.pub"))), Some(format!("line 1 lists the key of the CA that signed the certificate ({ca3})")));
    assert_eq!(only_ca3.certificate(&cert(fixture!("c-serial5-cert.pub"))), None);
    assert_eq!(list.path(), dir.path().join("revoked"));
}

/// What cannot be used refuses: a missing file, a line that is no key, a KRL that cannot be
/// followed.
#[test]
fn a_file_that_cannot_be_read_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(RevokedKeys::load(&dir.path().join("missing")).unwrap_err().starts_with("cannot read it"));
    let e = load(dir.path(), format!("{}not a key\n", fixture!("ca.pub")).as_bytes()).unwrap_err();
    assert_eq!(e, "line 2 is not a public key");
    let mut cut = include_bytes!("fixtures/revoked.krl").to_vec();
    cut.truncate(cut.len() - 5);
    assert!(load(dir.path(), &cut).unwrap_err().starts_with("it is a key revocation list that cannot be read"));
    assert!(load(dir.path(), &[0xff, 0xfe, 0]).is_err());
    assert!(load(dir.path(), b"").unwrap().key(&key(fixture!("ca.pub"))).is_none());
}

/// B99: a plain list is read line by line as bytes, as `ssh` reads it (`sshkey_in_file` in
/// its `authfile.c`): a comment line in Latin-1, or Latin-1 in the comment after a key, is
/// passed over. A key line that is not a key still refuses. Before, one byte that is not
/// UTF-8 anywhere in the file refused every host.
#[test]
fn a_plain_list_with_latin1_comments_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = b"# J\xf6rg's old laptop\n".to_vec();
    bytes.extend_from_slice(fixture!("explicit.pub").trim().as_bytes());
    bytes.extend_from_slice(b" j\xf6rg@laptop\n");
    bytes.extend_from_slice(fixture!("fine.pub").as_bytes());
    let list = load(dir.path(), &bytes).unwrap();
    assert_eq!(list.key(&key(fixture!("explicit.pub"))).as_deref(), Some("line 2 lists the key"));
    assert_eq!(list.key(&key(fixture!("fine.pub"))).as_deref(), Some("line 3 lists the key"));
    assert_eq!(list.key(&key(fixture!("sha1.pub"))), None);
    let mut bad = b"# fine\n".to_vec();
    bad.extend_from_slice(fixture!("fine.pub").replacen("AAAA", "AA\u{f6}A", 1).as_bytes());
    assert_eq!(load(dir.path(), &bad).unwrap_err(), "line 2 is not a public key");
    let mut latin1_key = b"ssh-ed25519 AAAA\xf6\n".to_vec();
    latin1_key.splice(0..0, b"\n".iter().copied());
    assert_eq!(load(dir.path(), &latin1_key).unwrap_err(), "line 2 is not a public key");
}

/// The fields of a key line may be apart by tabs or several spaces, as `ssh` reads them
/// (`sshkey_read` in its `sshkey.c`). Before, such a line was no public key, and the list
/// refused every host.
#[test]
fn key_fields_apart_by_tabs_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let (key_type, rest) = fixture!("explicit.pub").trim().split_once(' ').unwrap();
    let list = load(dir.path(), format!("{key_type}\t  {rest}\n").as_bytes()).unwrap();
    assert_eq!(list.key(&key(fixture!("explicit.pub"))).as_deref(), Some("line 1 lists the key"));
}

/// A hostile KRL neither panics nor hangs the reader: every cut of the `ssh-keygen` fixture
/// and every byte of it changed to a few telling values is read, or refused, and a key and
/// a certificate are then looked up in what was read.
#[test]
fn damaged_krls_neither_panic_nor_hang() {
    let base = include_bytes!("fixtures/revoked.krl");
    let probe_key = keys::blob(&key(fixture!("explicit.pub"))).unwrap();
    let probe_cert = cert(fixture!("c-serial5-cert.pub"));
    let ca = keys::blob(probe_cert.signature_key()).unwrap();
    let read = |bytes: &[u8]| {
        if let Ok(Some(k)) = krl::parse(bytes) {
            let _ = k.key(&probe_key);
            let _ = k.certificate(&ca, probe_cert.serial(), probe_cert.key_id());
        }
    };
    for cut in 0..base.len() {
        read(&base[..cut]);
    }
    for i in 0..base.len() {
        for v in [0u8, 1, 0x7f, 0x80, 0xff] {
            let mut m = base.to_vec();
            m[i] = v;
            read(&m);
        }
    }
}
