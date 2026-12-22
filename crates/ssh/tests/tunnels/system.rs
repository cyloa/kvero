//! The system ssh backend against the rig's sshd: a stream through `ssh -W`, the machine's
//! known_hosts files and ssh_config's `RevokedHostKeys` read as the built-in client reads
//! them, and a stream through a real ControlMaster.

use super::*;

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn via_system_ssh() {
    let rig = Rig::start();
    rig.system_ssh_config("");
    // The system ssh runs in batch mode and needs the host key on record: save it first.
    let m = rig.manager(scripted(HostKeyDecision::AcceptAndSave));
    let mut p = rig.profile("sys", rig.key_auth());
    m.connect(&p, None).await.unwrap();
    p.via = Via::System;
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "system ssh\n").await;
    drop(s);

    let e = m.open_stream(&p, TARGET, ECHO_PORT + 1).await.err().unwrap();
    let ssh_host = format!("tester@127.0.0.1:{}", rig.port);
    let target = format!("{TARGET}:{}", ECHO_PORT + 1);
    let unreached = Some(Unreached::Target);
    assert_eq!(e, SshError::Channel { ssh_host, target, reason: "connect failed: Connection refused".into(), unreached });
    println!("system ssh wrong port: {e}");

    // An unknown host key fails in batch mode, with ssh's own message.
    std::fs::write(rig.path("known_hosts"), "").unwrap();
    let e = m.open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    assert!(matches!(&e, SshError::HostKey(h) if matches!(**h, HostKeyError::Unverified { .. })), "{e}");
    assert!(e.to_string().contains("Host key verification failed"), "{e}");
    println!("system ssh, unknown host key: {e}");
}

/// Q24: the system ssh fails in the variants the built-in client fails with, read from what a
/// real OpenSSH says: a login the server refuses, with the methods it takes; a jump host that
/// cannot reach the SSH host, as that jump host's channel; an SSH host that refuses the
/// connection, and a name that does not resolve, with ssh's reason. Before, each was one
/// `SshError::System`, its text "System ssh to …" and ssh's words.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn system_ssh_fails_as_the_built_in_client_does() {
    let rig = Rig::start();
    rig.system_ssh_config("");
    // Both hosts' keys on record: the system ssh runs in batch mode.
    let jump = rig.profile("jump", rig.key_auth());
    let mut inner = SshProfile::new("inner", TARGET, rig.key_auth());
    (inner.port, inner.user, inner.jump) = (Some(INNER_SSH_PORT), Some("tester".into()), Some(Box::new(jump.clone())));
    let m = rig.manager(scripted(HostKeyDecision::AcceptAndSave));
    m.connect(&inner, None).await.unwrap();
    inner.via = Via::System;
    let mut s = m.open_stream(&inner, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "two hops through the system ssh\n").await;
    drop(s);
    let outer = format!("tester@127.0.0.1:{}", rig.port);

    // A key the server does not take: the throwaway one of the test's ssh_config.
    let mut refused = rig.profile("refused", SshAuth::KeyFile { path: rig.path("no default keys"), passphrase: None });
    refused.via = Via::System;
    let e = m.open_stream(&refused, TARGET, ECHO_PORT).await.err().unwrap();
    println!("system ssh, login refused: {e}");
    let SshError::Auth { ssh_host, server_methods, detail, .. } = &e else { panic!("{e:?}") };
    assert_eq!((ssh_host, server_methods.as_slice()), (&outer, ["publickey", "password", "keyboard-interactive"].map(String::from).as_slice()));
    assert!(detail.as_deref().is_some_and(|d| d.contains("tester@127.0.0.1: Permission denied")), "{e}");

    // The jump host cannot reach the SSH host behind it: nothing listens on that port.
    let mut wrong = inner.clone();
    (wrong.name, wrong.port) = ("wrong-port".into(), Some(INNER_SSH_PORT + 1));
    let e = m.open_stream(&wrong, TARGET, ECHO_PORT).await.err().unwrap();
    println!("system ssh, jump host cannot reach the SSH host: {e}");
    let target = format!("{TARGET}:{}", INNER_SSH_PORT + 1);
    let unreached = Some(Unreached::Ssh("wrong-port".into()));
    assert_eq!(e, SshError::Channel { ssh_host: outer.clone(), target, reason: "connect failed: Connection refused".into(), unreached });

    // An SSH host that refuses the connection: a port that was free a moment ago.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut closed = rig.profile("closed", rig.key_auth());
    (closed.port, closed.via) = (Some(port), Via::System);
    let e = m.open_stream(&closed, TARGET, ECHO_PORT).await.err().unwrap();
    println!("system ssh, SSH host refuses: {e}");
    assert_eq!(e, SshError::Tcp { host: "127.0.0.1".into(), port, reason: "Connection refused".into(), profile: "closed".into(), cause: Some(Cause::Refused) });

    let mut nowhere = rig.profile("nowhere", rig.key_auth());
    (nowhere.host, nowhere.via) = ("no-such-host.invalid".into(), Via::System);
    let e = m.open_stream(&nowhere, TARGET, ECHO_PORT).await.err().unwrap();
    println!("system ssh, name not found: {e}");
    assert!(matches!(&e, SshError::Dns { host, .. } if host == "no-such-host.invalid"), "{e:?}");
}

