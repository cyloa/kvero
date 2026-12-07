//! The system ssh (`via = "system"`) through a jump host, against OpenSSH servers on this
//! machine and without a network: the jump host is `sshd -i`, started by a ProxyCommand in the
//! test's ssh_config; the target is an sshd listening on a loopback port.
//!
//! Host keys, user keys, known_hosts and both configs are throwaway files in a temp folder,
//! which is also HOME and the XDG folders of this test and the runtime folder of its
//! environment (so the forward's own config file is written there), and the agent is switched
//! off (`IdentityAgent none`, no SSH_AUTH_SOCK).
//! Every hop is given its key with IdentitiesOnly, so `ssh` reaches for no key of the user;
//! a temporary HOME alone would not do that, as ssh finds `~` through the passwd entry. `ssh`
//! reads no config but the forward's own (`-F`). The test is skipped where no
//! `sshd` is installed. It is the only test in this file: it sets environment variables, which
//! is sound only while no other thread runs.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use kvero_ssh::testing::ScriptedPrompter;
use kvero_ssh::{HostKeyDecision, SshAuth, SshEnv, SshError, SshManager, SshOptions, SshProfile, Stage, Via};
use kvero_testkit::keygen;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// An sshd started by the test, stopped when the test ends.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sshd_program() -> Option<PathBuf> {
    // sshd has to be started by its absolute path.
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(["/usr/sbin".into(), "/usr/bin".into()]);
    dirs.into_iter().map(|d| d.join("sshd")).find(|p| p.is_absolute() && p.is_file())
}

/// An sshd config for the test user alone, with `authorized` as the only key that logs in.
fn sshd_config(dir: &Path, name: &str, host_key: &Path, authorized: &str) -> PathBuf {
    let keys = dir.join(format!("{name}_authorized_keys"));
    std::fs::write(&keys, format!("{authorized}\n")).unwrap();
    let path = dir.join(format!("{name}_sshd_config"));
    std::fs::write(
        &path,
        format!(
            "HostKey {}\nAuthorizedKeysFile {}\nUsePAM no\nStrictModes no\nPidFile none\n\
             PasswordAuthentication no\nKbdInteractiveAuthentication no\nAllowTcpForwarding yes\n\
             PerSourcePenalties no\nLogLevel ERROR\n",
            host_key.display(),
            keys.display()
        ),
    )
    .unwrap();
    path
}

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port()
}

fn conf_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "conf")).collect())
        .unwrap_or_default()
}

