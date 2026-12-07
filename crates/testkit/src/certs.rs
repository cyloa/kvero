//! A CA of the test's own and a certificate it signed for `localhost`, so the servers' TLS can be
//! verified without trusting anything of the machine's.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::run_ok;

/// Makes a CA and a server certificate for `localhost` (a DNS name only, no IP) with the host's
/// `openssl`, in `dir/certs`, and returns that folder. It holds `ca.crt`, `server.crt`,
/// `server.key`, and `server-644.key`: a readable copy of this throwaway key for the servers
/// that read it as their own user, not root. The folder is meant to be mounted read-only into
/// the servers' containers.
pub fn make_certs(dir: &Path) -> PathBuf {
    let d = dir.join("certs");
    std::fs::create_dir_all(&d).expect("the certificates' folder");
    let openssl = |args: &[&str]| run_ok(Command::new("openssl").current_dir(&d).args(args));
    openssl(&["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.crt", "-days", "2", "-subj", "/CN=kvero test CA"]);
    openssl(&["req", "-newkey", "rsa:2048", "-nodes", "-keyout", "server.key", "-out", "server.csr", "-subj", "/CN=localhost"]);
    std::fs::write(
        d.join("ext.cnf"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n",
    )
    .expect("the certificate's extensions");
    openssl(&[
        "x509", "-req", "-in", "server.csr", "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial", "-out", "server.crt", "-days", "2", "-extfile", "ext.cnf",
    ]);
    let key = std::fs::read(d.join("server.key")).expect("openssl wrote the key");
    std::fs::write(d.join("server-644.key"), key).expect("the readable copy of the key");
    run_ok(Command::new("chmod").arg("644").arg(d.join("server-644.key")).arg(d.join("server.crt")).arg(d.join("ca.crt")));
    run_ok(Command::new("chmod").arg("755").arg(&d));
    d
}