/// R12: the user's ssh_config at a path that holds `%` (also as `%d` and `%%`), glob characters
/// and spaces is the file the system ssh reads. The profile's host is an alias that only that
/// file names, with the rig's address, port, user and key, so the stream gets through only if
/// ssh read it. A sibling folder that the path would match as a pattern sorts first and points
/// the alias at a port nothing listens on: it is not read. A key file at such a path is the
/// one ssh logs in with.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn system_ssh_reads_the_users_config_whatever_its_path_holds() {
    let rig = Rig::start();
    std::fs::write(rig.path("known_hosts"), format!("{}\n", known_hosts_line(rig.port))).unwrap();
    let odd = "my 100%d %% [1]* ?";
    let write = |folder: &str, port: u16| {
        let dir = rig.path(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config");
        let text = format!(
            "Host rig-alias\n  HostName 127.0.0.1\n  Port {port}\n  User tester\n  IdentityFile \"{}\"\n  \
             IdentitiesOnly yes\n  IdentityAgent none\n",
            rig.key.display()
        );
        std::fs::write(&config, text).unwrap();
        config
    };
    let config = write(odd, rig.port);
    // What each special character of `odd` matches as a pattern, `%` taken for any character.
    write("my 100!d !! 1! !", 1);
    let env = SshEnv { ssh_config: Some(config), ..rig.env() };
    let m = SshManager::new(env, SshOptions::default(), scripted(HostKeyDecision::Reject));
    let mut p = SshProfile::new("alias", "rig-alias", SshAuth::Default);
    p.via = Via::System;
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap_or_else(|e| panic!("{e}"));
    echo(&mut s, "through a config at an odd path\n").await;
    drop(s);

    let key = rig.path(odd).join("id 100%d");
    std::fs::copy(&rig.key, &key).unwrap();
    rig.system_ssh_config("");
    let mut p = rig.profile("odd key", SshAuth::KeyFile { path: key, passphrase: None });
    p.via = Via::System;
    let m = rig.manager(scripted(HostKeyDecision::Reject));
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap_or_else(|e| panic!("{e}"));
    echo(&mut s, "with a key at an odd path\n").await;
}

