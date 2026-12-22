//! Tunnels against real sshd servers in Docker.
//!
//! The tests marked `#[ignore]` need Docker. Run them with
//!
//! ```sh
//! cargo test -p kvero-ssh --test tunnels -- --ignored --test-threads=4
//! ```
//!
//! Each test starts its own containers (`kvero-test-…`). The machine's Docker has no address
//! pools left for new networks, so the private network is a shared network namespace instead:
//! the outer sshd publishes port 22 on a loopback port Docker picks; an echo service on port
//! 7777 and a second sshd on port 2222 join the outer sshd's namespace (`--network
//! container:…`) and are published nowhere, so they are reachable only from the outer sshd
//! (`localhost:7777`, `localhost:2222`). The second sshd is the target of the ProxyJump tests.
//! Keys, known_hosts (a machine-wide one too), ssh_config, the agent socket and a ControlMaster's
//! socket are throwaway files in a temp folder; the real `~/.ssh` and `/etc/ssh` are never read
//! or written. Everything is removed when the test ends, and a process a test starts (an agent,
//! a ControlMaster) is stopped by its pid. The sshd image is the one every Docker suite shares
//! (`kvero_testkit::sshd_image`), built once and kept as a cache.
//!
//! The tests without `#[ignore]` need no Docker.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use kvero_ssh::testing::ScriptedPrompter;
use kvero_ssh::{Cause, HostKeyDecision, HostKeyError, SshAuth, SshEnv, SshError, SshManager, SshOptions, SshProfile, Stage, Unreached, Via};
use kvero_testkit::{Containers, docker, keygen, known_hosts_line, sshd_image, unique_id, wait_for_banner, wait_listening};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

mod certificates;
mod system;

/// The echo service and the inner sshd, as the outer sshd sees them.
const TARGET: &str = "localhost";
const INNER_SSH_PORT: u16 = 2222;
const ECHO_PORT: u16 = 7777;
const KEY_PASSPHRASE: &str = "key-passphrase";

// ---------------------------------------------------------------------------------------------
// Docker rig

/// Containers and temp files of one test; removed on drop, also when the test fails.
struct Rig {
    /// First, so the containers go before the folder.
    containers: Containers,
    /// Makes this test's container names unique.
    id: String,
    dir: tempfile::TempDir,
    /// The published loopback port of the outer sshd.
    port: u16,
    sshd1: String,
    /// Plain key, passphrase key, and a key that only the agent holds.
    key: PathBuf,
    enc_key: PathBuf,
    agent_key: PathBuf,
}

impl Rig {
    fn start() -> Rig {
        Rig::start_with(&[])
    }

    /// Like [`Rig::start`], with `sshd_lines` put at the top of the outer sshd's config.
    fn start_with(sshd_lines: &[&str]) -> Rig {
        Rig::start_mounting(sshd_lines, None)
    }

    /// Like [`Rig::start_with`], with the folder `extra` (when given) mounted read-only at
    /// `/extra` in the outer sshd, for files its config names (a certified host key).
    fn start_mounting(sshd_lines: &[&str], extra: Option<&std::path::Path>) -> Rig {
        let image = sshd_image();
        let id = unique_id();
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("id_plain");
        let enc_key = dir.path().join("id_enc");
        let agent_key = dir.path().join("id_agent");
        let authorized = [keygen(&key, ""), keygen(&enc_key, KEY_PASSPHRASE), keygen(&agent_key, "")].join("\n");
        let mut containers = Containers::new();
        let sshd1 = format!("kvero-test-sshd1-{id}");
        let keys_env = format!("AUTHORIZED_KEYS={authorized}");
        let script;
        let mut command: Vec<&str> = Vec::new();
        if !sshd_lines.is_empty() {
            // Global options have to come before the config's `Match` block.
            script = format!(
                "printf '%s\\n' {} | cat - /etc/ssh/sshd_config_test > /tmp/c \
                 && mv /tmp/c /etc/ssh/sshd_config_test && exec /entry.sh",
                sshd_lines.iter().map(|l| format!("'{l}'")).collect::<Vec<_>>().join(" ")
            );
            command.extend(["sh", "-c", &script]);
        }
        let mount = extra.map(|d| format!("{}:/extra:ro", d.display()));
        let mut options = vec!["-p", "127.0.0.1::22", "-e", &keys_env];
        if let Some(m) = &mount {
            options.extend(["-v", m]);
        }
        let port = containers.run(&sshd1, &options, image, &command).published(22);
        let in_sshd1 = format!("container:{sshd1}");
        let listen = format!("TCP-LISTEN:{ECHO_PORT},fork,reuseaddr");
        containers.run(format!("kvero-test-echo-{id}"), &["--network", &in_sshd1], "alpine/socat", &[&listen, "EXEC:cat"]);
        let port_env = format!("SSHD_PORT={INNER_SSH_PORT}");
        containers.run(format!("kvero-test-sshd2-{id}"), &["--network", &in_sshd1, "-e", &keys_env, "-e", &port_env], image, &[]);
        let rig = Rig { containers, id, dir, port, sshd1, key, enc_key, agent_key };
        rig.wait_ready();
        rig
    }

