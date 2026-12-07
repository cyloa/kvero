//! B23: the system ssh (`via = "system"`) opens no port on this machine, so no other local
//! process can take the place of the forward and receive what the driver sends (the database
//! password, in PostgreSQL's cleartext login).
//!
//! `ssh` here is a stand-in (`kvero_ssh::testing::fake_program`): it records its arguments,
//! says what OpenSSH says once its channel to the target is open, echoes its input as the
//! target behind a real `ssh -W` would, and stays up until it is stopped. A thief thread plays the other local process: given a
//! local port in ssh's arguments, it binds that port first and reads whatever reaches it. Before
//! the fix, the forward's readiness probe found the thief, and the driver's first bytes went to
//! it. Nothing connects anywhere, and no SSH key, agent or config is read. HOME and the XDG
//! folders are a temporary folder, so the forward's config is written there. It is the only
//! test in this file: it sets environment variables, which is sound only while no other thread
//! runs.

use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kvero_ssh::testing::{ScriptedPrompter, Step, fake_program, say};
use kvero_ssh::{HostKeyDecision, SshAuth, SshEnv, SshManager, SshOptions, SshProfile, Via};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the driver sends first; it must reach the target and nothing else.
const SECRET: &[u8] = b"the database password\n";

/// The local port in ssh's `-L` argument (`127.0.0.1:<port>:<host>:<port>`), if it has one.
fn local_port(args: &str) -> Option<u16> {
    let mut lines = args.lines();
    lines.find(|l| *l == "-L")?;
    lines.next()?.split(':').nth(1)?.parse().ok()
}

/// The other local process: once ssh's arguments are written, it binds the local port they
/// name, if any, before ssh could, and keeps every connection open while it reads from it for
/// `watch`. Returns what it read.
fn thief(args: &Path, watch: Duration) -> Vec<u8> {
    let start = Instant::now();
    let text = loop {
        if let Ok(t) = std::fs::read_to_string(args) {
            break t;
        }
        if start.elapsed() > watch {
            return Vec::new();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let Some(port) = local_port(&text) else {
        return Vec::new();
    };
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) else {
        return Vec::new();
    };
    listener.set_nonblocking(true).unwrap();
    let mut conns = Vec::new();
    let mut got = Vec::new();
    while start.elapsed() < watch {
        if let Ok((c, _)) = listener.accept() {
            c.set_nonblocking(true).unwrap();
            conns.push(c);
        }
        for c in &mut conns {
            let mut b = [0u8; 256];
            match c.read(&mut b) {
                Ok(n) => got.extend_from_slice(&b[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    got
}

#[test]
fn no_local_port_is_opened_for_the_system_ssh() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // Windows' own folders too, wherever the runtime folder is found there.
    let folders = [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_RUNTIME_DIR", "run"),
        ("USERPROFILE", "home"),
        ("APPDATA", "appdata"),
        ("LOCALAPPDATA", "localappdata"),
    ];
    for (var, sub) in folders {
        let d = root.join(sub);
        std::fs::create_dir_all(&d).unwrap();
        // SAFETY: the only test in this binary, and no other thread has started yet.
        unsafe { std::env::set_var(var, &d) };
    }
    let args = root.join("args");
    let ssh = fake_program(
        root,
        "ssh",
        &[
            Step::WriteArgs(args.clone()),
            say("debug2: channel 0: open confirm rwindow 2097152 rmax 32768"),
            Step::CopyInput,
            Step::Sleep(Duration::from_secs(30)),
        ],
    );
    let env = SshEnv { ssh_program: ssh, ..SshEnv::isolated(root) };
    let opts = SshOptions { connect_timeout: Duration::from_secs(2), ..SshOptions::default() };
    let manager = SshManager::new(env, opts, Arc::new(ScriptedPrompter::new(HostKeyDecision::Reject)));
    let mut profile = SshProfile::new("sys", "ssh-host.example", SshAuth::Agent);
    profile.via = Via::System;

    let watch = Duration::from_secs(3);
    let thief = {
        let args = args.clone();
        std::thread::spawn(move || thief(&args, watch))
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let echoed = rt.block_on(async {
        let mut s = manager.open_stream(&profile, "db.example", 5432).await.map_err(|e| e.to_string())?;
        s.write_all(SECRET).await.map_err(|e| e.to_string())?;
        s.flush().await.map_err(|e| e.to_string())?;
        let mut back = vec![0u8; SECRET.len()];
        tokio::time::timeout(Duration::from_secs(2), s.read_exact(&mut back))
            .await
            .map_err(|_| "nothing came back from the target".to_owned())?
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(back)
    });
    let stolen = thief.join().unwrap();
    // Only whether it was read is printed, never the secret itself.
    assert!(stolen.is_empty(), "another local process took the forward's port and read {} bytes from the driver", stolen.len());
    assert_eq!(echoed.as_deref(), Ok(SECRET), "the stream did not carry the driver's bytes to the target");

    // ssh was told about no local port: it carries the stream itself, to the target as given.
    let said = std::fs::read_to_string(&args).unwrap();
    let said: Vec<&str> = said.lines().collect();
    for forward in ["-L", "-D", "-R", "-N"] {
        assert!(!said.contains(&forward), "{forward} in {said:?}");
    }
    let w = said.iter().position(|a| *a == "-W").unwrap_or_else(|| panic!("no -W in {said:?}"));
    assert_eq!(said.get(w + 1), Some(&"db.example:5432"), "{said:?}");
    assert_eq!(said.last(), Some(&"ssh-host.example"), "{said:?}");
}