/// B33: a host key on record only in the machine's known_hosts file (a temp file stands in for
/// `/etc/ssh/ssh_known_hosts`) is trusted by both backends, without a question and without
/// anything written to the user's file. An `@revoked` line there refuses the key in both, also
/// when the user's own file trusts it. Before, neither backend read the machine's files.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn both_backends_read_the_machines_known_hosts() {
    let rig = Rig::start();
    rig.system_ssh_config("");
    let line = known_hosts_line(rig.port);
    let machine = rig.path("ssh_known_hosts");
    std::fs::write(&machine, format!("{line}\n")).unwrap();
    let env = SshEnv { global_known_hosts: vec![machine.clone()], ..rig.env() };
    let builtin = rig.profile("builtin", rig.key_auth());
    let mut system = rig.profile("system", rig.key_auth());
    system.via = Via::System;

    let asked = scripted(HostKeyDecision::Reject);
    let m = SshManager::new(env.clone(), SshOptions::default(), asked.clone());
    for p in [&system, &builtin] {
        let mut s = m.open_stream(p, TARGET, ECHO_PORT).await.unwrap_or_else(|e| panic!("{}: {e}", p.name));
        echo(&mut s, "known machine-wide\n").await;
    }
    assert!(asked.asked().is_empty(), "{:?}", asked.asked());
    assert_eq!(rig.known_hosts(), "");

    let key = line.split_once(' ').unwrap().1;
    std::fs::write(&machine, format!("# revoked by the administrator\n@revoked * {key}\n")).unwrap();
    std::fs::write(rig.path("known_hosts"), format!("{line}\n")).unwrap();
    let m = SshManager::new(env, SshOptions::default(), asked.clone());
    let e = m.open_stream(&builtin, TARGET, ECHO_PORT).await.err().unwrap();
    assert!(matches!(&e, SshError::HostKey(h) if matches!(&**h, HostKeyError::Revoked { known_hosts, line: 2, .. } if *known_hosts == machine)), "{e}");
    let e = m.open_stream(&system, TARGET, ECHO_PORT).await.err().unwrap();
    assert_eq!(e.stage(), Stage::HostKey, "{e}");
    assert!(e.to_string().contains("REVOKED"), "{e}");
    println!("revoked through the system ssh: {e}");
    assert!(asked.asked().is_empty(), "{:?}", asked.asked());
}

/// ssh_config's `RevokedHostKeys` refuses the sshd's host key in both backends, although the
/// user's known_hosts trusts it: as a plain list of keys, as a KRL that `ssh-keygen -k` made
/// from it, and when the file is missing (`ssh` refuses then, so the built-in client does
/// too). A list without the key lets both through. Before, the built-in client ignored the
/// option, so the backends disagreed.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn both_backends_honour_revoked_host_keys() {
    let rig = Rig::start();
    let line = known_hosts_line(rig.port);
    let key = line.split_once(' ').unwrap().1;
    let revoked = rig.path("revoked");
    rig.system_ssh_config(&format!("  RevokedHostKeys \"{}\"\n", revoked.display()));
    std::fs::write(rig.path("known_hosts"), format!("{line}\n")).unwrap();
    let builtin = rig.profile("builtin", rig.key_auth());
    let mut system = rig.profile("system", rig.key_auth());
    system.via = Via::System;
    let asked = scripted(HostKeyDecision::Reject);

    // Each backend's error, or `None` when it connects.
    let outcome = async |p: &SshProfile| -> Option<SshError> {
        let m = SshManager::new(rig.env(), SshOptions::default(), asked.clone());
        match m.open_stream(p, TARGET, ECHO_PORT).await {
            Ok(mut s) => {
                echo(&mut s, "not revoked\n").await;
                None
            }
            Err(e) => Some(e),
        }
    };

    std::fs::write(&revoked, "# none of the sshd's keys\n").unwrap();
    for p in [&builtin, &system] {
        assert!(outcome(p).await.is_none(), "{}", p.name);
    }

    let public = rig.path("host.pub");
    std::fs::write(&public, format!("{key}\n")).unwrap();
    std::fs::write(&revoked, format!("{key}\n")).unwrap();
    for form in ["a list", "a KRL", "missing"] {
        if form == "a KRL" {
            std::fs::remove_file(&revoked).unwrap();
            let made = Command::new("ssh-keygen").arg("-q").arg("-k").arg("-f").arg(&revoked).arg(&public).stdin(Stdio::null()).status().unwrap();
            assert!(made.success());
        }
        if form == "missing" {
            std::fs::remove_file(&revoked).unwrap();
        }
        let e = outcome(&builtin).await.unwrap_or_else(|| panic!("the built-in client connected with {form}"));
        assert_eq!(e.stage(), Stage::HostKey, "{form}: {e}");
        let typed = match &e {
            SshError::HostKey(h) => match &**h {
                HostKeyError::RevokedByFile { revoked_keys, .. } | HostKeyError::File { known_hosts: revoked_keys, .. } => revoked_keys == &revoked,
                _ => false,
            },
            _ => false,
        };
        assert!(typed, "{form}: {e}");
        let e = outcome(&system).await.unwrap_or_else(|| panic!("the system ssh connected with {form}"));
        assert_eq!(e.stage(), Stage::HostKey, "{form}: {e}");
        println!("{form}, through the system ssh: {e}");
    }
    assert!(asked.asked().is_empty(), "{:?}", asked.asked());
}