    /// Starts a service on `port` behind the outer sshd that runs `command` (no commas or
    /// colons) for each connection, with its output going to the connection. Returns the
    /// container's name.
    fn service(&mut self, name: &str, port: u16, command: &str) -> String {
        let c = format!("kvero-test-{name}-{}", self.id);
        let (listen, system) = (format!("TCP-LISTEN:{port},fork,reuseaddr"), format!("SYSTEM:{command}"));
        let net = format!("container:{}", self.sshd1);
        self.containers.run(&c, &["--network", &net], "alpine/socat", &[&listen, &system]);
        wait_listening(&self.sshd1, port, name);
        c
    }

    /// Waits until the echo service and the inner sshd listen and the outer sshd answers with
    /// its banner.
    fn wait_ready(&self) {
        wait_listening(&self.sshd1, ECHO_PORT, "the echo service");
        wait_listening(&self.sshd1, INNER_SSH_PORT, "the inner sshd");
        wait_for_banner(self.port);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn env(&self) -> SshEnv {
        SshEnv { ssh_config: Some(self.path("ssh_config")), ..SshEnv::isolated(self.dir.path()) }
    }

    fn profile(&self, name: &str, auth: SshAuth) -> SshProfile {
        let mut p = SshProfile::new(name, "127.0.0.1", auth);
        p.port = Some(self.port);
        p.user = Some("tester".into());
        p
    }

    fn key_auth(&self) -> SshAuth {
        SshAuth::KeyFile { path: self.key.clone(), passphrase: None }
    }

    fn manager(&self, prompter: Arc<ScriptedPrompter>) -> SshManager {
        SshManager::new(self.env(), SshOptions::default(), prompter)
    }

    fn known_hosts(&self) -> String {
        std::fs::read_to_string(self.path("known_hosts")).unwrap_or_default()
    }

    /// Writes the test's ssh_config for the system ssh, `extra` (options for every host) first.
    /// The system ssh takes `~` from the passwd entry, not HOME: the forward's config includes
    /// this one, which holds every host to the keys the test gives it, and to no agent. The
    /// extra IdentityFile, a throwaway key the server does not take, keeps ssh from adding its
    /// default key files should a given key be missing.
    fn system_ssh_config(&self, extra: &str) {
        keygen(&self.path("no default keys"), "");
        std::fs::write(
            self.path("ssh_config"),
            format!("Host *\n{extra}  IdentitiesOnly yes\n  IdentityAgent none\n  IdentityFile \"{}\"\n", self.path("no default keys").display()),
        )
        .unwrap();
    }
}

/// A process the test started, such as an ssh ControlMaster; stopped by its pid when the test
/// ends, also when it fails.
struct Process(std::process::Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Answers an unknown host key with `host_key` and cancels every other question.
fn scripted(host_key: HostKeyDecision) -> Arc<ScriptedPrompter> {
    Arc::new(ScriptedPrompter::new(host_key))
}

/// Sends a line through the echo service and checks it comes back.
async fn echo<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, text: &str) {
    s.write_all(text.as_bytes()).await.unwrap();
    s.flush().await.unwrap();
    let mut buf = vec![0u8; text.len()];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut buf)).await.expect("echo timed out").unwrap();
    assert_eq!(String::from_utf8_lossy(&buf), text);
}

