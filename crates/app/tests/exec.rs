//! `kvero --exec` through an SSH tunnel to PostgreSQL in Docker.
//!
//! Needs Docker and is ignored by default. Run it with
//!
//! ```sh
//! cargo test -p kvero --test exec -- --ignored
//! ```
//!
//! The rig is the one every crate's tests share (`kvero_testkit::Rig`): an sshd with PostgreSQL
//! behind it, in containers named `kvero-test-app-exec-…`. The binary runs in the environment
//! of `kvero_testkit::isolated`: `HOME` and the XDG folders in a temp folder and nothing of the
//! caller's environment, so the real `~/.ssh`, config and keyring are never touched.

use std::process::Command;

use kvero_testkit::{PgTls, Rig};

/// Runs `kvero --exec <args>` with its folders in `dir`, as a terminal outside Claude Code
/// would: `CLAUDECODE` is not passed on, so the test does not depend on where it runs (`--exec`
/// refuses to run under Claude Code, which [`exec_prints_tsv_through_the_tunnel`] checks first).
/// The rows are the test's own.
fn exec(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    exec_as(dir, args, None)
}

/// [`exec`] with `CLAUDECODE` set to `claude`, if given.
fn exec_as(dir: &std::path::Path, args: &[&str], claude: Option<&str>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kvero"));
    kvero_testkit::isolated(&mut cmd, dir);
    if let Some(v) = claude {
        cmd.env("CLAUDECODE", v);
    }
    let out = cmd.arg("--exec").args(args).stdin(std::process::Stdio::null()).output().expect("run kvero");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn exec_prints_tsv_through_the_tunnel() {
    let rig = Rig::start("app-exec", &[PgTls::Off], &[]);
    // No terminal to ask a password on: this role logs in without one.
    rig.trust_role(0, "nopass");
    rig.psql(0, "CREATE TABLE notes (id int, body text); INSERT INTO notes VALUES (1, 'tab\there'), (2, NULL); GRANT SELECT ON notes TO nopass;");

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
             [[connection]]\nid = \"pgexec\"\nname = \"PG exec\"\nengine = \"postgres\"\nssh = \"jump\"\n\
             host = \"localhost\"\nport = {}\ndatabase = \"app\"\nuser = \"nopass\"\n",
            rig.ssh_port,
            rig.key.display(),
            rig.pgs[0].port
        ),
    )
    .unwrap();

    // Under Claude Code it refuses before it reads the profile, and prints no row.
    let (code, out, err) = exec_as(&dir, &["PG exec", "SELECT id, body FROM notes ORDER BY id"], Some("1"));
    assert_eq!(code, 2, "stderr: {err}");
    assert_eq!(out, "");
    assert!(err.contains("does not run inside Claude Code"), "{err}");

    let (code, out, err) = exec(&dir, &["PG exec", "SELECT id, body FROM notes ORDER BY id; SELECT 'x' AS y"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "id\tbody\n1\ttab\\there\n2\tNULL\n\ny\nx\n");

    // By id, case-insensitive name, and many rows (paged through FetchMore).
    let (code, out, err) = exec(&dir, &["pgexec", "SELECT g FROM generate_series(1, 5000) g"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out.lines().count(), 5001);
    assert_eq!(out.lines().last(), Some("5000"));
    let (code, _, err) = exec(&dir, &["pg EXEC", "SELECT 1"]);
    assert_eq!(code, 0, "stderr: {err}");

    // Messages and errors go to stderr, with the position, and the exit status says so.
    let (code, out, err) = exec(&dir, &["pgexec", "DO $$ BEGIN RAISE NOTICE 'hi'; END $$;\nSELECT nope"]);
    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.contains("hi\n"), "{err}");
    assert!(err.contains("error at line 2, column 8: column \"nope\" does not exist (SQLSTATE 42703)"), "{err}");

    let (code, _, err) = exec(&dir, &["nowhere", "SELECT 1"]);
    assert_eq!(code, 2);
    assert!(err.contains("no connection named \"nowhere\""), "{err}");

    // The scratch database of the run is gone.
    let left: Vec<_> = std::fs::read_dir(dir.join("run/kvero")).map(|d| d.flatten().count()).into_iter().collect();
    assert!(left.iter().all(|n| *n == 0), "{left:?}");
}

/// PLAN-CONNECT-SCRIPT section 7: `--exec` asks on its terminal whether a script before
/// connecting may run; without one it declines, so the connect fails at the script, which never
/// ran, and nothing is printed. Needs no Docker: the connect stops before the network.
#[test]
#[cfg(unix)]
fn exec_without_a_terminal_declines_a_script() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = dir.path().join("config/kvero");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("connections.toml"),
        format!(
            "[script.fw]\nrun = [\"sh\", \"-c\", \"touch \\\"$0\\\"\", \"{}\"]\n\n\
             [[connection]]\nid = \"pg\"\nname = \"PG\"\nengine = \"postgres\"\nhost = \"127.0.0.1\"\nport = {port}\nuser = \"app\"\nbefore = \"fw\"\n",
            marker.display()
        ),
    )
    .unwrap();
    let (code, out, err) = exec(dir.path(), &["PG", "SELECT 1"]);
    assert_ne!(code, 0, "stderr: {err}");
    assert_eq!(out, "");
    assert!(err.contains("script fw: not allowed to run"), "{err}");
    assert!(!marker.exists(), "the script ran");
}