/// Starts an ssh ControlMaster to the rig's outer sshd at `socket`, logged in with the rig's
/// plain key, and waits until it takes sessions (its socket is there). It reads the test's
/// ssh_config and known_hosts only, none of the machine's, and asks nothing.
async fn control_master(rig: &Rig, socket: &std::path::Path) -> Process {
    let log = rig.path("master.log");
    let child = Command::new("ssh")
        .arg("-F")
        .arg(rig.path("ssh_config"))
        .arg("-M")
        .arg("-S")
        .arg(socket)
        .args(["-N", "-o", "BatchMode=yes", "-o", "GlobalKnownHostsFile=none", "-o"])
        .arg(format!("UserKnownHostsFile={}", rig.path("known_hosts").display()))
        .arg("-i")
        .arg(&rig.key)
        .args(["-p", &rig.port.to_string(), "-l", "tester", "127.0.0.1"])
        .env_remove("SSH_AUTH_SOCK")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .expect("ssh runs");
    let master = Process(child);
    for _ in 0..100 {
        if socket.exists() {
            return master;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the ControlMaster did not come up: {}", std::fs::read_to_string(&log).unwrap_or_default());
}

/// Sends `signal` (`STOP`, `CONT`) to the process `pid`, through the shell's `kill`.
fn signal(pid: u32, signal: &str) {
    let st = Command::new("sh").args(["-c", "kill -s \"$0\" \"$1\"", signal, &pid.to_string()]).status().unwrap();
    assert!(st.success(), "kill -s {signal} {pid}");
}

/// The system ssh through a ControlMaster that the user's ssh_config names (`ControlPath`):
/// ssh then says "master session id" instead of "open confirm", and the stream is ready on
/// that. The forward's profile cannot log in by itself (no agent, no key the server takes), so
/// a stream that carries data went through the master.
///
/// A master that takes the connection and never answers (stopped here) leaves the start
/// waiting for that line, and it gives up after twice the connect timeout, saying so. Once the
/// master is gone, ssh says that the control socket refuses, and logs in by itself, which the
/// server refuses.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn system_ssh_through_a_control_master() {
    let rig = Rig::start();
    let socket = rig.path("cm");
    rig.system_ssh_config(&format!("  ControlPath \"{}\"\n", socket.display()));
    std::fs::write(rig.path("known_hosts"), format!("{}\n", known_hosts_line(rig.port))).unwrap();
    let master = control_master(&rig, &socket).await;
    let asked = scripted(HostKeyDecision::Reject);
    let mut p = rig.profile("shared", SshAuth::Agent);
    p.via = Via::System;

    let m = rig.manager(asked.clone());
    let opened = tokio::time::timeout(Duration::from_secs(20), m.open_stream(&p, TARGET, ECHO_PORT)).await;
    let mut s = opened.expect("the stream through the master was not ready in time").unwrap_or_else(|e| panic!("{e}"));
    echo(&mut s, "through the master\n").await;
    echo(&mut s, "and again\n").await;
    drop(s);

    signal(master.0.id(), "STOP");
    let opts = SshOptions { connect_timeout: Duration::from_secs(2), ..SshOptions::default() };
    let m = SshManager::new(rig.env(), opts, asked.clone());
    let started = std::time::Instant::now();
    let e = m.open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    let waited = started.elapsed();
    println!("a ControlMaster that never answers, after {waited:?}: {e}");
    assert!(matches!(e, SshError::Session { .. }), "{e}");
    assert!(e.to_string().contains(&format!("the system ssh did not open the channel to {TARGET}:{ECHO_PORT} within 4 s")), "{e}");
    assert!(waited >= Duration::from_secs(4) && waited < Duration::from_secs(10), "{waited:?}");
    signal(master.0.id(), "CONT");

    drop(master);
    let e = m.open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    println!("the ControlMaster gone: {e}");
    assert!(matches!(e, SshError::Auth { .. }), "{e}");
    assert!(e.to_string().contains("Control socket"), "{e}");
    assert!(asked.asked().is_empty(), "{:?}", asked.asked());
}