// ---------------------------------------------------------------------------------------------
// Tests that need Docker

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn key_file_auth_and_unknown_host_saved() {
    let rig = Rig::start();
    let prompter = scripted(HostKeyDecision::AcceptAndSave);
    let m = rig.manager(prompter.clone());
    let p = rig.profile("main", rig.key_auth());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "hello through ssh\n").await;
    // The second stream shares the session.
    let mut s2 = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s2, "second\n").await;
    let asked = prompter.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].starts_with(&format!("host key 127.0.0.1:{} ssh-ed25519 SHA256:", rig.port)));
    assert!(rig.known_hosts().starts_with(&format!("[127.0.0.1]:{} ssh-ed25519 ", rig.port)));

    // A new manager finds the saved key and asks nothing.
    let quiet = scripted(HostKeyDecision::Reject);
    let m2 = rig.manager(quiet.clone());
    let mut s3 = m2.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s3, "again\n").await;
    assert!(quiet.asked().is_empty());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn encrypted_key_asks_for_passphrase() {
    let rig = Rig::start();
    let pr = Arc::new(ScriptedPrompter::new(HostKeyDecision::AcceptOnce).with_passphrase(KEY_PASSPHRASE));
    let m = rig.manager(pr.clone());
    let p = rig.profile("enc", SshAuth::KeyFile { path: rig.enc_key.clone(), passphrase: None });
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "enc\n").await;
    assert!(pr.asked().iter().any(|a| a.starts_with("passphrase ")));
    // AcceptOnce leaves known_hosts alone.
    assert_eq!(rig.known_hosts(), "");

    // A wrong passphrase given in the profile is asked for once; without an answer it is an
    // authentication error that says so.
    let pr = scripted(HostKeyDecision::AcceptOnce);
    let m = rig.manager(pr.clone());
    let p = rig.profile("enc-wrong", SshAuth::KeyFile { path: rig.enc_key.clone(), passphrase: Some("nope".into()) });
    let e = m.open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Auth, "{e}");
    assert!(e.to_string().contains("wrong passphrase"), "{e}");
    assert!(!e.to_string().contains("nope"));
    assert_eq!(pr.asked().iter().filter(|a| a.starts_with("passphrase ")).count(), 1);

    // With the right answer the login goes on.
    let pr = Arc::new(ScriptedPrompter::new(HostKeyDecision::AcceptOnce).with_passphrase(KEY_PASSPHRASE));
    let m = rig.manager(pr.clone());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "enc-again\n").await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn password_auth_and_wrong_password() {
    let rig = Rig::start();
    let pr = Arc::new(ScriptedPrompter::new(HostKeyDecision::AcceptOnce).with_password("testpass"));
    let m = rig.manager(pr.clone());
    let p = rig.profile("pw", SshAuth::Password { password: None });
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "pw\n").await;
    assert!(pr.asked().iter().any(|a| a == &format!("password tester@127.0.0.1:{}", rig.port)));

    // A wrong stored password is asked for once; cancelling reports the refusal.
    let pr = scripted(HostKeyDecision::AcceptOnce);
    let m = rig.manager(pr.clone());
    let p = rig.profile("pw-wrong", SshAuth::Password { password: Some("wrong-secret".into()) });
    let e = m.open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), Stage::Auth, "{text}");
    assert!(text.contains("refused the remembered password") && text.contains("Tried: remembered password") && text.contains("publickey"), "{text}");
    assert!(!text.contains("wrong-secret"));
    assert_eq!(pr.asked().iter().filter(|a| a.starts_with("password ")).count(), 1);
    println!("wrong password error: {text}");

    // With the right answer the login goes on.
    let pr = Arc::new(ScriptedPrompter::new(HostKeyDecision::AcceptOnce).with_password("testpass"));
    let m = rig.manager(pr.clone());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "pw-again\n").await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn keyboard_interactive() {
    let rig = Rig::start();
    // User `kbd` gets no `password` method, only keyboard-interactive (PAM).
    let m = rig.manager(scripted(HostKeyDecision::AcceptOnce));
    let mut p = rig.profile("kbd", SshAuth::Password { password: Some("kbdpass".into()) });
    p.user = Some("kbd".into());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "kbd\n").await;

    // Without a stored password the prompts go to the prompter.
    let pr = Arc::new(ScriptedPrompter::new(HostKeyDecision::AcceptOnce).with_keyboard("kbdpass"));
    let m = rig.manager(pr.clone());
    let mut p = rig.profile("kbd2", SshAuth::Password { password: None });
    p.user = Some("kbd".into());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "kbd2\n").await;
    assert!(pr.asked().iter().any(|a| a.starts_with("kbd ")), "{:?}", pr.asked());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn agent_auth() {
    let rig = Rig::start();
    let sock = rig.path("agent.sock");
    let mut agent =
        tokio::process::Command::new("ssh-agent").arg("-D").arg("-a").arg(&sock).stdout(Stdio::null()).kill_on_drop(true).spawn().expect("ssh-agent");
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let st = Command::new("ssh-add").arg(&rig.agent_key).env("SSH_AUTH_SOCK", &sock).stderr(Stdio::null()).status().unwrap();
    assert!(st.success());
    let mut env = rig.env();
    env.agent_socket = Some(sock.clone());
    let m = SshManager::new(env, SshOptions::default(), scripted(HostKeyDecision::AcceptOnce));
    let mut s = m.open_stream(&rig.profile("agent", SshAuth::Agent), TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "agent\n").await;

    // Without an agent the error says so.
    let m = rig.manager(scripted(HostKeyDecision::AcceptOnce));
    let e = m.open_stream(&rig.profile("noagent", SshAuth::Agent), TARGET, ECHO_PORT).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Auth);
    assert!(e.to_string().contains("no SSH_AUTH_SOCK"), "{e}");
    agent.kill().await.ok();
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn proxy_jump_from_profile_and_from_ssh_config() {
    let rig = Rig::start();
    let pr = scripted(HostKeyDecision::AcceptAndSave);
    let m = rig.manager(pr.clone());
    let jump = rig.profile("jump", rig.key_auth());
    let mut inner = SshProfile::new("inner", TARGET, rig.key_auth());
    inner.port = Some(INNER_SSH_PORT);
    inner.user = Some("tester".into());
    inner.jump = Some(Box::new(jump.clone()));
    let mut s = m.open_stream(&inner, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "two hops\n").await;
    assert!(m.is_open("jump").await && m.is_open("inner").await);
    // Both hosts were asked about and saved, the inner one under its own name.
    let kh = rig.known_hosts();
    assert!(kh.contains(&format!("[127.0.0.1]:{} ", rig.port)), "{kh}");
    assert!(kh.contains(&format!("\n[{TARGET}]:{INNER_SSH_PORT} ")), "{kh}");

    // The same through ssh_config: an alias with ProxyJump and IdentityFile.
    std::fs::write(
        rig.path("ssh_config"),
        format!(
            "Host inner-alias\n  HostName {TARGET}\n  Port {INNER_SSH_PORT}\n  User tester\n  \
             ProxyJump tester@127.0.0.1:{}\n  IdentityFile {}\nHost 127.0.0.1\n  IdentityFile {}\n",
            rig.port,
            rig.key.display(),
            rig.key.display()
        ),
    )
    .unwrap();
    let m = rig.manager(scripted(HostKeyDecision::Reject));
    let p = SshProfile::new("via-config", "inner-alias", SshAuth::Default);
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "config hops\n").await;

    // A wrong inner host shows as a channel failure on the jump host.
    let mut bad = inner.clone();
    bad.name = "bad-inner".into();
    bad.host = "no-such-host".into();
    let e = m.open_stream(&bad, TARGET, ECHO_PORT).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Channel, "{e}");
    println!("wrong inner host: {e}");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn unknown_host_key_rejected_and_accepted_once() {
    let rig = Rig::start();
    let pr = scripted(HostKeyDecision::Reject);
    let m = rig.manager(pr.clone());
    let p = rig.profile("main", rig.key_auth());
    let e = m.open_stream(&p, TARGET, ECHO_PORT).await.err().unwrap();
    assert!(matches!(&e, SshError::HostKey(h) if matches!(**h, HostKeyError::Rejected { .. })), "{e}");
    assert_eq!(pr.asked().len(), 1);
    assert_eq!(rig.known_hosts(), "");

    let pr = scripted(HostKeyDecision::AcceptOnce);
    let m = rig.manager(pr.clone());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "once\n").await;
    assert_eq!(rig.known_hosts(), "");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn changed_host_key_is_a_hard_error() {
    let rig = Rig::start();
    // known_hosts holds another Ed25519 key for this host and port.
    let other = rig.path("other");
    let other_pub = keygen(&other, "");
    let mut f = other_pub.split_whitespace();
    let line = format!("[127.0.0.1]:{} {} {}\n", rig.port, f.next().unwrap(), f.next().unwrap());
    std::fs::write(rig.path("known_hosts"), &line).unwrap();
    let pr = scripted(HostKeyDecision::AcceptAndSave);
    let m = rig.manager(pr.clone());
    let e = m.open_stream(&rig.profile("main", rig.key_auth()), TARGET, ECHO_PORT).await.err().unwrap();
    assert!(matches!(&e, SshError::HostKey(h) if matches!(**h, HostKeyError::Changed { line: 1, .. })), "{e}");
    assert!(e.to_string().contains("CHANGED") && e.to_string().contains("ssh-keygen -R"), "{e}");
    // Not asked, and the file is untouched.
    assert!(pr.asked().is_empty());
    assert_eq!(rig.known_hosts(), line);
    println!("changed key error: {e}");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn wrong_target_port_is_a_channel_error() {
    let rig = Rig::start();
    let m = rig.manager(scripted(HostKeyDecision::AcceptOnce));
    let p = rig.profile("main", rig.key_auth());
    let e = m.open_stream(&p, TARGET, ECHO_PORT + 1).await.err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), Stage::Channel, "{text}");
    assert!(text.contains(&format!("{TARGET}:{}", ECHO_PORT + 1)), "{text}");
    assert!(text.contains("Connection refused"), "{text}");
    assert_eq!(e.cause(), Some(Cause::Refused), "{text}");
    println!("wrong port error: {text}");
    // The session is still fine for the right port.
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "still fine\n").await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn session_dropped_mid_stream_then_reconnect() {
    let rig = Rig::start();
    let m = rig.manager(scripted(HostKeyDecision::AcceptOnce));
    let p = rig.profile("main", rig.key_auth());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "before\n").await;
    // Kill the server side of the session.
    docker(&["exec", &rig.sshd1, "pkill", "-f", "sshd-session"]);
    let mut buf = [0u8; 16];
    let r = tokio::time::timeout(Duration::from_secs(10), s.read(&mut buf)).await.expect("no error in time");
    let e = r.expect_err("read should fail");
    assert_eq!(e.kind(), ErrorKind::ConnectionAborted, "{e}");
    assert!(e.to_string().contains("was lost"), "{e}");
    assert!(e.to_string().contains("closed without a word from the server"), "{e}");
    assert!(!e.to_string().contains("early eof"), "{e}");
    println!("dropped session read error: {e}");
    assert!(!m.is_open("main").await);
    // The next request opens a new session.
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "after\n").await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn idle_session_closes_after_grace() {
    let rig = Rig::start();
    let opts = SshOptions { idle_close: Duration::from_millis(500), ..SshOptions::default() };
    let m = SshManager::new(rig.env(), opts, scripted(HostKeyDecision::AcceptOnce));
    let p = rig.profile("main", rig.key_auth());
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "x\n").await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(m.is_open("main").await, "closed while in use");
    drop(s);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!m.is_open("main").await, "still open after the grace period");
}

