use super::*;
use russh::keys::HashAlg;

// Two throwaway Ed25519 public keys, as `ssh-keygen` writes them.
const ED_A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAbc/Jt2fhIhO7PkCwYKoHdRZeSqBk7zz8hVjQyCNMyB";
const ED_B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEY3oe7esXTCoEsm715yPCzP2OevVZcLn6+AKySo0vdS";

fn key(s: &str) -> PublicKey {
    PublicKey::from_openssh(s).unwrap()
}

fn fingerprint(key: &PublicKey) -> String {
    keys::fingerprint(key.key_data())
}

/// `|1|salt|hash` for `label`, as `ssh-keygen -H` would write it.
fn hashed(label: &str, salt: &[u8]) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
    mac.update(label.as_bytes());
    let hash = mac.finalize().into_bytes();
    format!("|1|{}|{}", BASE64.encode(salt), BASE64.encode(&hash))
}

#[test]
fn plain_entry_known_and_changed() {
    let kh = KnownHosts::parse(&format!("# comment\n\ndb.example,10.0.0.5 {ED_A}\n"));
    assert_eq!(kh.check(&host_label("db.example", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(kh.check(&host_label("10.0.0.5", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(
        kh.check(&host_label("db.example", 22), &key(ED_B)),
        HostKeyStatus::Changed { file: PathBuf::new(), line: 3, trusted: Some(fingerprint(&key(ED_A))) }
    );
    assert_eq!(kh.check(&host_label("other", 22), &key(ED_A)), HostKeyStatus::Unknown { other_types: vec![] });
}

/// The fingerprint of the key on record is the one `ssh-keygen -lf` prints for it, and
/// differs from the presented key's.
#[test]
fn changed_names_the_trusted_fingerprint() {
    let kh = KnownHosts::parse(&format!("db {ED_A}\n"));
    let HostKeyStatus::Changed { trusted: Some(trusted), .. } = kh.check(&host_label("db", 22), &key(ED_B)) else {
        panic!("not changed");
    };
    assert!(trusted.starts_with("SHA256:"), "{trusted}");
    assert_eq!(trusted, fingerprint(&key(ED_A)));
    assert_ne!(trusted, fingerprint(&key(ED_B)));
}

#[test]
fn port_other_than_22_uses_brackets() {
    let kh = KnownHosts::parse(&format!("[db.example]:2222 {ED_A}\n"));
    assert_eq!(kh.check(&host_label("db.example", 2222), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(kh.check(&host_label("db.example", 22), &key(ED_A)), HostKeyStatus::Unknown { other_types: vec![] });
    assert_eq!(host_label("h", 22), "h");
    assert_eq!(host_label("h", 2200), "[h]:2200");
}

#[test]
fn hashed_entries() {
    let text = format!("{} {ED_A}\n{} {ED_A}\n", hashed("db.example", b"0123456789abcdefghij"), hashed("[127.0.0.1]:4022", b"saltsaltsaltsaltsalt"));
    let kh = KnownHosts::parse(&text);
    assert_eq!(kh.check(&host_label("db.example", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(kh.check(&host_label("127.0.0.1", 4022), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(
        kh.check(&host_label("127.0.0.1", 4022), &key(ED_B)),
        HostKeyStatus::Changed { file: PathBuf::new(), line: 2, trusted: Some(fingerprint(&key(ED_A))) }
    );
    assert!(matches!(kh.check(&host_label("db.other", 22), &key(ED_A)), HostKeyStatus::Unknown { .. }));
}

#[test]
fn wildcards_and_negation() {
    let kh = KnownHosts::parse(&format!("*.acme,!evil.acme {ED_A}\n"));
    assert_eq!(kh.check(&host_label("db.acme", 22), &key(ED_A)), HostKeyStatus::Known);
    assert!(matches!(kh.check(&host_label("evil.acme", 22), &key(ED_A)), HostKeyStatus::Unknown { .. }));
}

#[test]
fn other_key_type_is_not_a_change() {
    let rsa = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQC7";
    let kh = KnownHosts::parse(&format!("h {rsa}\n"));
    assert_eq!(kh.check(&host_label("h", 22), &key(ED_A)), HostKeyStatus::Unknown { other_types: vec!["ssh-rsa".into()] });
}

#[test]
fn revoked_and_cert_authority() {
    let kh = KnownHosts::parse(&format!("@cert-authority *.acme {ED_B}\n@revoked * {ED_A}\nh {ED_A}\n"));
    assert_eq!(kh.check(&host_label("h", 22), &key(ED_A)), HostKeyStatus::Revoked { file: PathBuf::new(), line: 2 });
    // The CA line is not a host key for db.acme.
    assert!(matches!(kh.check(&host_label("db.acme", 22), &key(ED_B)), HostKeyStatus::Unknown { .. }));
}

/// Revoking a key usually comes after trusting it: the `@revoked` line further down still
/// wins over the older entry.
#[test]
fn revoked_after_trusted() {
    let kh = KnownHosts::parse(&format!("db {ED_A}\n@revoked * {ED_A}\n"));
    assert_eq!(kh.check(&host_label("db", 22), &key(ED_A)), HostKeyStatus::Revoked { file: PathBuf::new(), line: 2 });
    assert!(kh.key_types("db").contains(&"ssh-ed25519".to_owned()));
}

/// `ssh` writes and hashes host names in lower case, so a name typed with capitals must
/// find those entries, also to report a changed key.
#[test]
fn host_names_are_lower_case() {
    let text = format!("{} {ED_A}\nPlain.Example {ED_A}\n", hashed("db.example", b"0123456789abcdefghij"));
    let kh = KnownHosts::parse(&text);
    assert_eq!(kh.check(&host_label("DB.Example", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(
        kh.check(&host_label("DB.example", 22), &key(ED_B)),
        HostKeyStatus::Changed { file: PathBuf::new(), line: 1, trusted: Some(fingerprint(&key(ED_A))) }
    );
    assert_eq!(kh.check(&host_label("plain.example", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(host_label("DB.Example", 2222), "[db.example]:2222");
    assert_eq!(lookup_name("db", 2222, Some("Prod-DB")), "prod-db");
    assert_eq!(lookup_name("db", 2222, None), "[db]:2222");
}

#[test]
fn key_types_of_a_host() {
    let rsa = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQC7";
    let kh = KnownHosts::parse(&format!("h {rsa}\nh,other {ED_A}\n@revoked h {ED_B}\nnot-h {ED_B}\n"));
    assert_eq!(kh.key_types("h"), ["ssh-rsa", "ssh-ed25519"]);
    assert!(kh.key_types("nobody").is_empty());
}

#[test]
fn garbage_lines_are_skipped() {
    let kh = KnownHosts::parse(&format!("onlyhost\nh ssh-ed25519 !!notbase64\nh {ED_A}\n"));
    assert_eq!(kh.check(&host_label("h", 22), &key(ED_A)), HostKeyStatus::Known);
}

#[test]
fn append_creates_and_continues_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/known_hosts");
    append(&path, &host_label("a", 22), &key(ED_A)).unwrap();
    // A file whose last line has no newline gets one before the new entry.
    let mut text = fs::read_to_string(&path).unwrap();
    text.pop();
    fs::write(&path, &text).unwrap();
    append(&path, &host_label("b", 2200), &key(ED_B)).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text, format!("a {ED_A}\n[b]:2200 {ED_B}\n"));
    let kh = KnownHosts::load(&path).unwrap();
    assert_eq!(kh.check(&host_label("b", 2200), &key(ED_B)), HostKeyStatus::Known);

    // Under a HostKeyAlias the key is saved and found by the alias.
    append(&path, &lookup_name("b", 2200, Some("Alias")), &key(ED_A)).unwrap();
    let kh = KnownHosts::load(&path).unwrap();
    assert_eq!(kh.check("alias", &key(ED_A)), HostKeyStatus::Known);
    assert!(fs::read_to_string(&path).unwrap().ends_with(&format!("alias {ED_A}\n")));
}

/// A name that known_hosts would read as more than one host, as a pattern, or as no host at
/// all is not written, with the character that is wrong in the error, and the file stays as it
/// was: a key saved for `*` or `db,bank.example` would be trusted for other hosts.
#[test]
fn a_name_that_covers_other_hosts_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("known_hosts");
    let before = format!("other {ED_B}\n");
    fs::write(&path, &before).unwrap();
    for (name, says) in [
        ("db,bank.example", "\",\" parts two names"),
        ("[db,bank.example]:2222", "\",\" parts two names"),
        ("*", "\"*\" stands for any characters"),
        ("*.example", "\"*\" stands for any characters"),
        ("db?", "\"?\" stands for any characters"),
        ("!db", "starts with \"!\""),
        ("|1|c2FsdA==|aGFzaA==", "starts with \"|\""),
        ("#db", "starts with \"#\""),
        ("@cert-authority", "starts with \"@\""),
        ("db bank", "a space"),
        ("db\tbank", "a space"),
        ("db\n* ssh-ed25519", "a line break"),
        ("db\u{2028}bank", "a line break"),
        ("db\u{1b}[2J", "control character"),
        ("", "it is empty"),
    ] {
        let e = append(&path, name, &key(ED_A)).unwrap_err().to_string();
        assert!(e.starts_with("the host name ") && e.contains(says), "{name:?}: {e}");
        assert!(!e.contains(['\n', '\u{1b}']), "the name is shown, not acted on: {e:?}");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

/// Every name in use today is written, found again under itself, and under no other name:
/// addresses with a zone, `[host]:port`, names of any script, and an alias with a sign that
/// means something only in front.
#[test]
fn a_name_of_one_host_is_written_and_found() {
    let dir = tempfile::tempdir().unwrap();
    let names = [
        host_label("db.example", 22),
        host_label("DB_1.example", 2222),
        host_label("10.0.0.5", 22),
        host_label("fe80::1%eth0", 22),
        host_label("fe80::1%eth0", 2222),
        host_label("b\u{fc}cher.example", 22),
        host_label("xn--bcher-kva.example", 22),
        lookup_name("db", 2222, Some("[db.example]:2200")),
        lookup_name("db", 22, Some("prod@lab#1")),
    ];
    for (i, name) in names.iter().enumerate() {
        let path = dir.path().join(i.to_string());
        append(&path, name, &key(ED_A)).unwrap();
        let kh = KnownHosts::load(&path).unwrap();
        for other in &names {
            let known = kh.check(other, &key(ED_A)) == HostKeyStatus::Known;
            assert_eq!(known, other == name, "saved for {name}, asked for {other}");
        }
    }
}

/// L5: several files read as one, user files first: a key is known from any of them, a
/// changed or revoked one is reported with the file that says so, and a missing file is
/// empty. A user file that cannot be read is an error; a global one is passed over, as
/// `ssh` does.
#[test]
fn several_files_are_read_as_one() {
    let dir = tempfile::tempdir().unwrap();
    let (user1, user2, global) = (dir.path().join("u1"), dir.path().join("u2"), dir.path().join("g"));
    fs::write(&user2, format!("# second\na {ED_A}\n")).unwrap();
    fs::write(&global, format!("b {ED_A}\n@revoked * {ED_B}\n")).unwrap();
    let files = HostKeyFiles { user: vec![user1.clone(), user2.clone()], global: vec![global.clone()] };
    let kh = KnownHosts::load_files(&files).unwrap();
    assert_eq!(kh.check(&host_label("a", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(kh.check(&host_label("b", 22), &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(kh.check(&host_label("b", 22), &key(ED_B)), HostKeyStatus::Revoked { file: global.clone(), line: 2 });
    fs::write(&global, format!("a {ED_B}\n")).unwrap();
    let kh = KnownHosts::load_files(&HostKeyFiles { user: vec![user1.clone()], global: vec![global.clone()] }).unwrap();
    assert_eq!(kh.check(&host_label("a", 22), &key(ED_A)), HostKeyStatus::Changed { file: global.clone(), line: 1, trusted: Some(fingerprint(&key(ED_B))) });
    assert_eq!(files.write_to(), Some(user1.as_path()));
    assert_eq!(HostKeyFiles::default().write_to(), None);

    // A folder in place of a file cannot be read.
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let kh = KnownHosts::load_files(&HostKeyFiles { user: vec![user2.clone()], global: vec![folder.clone()] }).unwrap();
    assert_eq!(kh.check(&host_label("a", 22), &key(ED_A)), HostKeyStatus::Known);
    let e = KnownHosts::load_files(&HostKeyFiles { user: vec![folder.clone(), user2], global: Vec::new() }).unwrap_err();
    assert_eq!(e.0, folder);
}

/// A comment in Latin-1 costs no file, the machine's or the user's: what the other lines trust
/// and revoke holds, under their own line numbers. Before, the machine's file was dropped
/// without a word, its `@revoked` lines with it, and the user's refused every host. A user's
/// file in UTF-16 (PowerShell's `>` writes one) is still an error, as nothing in it counts.
#[test]
fn a_file_that_is_not_utf8_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (user, global) = (dir.path().join("user"), dir.path().join("global"));
    let latin1 = |line: String| [b"# J\xf6rgs Rechner\n", line.as_bytes(), b" j\xf6rg@laptop\n"].concat();
    fs::write(&user, latin1(format!("a {ED_A}"))).unwrap();
    fs::write(&global, latin1(format!("@revoked * {ED_B}"))).unwrap();
    let files = HostKeyFiles { user: vec![user.clone()], global: vec![global.clone()] };
    let kh = KnownHosts::load_files(&files).unwrap();
    assert_eq!(kh.check("a", &key(ED_A)), HostKeyStatus::Known);
    assert_eq!(kh.check("a", &key(ED_B)), HostKeyStatus::Revoked { file: global, line: 2 });

    let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain(format!("a {ED_A}\r\n").bytes().flat_map(|b| [b, 0])).collect();
    fs::write(&user, utf16).unwrap();
    let (path, e) = KnownHosts::load_files(&files).unwrap_err();
    assert_eq!(path, user);
    assert!(e.to_string().contains("UTF-16"), "{e}");
}

#[test]
fn fingerprint_format() {
    assert!(fingerprint(&key(ED_A)).starts_with("SHA256:"));
}

// -----------------------------------------------------------------------------------------
// Host certificates

use russh::keys::PrivateKey;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::ssh_key::private::Ed25519Keypair;

/// A throwaway Ed25519 key, the same for the same `seed`.
fn throwaway(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

/// The time the certificate tests check at, and a day.
const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

/// OpenSSH's default `CASignatureAlgorithms`.
fn defaults() -> Vec<String> {
    crate::config::ca_signature_algorithms(None).unwrap()
}

/// What a test certificate is made of; [`Cert::sign`] makes it.
struct Cert {
    host: u8,
    ca: u8,
    kind: CertType,
    principals: Vec<&'static str>,
    after: u64,
    before: u64,
    critical: bool,
}

impl Default for Cert {
    fn default() -> Self {
        Cert { host: 7, ca: 20, kind: CertType::Host, principals: vec!["db.example"], after: NOW - DAY, before: NOW + DAY, critical: false }
    }
}

impl Cert {
    fn sign(self) -> Certificate {
        let host = throwaway(self.host);
        let mut b = Builder::new([9u8; 32], host.public_key().key_data().clone(), self.after, self.before).unwrap();
        b.cert_type(self.kind).unwrap().key_id("test").unwrap();
        if self.principals.is_empty() {
            b.all_principals_valid().unwrap();
        }
        for p in &self.principals {
            b.valid_principal(*p).unwrap();
        }
        if self.critical {
            b.critical_option("force-command", "/bin/true").unwrap();
        }
        b.sign(&throwaway(self.ca)).unwrap()
    }
}

/// The known_hosts line text of a throwaway key: `ssh-ed25519 AAAA…`.
fn line_key(seed: u8) -> String {
    throwaway(seed).public_key().to_openssh().unwrap()
}

/// The CA of seed 20 for `*.example`, and an unrelated host key.
fn with_ca() -> KnownHosts {
    KnownHosts::parse(&format!("other.example {ED_A}\n@cert-authority *.example,!evil.example {}\n", line_key(20)))
}

fn plain_key(status: CertificateStatus) -> String {
    match status {
        CertificateStatus::PlainKey { reason } => reason.to_string(),
        other => panic!("not set aside for the plain key: {other:?}"),
    }
}

/// A host certificate signed by a CA that an `@cert-authority` line holds for the host,
/// valid now and naming the host, is trusted. The CA line is not a host key.
#[test]
fn a_certificate_from_the_hosts_ca_is_trusted() {
    let kh = with_ca();
    let cert = Cert::default().sign();
    assert_eq!(kh.check_certificate("db.example", "db.example", &cert, NOW, &defaults()), CertificateStatus::Trusted);
    assert_eq!(kh.check(&host_label("db.example", 22), &key(&line_key(20))), HostKeyStatus::Unknown { other_types: vec![] });
    assert!(kh.key_types("db.example").is_empty());
}

/// Whether a host is asked for certificates: an `@cert-authority` line's patterns, with
/// negation and hashing, decide, under the host's lookup name.
#[test]
fn which_hosts_have_a_ca() {
    let kh = KnownHosts::parse(&format!(
        "@cert-authority *.example,!evil.example {}\n@cert-authority {} {}\n@cert-authority [p.test]:2222 {}\n",
        line_key(20),
        hashed("hashed.test", b"0123456789abcdefghij"),
        line_key(21),
        line_key(22)
    ));
    assert!(kh.has_cert_authority("db.example"));
    assert!(!kh.has_cert_authority("evil.example"));
    assert!(kh.has_cert_authority("hashed.test"));
    assert!(kh.has_cert_authority(&host_label("p.test", 2222)));
    assert!(!kh.has_cert_authority("p.test"));
    assert!(!KnownHosts::parse(&format!("db.example {ED_A}\n")).has_cert_authority("db.example"));
}

/// The CA line has to name the host (by its lookup name, so with the port), and hold the
/// very key that signed: otherwise the certificate is set aside for its plain key.
#[test]
fn a_ca_for_another_host_or_another_ca_is_no_ca() {
    let kh = with_ca();
    let cert = Cert::default().sign();
    assert!(plain_key(kh.check_certificate("db.other", "db.example", &cert, NOW, &defaults())).contains("no @cert-authority line for db.other"));
    assert!(plain_key(kh.check_certificate("evil.example", "db.example", &cert, NOW, &defaults())).contains("no @cert-authority line"));
    let foreign = Cert { ca: 21, ..Cert::default() }.sign();
    assert!(
        plain_key(kh.check_certificate("db.example", "db.example", &foreign, NOW, &defaults())).contains("holds the key of the CA that signed it (SHA256:")
    );
    // A port other than 22 is part of the lookup name, not of the principal.
    let kh = KnownHosts::parse(&format!("@cert-authority [db.example]:2222 {}\n", line_key(20)));
    assert_eq!(kh.check_certificate(&host_label("db.example", 2222), "db.example", &cert, NOW, &defaults()), CertificateStatus::Trusted);
    assert!(matches!(kh.check_certificate("db.example", "db.example", &cert, NOW, &defaults()), CertificateStatus::PlainKey { .. }));
}

/// Each check of OpenSSH's `sshkey_cert_check_host`, and why it set the certificate aside in
/// the words the unknown-host question shows: a user certificate, one not yet or no longer
/// valid (`valid_before` is the first second it is not, and the day is UTC's), one without
/// principals, one for other names, and one with critical options.
#[test]
fn every_check_sets_a_certificate_aside() {
    let kh = with_ca();
    let check = |c: Cert| kh.check_certificate("db.example", "db.example", &c.sign(), NOW, &defaults());
    assert_eq!(plain_key(check(Cert { kind: CertType::User, ..Cert::default() })), "it is a user certificate, not a host certificate");
    // NOW is 2027-01-15 08:00 UTC.
    assert_eq!(plain_key(check(Cert { after: NOW + 1, ..Cert::default() })), "it is valid only from 2027-01-15");
    assert_eq!(check(Cert { after: NOW, ..Cert::default() }), CertificateStatus::Trusted);
    assert_eq!(check(Cert { before: NOW, ..Cert::default() }), CertificateStatus::PlainKey { reason: SetAside::Expired { until: NOW } });
    assert_eq!(plain_key(check(Cert { after: NOW - 400 * DAY, before: NOW - 106 * DAY, ..Cert::default() })), "it expired on 2026-10-01");
    assert_eq!(check(Cert { before: NOW + 1, ..Cert::default() }), CertificateStatus::Trusted);
    assert_eq!(plain_key(check(Cert { principals: vec![], ..Cert::default() })), "it names no host");
    let other = plain_key(check(Cert { principals: vec!["db.other", "DB.example"], ..Cert::default() }));
    assert_eq!(other, "it is for db.other, DB.example, not for db.example");
    assert_eq!(plain_key(check(Cert { critical: true, ..Cert::default() })), "it has critical options (force-command), which a host certificate may not have");
}

/// Principals are patterns for host certificates, as in OpenSSH 10.3; the name to match is
/// the host without its port, or the `HostKeyAlias`, either in lower case.
#[test]
fn principals_match_as_patterns() {
    let kh = with_ca();
    let cert = Cert { principals: vec!["web", "*.example"], ..Cert::default() }.sign();
    assert_eq!(kh.check_certificate("db.example", "db.example", &cert, NOW, &defaults()), CertificateStatus::Trusted);
    let cert = Cert { principals: vec!["db?.example"], ..Cert::default() }.sign();
    assert_eq!(kh.check_certificate("db.example", "db1.example", &cert, NOW, &defaults()), CertificateStatus::Trusted);
    assert!(matches!(kh.check_certificate("db.example", "db.example", &cert, NOW, &defaults()), CertificateStatus::PlainKey { .. }));
    assert_eq!(principal_name("DB.Example", None), "db.example");
    assert_eq!(principal_name("db.example", Some("Prod-DB")), "prod-db");
}

/// `ssh` lowers a `HostKeyAlias` before it checks a certificate against it, and matches the
/// principals case for case: an alias written `Prod-DB` is vouched for by a certificate for
/// `prod-db`, not by one that lists `Prod-DB` only.
#[test]
fn an_alias_is_matched_in_lower_case() {
    let kh = KnownHosts::parse(&format!("@cert-authority prod-db {}\n", line_key(20)));
    let name = lookup_name("db.example", 2222, Some("Prod-DB"));
    let principal = principal_name("db.example", Some("Prod-DB"));
    let lower = Cert { principals: vec!["prod-db"], ..Cert::default() }.sign();
    assert_eq!(kh.check_certificate(&name, &principal, &lower, NOW, &defaults()), CertificateStatus::Trusted);
    let as_written = Cert { principals: vec!["Prod-DB"], ..Cert::default() }.sign();
    assert_eq!(plain_key(kh.check_certificate(&name, &principal, &as_written, NOW, &defaults())), "it is for Prod-DB, not for prod-db");
}

/// Refused, not set aside: a signature that does not verify, and a certificate whose key or
/// CA key is `@revoked` (whichever host the revoked line names, as for plain keys), even
/// when the certificate would fail other checks too.
#[test]
fn a_bad_signature_or_a_revoked_key_refuses_the_certificate() {
    let kh = with_ca();
    let cert = Cert::default().sign();
    let mut bytes = cert.to_bytes().unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    let forged = Certificate::from_bytes(&bytes).unwrap();
    assert_eq!(kh.check_certificate("db.example", "db.example", &forged, NOW, &defaults()), CertificateStatus::BadSignature);
    assert_eq!(kh.check_certificate("db.other", "nobody", &forged, NOW, &defaults()), CertificateStatus::BadSignature);

    let text = format!("@cert-authority *.example {}\n@revoked * {}\n", line_key(20), line_key(7));
    let kh = KnownHosts::parse(&text);
    assert_eq!(kh.check_certificate("db.example", "db.example", &cert, NOW, &defaults()), CertificateStatus::KeyRevoked { file: PathBuf::new(), line: 2 });
    let text = format!("@cert-authority *.example {}\n# the CA was lost\n@revoked nothing.test {}\n", line_key(20), line_key(20));
    let kh = KnownHosts::parse(&text);
    assert_eq!(
        kh.check_certificate("db.example", "db.example", &cert, NOW, &defaults()),
        CertificateStatus::AuthorityRevoked { file: PathBuf::new(), line: 3 }
    );
    let expired = Cert { before: NOW, ..Cert::default() }.sign();
    assert_eq!(
        kh.check_certificate("db.example", "db.example", &expired, NOW, &defaults()),
        CertificateStatus::AuthorityRevoked { file: PathBuf::new(), line: 3 }
    );
}

/// The default `CASignatureAlgorithms` is OpenSSH's: no RSA with SHA-1, no DSA. ssh_config's
/// takes its place: a CA's Ed25519 signature that it leaves out sets the certificate aside.
#[test]
fn ca_signature_algorithms_are_openssh_defaults_or_ssh_configs() {
    let kh = with_ca();
    let cert = Cert::default().sign();
    let no_ed25519 = crate::config::ca_signature_algorithms(Some("-ssh-ed25519")).unwrap();
    assert_eq!(
        kh.check_certificate("db.example", "db.example", &cert, NOW, &no_ed25519),
        CertificateStatus::PlainKey { reason: SetAside::Algorithm { algorithm: "ssh-ed25519".into() } }
    );
    assert_eq!(
        plain_key(kh.check_certificate("db.example", "db.example", &cert, NOW, &no_ed25519)),
        "its CA signed it with ssh-ed25519, which CASignatureAlgorithms does not allow"
    );
    let only = crate::config::ca_signature_algorithms(Some("ssh-ed25519")).unwrap();
    assert_eq!(kh.check_certificate("db.example", "db.example", &cert, NOW, &only), CertificateStatus::Trusted);
    let with_sha1 = crate::config::ca_signature_algorithms(Some("+ssh-rsa")).unwrap();
    assert!(allowed_ca_signature(&Algorithm::Rsa { hash: None }, &with_sha1));
    use russh::keys::EcdsaCurve;
    assert!(allowed_ca_signature(&Algorithm::Ed25519, &defaults()));
    assert!(allowed_ca_signature(&Algorithm::Ecdsa { curve: EcdsaCurve::NistP384 }, &defaults()));
    assert!(allowed_ca_signature(&Algorithm::Rsa { hash: Some(HashAlg::Sha512) }, &defaults()));
    assert!(allowed_ca_signature(&Algorithm::Rsa { hash: Some(HashAlg::Sha256) }, &defaults()));
    assert!(!allowed_ca_signature(&Algorithm::Rsa { hash: None }, &defaults()));
    assert!(!allowed_ca_signature(&Algorithm::Dsa, &defaults()));
}

/// B97: an `@revoked` line that holds a host certificate revokes the key inside it, as `ssh`
/// compares keys there (`check_key_not_revoked` in its `hostfile.c` uses
/// `sshkey_equal_public`, which reads the key inside a certificate). So the plain key, any
/// other certificate of that key, and a certificate that key signed as a CA are refused. The
/// CA that signed the revoked certificate is not revoked by the line. Before, the line was
/// compared as the certificate's own blob, and the plain key was `Known`.
#[test]
fn a_revoked_certificate_line_revokes_the_key_inside_it() {
    let revoked = Cert::default().sign().to_openssh().unwrap();
    let text = format!("@cert-authority *.example {}\n@revoked * {revoked}\ndb.example {}\n", line_key(20), line_key(7));
    let kh = KnownHosts::parse(&text);
    assert_eq!(kh.check("db.example", throwaway(7).public_key()), HostKeyStatus::Revoked { file: PathBuf::new(), line: 2 });
    let another = Cert { after: NOW - 2 * DAY, ..Cert::default() }.sign();
    assert_eq!(kh.check_certificate("db.example", "db.example", &another, NOW, &defaults()), CertificateStatus::KeyRevoked { file: PathBuf::new(), line: 2 });
    let signed_by_it = Cert { host: 8, ca: 7, ..Cert::default() }.sign();
    assert_eq!(
        kh.check_certificate("db.example", "db.example", &signed_by_it, NOW, &defaults()),
        CertificateStatus::AuthorityRevoked { file: PathBuf::new(), line: 2 }
    );
    let same_ca = Cert { host: 8, ..Cert::default() }.sign();
    assert_eq!(kh.check_certificate("db.example", "db.example", &same_ca, NOW, &defaults()), CertificateStatus::Trusted);
}