/// B44 and B45: through `-J`, the jump host's ssh gets BatchMode, our known_hosts file (in a
/// folder with a space in its name) and the jump profile's key; the forward then carries
/// data. A jump host key missing from our known_hosts fails at once instead of asking, and so
/// does a jump host that does not take the key given. The forward's config file is private
/// and removed with the forward.
#[test]
fn jump_hosts_of_the_system_ssh_get_our_options() {
    let Some(sshd) = sshd_program() else {
        eprintln!("no sshd installed; skipped");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (var, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"), ("XDG_RUNTIME_DIR", "run")] {
        let d = root.join(sub);
        std::fs::create_dir_all(&d).unwrap();
        // SAFETY: the only test in this binary, and no other thread has started yet.
        unsafe { std::env::set_var(var, &d) };
    }
    let run_dir = root.join("run").join("kvero");

    let servers = root.join("sshd");
    let ssh_dir = root.join("ssh dir");
    std::fs::create_dir_all(&servers).unwrap();
    std::fs::create_dir_all(&ssh_dir).unwrap();
    let jump_host_key = keygen(&servers.join("jump_host_key"), "");
    let target_host_key = keygen(&servers.join("target_host_key"), "");
    let jump_key = ssh_dir.join("jump key");
    let target_key = ssh_dir.join("target key");
    let jump_pub = keygen(&jump_key, "");
    let target_pub = keygen(&target_key, "");
    let jump_conf = sshd_config(&servers, "jump", &servers.join("jump_host_key"), &jump_pub);
    let target_conf = sshd_config(&servers, "target", &servers.join("target_host_key"), &target_pub);

    let port = free_port();
    let _target = Daemon(
        Command::new(&sshd)
            .args(["-D", "-e", "-f"])
            .arg(&target_conf)
            .args(["-o", &format!("ListenAddress=127.0.0.1:{port}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start sshd"),
    );
    let up = (0..100).any(|_| {
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
        false
    });
    assert!(up, "the target sshd did not come up");

    // The echo service behind the target, for the forward to reach.
    let echo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in echo.incoming() {
            let Ok(mut s) = s else { return };
            std::thread::spawn(move || {
                let mut b = [0u8; 1024];
                while let Ok(n) = s.read(&mut b) {
                    if n == 0 || s.write_all(&b[..n]).is_err() {
                        return;
                    }
                }
            });
        }
    });

    // OpenSSH takes `~` from the passwd entry, not from HOME, so a temporary HOME does not
    // keep it away from the user's keys: every host is held to the keys the test gives it
    // and to no agent. The extra IdentityFile, a throwaway key no server takes, keeps ssh
    // from adding its default key files should a given key be missing.
    keygen(&ssh_dir.join("no default keys"), "");
    let user_config = ssh_dir.join("config");
    std::fs::write(
        &user_config,
        format!(
            "Host jump\n  ProxyCommand {} -i -f {}\nHost *\n  IdentitiesOnly yes\n  \
             IdentityAgent none\n  IdentityFile \"{}\"\n",
            sshd.display(),
            jump_conf.display(),
            ssh_dir.join("no default keys").display()
        ),
    )
    .unwrap();
    let known_hosts = ssh_dir.join("known_hosts");
    let target_entry = format!("[127.0.0.1]:{port} {target_host_key}\n");
    // The runtime folder of its own, as the folder of the test's files has a space in its name,
    // which the jump host's ssh command would part.
    let env = SshEnv { ssh_config: Some(user_config), run_dir: run_dir.clone(), ..SshEnv::isolated(&ssh_dir) };
    let profile = |key: &Path| {
        let jump = SshProfile::new("jump", "jump", SshAuth::KeyFile { path: key.to_owned(), passphrase: None });
        let mut p = SshProfile::new("target", "127.0.0.1", SshAuth::KeyFile { path: target_key.clone(), passphrase: None });
        p.port = Some(port);
        p.via = Via::System;
        p.jump = Some(Box::new(jump));
        p
    };
    // The system ssh never asks: everything it needs is in files.
    let questions = Arc::new(ScriptedPrompter::new(HostKeyDecision::Reject));
    let manager = SshManager::new(env, SshOptions::default(), questions.clone());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

    // Both host keys on record, each hop with its own key: the forward works.
    std::fs::write(&known_hosts, format!("jump {jump_host_key}\n{target_entry}")).unwrap();
    let mut s = rt.block_on(manager.open_stream(&profile(&jump_key), "127.0.0.1", echo_port)).unwrap_or_else(|e| panic!("{e}"));
    let mut back = [0u8; 22];
    rt.block_on(async {
        s.write_all(b"through the jump host\n").await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut back)).await.unwrap().unwrap();
    });
    assert_eq!(&back, b"through the jump host\n");
    // The jump host's ssh has read the config by the time the forward is up, so it is gone
    // already: a crash or a kill from here on leaves nothing behind.
    let files = conf_files(&run_dir);
    assert!(files.is_empty(), "the forward's config stays while it runs: {files:?}");
    let mut back = [0u8; 12];
    rt.block_on(async {
        s.write_all(b"still there\n").await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut back)).await.unwrap().unwrap();
    });
    assert_eq!(&back, b"still there\n");
    // The stream holds the forward: dropping it ends both.
    drop(s);
    assert!(conf_files(&run_dir).is_empty(), "the forward's config was left behind");

    // The jump host's key is not in our known_hosts: no question, a clear refusal.
    std::fs::write(&known_hosts, &target_entry).unwrap();
    let e = rt.block_on(manager.open_stream(&profile(&jump_key), "127.0.0.1", echo_port)).err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), Stage::HostKey, "{text}");
    assert!(text.contains("Host key verification failed"), "{text}");

    // The jump host is given the target's key, which it does not take.
    std::fs::write(&known_hosts, format!("jump {jump_host_key}\n{target_entry}")).unwrap();
    let e: SshError = rt.block_on(manager.open_stream(&profile(&target_key), "127.0.0.1", echo_port)).err().unwrap();
    let text = e.to_string();
    assert!(text.contains("Permission denied"), "{text}");
    assert!(conf_files(&run_dir).is_empty());
    assert!(questions.asked().is_empty(), "the system ssh asked {:?}", questions.asked());
}
