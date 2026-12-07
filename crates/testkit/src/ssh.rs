//! The SSH side of the rig: the sshd image every Docker suite runs, throwaway keys, and the waits
//! for an sshd to answer.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use crate::docker::docker_ok;

/// The sshd image's Dockerfile, the only copy in the workspace.
const DOCKERFILE: &str = include_str!("sshd.Dockerfile");

/// The sshd image, built when this machine does not have it yet; returns its tag.
///
/// The image is Alpine's OpenSSH with PAM. Its users are `tester` (password `testpass`) and
/// `kbd` (`kbdpass`, keyboard-interactive only); both take the keys in `$AUTHORIZED_KEYS`, one per
/// line. It listens on port `$SSHD_PORT`, 22 by default, allows TCP forwarding, and has a fresh
/// Ed25519 host key in every container.
///
/// The tag is `kvero-test-sshd:` and a hash of the Dockerfile, so a changed Dockerfile is a
/// new tag: no suite runs against an image built from an older Dockerfile, whichever suite built
/// first. Two suites that start at once may both build the tag; that is the same image, and a
/// build Docker refuses because the other one tagged it first counts once the image is there.
pub fn sshd_image() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        let tag = format!("kvero-test-sshd:{:016x}", fnv1a(DOCKERFILE.as_bytes()));
        build(&tag);
        tag
    })
}

/// Builds `tag` from [`DOCKERFILE`] unless the image exists.
fn build(tag: &str) {
    let mut said = String::new();
    for _ in 0..3 {
        if docker_ok(&["image", "inspect", tag]) {
            return;
        }
        let mut child = Command::new("docker")
            .args(["build", "-q", "-t", tag, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("docker build runs");
        child.stdin.take().expect("piped").write_all(DOCKERFILE.as_bytes()).expect("the Dockerfile goes to docker build");
        let out = child.wait_with_output().expect("docker build ends");
        if out.status.success() {
            return;
        }
        said = String::from_utf8_lossy(&out.stderr).into_owned();
        std::thread::sleep(Duration::from_secs(2));
    }
    assert!(docker_ok(&["image", "inspect", tag]), "docker build of {tag} failed: {said}");
}

/// FNV-1a, 64 bits: a hash that is the same on every machine and every Rust release, unlike
/// `std`'s, so the tag of a Dockerfile never changes by itself.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// A throwaway Ed25519 key pair at `path` and `path.pub`, protected by `passphrase` (`""` for
/// none); returns the public key's line. The passphrase is left out of every message.
pub fn keygen(path: &Path, passphrase: &str) -> String {
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-C", "kvero-test", "-N", passphrase, "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .expect("ssh-keygen runs");
    assert!(out.status.success(), "ssh-keygen for {}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    std::fs::read_to_string(path.with_extension("pub")).expect("ssh-keygen wrote the public key").trim().to_owned()
}

/// Waits until the sshd published on loopback `port` sends its banner: then it takes logins.
pub fn wait_for_banner(port: u16) {
    for _ in 0..300 {
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            s.set_read_timeout(Some(Duration::from_secs(1))).ok();
            let mut b = [0u8; 4];
            if s.read_exact(&mut b).is_ok() && &b == b"SSH-" {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("the sshd on 127.0.0.1:{port} did not come up");
}

/// The Ed25519 host key of the sshd published on loopback `port`, as a known_hosts line, so a
/// run without a terminal need not ask about it.
pub fn known_hosts_line(port: u16) -> String {
    let out = Command::new("ssh-keyscan").args(["-p", &port.to_string(), "-t", "ed25519", "127.0.0.1"]).output().expect("ssh-keyscan runs");
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().find(|l| !l.starts_with('#')).unwrap_or_else(|| panic!("no host key from 127.0.0.1:{port}")).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tag follows the Dockerfile: the FNV-1a of known inputs, so the hash cannot drift.
    #[test]
    fn the_tag_is_a_stable_hash_of_the_dockerfile() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(fnv1a(DOCKERFILE.as_bytes()), fnv1a(format!("{DOCKERFILE} ").as_bytes()));
    }
}