/// Checks that a stream is `seq`'s output: decimal numbers counting up from 1, one per line.
struct SeqCheck {
    next: u64,
    line: Vec<u8>,
    bytes: u64,
}

impl SeqCheck {
    fn new() -> Self {
        SeqCheck { next: 1, line: Vec::new(), bytes: 0 }
    }

    fn feed(&mut self, data: &[u8]) {
        self.bytes += data.len() as u64;
        for &b in data {
            if b == b'\n' {
                let n: u64 = std::str::from_utf8(&self.line).ok().and_then(|t| t.parse().ok()).unwrap_or_else(|| panic!("not a number: {:?}", self.line));
                assert_eq!(n, self.next, "after {} bytes", self.bytes);
                self.next += 1;
                self.line.clear();
            } else {
                self.line.push(b);
            }
        }
    }
}

const FLOOD_PORT: u16 = 7778;
const BULK_PORT: u16 = 7779;

fn rss() -> u64 {
    kvero_platform::memory::rss().expect("resident set size")
}

/// One channel that nobody reads while its service sends without end must not hold up the
/// session: another channel keeps echoing promptly, a new one can be opened, keepalives in both
/// directions keep the session alive, and memory stays bounded. Read again, the unread channel
/// delivers its data in order, and dropped, it ends cleanly.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn unread_channel_does_not_stall_the_session() {
    // The server drops a client that leaves three keepalives in a row unanswered for 2 s each.
    let mut rig = Rig::start_with(&["ClientAliveInterval 2", "ClientAliveCountMax 3"]);
    let flood = rig.service("flood", FLOOD_PORT, "seq 1 4000000000");
    let opts = SshOptions { keepalive: Duration::from_secs(1), ..SshOptions::default() };
    let m = SshManager::new(rig.env(), opts, scripted(HostKeyDecision::AcceptOnce));
    let p = rig.profile("main", rig.key_auth());

    let mut unread = m.open_stream(&p, TARGET, FLOOD_PORT).await.unwrap();
    let mut check = SeqCheck::new();
    let mut buf = vec![0u8; 64 * 1024];
    while check.bytes < 1024 * 1024 {
        let n = unread.read(&mut buf).await.unwrap();
        check.feed(&buf[..n]);
    }
    // From here on the flood channel is not read: its window fills and the server stops.
    let mut s = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
    echo(&mut s, "warm up\n").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let rss_start = rss();
    let mut rss_max = rss_start;

    let start = tokio::time::Instant::now();
    let mut slowest = Duration::ZERO;
    let mut rounds = 0u32;
    let mut opened_third = false;
    while start.elapsed() < Duration::from_secs(65) {
        let t = start.elapsed();
        // A quiet stretch, longer than either side's keepalive limit: only keepalives flow.
        if (Duration::from_secs(20)..Duration::from_secs(32)).contains(&t) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        }
        let before = tokio::time::Instant::now();
        echo(&mut s, &format!("round {rounds}\n")).await;
        slowest = slowest.max(before.elapsed());
        rounds += 1;
        if !opened_third && t > Duration::from_secs(40) {
            let mut third = m.open_stream(&p, TARGET, ECHO_PORT).await.unwrap();
            echo(&mut third, "third channel\n").await;
            opened_third = true;
        }
        rss_max = rss_max.max(rss());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(opened_third);
    assert!(m.is_open("main").await, "the session ended during the stall");
    let grown = rss_max.saturating_sub(rss_start);
    println!(
        "stall: {rounds} echo rounds, slowest {slowest:?}; resident memory {} MiB at the start, \
         grew by at most {} KiB",
        rss_start / (1024 * 1024),
        grown / 1024
    );
    assert!(slowest < Duration::from_secs(1), "slowest echo {slowest:?}");
    assert!(grown < 16 * 1024 * 1024, "memory grew by {grown} bytes");

    // Read again: the data continues where it stopped, nothing lost or repeated.
    let resumed = tokio::time::Instant::now();
    while check.bytes < 64 * 1024 * 1024 {
        let n = tokio::time::timeout(Duration::from_secs(10), unread.read(&mut buf)).await.expect("the unread channel did not resume").unwrap();
        assert!(n > 0, "the unread channel ended");
        check.feed(&buf[..n]);
    }
    println!("resumed: read up to {} MiB (number {}) in {:?}", check.bytes / (1024 * 1024), check.next - 1, resumed.elapsed());

    // Dropped, the channel closes: the service's `seq` ends, the session stays.
    let running = |ps: &str| ps.lines().any(|l| l.contains("seq 1") && !l.trim_start().starts_with("socat"));
    assert!(running(&docker(&["exec", &flood, "ps", "-o", "args"])));
    drop(unread);
    let mut ended = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if !running(&docker(&["exec", &flood, "ps", "-o", "args"])) {
            ended = true;
            break;
        }
    }
    assert!(ended, "the service still runs after the channel was dropped");
    echo(&mut s, "after the drop\n").await;
    assert!(m.is_open("main").await);
}

