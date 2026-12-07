//! `kvero --exec` through an SSH tunnel to SQL Server and MySQL in Docker.
//!
//! Needs Docker and the binary, and is ignored by default. Run it with
//!
//! ```sh
//! cargo build -p kvero
//! cargo test -p kvero-engine --test exec -- --ignored
//! ```
//!
//! The binary is `target/debug/kvero` (or `KVERO_BIN`). It runs under `script`, so it has a
//! terminal to ask the database password on, in the environment of `kvero_testkit::isolated`:
//! `HOME` and the XDG folders in a temp folder and nothing of the caller's environment, so the
//! real `~/.ssh`, config and keyring are never touched. The rig is `common/mod.rs`.

mod common;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{MSSQL_PASSWORD, MY_PASSWORD, Other, Rig};

fn binary() -> PathBuf {
    let p = std::env::var_os("KVERO_BIN").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/kvero"));
    assert!(p.exists(), "{} is missing: run `cargo build -p kvero` first", p.display());
    p
}

/// Runs `kvero --exec <args>` on a terminal with its folders in `dir`, typing `password` when
/// it asks for one. Returns the exit status and what the terminal showed (stdout and stderr
/// together, the password not echoed). `CLAUDECODE` is not passed on, as from a terminal outside
/// Claude Code, so the test does not depend on where it runs: `--exec` refuses to run under
/// Claude Code (the app's own `--exec` test checks that). The rows are the test's own.
fn exec(dir: &Path, args: &[&str], password: &str) -> (i32, String) {
    let mut cmd = format!("{} --exec", binary().display());
    for a in args {
        cmd.push_str(" '");
        cmd.push_str(&a.replace('\'', "'\\''"));
        cmd.push('\'');
    }
    let mut script = Command::new("script");
    let mut child = kvero_testkit::isolated(&mut script, dir)
        .args(["-q", "-e", "-c", &cmd, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("run script");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut out = Vec::new();
    let mut typed = false;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(b) => out.extend(b),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !typed && String::from_utf8_lossy(&out).contains("Password for ") {
            // Echo is off by now: the prompt is written after turning it off.
            std::thread::sleep(Duration::from_millis(200));
            stdin.write_all(format!("{password}\n").as_bytes()).unwrap();
            stdin.flush().unwrap();
            typed = true;
        }
        assert!(Instant::now() < deadline, "kvero --exec hangs: {}", String::from_utf8_lossy(&out));
    }
    drop(stdin);
    let status = child.wait().unwrap().code().unwrap_or(-1);
    let text = String::from_utf8_lossy(&out).replace('\r', "");
    assert!(!text.contains(password), "the password is not echoed");
    (status, text)
}

#[test]
#[ignore = "needs Docker and the binary; see the file header"]
fn exec_prints_tsv_through_the_tunnel() {
    let rig = Rig::start_with(&[], &[Other::Mssql, Other::Mysql]);
    rig.sqlcmd("CREATE TABLE dbo.notes (id int, body nvarchar(20)); INSERT INTO dbo.notes VALUES (1, N'tab\there'), (2, NULL)");
    rig.mysql(Other::Mysql, "CREATE TABLE notes (id int, body varchar(20)); INSERT INTO notes VALUES (1, 'grüße'), (2, NULL)");

    // The binary's folders, as `kvero_testkit::isolated` lays them out.
    let dir = rig.dir.path().join("exec");
    let ssh = dir.join("home/.ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::write(ssh.join("known_hosts"), format!("{}\n", rig.known_hosts_line())).unwrap();
    let cfg = dir.join("config/kvero");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("connections.toml"),
        format!(
            "[ssh.jump]\nhost = \"127.0.0.1\"\nport = {}\nuser = \"tester\"\nauth = \"key\"\nkey = \"{}\"\n\n\
             [[connection]]\nid = \"msexec\"\nname = \"MS exec\"\nengine = \"mssql\"\nssh = \"jump\"\n\
             host = \"localhost\"\nport = {}\nuser = \"sa\"\ndatabase = \"master\"\n\n\
             [[connection]]\nid = \"myexec\"\nname = \"My exec\"\nengine = \"mysql\"\nssh = \"jump\"\n\
             host = \"localhost\"\nport = {}\nuser = \"tester\"\ndatabase = \"app\"\ntls = \"verify\"\ntls_ca = \"{}\"\n",
            rig.ssh_port,
            rig.key.display(),
            rig.other(Other::Mssql).port,
            rig.other(Other::Mysql).port,
            rig.ca.display(),
        ),
    )
    .unwrap();

    let (code, out) = exec(&dir, &["MS exec", "SELECT id, body FROM dbo.notes ORDER BY id\nGO\nSELECT 'x' AS y"], MSSQL_PASSWORD);
    assert_eq!(code, 0, "{out}");
    assert!(out.ends_with("id\tbody\n1\ttab\\there\n2\tNULL\n\ny\nx\n"), "{out:?}");

    let (code, out) = exec(&dir, &["myexec", "SELECT id, body FROM notes ORDER BY id; SELECT 'x' AS y"], MY_PASSWORD);
    assert_eq!(code, 0, "{out}");
    assert!(out.ends_with("id\tbody\n1\tgrüße\n2\tNULL\n\ny\nx\n"), "{out:?}");

    // Errors go to stderr with their line, and the exit status says so.
    // (SQL Server compiles a batch as a whole, so the PRINT is in a batch of its own.)
    let (code, out) = exec(&dir, &["msexec", "PRINT 'hi'\nGO\nSELECT nope"], MSSQL_PASSWORD);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("\nhi\n") && out.contains("Invalid column name 'nope'") && out.contains("line 3"), "{out}");
}
