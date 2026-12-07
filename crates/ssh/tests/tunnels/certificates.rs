//! Host certificates against the rig's sshd: its outer sshd presents an ECDSA host key with a
//! certificate signed by a throwaway CA of the test, besides its plain Ed25519 key, and the
//! test's own known_hosts names that CA in an `@cert-authority` line.

use super::*;

/// A throwaway CA, and an ECDSA host key it certified for `principals` (comma-separated) from
/// five minutes ago for an hour, made with the machine's `ssh-keygen` in a folder of their own
/// that the rig mounts into the outer sshd. Returns the folder and the CA's public key line.
fn certified_host_key(principals: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let ca = keygen(&dir.path().join("ca"), "");
    let host_key = dir.path().join("host_key");
    let made = Command::new("ssh-keygen").args(["-q", "-t", "ecdsa", "-b", "256", "-N", "", "-f"]).arg(&host_key).stdin(Stdio::null()).output().unwrap();
    assert!(made.status.success(), "ssh-keygen: {}", String::from_utf8_lossy(&made.stderr));
    let signed = Command::new("ssh-keygen")
        .args(["-q", "-s"])
        .arg(dir.path().join("ca"))
        .args(["-I", "kvero-test-host", "-h", "-n", principals, "-V", "-5m:+1h"])
        .arg(host_key.with_extension("pub"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(signed.status.success(), "ssh-keygen -s: {}", String::from_utf8_lossy(&signed.stderr));
    // The folder is read by the container's root.
    let readable = Command::new("chmod").arg("755").arg(dir.path()).status().unwrap();
    assert!(readable.success());
    (dir, ca)
}

/// The rig, its outer sshd presenting the certified host key of `certified`.
fn certified_rig(certified: &std::path::Path) -> Rig {
    Rig::start_mounting(&["HostKey /extra/host_key", "HostCertificate /extra/host_key-cert.pub"], Some(certified))
}

/// The built-in client honours `@cert-authority` as OpenSSH does. With the CA named for the
/// host it connects without a question and writes nothing, and the system ssh, which is
/// OpenSSH, connects in batch mode with the same files. A certificate that does not list the
/// name the host is checked under (here a `HostKeyAlias`) is set aside for the plain ECDSA key
/// inside it, which is unknown, so the user is asked about that key. A revoked CA refuses, at
/// the host key stage. Without a CA line the host is asked for plain keys, as before: the
/// question is about its Ed25519 key.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn host_certificates_from_a_trusted_ca() {
    let (certified, ca) = certified_host_key("127.0.0.1,localhost");
    let rig = certified_rig(certified.path());
    rig.system_ssh_config("");
    let p = rig.profile("cert", rig.key_auth());
    let ca_line = format!("@cert-authority [127.0.0.1]:{} {ca}\n", rig.port);

    std::fs::write(rig.path("known_hosts"), &ca_line).unwrap();
    let quiet = scripted(HostKeyDecision::Reject);
    let mut s = rig.manager(quiet.clone()).open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "certified\n").await;
    assert!(quiet.asked().is_empty(), "{:?}", quiet.asked());
    assert_eq!(rig.known_hosts(), ca_line);

    let mut system = p.clone();
    system.via = Via::System;
    let mut s = rig.manager(scripted(HostKeyDecision::Reject)).open_stream(&system, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "certified, system ssh\n").await;

    // Checked under an alias the certificate does not list.
    let config = std::fs::read_to_string(rig.path("ssh_config")).unwrap();
    std::fs::write(rig.path("ssh_config"), format!("Host *\n  HostKeyAlias cert-alias\n{config}")).unwrap();
    std::fs::write(rig.path("known_hosts"), format!("@cert-authority cert-alias {ca}\n")).unwrap();
    let pr = scripted(HostKeyDecision::Reject);
    let e = rig.manager(pr.clone()).open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    assert!(matches!(&e, SshError::HostKey(h) if matches!(**h, HostKeyError::Rejected { .. })), "{e}");
    let asked = pr.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains(" ecdsa-sha2-nistp256 SHA256:"), "{asked:?}");
    println!("certificate for other principals, then: {e}");
    std::fs::write(rig.path("ssh_config"), config).unwrap();

    std::fs::write(rig.path("known_hosts"), format!("{ca_line}@revoked * {ca}\n")).unwrap();
    let pr = scripted(HostKeyDecision::AcceptOnce);
    let e = rig.manager(pr.clone()).open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    assert_eq!(e.stage(), Stage::HostKey, "{e}");
    assert!(
        matches!(&e, SshError::HostKey(h) if matches!(&**h, HostKeyError::CertificateRefused { why: kvero_ssh::CertificateRefusal::AuthorityRevoked { line: 2, .. }, .. })),
        "{e}"
    );
    assert!(pr.asked().is_empty(), "{:?}", pr.asked());
    println!("revoked CA: {e}");

    std::fs::write(rig.path("known_hosts"), "").unwrap();
    let pr = scripted(HostKeyDecision::Reject);
    assert!(rig.manager(pr.clone()).open_stream(&p, TARGET, ECHO_PORT).await.is_err());
    let asked = pr.asked();
    assert!(asked.len() == 1 && asked[0].contains(" ssh-ed25519 SHA256:"), "{asked:?}");
}