/// The throughput of one channel that is read as fast as possible: 1 GiB from `/dev/zero`.
/// Prints the rate; run it alone for numbers worth writing down:
/// `cargo test --release -p kvero-ssh --test tunnels -- --ignored --nocapture throughput`.
#[tokio::test(flavor = "current_thread")]
#[ignore = "needs Docker; see the file header"]
async fn throughput_of_one_channel() {
    const SIZE: u64 = 1 << 30;
    let mut rig = Rig::start();
    rig.service("bulk", BULK_PORT, &format!("head -c {SIZE} /dev/zero"));
    let m = rig.manager(scripted(HostKeyDecision::AcceptOnce));
    let p = rig.profile("main", rig.key_auth());
    let mut buf = vec![0u8; 256 * 1024];
    for round in 0..3 {
        let mut s = m.open_stream(&p, TARGET, BULK_PORT).await.unwrap();
        let start = std::time::Instant::now();
        let mut total = 0u64;
        loop {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            total += n as u64;
        }
        let secs = start.elapsed().as_secs_f64();
        assert_eq!(total, SIZE);
        println!("throughput round {round}: {} MiB in {secs:.2} s = {:.0} MiB/s", total >> 20, total as f64 / secs / (1024.0 * 1024.0));
    }
}

// ---------------------------------------------------------------------------------------------
// Tests without Docker

#[tokio::test(flavor = "current_thread")]
async fn dns_failure_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let env = SshEnv::isolated(dir.path());
    let m = SshManager::new(env, SshOptions::default(), scripted(HostKeyDecision::Reject));
    let p = SshProfile::new("dns", "no-such-host.invalid", SshAuth::Agent);
    let e = m.open_stream(&p, "db", 5432).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Dns, "{e}");
}

#[tokio::test(flavor = "current_thread")]
async fn tcp_failure_is_named() {
    // A port that was free a moment ago: nothing listens there.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let dir = tempfile::tempdir().unwrap();
    let env = SshEnv::isolated(dir.path());
    let m = SshManager::new(env, SshOptions::default(), scripted(HostKeyDecision::Reject));
    let mut p = SshProfile::new("tcp", "127.0.0.1", SshAuth::Agent);
    p.port = Some(port);
    let e = m.open_stream(&p, "db", 5432).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Tcp, "{e}");
    assert!(e.to_string().contains(&format!("127.0.0.1:{port}")), "{e}");
}

#[tokio::test(flavor = "current_thread")]
async fn jump_loop_is_a_config_error() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config");
    std::fs::write(&cfg, "Host a\n  ProxyJump b\nHost b\n  ProxyJump a\n").unwrap();
    let env = SshEnv { ssh_config: Some(cfg), ..SshEnv::isolated(dir.path()) };
    let m = SshManager::new(env, SshOptions::default(), scripted(HostKeyDecision::Reject));
    let e = m.open_stream(&SshProfile::new("a", "a", SshAuth::Default), "db", 1).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Config, "{e}");
    assert!(e.to_string().contains("loop"), "{e}");
}
